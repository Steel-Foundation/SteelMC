use std::sync::{Arc, Weak};

use glam::DVec3;
use simdnbt::{borrow::BaseNbtCompound, owned::NbtCompound};
use text_components::TextComponent;

use steel_protocol::packets::game::SoundSource;
use steel_registry::{
    block_entity_type::BlockEntityTypeRef,
    blocks::{
        block_state_ext::BlockStateExt as _,
        properties::{BlockStateProperties, ChestType},
    },
    data_components::{DataComponentMap, vanilla_components::SeededContainerLoot},
    vanilla_block_entity_types, vanilla_game_events,
};
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey, translations};

use crate::entity::EntityMethods as _;
use crate::{
    behavior::{BLOCK_BEHAVIORS, blocks::ChestBlock},
    block_entity::{
        BlockEntity, BlockEntityBase, BlockEntityLifecycleExt as _, ImplicitComponentGetter,
        RandomizableContainer,
        container_openers_counter::{ContainerOpenersCounter, OpenersChange},
        container_properties::ContainerProperties,
        randomizable_container::RandomizableContainerStorage,
    },
    entity::{ContainerUser, Entity},
    inventory::lock::ContainerRef,
    loot::OperationResult,
    nameable::Nameable,
    player::Player,
    world::{World, game_event::GameEventContext},
};

/// Slots stored independently by each half of a chest.
pub const CHEST_SLOTS: usize = 27;

const EVENT_SET_OPEN_COUNT: i32 = 1;

/// Inventory, loot, name/lock, and open-count state of a normal, copper, or trapped chest half.
pub struct ChestBlockEntity {
    storage: RandomizableContainerStorage,
    properties: ContainerProperties,
    openers: ContainerOpenersCounter,
}

// SAFETY: This Steel-owned key uniquely identifies `ChestBlockEntity`.
unsafe impl DowncastType for ChestBlockEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:block_entity/chest");
}

impl ChestBlockEntity {
    /// Creates one independently persisted chest half.
    #[must_use]
    pub fn new_chest(level: Weak<World>, pos: BlockPos, state: BlockStateId) -> Self {
        Self::with_type(&vanilla_block_entity_types::CHEST, level, pos, state)
    }

    /// Creates a trapped chest half, whose open count also drives redstone.
    #[must_use]
    pub fn new_trapped(level: Weak<World>, pos: BlockPos, state: BlockStateId) -> Self {
        Self::with_type(
            &vanilla_block_entity_types::TRAPPED_CHEST,
            level,
            pos,
            state,
        )
    }

    fn with_type(
        block_entity_type: BlockEntityTypeRef,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> Self {
        Self {
            storage: RandomizableContainerStorage::new(
                block_entity_type,
                CHEST_SLOTS,
                level,
                pos,
                state,
            ),
            properties: ContainerProperties::default(),
            openers: ContainerOpenersCounter::default(),
        }
    }

    /// Checks the lock and the spectator restriction on unopened loot.
    pub(crate) fn can_open(&self, player: &Player) -> bool {
        (!player.is_spectator() || self.loot_table().is_none()) && self.properties.can_open(player)
    }

    /// Reconciles the counter with live container users after a scheduled tick.
    pub fn recheck_open(&self) {
        if self.is_removed() {
            return;
        }
        let Some(world) = self.get_level() else {
            return;
        };
        let change = self.openers.recheck(
            &world,
            self.get_block_pos(),
            self.storage.container_ref.container_id(),
        );
        let open = change.current > 0;
        self.publish_openers_change(&world, change, None);
        if open {
            self.schedule_recheck(&world);
        }
    }

    /// Whether any non-spectator user currently has this chest open.
    #[must_use]
    pub fn has_entities_with_container_open(&self) -> bool {
        self.get_level().is_some_and(|world| {
            self.openers.has_entities_with_container_open(
                &world,
                self.get_block_pos(),
                self.storage.container_ref.container_id(),
            )
        })
    }

    /// Number of users that currently have this chest open.
    #[must_use]
    pub fn open_count(&self) -> i32 {
        self.openers.opener_count()
    }

    fn schedule_recheck(&self, world: &World) {
        world.schedule_block_tick_default(
            self.get_block_pos(),
            self.get_block_state().get_block(),
            ContainerOpenersCounter::CHECK_TICK_DELAY,
        );
    }

    fn publish_openers_change(
        &self,
        world: &Arc<World>,
        change: OpenersChange,
        source: Option<&dyn Entity>,
    ) {
        let state = self.get_block_state();
        let pos = self.get_block_pos();
        let opening = change.previous == 0 && change.current != 0;
        let closing = change.previous != 0 && change.current == 0;
        if opening || closing {
            self.play_sound(world, state, opening);
            world.game_event(
                if opening {
                    &vanilla_game_events::CONTAINER_OPEN
                } else {
                    &vanilla_game_events::CONTAINER_CLOSE
                },
                pos,
                &GameEventContext::new(source, None),
            );
        }
        let block = state.get_block();
        world.block_event(pos, block, EVENT_SET_OPEN_COUNT, change.current);
        if self.get_type() == &vanilla_block_entity_types::TRAPPED_CHEST
            && change.previous != change.current
        {
            // The open count is the redstone signal, but it is not part of the block state.
            world.update_neighbors_at(pos, block);
            world.update_neighbors_at(pos.below(), block);
        }
    }

    fn play_sound(&self, world: &World, state: BlockStateId, opening: bool) {
        let chest_type = state.get_value(&BlockStateProperties::CHEST_TYPE);
        if chest_type == ChestType::Left {
            return;
        }
        let Some((open_sound, close_sound)) = BLOCK_BEHAVIORS
            .get_behavior(state.get_block())
            .chest_sounds()
        else {
            return;
        };
        let mut center = self.get_block_pos().get_center();
        if chest_type == ChestType::Right {
            center += DVec3::from(ChestBlock::connected_direction(state).offset_vec()) * 0.5;
        }
        world.play_sound_at(
            if opening { open_sound } else { close_sound },
            SoundSource::Blocks,
            center,
            0.5,
            rand::random_range(0.9..1.0),
            None,
        );
    }
}

impl BlockEntity for ChestBlockEntity {
    fn base(&self) -> &BlockEntityBase {
        &self.storage.base
    }

    fn load_additional(&self, nbt: &BaseNbtCompound<'_>) {
        self.properties.load(nbt);
        self.storage.load_additional(nbt);
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        self.properties.save(nbt);
        self.storage.save_additional(nbt);
    }

    fn apply_implicit_components(&self, components: &mut ImplicitComponentGetter<'_>) {
        self.properties.apply_components(components);
        self.storage.apply_implicit_components(components);
    }

    fn collect_implicit_components(&self, components: &mut DataComponentMap) {
        self.properties.collect_components(components);
        self.storage.collect_implicit_components(components);
    }

    fn pre_remove_side_effects(&self, pos: BlockPos, _state: BlockStateId) {
        self.storage.pre_remove_side_effects(pos);
    }

    fn container_ref(&self) -> Option<ContainerRef> {
        Some(self.storage.container_ref.clone())
    }

    fn as_nameable(&self) -> Option<&dyn Nameable> {
        Some(self)
    }

    fn as_randomizable_container(&self) -> Option<&dyn RandomizableContainer> {
        Some(self)
    }

    fn start_open(&self, user: &dyn ContainerUser) {
        if self.is_removed() || user.is_spectator() {
            return;
        }
        let Some(world) = self.get_level() else {
            return;
        };
        let change = self.openers.increment(user);
        let first = change.previous == 0;
        self.publish_openers_change(&world, change, Some(user));
        if first {
            self.schedule_recheck(&world);
        }
    }

    fn stop_open(&self, user: &dyn ContainerUser) {
        if self.is_removed() || user.is_spectator() {
            return;
        }
        let Some(world) = self.get_level() else {
            return;
        };
        self.publish_openers_change(&world, self.openers.decrement(), Some(user));
    }

    fn trigger_event(&self, param_a: i32, _param_b: i32) -> bool {
        // Lid interpolation is client-side; the server publishes the open-count event.
        param_a == EVENT_SET_OPEN_COUNT
    }
}

impl RandomizableContainer for ChestBlockEntity {
    fn loot_table(&self) -> Option<SeededContainerLoot> {
        self.storage.loot_table()
    }

    fn set_loot_table(&self, loot: Option<SeededContainerLoot>) {
        self.storage.set_loot_table(loot);
    }

    fn unpack_loot_table(&self, player: Option<&Player>) -> OperationResult<()> {
        self.storage.unpack_loot_table(player)
    }
}

impl Nameable for ChestBlockEntity {
    fn custom_name(&self) -> Option<TextComponent> {
        self.properties.custom_name()
    }

    fn name(&self) -> TextComponent {
        self.properties
            .custom_name()
            .unwrap_or_else(|| translations::CONTAINER_CHEST.msg().component())
    }
}
