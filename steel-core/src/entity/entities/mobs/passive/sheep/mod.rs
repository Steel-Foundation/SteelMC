//! Vanilla Sheep entity: wool color, shearing and eating grass.

mod color_spawn_rules;

use std::sync::Arc;

use glam::DVec3;
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::data_components::DataComponentMap;
use steel_registry::data_components::vanilla_components::{DYE, SHEEP_COLOR};
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_data::SheepEntityData;
use steel_registry::vanilla_item_tags::ItemTag;
use steel_registry::{DyeColor, REGISTRY, TaggedRegistryExt, sound_events, vanilla_items};
use steel_utils::BlockPos;
use steel_utils::BlockStateId;
use steel_utils::Downcast as _;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtNumeric as _;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::random::legacy_random::LegacyRandom;
use steel_utils::types::InteractionHand;

use crate::behavior::InteractionResult;
use crate::entity::EntitySpawnReason;
use crate::entity::EntityTable;
use crate::entity::LivingTable;
use crate::entity::MobTable;
use crate::entity::SpawnGroupData;
use crate::entity::ageable;
use crate::entity::ageable::{Age, Ageable, AgeableProps, AgeableTable};
use crate::entity::ai::goal::{
    BreedGoal, EatBlockGoal, FloatGoal, FollowParentGoal, LookAtPlayerGoal, PanicGoal,
    RandomLookAroundGoal, TemptGoal, WaterAvoidingRandomStrollGoal,
};
use crate::entity::animal::{self, AnimalProps, AnimalTable, Breeding};
use crate::entity::mob;
use crate::entity::prelude::*;
use crate::entity::shearable::{self, Shearable};
use crate::entity::{
    EntityBase, EntityProps, LivingEntityBase, LivingProps, MobBase, MobProps, SharedEntity,
    SpawnRule,
};
use crate::loot::vanilla_loot_tables;
use crate::player::Player;
use crate::world::{DifficultyInstance, World};
use crate::worldgen::spawn::finalize::{
    DEFAULT_AGEABLE_GROUP_DATA, Sample, SpawnGroupFactory, typed_initializer, with_ageable_group,
};
use crate::worldgen::spawn::rules::WorldgenSpawnRule;

/// Low 4 bits of the synced wool byte: the wool color id.
const COLOR_ID_MASK: i8 = 0x0F;
/// Bit 5 of the synced wool byte: sheared.
const SHEARED_BIT: i8 = 0x10;
const ATE_AGE_UP_SECONDS: i32 = 60;

/// Vanilla sheep entity.
#[entity_behavior(class = "Sheep", spawn_rule)]
#[derive(Entity)]
#[entity(save = Self::save_sheep, load = Self::load_sheep)]
pub struct SheepEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    living_base: LivingEntityBase,
    #[entity(component)]
    mob_base: MobBase,
    #[entity(component)]
    age: Age,
    #[entity(component)]
    breeding: Breeding,
    entity_data: SyncMutex<SheepEntityData>,
}

impl FromEntityBase for SheepEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = SheepEntityData::new();
        let living_base = LivingEntityBase::new(entity_type, &mut entity_data);
        Self {
            base,
            entity_type,
            living_base,
            mob_base: MobBase::new(Self::construct),
            age: Age::new(),
            breeding: Breeding::new(),
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl AgeableTable for SheepEntity {
    const AGEABLE: AgeableProps<Self> = AgeableProps {
        breed_offspring: Self::ageable_breed_offspring,
        ..animal::ageable_props()
    };
}

impl AnimalTable for SheepEntity {
    const ANIMAL: AnimalProps<Self> = AnimalProps {
        is_food: |_, item_stack| Self::is_food(item_stack),
        ..AnimalProps::new()
    };
}

impl SheepEntity {
    /// Vanilla `SpawnPlacements` predicate: `Animal.checkAnimalSpawnRules`.
    pub(crate) const SPAWN_RULE: SpawnRule = |entity_type, level, spawn_reason, pos, random| {
        animal::check_animal_spawn_rules(entity_type, level, spawn_reason, pos, random)
    };

    pub(crate) const WORLDGEN_SPAWN_RULE: WorldgenSpawnRule =
        WorldgenSpawnRule::new(|level, spawn_reason, pos| {
            animal::check_animal_spawn_placement(level, spawn_reason, pos)
        });

    pub(crate) const WORLDGEN_SPAWN_GROUP: SpawnGroupFactory = |run| {
        with_ageable_group(run, DEFAULT_AGEABLE_GROUP_DATA, (), |(), _, context| {
            let color = color_spawn_rules::sheep_color(Some(context.biome), context.random);
            Sample::typed(typed_initializer(move |sheep: &Self| {
                sheep.set_color(color);
            }))
        });
    };

    /// `Mob`'s constructor registers goals before `Animal`'s sets its malus.
    fn construct(mob_base: &MobBase) {
        Self::register_goals(mob_base);
        animal::construct(mob_base);
    }

    /// `Sheep.isFood`.
    #[must_use]
    pub fn is_food(item_stack: &ItemStack) -> bool {
        REGISTRY
            .items
            .is_in_tag(item_stack.item(), ItemTag::SHEEP_FOOD)
    }

    /// The wool color.
    #[must_use]
    pub fn color(&self) -> DyeColor {
        DyeColor::by_id(i32::from(
            *self.entity_data.lock().wool.get() & COLOR_ID_MASK,
        ))
    }

    /// Sets the wool color, keeping the sheared bit.
    pub fn set_color(&self, color: DyeColor) {
        let mut entity_data = self.entity_data.lock();
        let current = *entity_data.wool.get();
        entity_data
            .wool
            .set((current & !COLOR_ID_MASK) | ((color.id() & 15) as i8));
    }

    /// Whether the wool has been sheared off.
    #[must_use]
    pub fn is_sheared(&self) -> bool {
        (*self.entity_data.lock().wool.get() & SHEARED_BIT) != 0
    }

    /// Sets the sheared state, keeping the color bits.
    pub fn set_sheared(&self, sheared: bool) {
        let mut entity_data = self.entity_data.lock();
        let current = *entity_data.wool.get();
        let next = if sheared {
            current | SHEARED_BIT
        } else {
            current & !SHEARED_BIT
        };
        entity_data.wool.set(next);
    }

    /// `Sheep.registerGoals`.
    fn register_goals(mob_base: &MobBase) {
        let goal_selector = mob_base.goal_selector();
        goal_selector.add_goal(0, FloatGoal::new(mob_base));
        goal_selector.add_goal(1, PanicGoal::new(1.25));
        goal_selector.add_goal(2, BreedGoal::new(1.0));
        goal_selector.add_goal(3, TemptGoal::new(1.1, Self::is_food, false));
        goal_selector.add_goal(4, FollowParentGoal::new(1.1));
        goal_selector.add_goal(5, EatBlockGoal::new());
        goal_selector.add_goal(6, WaterAvoidingRandomStrollGoal::new(1.0));
        goal_selector.add_goal(7, LookAtPlayerGoal::new(6.0));
        goal_selector.add_goal(8, RandomLookAroundGoal::new());
    }

    /// `Sheep.mobInteract` before `super`: shears always end the interaction.
    fn shear_by_player(&self, player: &Player, hand: InteractionHand) -> Option<InteractionResult> {
        let holds_shears = player
            .inventory
            .lock()
            .get_item_in_hand(hand)
            .is(&vanilla_items::SHEARS);
        if !holds_shears {
            return None;
        }
        Some(if self.ready_for_shearing() {
            shearable::shear_by_player(self, player, hand);
            InteractionResult::SuccessServer
        } else {
            InteractionResult::Consume
        })
    }

    /// Dyes the wool with a held `sheep_wool_dyes` item, consuming the click even
    /// when the color would not change.
    fn dye_by_player(&self, player: &Player, hand: InteractionHand) -> Option<InteractionResult> {
        let mut inventory = player.inventory.lock();
        let stack = inventory.get_item_in_hand_mut(hand);
        if !stack.item().has_tag(ItemTag::SHEEP_WOOL_DYES) || !self.is_alive() || self.is_sheared()
        {
            return None;
        }
        let Some(color) = stack
            .get(DYE)
            .copied()
            .filter(|color| *color != self.color())
        else {
            return Some(InteractionResult::Consume);
        };
        stack.shrink_one();
        drop(inventory);

        self.set_color(color);
        if let Some(world) = self.level() {
            world.play_sound_at(
                &sound_events::ITEM_DYE_USE,
                SoundSource::Players,
                self.position(),
                1.0,
                1.0,
                Some(player.id()),
            );
        }
        Some(InteractionResult::Success)
    }

    /// `Sheep.ate`: after `super`, eating grass regrows the wool and speeds up
    /// a lamb's growth.
    fn mob_ate(&self) {
        mob::ate(self);
        self.set_sheared(false);
        let ageable = self.ageable();
        if ageable.can_age_up() {
            ageable.age_up(ATE_AGE_UP_SECONDS, false);
        }
    }

    /// `Sheep.finalizeSpawn` before `super`: the wool color for the biome.
    fn pick_spawn_color(&self, world: &World) {
        let biome = world.biome_at(self.block_position());
        let mut random = LegacyRandom::from_seed(rand::random());
        self.set_color(color_spawn_rules::sheep_color(biome, &mut random));
    }

    /// `Sheep.getBreedOffspring`: a lamb with the parents' colors mixed.
    fn ageable_breed_offspring(
        &self,
        world: &Arc<World>,
        partner: &Ageable<'_>,
    ) -> Option<SharedEntity> {
        let offspring = self.ageable().create_offspring(world)?;
        if let (Some(mate_color), Some(lamb)) = (
            partner.entity().downcast_ref::<Self>().map(Self::color),
            offspring.downcast_ref::<Self>(),
        ) {
            lamb.set_color(DyeColor::get_mixed_color(self.color(), mate_color));
        }
        Some(offspring)
    }

    fn mob_interact(&self, player: &Player, hand: InteractionHand) -> InteractionResult {
        if let Some(result) = self.shear_by_player(player, hand) {
            return result;
        }
        if let Some(result) = self.dye_by_player(player, hand) {
            return result;
        }
        animal::mob_interact(self, player, hand)
    }

    /// `Sheep.finalizeSpawn` picks the wool color before `super`.
    fn mob_finalize_spawn(
        &self,
        world: &Arc<World>,
        difficulty: DifficultyInstance,
        reason: EntitySpawnReason,
        group_data: Option<SpawnGroupData>,
    ) -> Option<SpawnGroupData> {
        self.pick_spawn_color(world);
        ageable::finalize_spawn(self, world, difficulty, reason, group_data)
    }

    fn entity_collect_implicit_item_components(&self, components: &mut DataComponentMap) {
        components.set(SHEEP_COLOR, Some(self.color()));
    }

    fn entity_apply_implicit_item_components(&self, item_stack: &ItemStack) {
        if let Some(color) = item_stack.get(SHEEP_COLOR) {
            self.set_color(*color);
        }
    }

    fn entity_play_step_sound(&self, _: BlockPos, _: BlockStateId) {
        self.play_sound(&sound_events::ENTITY_SHEEP_STEP, 0.15, 1.0);
    }

    fn save_sheep(&self, nbt: &mut NbtCompound) {
        nbt.insert("Sheared", i8::from(self.is_sheared()));
        // `DyeColor.LEGACY_ID_CODEC`: the color id as a byte.
        nbt.insert("Color", self.color().id() as i8);
    }

    fn load_sheep(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        self.set_sheared(nbt.byte_value("Sheared").is_some_and(|value| value != 0));
        self.set_color(DyeColor::by_id(i32::from(
            nbt.get("Color").and_then(|tag| tag.codec_i8()).unwrap_or(0),
        )));
    }
}

impl MobTable for SheepEntity {
    const MOB: MobProps<Self> = MobProps {
        ambient_sound: |_| Some(&sound_events::ENTITY_SHEEP_AMBIENT),
        mob_interact: Self::mob_interact,
        finalize_spawn: Self::mob_finalize_spawn,
        ate: Self::mob_ate,
        ..animal::mob_props()
    };
}

impl LivingTable for SheepEntity {
    const LIVING: LivingProps<Self> = LivingProps {
        hurt_sound: |_, _| Some(&sound_events::ENTITY_SHEEP_HURT),
        death_sound: |_| Some(&sound_events::ENTITY_SHEEP_DEATH),
        sheep_loot_state: |sheep| Some((sheep.color(), sheep.is_sheared())),
        ..animal::living_props()
    };
}

impl Shearable for SheepEntity {
    /// `Sheep.shear`: drops each sheared item one at a time with a small random push.
    fn shear(&self, world: &World, sound_source: SoundSource, tool: &ItemStack) {
        world.play_sound_at(
            &sound_events::ENTITY_SHEEP_SHEAR,
            sound_source,
            self.position(),
            1.0,
            1.0,
            None,
        );
        for drop in self
            .living()
            .shearing_loot(&vanilla_loot_tables::SHEARING_SHEEP, tool)
        {
            for _ in 0..drop.count() {
                let Some(item) = self.spawn_at_location(drop.copy_with_count(1), 1.0) else {
                    continue;
                };
                let jitter = DVec3::new(
                    f64::from((rand::random::<f32>() - rand::random::<f32>()) * 0.1),
                    f64::from(rand::random::<f32>() * 0.05),
                    f64::from((rand::random::<f32>() - rand::random::<f32>()) * 0.1),
                );
                item.set_velocity(item.velocity() + jitter);
            }
        }
        self.set_sheared(true);
    }

    fn ready_for_shearing(&self) -> bool {
        !self.is_sheared() && !self.animal().is_baby()
    }
}

impl EntityTable for SheepEntity {
    type Layer = AnimalLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        apply_implicit_item_components: Self::entity_apply_implicit_item_components,
        collect_implicit_item_components: Self::entity_collect_implicit_item_components,
        play_step_sound: Self::entity_play_step_sound,
        ..animal::entity_props()
    };
}

#[cfg(test)]
mod tests;
