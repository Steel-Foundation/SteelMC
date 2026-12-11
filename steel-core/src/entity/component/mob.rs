//! State shared by mobs, including their goals, navigation and persistence fields.

use std::sync::Arc;

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::{NbtCompound, NbtTag};

use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtNumeric as _;
use steel_utils::{BlockPos, DowncastType, DowncastTypeKey, Identifier};

use super::Component;
use crate::entity::ai::control::MobControls;
use crate::entity::ai::goal::GoalSelector;
use crate::entity::ai::navigation::PathNavigation;
use crate::entity::ai::path::PathfindingMalus;
use crate::entity::ai::sensing::Sensing;
use crate::entity::leash::LeashSlot;
use crate::entity::mob::Mob;
use crate::entity::{Entity, Living, SharedEntity, WeakEntity};
use crate::inventory::equipment::EquipmentSlot;

const PRESERVE_ITEM_DROP_CHANCE: f32 = 2.0;
const PRESERVE_ITEM_DROP_CHANCE_THRESHOLD: f32 = 1.0;
const DEFAULT_EQUIPMENT_DROP_CHANCE: f32 = 0.085;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::entity) struct DropChances {
    by_equipment: [f32; EquipmentSlot::ALL.len()],
}

impl DropChances {
    const DEFAULT: Self = Self {
        by_equipment: [DEFAULT_EQUIPMENT_DROP_CHANCE; EquipmentSlot::ALL.len()],
    };

    #[must_use]
    pub(in crate::entity) const fn by_equipment(self, slot: EquipmentSlot) -> f32 {
        self.by_equipment[slot.index()]
    }

    pub(in crate::entity) const fn set_guaranteed_drop(&mut self, slot: EquipmentSlot) {
        self.by_equipment[slot.index()] = PRESERVE_ITEM_DROP_CHANCE;
    }

    pub(in crate::entity) fn set_equipment_chance(
        &mut self,
        slot: EquipmentSlot,
        chance: f32,
    ) -> bool {
        if chance < 0.0 {
            return false;
        }

        self.by_equipment[slot.index()] = chance;
        true
    }

    #[must_use]
    pub(in crate::entity) fn is_preserved(self, slot: EquipmentSlot) -> bool {
        self.by_equipment(slot) > PRESERVE_ITEM_DROP_CHANCE_THRESHOLD
    }

    pub(in crate::entity) fn save(self, nbt: &mut NbtCompound) {
        if self == Self::DEFAULT {
            return;
        }

        let mut drop_chances = NbtCompound::new();
        for slot in EquipmentSlot::ALL {
            let chance = self.by_equipment(slot);
            if chance.to_bits() != DEFAULT_EQUIPMENT_DROP_CHANCE.to_bits() {
                drop_chances.insert(slot.name(), chance);
            }
        }

        nbt.insert("drop_chances", NbtTag::Compound(drop_chances));
    }

    pub(in crate::entity) fn load(nbt: BorrowedNbtCompoundView<'_, '_>) -> Self {
        let Some(drop_chances) = nbt.compound("drop_chances") else {
            return Self::DEFAULT;
        };

        let mut loaded = Self::DEFAULT;
        for slot in EquipmentSlot::ALL {
            let Some(chance) = drop_chances
                .get(slot.name())
                .and_then(|tag| tag.codec_f32())
            else {
                continue;
            };
            if !loaded.set_equipment_chance(slot, chance) {
                return Self::DEFAULT;
            }
        }

        loaded
    }
}

pub struct MobBase {
    goal_selector: GoalSelector,
    target_selector: GoalSelector,
    target: SyncMutex<Option<WeakEntity>>,
    sensing: SyncMutex<Sensing>,
    controls: SyncMutex<MobControls>,
    navigation: SyncMutex<PathNavigation>,
    pathfinding_malus: SyncMutex<PathfindingMalus>,
    pub(in crate::entity) state: SyncMutex<MobState>,
    leash_data: LeashSlot,
}

/// A mob's plain per-instance values: persistence, loot, home and timers.
pub(in crate::entity) struct MobState {
    pub(in crate::entity) persistence_required: bool,
    pub(in crate::entity) can_pick_up_loot: bool,
    pub(in crate::entity) drop_chances: DropChances,
    pub(in crate::entity) home_restriction: MobHomeRestriction,
    pub(in crate::entity) death_loot_table: Option<Identifier>,
    pub(in crate::entity) death_loot_table_seed: i64,
    ambient_sound_time: i32,
    xp_reward: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::entity) struct MobHomeRestriction {
    pub(in crate::entity) position: BlockPos,
    pub(in crate::entity) radius: i32,
}
impl MobHomeRestriction {
    const fn none() -> Self {
        Self {
            position: BlockPos::ZERO,
            radius: -1,
        }
    }
}

impl MobBase {
    /// Creates the mob state and runs `construct` on it: the type's part of
    /// the vanilla constructor chain (`Mob.registerGoals` and the layers'
    /// constructors, in vanilla's order), before the entity itself exists.
    #[must_use]
    pub fn new(construct: fn(&Self)) -> Self {
        let mob_base = Self {
            goal_selector: GoalSelector::new(),
            target_selector: GoalSelector::new(),
            target: SyncMutex::new(None),
            sensing: SyncMutex::new(Sensing::new()),
            controls: SyncMutex::new(MobControls::new()),
            navigation: SyncMutex::new(PathNavigation::new()),
            pathfinding_malus: SyncMutex::new(PathfindingMalus::new()),
            state: SyncMutex::new(MobState {
                persistence_required: false,
                can_pick_up_loot: false,
                drop_chances: DropChances::DEFAULT,
                home_restriction: MobHomeRestriction::none(),
                death_loot_table: None,
                death_loot_table_seed: 0,
                ambient_sound_time: 0,
                xp_reward: 0,
            }),
            leash_data: LeashSlot::new(),
        };
        construct(&mob_base);
        mob_base
    }

    #[must_use]
    pub const fn goal_selector(&self) -> &GoalSelector {
        &self.goal_selector
    }

    #[must_use]
    pub const fn target_selector(&self) -> &GoalSelector {
        &self.target_selector
    }

    #[must_use]
    pub(crate) const fn sensing(&self) -> &SyncMutex<Sensing> {
        &self.sensing
    }

    #[must_use]
    pub fn target(&self, is_valid: impl Fn(&Living<'_>) -> bool) -> Option<SharedEntity> {
        let mut target = self.target.lock();
        let Some(upgraded) = target.as_ref().and_then(WeakEntity::upgrade) else {
            *target = None;
            return None;
        };
        let living_target = upgraded.as_living_entity()?;
        if !is_valid(&living_target) {
            return None;
        }
        Some(upgraded)
    }

    pub fn set_target(
        &self,
        target: Option<&SharedEntity>,
        is_valid: impl Fn(&Living<'_>) -> bool,
    ) -> bool {
        let Some(target) = target else {
            *self.target.lock() = None;
            return true;
        };
        if !target.is_living_entity() {
            return false;
        }
        let Some(living_target) = target.as_living_entity() else {
            return false;
        };
        if !is_valid(&living_target) {
            *self.target.lock() = None;
            return false;
        }

        *self.target.lock() = Some(Arc::downgrade(target));
        true
    }

    #[must_use]
    pub const fn controls(&self) -> &SyncMutex<MobControls> {
        &self.controls
    }

    #[must_use]
    pub const fn navigation(&self) -> &SyncMutex<PathNavigation> {
        &self.navigation
    }

    #[must_use]
    pub const fn pathfinding_malus(&self) -> &SyncMutex<PathfindingMalus> {
        &self.pathfinding_malus
    }

    pub(in crate::entity) const fn leash_data(&self) -> &LeashSlot {
        &self.leash_data
    }

    #[must_use]
    pub fn ambient_sound_time(&self) -> i32 {
        self.state.lock().ambient_sound_time
    }

    pub fn set_ambient_sound_time(&self, ambient_sound_time: i32) {
        self.state.lock().ambient_sound_time = ambient_sound_time;
    }

    pub(in crate::entity) fn get_and_increment_ambient_sound_time(&self) -> i32 {
        let mut state = self.state.lock();
        let previous = state.ambient_sound_time;
        state.ambient_sound_time += 1;
        previous
    }

    #[must_use]
    pub fn xp_reward(&self) -> i32 {
        self.state.lock().xp_reward
    }

    pub fn set_xp_reward(&self, xp_reward: i32) {
        self.state.lock().xp_reward = xp_reward;
    }
}

// SAFETY: This key is owned by Steel and uniquely identifies `MobBase`.
unsafe impl DowncastType for MobBase {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/mob");
}

impl Component for MobBase {
    fn save(&self, owner: &dyn Entity, nbt: &mut NbtCompound) {
        let Some(mob) = Mob::of(owner) else {
            debug_assert!(
                false,
                "entity with MobBase component must implement MobTable"
            );
            return;
        };
        mob.save_mob(nbt);
    }

    fn load(&self, owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let Some(mob) = Mob::of(owner) else {
            debug_assert!(
                false,
                "entity with MobBase component must implement MobTable"
            );
            return;
        };
        mob.load_mob(nbt);
    }
}
