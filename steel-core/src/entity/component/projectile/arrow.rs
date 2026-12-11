//! Runtime state shared by arrow-like projectiles.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_registry::item_stack::ItemStack;
use steel_registry::sound_event::SoundEventRef;
use steel_utils::locks::SyncMutex;
use steel_utils::{BlockStateId, DowncastType, DowncastTypeKey};

use crate::entity::Entity;
use crate::entity::component::Component;

/// Base damage before multiplying by speed.
pub(in crate::entity) const DEFAULT_BASE_DAMAGE: f64 = 2.0;

/// How this arrow can be picked up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArrowPickup {
    /// Cannot be picked up.
    Disallowed,
    /// Can be picked up by any player.
    Allowed,
    /// Can only be picked up in creative mode.
    CreativeOnly,
}

impl ArrowPickup {
    #[must_use]
    pub const fn from_legacy_byte(value: i8) -> Self {
        match value {
            1 => Self::Allowed,
            2 => Self::CreativeOnly,
            _ => Self::Disallowed,
        }
    }

    #[must_use]
    pub const fn legacy_byte(self) -> i8 {
        match self {
            Self::Disallowed => 0,
            Self::Allowed => 1,
            Self::CreativeOnly => 2,
        }
    }
}

struct ArrowState {
    last_state: Option<BlockStateId>,
    in_ground_time: i32,
    pickup: ArrowPickup,
    shake_time: i32,
    life: i32,
    base_damage: f64,
    sound_event: SoundEventRef,
    default_sound_event: SoundEventRef,
    default_pickup_item: ItemStack,
    ignored_entity_ids: Vec<i32>,
    pickup_item_stack: ItemStack,
    weapon: Option<ItemStack>,
}

/// Runtime state shared by arrow-like projectiles.
pub struct ArrowBase {
    state: SyncMutex<ArrowState>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `ArrowBase`.
unsafe impl DowncastType for ArrowBase {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity_component/arrow");
}

impl Component for ArrowBase {
    fn save(&self, _owner: &dyn Entity, _nbt: &mut NbtCompound) {
        // Saved by `arrow::save` alongside synced arrow flags and pickup item hooks.
    }

    fn load(&self, _owner: &dyn Entity, _nbt: BorrowedNbtCompoundView<'_, '_>) {
        // Loaded by `arrow::load` so concrete arrows update synced data on pickup-item load.
    }
}

impl ArrowBase {
    #[must_use]
    pub(crate) fn new(default_sound_event: SoundEventRef, default_pickup_item: ItemStack) -> Self {
        Self {
            state: SyncMutex::new(ArrowState {
                last_state: None,
                in_ground_time: 0,
                pickup: ArrowPickup::Disallowed,
                shake_time: 0,
                life: 0,
                base_damage: DEFAULT_BASE_DAMAGE,
                sound_event: default_sound_event,
                default_sound_event,
                ignored_entity_ids: Vec::new(),
                pickup_item_stack: default_pickup_item.clone(),
                default_pickup_item,
                weapon: None,
            }),
        }
    }

    pub(crate) fn set_last_state(&self, last_state: Option<BlockStateId>) {
        self.state.lock().last_state = last_state;
    }

    #[must_use]
    pub(crate) fn last_state(&self) -> Option<BlockStateId> {
        self.state.lock().last_state
    }

    #[must_use]
    pub(crate) fn in_ground_time(&self) -> i32 {
        self.state.lock().in_ground_time
    }

    pub(crate) fn set_in_ground_time(&self, in_ground_time: i32) {
        self.state.lock().in_ground_time = in_ground_time;
    }

    pub(crate) fn increment_in_ground_time(&self) {
        self.state.lock().in_ground_time += 1;
    }

    #[must_use]
    pub(crate) fn pickup(&self) -> ArrowPickup {
        self.state.lock().pickup
    }

    pub(crate) fn set_pickup(&self, pickup: ArrowPickup) {
        self.state.lock().pickup = pickup;
    }

    #[must_use]
    pub(crate) fn shake_time(&self) -> i32 {
        self.state.lock().shake_time
    }

    pub(crate) fn set_shake_time(&self, shake_time: i32) {
        self.state.lock().shake_time = shake_time;
    }

    pub(crate) fn decrement_shake_time(&self) {
        let mut state = self.state.lock();
        if state.shake_time > 0 {
            state.shake_time -= 1;
        }
    }

    #[must_use]
    pub(crate) fn life(&self) -> i32 {
        self.state.lock().life
    }

    pub(crate) fn increment_life(&self) -> i32 {
        let mut state = self.state.lock();
        state.life += 1;
        state.life
    }

    pub(crate) fn set_life(&self, life: i32) {
        self.state.lock().life = life;
    }

    #[must_use]
    pub(crate) fn base_damage(&self) -> f64 {
        self.state.lock().base_damage
    }

    pub(crate) fn set_base_damage(&self, base_damage: f64) {
        self.state.lock().base_damage = base_damage;
    }

    #[must_use]
    pub(crate) fn sound_event(&self) -> SoundEventRef {
        self.state.lock().sound_event
    }

    pub(crate) fn set_sound_event(&self, sound_event: SoundEventRef) {
        self.state.lock().sound_event = sound_event;
    }

    #[must_use]
    pub(crate) fn default_sound_event(&self) -> SoundEventRef {
        self.state.lock().default_sound_event
    }

    #[must_use]
    pub(crate) fn default_pickup_item(&self) -> ItemStack {
        self.state.lock().default_pickup_item.clone()
    }

    pub(crate) fn ignore_entity(&self, entity_id: i32) {
        let mut state = self.state.lock();
        if !state.ignored_entity_ids.contains(&entity_id) {
            state.ignored_entity_ids.push(entity_id);
        }
    }

    #[must_use]
    pub(crate) fn is_ignored(&self, entity_id: i32) -> bool {
        self.state.lock().ignored_entity_ids.contains(&entity_id)
    }

    #[must_use]
    pub(crate) fn ignored_entity_count(&self) -> usize {
        self.state.lock().ignored_entity_ids.len()
    }

    pub(crate) fn clear_ignored(&self) {
        self.state.lock().ignored_entity_ids.clear();
    }

    #[must_use]
    pub(crate) fn pickup_item_stack(&self) -> ItemStack {
        self.state.lock().pickup_item_stack.clone()
    }

    pub(crate) fn set_pickup_item_stack(&self, item_stack: ItemStack) {
        let mut state = self.state.lock();
        state.pickup_item_stack = if item_stack.is_empty() {
            state.default_pickup_item.clone()
        } else {
            item_stack
        };
    }

    #[must_use]
    pub(crate) fn weapon(&self) -> Option<ItemStack> {
        self.state.lock().weapon.clone()
    }

    pub(crate) fn set_weapon(&self, weapon: Option<ItemStack>) {
        self.state.lock().weapon = weapon;
    }
}
