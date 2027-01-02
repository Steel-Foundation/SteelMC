//! Block entity system for blocks that need additional data storage.
//!
//! Block entities provide additional data storage and functionality for blocks
//! that need more than what block state properties can offer (e.g., chests,
//! furnaces, signs, etc.).
//!
//! # Architecture
//!
//! Similar to the block/item behavior system, block entities use a registry
//! pattern:
//! - `BlockEntityRegistry` - maps `BlockEntityType` to factory functions
//! - `BlockEntityStorage` - stores block entities in a chunk
//!
//! # Usage
//!
//! ```ignore
//! use steel_core::block_entity::{init_block_entities, BLOCK_ENTITIES};
//!
//! // After registry is frozen, call once at startup:
//! init_block_entities();
//!
//! // Create a block entity:
//! let entity = BLOCK_ENTITIES.create(block_entity_type, pos, state);
//! ```

pub(crate) mod block_state_nbt;
mod components;
mod container_openers_counter;
mod container_properties;
pub mod entities;
mod randomizable_container;
mod registry;
mod storage;

use std::{
    io::Cursor,
    ptr,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use simdnbt::FromNbtTag;
use simdnbt::borrow::{
    BaseNbtCompound as BorrowedNbtCompound, NbtCompound as BorrowedNbtCompoundView,
    read_compound as read_borrowed_compound,
};
use simdnbt::owned::NbtCompound;
use smallvec::SmallVec;

use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::{
    block_entity_type::BlockEntityTypeRef, data_components::DataComponentMap, item_stack::ItemStack,
};
use steel_utils::nbt::{merge_nbt_compounds, nbt_compounds_equal};
use steel_utils::{
    BlockPos, BlockStateId, ErasedType,
    locks::{SyncMutex, SyncRwLock},
};

use crate::block_entity::entities::Spawner;
use crate::entity::ContainerUser;
use crate::inventory::container::DEFAULT_DISTANCE_BUFFER;
use crate::inventory::lock::ContainerRef;
use crate::nameable::Nameable;
use crate::player::Player;
use crate::world::World;
use crate::world::game_event::SharedGameEventListener;
pub use components::ImplicitComponentGetter;
pub use randomizable_container::RandomizableContainer;
pub use registry::{BLOCK_ENTITIES, BlockEntityFactory, BlockEntityRegistry, init_block_entities};
pub(crate) use storage::{
    BlockEntityInsert, BlockEntityLookup, BlockEntityStorage, ClearedBlockEntities,
    DetachedBlockEntity, LifecycleDispatchers,
};

/// Erased block-state-selected ticker for one concrete block-entity type.
///
/// Vanilla obtains this callback from the owning block behavior. Keeping the
/// expected type with the callback preserves that selection boundary while
/// allowing Steel's world ticker to store heterogeneous entries.
#[derive(Clone, Copy)]
pub struct BlockEntityTicker {
    block_entity_type: BlockEntityTypeRef,
    tick: fn(&Arc<World>, BlockPos, BlockStateId, &dyn BlockEntity),
}

impl BlockEntityTicker {
    /// Creates a ticker for one block-entity type.
    #[must_use]
    pub const fn new(
        block_entity_type: BlockEntityTypeRef,
        tick: fn(&Arc<World>, BlockPos, BlockStateId, &dyn BlockEntity),
    ) -> Self {
        Self {
            block_entity_type,
            tick,
        }
    }

    /// Creates a state-selected ticker that dispatches to [`BlockEntity::tick`].
    #[must_use]
    pub const fn for_entity_tick(block_entity_type: BlockEntityTypeRef) -> Self {
        Self::new(block_entity_type, Self::tick_entity)
    }

    /// Creates the default entity callback only when Vanilla's requested type matches.
    #[must_use]
    pub fn for_matching_entity_tick(
        actual: BlockEntityTypeRef,
        expected: BlockEntityTypeRef,
    ) -> Option<Self> {
        ptr::eq(actual, expected).then(|| Self::for_entity_tick(expected))
    }

    /// Returns whether this ticker accepts the concrete block-entity type.
    #[must_use]
    pub fn accepts(self, block_entity_type: BlockEntityTypeRef) -> bool {
        ptr::eq(self.block_entity_type, block_entity_type)
    }

    pub(crate) fn tick(
        self,
        world: &Arc<World>,
        pos: BlockPos,
        state: BlockStateId,
        block_entity: &dyn BlockEntity,
    ) {
        (self.tick)(world, pos, state, block_entity);
    }

    fn tick_entity(
        world: &Arc<World>,
        _pos: BlockPos,
        _state: BlockStateId,
        block_entity: &dyn BlockEntity,
    ) {
        block_entity.tick(world);
    }
}

const INLINE_LIFECYCLE_EVENTS: usize = 2;

struct BlockEntityLifecycle {
    block_state: BlockStateId,
    events: SmallVec<BlockEntityLifecycleEvent, INLINE_LIFECYCLE_EVENTS>,
    dispatching_events: bool,
}

impl BlockEntityLifecycle {
    const fn new(block_state: BlockStateId) -> Self {
        Self {
            block_state,
            events: SmallVec::new(),
            dispatching_events: false,
        }
    }
}

#[derive(Clone, Copy)]
enum BlockEntityLifecycleEvent {
    SetRemoved,
    ClearRemoved,
    BlockStateChanged(BlockStateId),
}

/// Immutable block-entity identity and its short-lived lifecycle state.
///
/// Concrete block entities keep gameplay data behind their own focused locks.
/// The lifecycle lock is never held while invoking world callbacks.
pub struct BlockEntityBase {
    block_entity_type: BlockEntityTypeRef,
    level: Weak<World>,
    pos: BlockPos,
    /// Lock-free removal snapshot; lifecycle writers remain serialized below.
    removed: AtomicBool,
    lifecycle: SyncMutex<BlockEntityLifecycle>,
    components: SyncRwLock<DataComponentMap>,
}

struct BlockEntityLifecycleDispatchGuard<'a> {
    base: &'a BlockEntityBase,
    armed: bool,
}

impl Drop for BlockEntityLifecycleDispatchGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut lifecycle = self.base.lifecycle.lock();
        lifecycle.events.clear();
        lifecycle.dispatching_events = false;
    }
}

impl BlockEntityBase {
    /// Creates common metadata for one block entity.
    ///
    /// # Panics
    ///
    /// Panics if `block_state` is not accepted by `block_entity_type`.
    #[must_use]
    pub fn new(
        block_entity_type: BlockEntityTypeRef,
        level: Weak<World>,
        pos: BlockPos,
        block_state: BlockStateId,
    ) -> Self {
        assert!(
            block_entity_type.is_valid(block_state.get_block()),
            "invalid block entity {} state {} at {pos:?}",
            block_entity_type.key,
            block_state.get_block().key,
        );
        Self {
            block_entity_type,
            level,
            pos,
            removed: AtomicBool::new(false),
            lifecycle: SyncMutex::new(BlockEntityLifecycle::new(block_state)),
            components: SyncRwLock::new(DataComponentMap::new()),
        }
    }

    #[must_use]
    const fn block_entity_type(&self) -> BlockEntityTypeRef {
        self.block_entity_type
    }

    #[must_use]
    const fn pos(&self) -> BlockPos {
        self.pos
    }

    #[must_use]
    fn block_state(&self) -> BlockStateId {
        self.lifecycle.lock().block_state
    }

    fn queue_block_state_change(&self, state: BlockStateId) -> bool {
        assert!(
            self.block_entity_type.is_valid(state.get_block()),
            "invalid block entity {} state {} at {:?}",
            self.block_entity_type.key,
            state.get_block().key,
            self.pos,
        );
        let mut lifecycle = self.lifecycle.lock();
        if lifecycle.block_state == state {
            return false;
        }
        lifecycle.block_state = state;
        lifecycle
            .events
            .push(BlockEntityLifecycleEvent::BlockStateChanged(state));
        if lifecycle.dispatching_events {
            false
        } else {
            lifecycle.dispatching_events = true;
            true
        }
    }

    #[must_use]
    fn is_removed(&self) -> bool {
        self.removed.load(Ordering::Relaxed)
    }

    fn queue_set_removed(&self) -> bool {
        let mut lifecycle = self.lifecycle.lock();
        self.removed.store(true, Ordering::Relaxed);
        lifecycle.events.push(BlockEntityLifecycleEvent::SetRemoved);
        if lifecycle.dispatching_events {
            false
        } else {
            lifecycle.dispatching_events = true;
            true
        }
    }

    fn queue_clear_removed(&self) -> bool {
        let mut lifecycle = self.lifecycle.lock();
        if !self.removed.load(Ordering::Relaxed) {
            return false;
        }
        self.removed.store(false, Ordering::Relaxed);
        lifecycle
            .events
            .push(BlockEntityLifecycleEvent::ClearRemoved);
        if lifecycle.dispatching_events {
            false
        } else {
            lifecycle.dispatching_events = true;
            true
        }
    }

    #[must_use]
    fn level(&self) -> Option<Arc<World>> {
        self.level.upgrade()
    }

    pub(crate) fn set_changed(&self) {
        let Some(world) = self.level() else {
            return;
        };
        let state = self.block_state();
        world.block_entity_changed(self.pos);
        if !state.is_air() {
            world.update_neighbor_for_output_signal(self.pos, state.get_block());
        }
    }

    fn load_components(&self, nbt: &BorrowedNbtCompound<'_>) {
        let nbt_view: BorrowedNbtCompoundView<'_, '_> = nbt.into();
        let components = match nbt_view.get("components") {
            Some(tag) => DataComponentMap::from_nbt_tag(tag).unwrap_or_else(|| {
                log::warn!(
                    "Discarding malformed stored components for block entity {} at {:?}",
                    self.block_entity_type.key,
                    self.pos,
                );
                DataComponentMap::new()
            }),
            None => DataComponentMap::new(),
        };
        *self.components.write() = components;
    }

    fn stored_components(&self) -> DataComponentMap {
        self.components.read().clone()
    }

    fn set_components(&self, components: DataComponentMap) {
        *self.components.write() = components;
    }

    pub(crate) fn is_valid_container_for(&self, player: &Player) -> bool {
        if self.is_removed() {
            return false;
        }
        let Some(world) = self.level() else {
            return false;
        };
        let Some(current) = world.get_block_entity(self.pos) else {
            return false;
        };
        ptr::eq(current.base(), self)
            && player.is_within_block_interaction_range_with_buffer(
                self.pos,
                f64::from(DEFAULT_DISTANCE_BUFFER),
            )
    }
}

/// Trait for all block entities.
///
/// Block entities are attached to specific blocks in the world and provide
/// additional data storage beyond what block states can hold. Concrete
/// implementations must claim a unique [`steel_utils::DowncastTypeKey`] through
/// [`steel_utils::DowncastType`].
pub trait BlockEntity: ErasedType + Send + Sync {
    /// Returns the common metadata owned by this block entity.
    fn base(&self) -> &BlockEntityBase;

    /// Returns the type of this block entity.
    fn get_type(&self) -> BlockEntityTypeRef {
        self.base().block_entity_type()
    }

    /// Returns the position of this block entity in the world.
    fn get_block_pos(&self) -> BlockPos {
        self.base().pos()
    }

    /// Returns the current block state associated with this entity.
    fn get_block_state(&self) -> BlockStateId {
        self.base().block_state()
    }

    /// Returns whether this entity's registered type accepts `state`.
    fn is_valid_block_state(&self, state: BlockStateId) -> bool {
        self.get_type().is_valid(state.get_block())
    }

    /// Called after the cached block state changes.
    ///
    /// Storage and section locks are not held during this callback. This is Steel's staged
    /// equivalent of Vanilla block entities overriding `setBlockState`; implementations should
    /// derive any cached fields from `state` here.
    fn on_block_state_changed(&self, _state: BlockStateId) {}

    /// Called after each invocation that marks this entity removed.
    ///
    /// Storage locks are not held during this callback. This mirrors Vanilla overrides of
    /// `setRemoved`, which run even if the entity was already marked removed.
    fn on_set_removed(&self) {}

    /// Called after this entity transitions from removed back to active.
    ///
    /// Storage locks are not held during this callback.
    fn on_clear_removed(&self) {}

    /// Called when the block entity's data changes.
    ///
    /// Marks the containing chunk as dirty so changes are persisted to disk.
    fn set_changed(&self) {
        self.base().set_changed();
    }

    /// Gets the world reference if still valid.
    ///
    /// Block entities receive a `Weak<World>` at construction time.
    fn get_level(&self) -> Option<Arc<World>> {
        self.base().level()
    }

    /// Handles a block event delegated by the owning block behavior.
    fn trigger_event(&self, _param_a: i32, _param_b: i32) -> bool {
        false
    }

    /// Returns this block entity as a spawner.
    fn as_spawner(&self) -> Option<&dyn Spawner> {
        None
    }

    /// Called before the block entity is removed to handle side effects.
    ///
    /// For example, containers should drop their contents here.
    ///
    /// # Arguments
    /// * `pos` - The position of the block entity
    /// * `state` - The block state being removed
    #[expect(
        unused_variables,
        reason = "default trait impl; parameters used by overrides"
    )]
    fn pre_remove_side_effects(&self, pos: BlockPos, state: BlockStateId) {
        // Default: no side effects
    }

    /// Loads additional data from NBT.
    ///
    /// Called when loading the block entity from disk or receiving initial
    /// chunk data from the server.
    fn load_additional(&self, nbt: &BorrowedNbtCompound<'_>);

    /// Loads entity-specific data and the base block-entity component map.
    fn load_with_components(&self, nbt: &BorrowedNbtCompound<'_>) {
        self.load_additional(nbt);
        self.base().load_components(nbt);
    }

    /// Reads the components this entity represents through its own fields.
    ///
    /// Every component read is excluded from the stored component map.
    fn apply_implicit_components(&self, _components: &mut ImplicitComponentGetter<'_>) {}

    /// Adds the components this entity represents through its own fields.
    ///
    /// The inverse of [`Self::apply_implicit_components`].
    fn collect_implicit_components(&self, _components: &mut DataComponentMap) {}

    /// Applies the placed stack's components: implicit ones through
    /// [`Self::apply_implicit_components`], the rest into the stored component map.
    ///
    /// Do not override; customize [`Self::apply_implicit_components`] instead.
    fn apply_components_from_item_stack(&self, stack: &ItemStack) {
        let mut getter = ImplicitComponentGetter::new(stack);
        self.apply_implicit_components(&mut getter);
        self.base()
            .set_components(getter.remaining_stored_components());
    }

    /// Returns the stored components together with the implicit ones.
    ///
    /// Do not override; customize [`Self::collect_implicit_components`] instead.
    fn collect_components(&self) -> DataComponentMap {
        let mut components = self.base().stored_components();
        self.collect_implicit_components(&mut components);
        components
    }

    /// Loads entity data from an owned command/runtime compound.
    ///
    /// `simdnbt` keeps its read-facing representation borrowed, so this
    /// performs a checked in-memory encode/decode bridge rather than making
    /// every command caller duplicate that conversion.
    fn load_with_owned_components(&self, nbt: &NbtCompound) -> Result<(), simdnbt::Error> {
        let mut encoded = Vec::new();
        nbt.write(&mut encoded);
        let borrowed = read_borrowed_compound(&mut Cursor::new(encoded.as_slice()))?;
        self.load_with_components(&borrowed);
        Ok(())
    }

    /// Merges item `block_entity_data` over this entity's current data and reloads it.
    ///
    /// Callers validate the declared block-entity type and placement permission.
    /// Returns whether the merge changed and reloaded the entity.
    fn merge_custom_data(&self, payload: &NbtCompound) -> bool {
        let before = self.save_custom_only();
        let mut merged = before.clone();
        merge_nbt_compounds(&mut merged, payload);
        if nbt_compounds_equal(&before, &merged) {
            return false;
        }

        let mut encoded = Vec::new();
        merged.write(&mut encoded);
        let Ok(borrowed) = read_borrowed_compound(&mut Cursor::new(encoded.as_slice())) else {
            log::warn!(
                "Failed to apply custom data to block entity at {:?}",
                self.get_block_pos()
            );
            return false;
        };
        self.load_additional(&borrowed);
        self.set_changed();
        true
    }

    /// Saves additional data to NBT.
    ///
    /// Called when saving the block entity to disk.
    fn save_additional(&self, nbt: &mut NbtCompound);

    /// Saves only entity-specific data, excluding vanilla type and position metadata.
    fn save_custom_only(&self) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        self.save_additional(&mut nbt);
        for key in ["id", "x", "y", "z"] {
            while nbt.remove(key).is_some() {}
        }
        nbt
    }

    /// Saves entity-specific data and stored components without position/type metadata.
    fn save_without_metadata(&self) -> NbtCompound {
        let mut nbt = self.save_custom_only();
        nbt.insert(
            "components",
            self.base().stored_components().to_nbt_tag_ref(),
        );
        nbt
    }

    /// Saves command-visible data together with vanilla block-entity metadata.
    fn save_with_full_metadata(&self) -> NbtCompound {
        let mut nbt = self.save_without_metadata();
        let pos = self.get_block_pos();
        nbt.insert("id", self.get_type().key.to_string());
        nbt.insert("x", pos.x());
        nbt.insert("y", pos.y());
        nbt.insert("z", pos.z());
        nbt
    }

    /// Returns the NBT data to send to clients for initial sync.
    ///
    /// This is included in the chunk data packet when the chunk is first sent.
    /// Return `None` if no client sync is needed.
    fn get_update_tag(&self) -> Option<NbtCompound> {
        None
    }

    /// Called every game tick for ticking block entities.
    ///
    /// The live block behavior selects this callback through its block-entity
    /// ticker, matching Vanilla's state-owned ticker selection.
    #[expect(
        unused_variables,
        reason = "default trait impl; parameter used by overrides"
    )]
    fn tick(&self, world: &Arc<World>) {}

    /// Returns the independently lockable container capability owned by this entity.
    fn container_ref(&self) -> Option<ContainerRef> {
        None
    }

    /// Owner-side open notification, called after inventory locks are released.
    fn start_open(&self, _user: &dyn ContainerUser) {}

    /// Owner-side close notification, called without inventory locks.
    fn stop_open(&self, _user: &dyn ContainerUser) {}

    /// Returns the lazy loot capability when this entity owns a randomizable container.
    fn as_randomizable_container(&self) -> Option<&dyn RandomizableContainer> {
        None
    }

    /// Name capability used by block loot and container titles.
    fn as_nameable(&self) -> Option<&dyn Nameable> {
        None
    }

    /// Returns this entity's fixed game-event listener, if it provides one.
    ///
    /// Mirrors Vanilla `GameEventListener.Provider.getListener`. The owning block behavior keeps
    /// final selection authority through `BlockBehavior::get_game_event_listener`.
    fn game_event_listener(&self) -> Option<SharedGameEventListener> {
        None
    }
}

/// Final block-entity common-state operations.
///
/// This blanket implementation prevents concrete entities from replacing metadata transitions.
/// Custom behavior belongs in the corresponding `BlockEntity::on_*` hook, which runs after the
/// update without storage or section locks.
pub trait BlockEntityLifecycleExt: BlockEntity {
    /// Returns whether this block entity has been marked for removal.
    fn is_removed(&self) -> bool {
        self.base().is_removed()
    }

    /// Updates the cached block state and orders its callback.
    fn set_block_state(&self, state: BlockStateId) {
        if self.base().queue_block_state_change(state) {
            self.dispatch_lifecycle_events();
        }
    }

    /// Marks this block entity as removed and orders its lifecycle callback.
    fn set_removed(&self) {
        if self.base().queue_set_removed() {
            self.dispatch_lifecycle_events();
        }
    }

    /// Reactivates this block entity and orders its lifecycle callback when the flag changed.
    fn clear_removed(&self) {
        if self.base().queue_clear_removed() {
            self.dispatch_lifecycle_events();
        }
    }

    /// Drains lifecycle callbacks in flag-update order without retaining the lifecycle lock.
    ///
    /// A callback may re-enter the entity. Its event is appended and drained by the active
    /// dispatcher rather than recursively invoking another callback.
    fn dispatch_lifecycle_events(&self) {
        let mut guard = BlockEntityLifecycleDispatchGuard {
            base: self.base(),
            armed: true,
        };
        loop {
            let event = {
                let mut lifecycle = self.base().lifecycle.lock();
                if lifecycle.events.is_empty() {
                    lifecycle.dispatching_events = false;
                    guard.armed = false;
                    return;
                }
                lifecycle.events.remove(0)
            };
            match event {
                BlockEntityLifecycleEvent::SetRemoved => self.on_set_removed(),
                BlockEntityLifecycleEvent::ClearRemoved => self.on_clear_removed(),
                BlockEntityLifecycleEvent::BlockStateChanged(state) => {
                    self.on_block_state_changed(state);
                }
            }
        }
    }
}

impl<T: BlockEntity + ?Sized> BlockEntityLifecycleExt for T {}

/// A stable shared block entity without a whole-object mutex.
pub type SharedBlockEntity = Arc<dyn BlockEntity>;
