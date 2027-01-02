use std::sync::{Arc, Weak};

use glam::DVec3;
use parking_lot::{MappedMutexGuard, MutexGuard};
use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_macros::entity_behavior;
use steel_registry::data_components::vanilla_components::INTANGIBLE_PROJECTILE;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_entity_data::{AbstractArrowEntityData, ThrownTridentEntityData};
use steel_registry::{sound_events, vanilla_damage_types, vanilla_entities, vanilla_items};
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;

use crate::enchantment_helper::{self, EnchantmentDamageContext, EnchantmentPostAttackContext};
use crate::entity::damage::DamageSource;
use crate::entity::prelude::*;
use crate::entity::projectile::arrow::{self, AbstractArrow};
use crate::entity::projectile::{
    ArrowBase, ArrowPickup, ProjectileDeflection, ProjectileProps, ProjectileTable,
    THROWN_ITEM_SPAWN_EYE_OFFSET,
};
use crate::entity::{
    EntityBase, EntityHitResult, EntityProps, EntityTable, FromEntityBase, Living, ProjectileBase,
    RemovalReason, SharedEntity,
};
use crate::inventory::container::Container as _;
use crate::player::Player;
use crate::world::World;

const WATER_INERTIA: f32 = 0.99;
const TRIDENT_DAMAGE: f32 = 8.0;

// Loyalty is stored in a signed byte.
const MAX_LOYALTY: i32 = i8::MAX as i32;
const RETURN_VELOCITY_SCALE: f64 = 0.95;
const RETURN_Y_LIFT: f64 = 0.015;
const RETURN_ACCELERATION: f64 = 0.05;
const RETURN_SOUND_VOLUME: f32 = 10.0;

const DEALT_DAMAGE_GROUND_TIME: i32 = 4;
const OWNER_PICKUP_DISTANCE: f64 = 1.0;
const HIT_DEFLECTION_POWER: DVec3 = DVec3::new(0.02, 0.2, 0.02);

#[derive(Default)]
struct ThrownTridentState {
    dealt_damage: bool,
    return_tick_count: i32,
}

/// A thrown trident.
#[entity_behavior(class = "ThrownTrident")]
#[derive(Entity)]
#[entity(save = Self::save_thrown_trident, load = Self::load_thrown_trident)]
pub struct ThrownTridentEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile_base: ProjectileBase,
    #[entity(component)]
    arrow_base: ArrowBase,
    /// Synced loyalty and glint.
    entity_data: SyncMutex<ThrownTridentEntityData>,
    state: SyncMutex<ThrownTridentState>,
}

impl FromEntityBase for ThrownTridentEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        Self {
            base,
            entity_type,
            projectile_base: ProjectileBase::new(),
            arrow_base: ArrowBase::new(
                &sound_events::ITEM_TRIDENT_HIT_GROUND,
                ItemStack::with_count(&vanilla_items::TRIDENT, 1),
            ),
            entity_data: SyncMutex::new(ThrownTridentEntityData::new()),
            state: SyncMutex::new(ThrownTridentState::default()),
        }
    }
}

impl ThrownTridentEntity {
    /// Creates a trident owned by `owner`.
    #[must_use]
    pub fn from_owner(
        id: i32,
        world: Weak<World>,
        trident_item: &mut ItemStack,
        owner: &SharedEntity,
    ) -> Arc<Self> {
        let spawn_position = owner
            .position()
            .with_y(owner.eye_y() - THROWN_ITEM_SPAWN_EYE_OFFSET);
        let entity = Self::new(&vanilla_entities::TRIDENT, id, spawn_position, world);
        entity.set_pickup_item_stack(trident_item.clone());
        entity.apply_components_from_item_stack(trident_item);
        if trident_item.has(INTANGIBLE_PROJECTILE) {
            trident_item.remove(INTANGIBLE_PROJECTILE);
            entity.arrow_base().set_pickup(ArrowPickup::CreativeOnly);
        }
        entity.apply_item_data(trident_item);
        entity.projectile().set_owner(Some(owner));
        entity
    }

    fn apply_item_data(&self, trident_item: &ItemStack) {
        let loyalty = self.get_loyalty_from_item(trident_item);
        let mut data = self.entity_data.lock();
        data.id_loyalty.set(loyalty);
        data.id_foil.set(trident_item.has_foil());
    }

    fn get_loyalty_from_item(&self, trident_item: &ItemStack) -> i8 {
        let acceleration =
            enchantment_helper::get_trident_return_to_owner_acceleration(trident_item, self);
        acceleration.clamp(0, MAX_LOYALTY) as i8
    }

    #[must_use]
    fn loyalty(&self) -> i32 {
        i32::from(*self.entity_data.lock().id_loyalty.get())
    }

    fn is_acceptable_return_owner(owner: &SharedEntity) -> bool {
        if !owner.is_alive() {
            return false;
        }
        owner.cast::<Player>().is_none() || !owner.is_spectator()
    }

    /// Returns `false` when the owner picked it up.
    fn loyalty_tick(&self) -> bool {
        let loyalty = self.loyalty();
        let dealt_damage = self.state.lock().dealt_damage;
        if loyalty <= 0 || !(dealt_damage || self.no_physics()) {
            return true;
        }
        let Some(current_owner) = self.projectile().owner() else {
            return true;
        };

        if !Self::is_acceptable_return_owner(&current_owner) {
            if self.arrow_base().pickup() == ArrowPickup::Allowed {
                let _ = self.spawn_at_location_with_offset(
                    self.arrow_base().pickup_item_stack(),
                    arrow::PICKUP_SPAWN_OFFSET,
                );
            }
            self.set_removed(RemovalReason::Discarded);
            return true;
        }

        let position = self.position();
        let eye_position = current_owner.position().with_y(current_owner.eye_y());
        if current_owner.cast::<Player>().is_none() {
            let owner_box = current_owner.bounding_box();
            if position.distance(eye_position) < owner_box.width() + OWNER_PICKUP_DISTANCE {
                self.set_removed(RemovalReason::Discarded);
                return false;
            }
        }

        self.set_no_physics(true);
        let to_owner = eye_position - position;
        if let Err(error) = self.try_set_position(DVec3::new(
            position.x,
            position.y + to_owner.y * RETURN_Y_LIFT * f64::from(loyalty),
            position.z,
        )) {
            log::debug!(
                "Rejected trident loyalty reposition for entity {}: {error}",
                self.id()
            );
        }
        let direction = to_owner.normalize_or_zero();
        self.set_velocity(
            self.velocity() * RETURN_VELOCITY_SCALE
                + direction * (RETURN_ACCELERATION * f64::from(loyalty)),
        );

        let play_return_sound = {
            let mut state = self.state.lock();
            let play = state.return_tick_count == 0;
            state.return_tick_count += 1;
            play
        };
        if play_return_sound {
            self.play_sound(&sound_events::ITEM_TRIDENT_RETURN, RETURN_SOUND_VOLUME, 1.0);
        }
        true
    }

    fn entity_tick(&self) {
        if self.arrow_base().in_ground_time() > DEALT_DAMAGE_GROUND_TIME {
            self.state.lock().dealt_damage = true;
        }
        if !self.loyalty_tick() {
            return;
        }
        arrow::tick(self);
    }

    fn save_thrown_trident(&self, nbt: &mut NbtCompound) {
        arrow::save(self, nbt);
        nbt.insert("DealtDamage", i8::from(self.state.lock().dealt_damage));
    }

    fn load_thrown_trident(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        arrow::load(self, nbt);
        self.state.lock().dealt_damage = nbt
            .byte_value("DealtDamage")
            .is_some_and(|value| value != 0);

        let loyalty = self.get_loyalty_from_item(&self.arrow_base().pickup_item_stack());
        self.entity_data.lock().id_loyalty.set(loyalty);
    }

    fn on_hit_entity(&self, entity: &SharedEntity, _location: DVec3) {
        // Tridents survive impact, so they don't reuse the arrow hit path.
        let Some(world) = entity.level() else {
            return;
        };
        let Some(shared) = self.shared() else {
            return;
        };

        let owner = self.projectile().owner();
        let causing_entity = owner.clone().unwrap_or_else(|| Arc::clone(&shared));
        let damage_source = DamageSource::environment(&vanilla_damage_types::TRIDENT)
            .with_direct_entity(shared)
            .with_causing_entity(causing_entity);

        let weapon_item = self.arrow_base().pickup_item_stack();
        let context = EnchantmentDamageContext::new(
            entity.entity_type(),
            owner.as_ref().map(|owner| owner.entity_type()),
            Some(self.entity_type()),
            &damage_source,
        );
        let damage = enchantment_helper::modify_damage(&weapon_item, &context, TRIDENT_DAMAGE);

        self.state.lock().dealt_damage = true;
        let was_hurt = entity.hurt(&world, &damage_source, damage);
        if was_hurt {
            let post_attack = EnchantmentPostAttackContext::new(entity, &damage_source);
            let on_break = |_item: &ItemStack| self.kill(&world);
            enchantment_helper::do_post_attack_effects_with_item_source_on_break(
                &world,
                entity.as_ref(),
                Some(weapon_item),
                &post_attack,
                Some(&on_break),
            );

            if let Some(mob) = entity.cast::<Living<'_>>() {
                arrow::do_knockback(self, &mob, &damage_source);
                self.do_post_hurt_effects(&mob);
            }
        }

        if entity.projectile_receives_side_effects_on_hit(was_hurt) {
            self.play_sound(&sound_events::ITEM_TRIDENT_HIT, 1.0, 1.0);
            let owner_reference = self.projectile().owner_reference();
            let _ = self.projectile().deflect_with_power(
                ProjectileDeflection::Reverse,
                Some(entity.as_ref()),
                owner_reference,
                false,
                HIT_DEFLECTION_POWER,
            );
        }
    }
}

impl EntityTable for ThrownTridentEntity {
    type Layer = AbstractArrowLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        tick: Self::entity_tick,
        player_touch: |trident, player| {
            if trident.projectile().owned_by(player.as_ref())
                || trident.projectile().owner().is_none()
            {
                arrow::player_touch(trident, player);
            }
        },
        ..arrow::entity_props()
    };
}

impl ProjectileTable for ThrownTridentEntity {
    // TODO: support channeling on entity and lightning rod hits once required enchantment conditions, entity summoning and blockhit effects are impl
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit_entity: Self::on_hit_entity,
        ..arrow::projectile_props()
    };
}

impl AbstractArrow for ThrownTridentEntity {
    fn abstract_arrow_data(&self) -> MappedMutexGuard<'_, AbstractArrowEntityData> {
        MutexGuard::map(self.entity_data.lock(), |data| data.abstract_arrow_mut())
    }

    fn water_inertia(&self) -> f32 {
        WATER_INERTIA
    }

    fn tick_despawn(&self) {
        if self.arrow_base().pickup() != ArrowPickup::Allowed || self.loyalty() <= 0 {
            arrow::tick_despawn(self);
        }
    }

    fn try_pickup(&self, player: &Arc<Player>) -> bool {
        if arrow::try_pickup(self, player) {
            return true;
        }
        let mut item = self.arrow_base().pickup_item_stack();
        self.no_physics()
            && self.projectile().owned_by(player.as_ref())
            && player.inventory.lock().add(&mut item)
    }

    fn find_hit_entity(&self, from: DVec3, to: DVec3) -> Option<EntityHitResult> {
        if self.state.lock().dealt_damage {
            return None;
        }
        arrow::find_hit_entity(self, from, to)
    }

    fn find_hit_entities(&self, from: DVec3, to: DVec3) -> Vec<EntityHitResult> {
        self.find_hit_entity(from, to).into_iter().collect()
    }

    fn get_weapon_item(&self) -> Option<ItemStack> {
        Some(self.arrow_base().pickup_item_stack())
    }
}
