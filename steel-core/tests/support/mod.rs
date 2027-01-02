use std::cell::{Cell, RefCell};
use std::io::Cursor;
use std::ops::Deref;
use std::slice;
use std::sync::{Arc, OnceLock, Weak};

use glam::DVec3;
use simdnbt::borrow::read_compound;
use simdnbt::owned::NbtCompound;
use tokio::runtime::{Builder, Runtime};
use toml::map::Map;

use steel_registry::blocks::{BlockRef, block_state_ext::BlockStateExt};
use steel_registry::data_components::vanilla_components::ENCHANTMENTS;
use steel_registry::dimension_type::DimensionTypeRef;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::fluid::FluidRef;
use steel_registry::game_events::GameEventRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_entity_data::VanillaEntityData;
use steel_registry::{
    init_vanilla_registry, vanilla_blocks, vanilla_dimension_types, vanilla_entities,
    vanilla_fluids,
};
use steel_utils::ChunkPos;
use steel_utils::types::{Difficulty, GameType, UpdateFlags};
use steel_utils::{BlockPos, BlockStateId, Identifier, WorldAabb};
use steel_worldgen::density_functions::{
    end::EndNoiseSettings, nether::NetherNoiseSettings, overworld::OverworldNoiseSettings,
};

use crate::chunk::Chunk;
use crate::chunk::chunk_holder::{ChunkHolder, TickingReadiness};
use crate::chunk::chunk_ticket_manager::ChunkTicketLevel;
use crate::chunk::section::{ChunkSection, Sections};
use crate::chunk::status::ChunkStatus;
use crate::config::ResolvedDomainConfig;
use crate::entity::WeakSelf;
use crate::entity::damage::DamageHistory;
use crate::entity::layer::EntityLayer;
use crate::entity::{Entity, EntityBase, SharedEntity};
use crate::entity::{EntityProps, EntityTable};
use crate::level_data::{GameTimeSource, WorldGenerationSettings};
use crate::player::Player;
use crate::save::SaveDurability;
use crate::server::worlds::WorldMap;
use crate::world::game_event::GameEventContext;
use crate::world::{
    LevelAccessor, LevelReader, ScheduledTickAccess, World, WorldConfig, WorldStorageConfig,
};
use crate::worldgen::{ChunkGeneratorType, EmptyChunkGenerator};

mod connection;
mod player;

pub(crate) use connection::TestConnection;
pub(crate) use player::{TestPlayerBuilder, test_runtime_config};

/// Edge length of the cube searched for dropped items in tests.
pub(crate) const DROPPED_ITEM_SEARCH_SIZE: f64 = 3.0;

pub(crate) struct TestEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
}

impl TestEntity {
    pub(crate) fn new(
        id: i32,
        position: DVec3,
        world: Weak<World>,
        entity_type: EntityTypeRef,
    ) -> Self {
        Self {
            base: EntityBase::new(
                id,
                position,
                entity_type.dimensions,
                world,
                WeakSelf::detached(),
            ),
            entity_type,
        }
    }

    pub(crate) fn shared(
        id: i32,
        position: DVec3,
        world: Weak<World>,
        entity_type: EntityTypeRef,
    ) -> SharedEntity {
        Arc::new(Self::new(id, position, world, entity_type))
    }
}

crate::entity::impl_test_downcast_type!(TestEntity);

impl Entity for TestEntity {
    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        self.entity_type
    }
}

impl EntityTable for TestEntity {
    type Layer = EntityLayer;
    const ENTITY: EntityProps<Self> = EntityProps::new();
}

pub(crate) fn test_world() -> &'static Arc<World> {
    static WORLD: OnceLock<Arc<World>> = OnceLock::new();
    WORLD.get_or_init(|| create_static_test_world("test", Difficulty::Normal))
}

pub(crate) fn enchanted_item(item: ItemRef, enchantment: Identifier, level: u32) -> ItemStack {
    with_enchantment(ItemStack::new(item), enchantment, level)
}

pub(crate) fn with_enchantment(
    mut stack: ItemStack,
    enchantment: Identifier,
    level: u32,
) -> ItemStack {
    let mut enchantments = stack.get_enchantments().cloned().unwrap_or_default();
    enchantments.set(enchantment, level);
    stack.set(ENCHANTMENTS, enchantments);
    stack
}

/// Returns the dropped item entities within [`DROPPED_ITEM_SEARCH_SIZE`] of `center`.
pub(crate) fn dropped_items(world: &World, center: DVec3) -> Vec<SharedEntity> {
    world.get_entities_in_aabb_matching(
        &WorldAabb::of_size(
            center,
            DROPPED_ITEM_SEARCH_SIZE,
            DROPPED_ITEM_SEARCH_SIZE,
            DROPPED_ITEM_SEARCH_SIZE,
        ),
        |entity| entity.entity_type() == &vanilla_entities::ITEM,
    )
}

pub(crate) fn fresh_test_world(key: &'static str) -> TestWorld {
    create_test_world(key)
}

/// A fresh test world with the full chunk at (0, 0) ready, where most
/// entity tests place their entities.
pub(crate) fn fresh_loaded_test_world(key: &'static str) -> TestWorld {
    let fixture = fresh_test_world(key);
    insert_ready_full_chunk(&fixture.world, ChunkPos::new(0, 0));
    fixture
}

pub(crate) fn fresh_disk_test_world(key: &'static str, path: String) -> Arc<World> {
    create_test_world_with_storage(
        Identifier::vanilla_static(key),
        Difficulty::Normal,
        &vanilla_dimension_types::OVERWORLD,
        GameTimeSource::Primary,
        &test_world_resources().damage_history,
        WorldStorageConfig::Disk { path },
    )
}

pub(crate) fn fresh_test_world_in_domain(domain: &'static str, key: &'static str) -> TestWorld {
    create_test_world_with_key(Identifier::new_static(domain, key), Difficulty::Normal)
}

pub(crate) fn fresh_test_world_with_dimension_type(
    domain: &'static str,
    key: &'static str,
    dimension_type: DimensionTypeRef,
) -> TestWorld {
    create_test_world_with_key_and_dimension_type(
        Identifier::new_static(domain, key),
        Difficulty::Normal,
        dimension_type,
    )
}

/// Loads `nbt` into `entity` as its saved additional data, through the
/// borrowed NBT view a chunk load reads.
pub(crate) fn load_additional(entity: &dyn Entity, nbt: &NbtCompound) {
    let mut bytes = Vec::new();
    nbt.write(&mut bytes);
    let borrowed = read_compound(&mut Cursor::new(&bytes))
        .unwrap_or_else(|error| panic!("test NBT should reborrow: {error}"));
    entity.load_additional((&borrowed).into());
}

/// Saves `world` durably and closes its region files, as shutdown does.
pub(crate) async fn save_and_close_world(world: &Arc<World>) {
    let saved = world.save_all(SaveDurability::Synced).await;
    let closed = world.close_storage().await;
    assert!(
        saved.succeeded() && closed.succeeded(),
        "world save and close should succeed"
    );
}

pub(crate) fn insert_ready_full_chunk(world: &Arc<World>, pos: ChunkPos) -> Arc<ChunkHolder> {
    insert_full_chunk(world, pos, true)
}

pub(crate) fn insert_unready_full_chunk(world: &Arc<World>, pos: ChunkPos) -> Arc<ChunkHolder> {
    insert_full_chunk(world, pos, false)
}

pub(crate) fn insert_full_chunk(
    world: &Arc<World>,
    pos: ChunkPos,
    block_ticking_ready: bool,
) -> Arc<ChunkHolder> {
    let min_y = world.get_min_y();
    let height = world.get_height();
    let sections = (0..height / 16)
        .map(|_| ChunkSection::new_empty())
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let proto = Chunk::new(
        Sections::from_owned(sections),
        pos,
        min_y,
        height,
        Arc::downgrade(world),
    );
    let _ = proto.promote_to_full();
    let holder = Arc::new(ChunkHolder::new(
        pos,
        ChunkTicketLevel::BLOCK_TICKING_CHUNK,
        Some(ChunkTicketLevel::BLOCK_TICKING_CHUNK),
        min_y,
        height,
    ));
    holder.insert_chunk(proto, ChunkStatus::Full);
    if block_ticking_ready {
        assert_eq!(
            holder.transition_ticking_readiness(TickingReadiness::BlockTicking),
            Some(TickingReadiness::Unready)
        );
    }
    let _ = world.chunk_map.chunks.insert_sync(pos, Arc::clone(&holder));
    world.update_entity_chunk_visibility(pos, holder.entity_visibility());
    world
        .chunk_map
        .activate_block_entities(slice::from_ref(&holder));
    world.chunk_map.rebuild_ticking_chunk_snapshot();
    holder
}

pub(crate) fn cross_world_damage_test_world() -> &'static Arc<World> {
    static WORLD: OnceLock<Arc<World>> = OnceLock::new();
    WORLD.get_or_init(|| {
        let world = create_static_test_world("test_cross_world_damage", Difficulty::Normal);
        advance_test_game_time_to(&world, 100);
        world
    })
}

pub(crate) fn hard_damage_test_world() -> &'static Arc<World> {
    static WORLD: OnceLock<Arc<World>> = OnceLock::new();
    WORLD.get_or_init(|| create_static_test_world("test_hard_damage", Difficulty::Hard))
}

pub(crate) fn world_border_projectile_test_world() -> &'static Arc<World> {
    static WORLD: OnceLock<Arc<World>> = OnceLock::new();
    WORLD.get_or_init(|| {
        let world = create_static_test_world("test_world_border_projectile", Difficulty::Normal);
        let result = world.set_world_border_size(10.0);
        assert!(
            result.is_ok(),
            "test world border should resize: {result:?}"
        );
        world
    })
}

struct TestWorldResources {
    damage_history: Arc<DamageHistory>,
    runtime: Arc<Runtime>,
    generation_pool: Arc<rayon::ThreadPool>,
}

fn test_world_resources() -> &'static TestWorldResources {
    static RESOURCES: OnceLock<TestWorldResources> = OnceLock::new();
    RESOURCES.get_or_init(|| TestWorldResources {
        damage_history: Arc::new(DamageHistory::default()),
        runtime: Arc::new(
            Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("test world runtime should start"),
        ),
        generation_pool: Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(1)
                .thread_name(|index| format!("steel-test-world-{index}"))
                .build()
                .expect("test world generation pool should start"),
        ),
    })
}

fn create_test_world(key: &'static str) -> TestWorld {
    create_test_world_with_difficulty(key, Difficulty::Normal)
}

fn create_test_world_with_difficulty(key: &'static str, difficulty: Difficulty) -> TestWorld {
    create_test_world_with_key(Identifier::vanilla_static(key), difficulty)
}

fn create_test_world_with_key(key: Identifier, difficulty: Difficulty) -> TestWorld {
    create_test_world_with_key_and_dimension_type(
        key,
        difficulty,
        &vanilla_dimension_types::OVERWORLD,
    )
}

fn create_test_world_with_key_and_dimension_type(
    key: Identifier,
    difficulty: Difficulty,
    dimension_type: DimensionTypeRef,
) -> TestWorld {
    create_test_world_with_time_source(key, difficulty, dimension_type, GameTimeSource::Primary)
}

/// Owns damage history for test worlds constructed without a server.
/// Keep the fixture alive while using its world handles.
#[derive(Clone)]
pub(crate) struct TestWorld {
    pub(crate) world: Arc<World>,
    history: Arc<DamageHistory>,
}

thread_local! {
    // Weak so entities are destroyed during test teardown, before thread-local collectors.
    static DAMAGE_HISTORY: RefCell<Weak<DamageHistory>> = RefCell::default();
}

fn create_static_test_world(key: &'static str, difficulty: Difficulty) -> Arc<World> {
    create_test_world_with_damage_history(
        Identifier::vanilla_static(key),
        difficulty,
        &vanilla_dimension_types::OVERWORLD,
        GameTimeSource::Primary,
        &test_world_resources().damage_history,
    )
}

pub(crate) fn create_test_world_with_time_source(
    key: Identifier,
    difficulty: Difficulty,
    dimension_type: DimensionTypeRef,
    game_time_source: GameTimeSource,
) -> TestWorld {
    let history = DAMAGE_HISTORY.with(|slot| {
        let mut weak = slot.borrow_mut();
        if let Some(history) = weak.upgrade() {
            return history;
        }
        let history = Arc::new(DamageHistory::default());
        *weak = Arc::downgrade(&history);
        history
    });
    let world = create_test_world_with_damage_history(
        key,
        difficulty,
        dimension_type,
        game_time_source,
        &history,
    );
    TestWorld { world, history }
}

pub(crate) fn create_test_world_with_damage_history(
    key: Identifier,
    difficulty: Difficulty,
    dimension_type: DimensionTypeRef,
    game_time_source: GameTimeSource,
    history: &Arc<DamageHistory>,
) -> Arc<World> {
    create_test_world_with_storage(
        key,
        difficulty,
        dimension_type,
        game_time_source,
        history,
        WorldStorageConfig::RamOnly,
    )
}

fn create_test_world_with_storage(
    key: Identifier,
    difficulty: Difficulty,
    dimension_type: DimensionTypeRef,
    game_time_source: GameTimeSource,
    history: &Arc<DamageHistory>,
    storage: WorldStorageConfig,
) -> Arc<World> {
    use crate::loot::random_sequences::RandomSequences;

    // Test worlds with disk storage keep level data beside their region files
    // because POI storage needs a level data directory.
    let level_data_path = match &storage {
        WorldStorageConfig::Disk { path } => Some(path.clone()),
        WorldStorageConfig::RamOnly => None,
    };

    init_vanilla_registry();
    let resources = test_world_resources();
    let generator = Arc::new(ChunkGeneratorType::Empty(EmptyChunkGenerator::new()));
    let generator_config = toml::Value::Table(Map::new());
    let generation_settings = WorldGenerationSettings::from_generator_config(
        Identifier::vanilla_static("empty"),
        &generator_config,
        dimension_type.key.clone(),
        dimension_type.min_y,
        dimension_type.height,
    );
    let sea_level = if dimension_type == &vanilla_dimension_types::THE_NETHER {
        NetherNoiseSettings::SEA_LEVEL
    } else if dimension_type == &vanilla_dimension_types::THE_END {
        EndNoiseSettings::SEA_LEVEL
    } else {
        OverworldNoiseSettings::SEA_LEVEL
    };

    let world = resources
        .runtime
        .block_on(World::new_with_config(
            Arc::clone(&resources.runtime),
            key,
            dimension_type,
            0,
            WorldConfig {
                damage_history: Arc::clone(history),
                game_time_source,
                storage,
                level_data_path,
                generator,
                generation_settings,
                view_distance: 2,
                simulation_distance: 2,
                max_chained_neighbor_updates: 1_000_000,
                compression: None,
                is_flat: false,
                sea_level,
                default_gamemode: GameType::Survival,
                difficulty,
            },
            Arc::clone(&resources.generation_pool),
        ))
        .expect("test world should initialize");
    // Standalone fixtures own their streams; domain fixtures rebind through
    // DomainRandomSequences::load, just as the server does.
    *world.random_sequences.write() = Some(Arc::new(RandomSequences::new_for_test(
        world.level_data.read().seed(),
    )));
    world
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlacedBlockState {
    pub(crate) pos: BlockPos,
    pub(crate) state: BlockStateId,
    pub(crate) flags: UpdateFlags,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScheduledBlockTick {
    pub(crate) pos: BlockPos,
    pub(crate) block: BlockRef,
    pub(crate) delay: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScheduledFluidTick {
    pub(crate) pos: BlockPos,
    pub(crate) fluid: FluidRef,
    pub(crate) delay: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PlayedBlockSound {
    pub(crate) sound: SoundEventRef,
    pub(crate) pos: BlockPos,
    pub(crate) volume: f32,
    pub(crate) pitch: f32,
    pub(crate) exclude: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecordedGameEvent {
    pub(crate) event: GameEventRef,
    pub(crate) pos: BlockPos,
    pub(crate) source_entity_id: Option<i32>,
    pub(crate) affected_state: Option<BlockStateId>,
}

pub(crate) struct TestLevel {
    blocks: RefCell<Vec<(BlockPos, BlockStateId)>>,
    default_block_state: RefCell<Option<BlockStateId>>,
    raw_brightness: Cell<u8>,
    min_y: Cell<i32>,
    height: Cell<i32>,
    fluid_tick_delay: Cell<i32>,
    pub(crate) placed_blocks: RefCell<Vec<PlacedBlockState>>,
    pub(crate) scheduled_block_ticks: RefCell<Vec<ScheduledBlockTick>>,
    pub(crate) scheduled_fluid_ticks: RefCell<Vec<ScheduledFluidTick>>,
    pub(crate) block_sounds: RefCell<Vec<PlayedBlockSound>>,
    pub(crate) game_events: RefCell<Vec<RecordedGameEvent>>,
}

impl Default for TestLevel {
    fn default() -> Self {
        Self {
            blocks: RefCell::new(Vec::new()),
            default_block_state: RefCell::new(None),
            raw_brightness: Cell::new(0),
            min_y: Cell::new(OverworldNoiseSettings::MIN_Y),
            height: Cell::new(OverworldNoiseSettings::HEIGHT),
            fluid_tick_delay: Cell::new(5),
            placed_blocks: RefCell::new(Vec::new()),
            scheduled_block_ticks: RefCell::new(Vec::new()),
            scheduled_fluid_ticks: RefCell::new(Vec::new()),
            block_sounds: RefCell::new(Vec::new()),
            game_events: RefCell::new(Vec::new()),
        }
    }
}

impl TestLevel {
    pub(crate) fn with_default_block_state(self, state: BlockStateId) -> Self {
        *self.default_block_state.borrow_mut() = Some(state);
        self
    }

    pub(crate) fn with_block(self, pos: BlockPos, state: BlockStateId) -> Self {
        self.set_test_block(pos, state);
        self
    }

    pub(crate) fn with_raw_brightness(self, raw_brightness: u8) -> Self {
        self.raw_brightness.set(raw_brightness);
        self
    }

    pub(crate) fn with_min_y(self, min_y: i32) -> Self {
        self.min_y.set(min_y);
        self
    }

    pub(crate) fn with_height(self, height: i32) -> Self {
        self.height.set(height);
        self
    }

    pub(crate) fn set_test_block(&self, pos: BlockPos, state: BlockStateId) {
        let mut blocks = self.blocks.borrow_mut();
        if let Some((_, existing)) = blocks.iter_mut().find(|(block_pos, _)| *block_pos == pos) {
            *existing = state;
        } else {
            blocks.push((pos, state));
        }
    }

    pub(crate) fn last_placed_state(&self) -> Option<BlockStateId> {
        self.placed_blocks
            .borrow()
            .last()
            .map(|placed| placed.state)
    }

    pub(crate) fn scheduled_water_tick(&self) -> bool {
        self.scheduled_fluid_ticks
            .borrow()
            .iter()
            .any(|tick| tick.fluid == &vanilla_fluids::WATER)
    }
}

impl LevelReader for TestLevel {
    fn get_block_state(&self, pos: BlockPos) -> BlockStateId {
        self.blocks
            .borrow()
            .iter()
            .rev()
            .find(|(block_pos, _)| *block_pos == pos)
            .map_or_else(
                || {
                    self.default_block_state
                        .borrow()
                        .unwrap_or_else(|| vanilla_blocks::AIR.default_state())
                },
                |(_, state)| *state,
            )
    }

    fn raw_brightness(&self, _pos: BlockPos, _sky_darkening: u8) -> u8 {
        self.raw_brightness.get()
    }

    fn min_y(&self) -> i32 {
        self.min_y.get()
    }

    fn height(&self) -> i32 {
        self.height.get()
    }

    fn sea_level(&self) -> i32 {
        OverworldNoiseSettings::SEA_LEVEL
    }
}

impl ScheduledTickAccess for TestLevel {
    fn fluid_tick_delay(&self, _fluid: FluidRef) -> i32 {
        self.fluid_tick_delay.get()
    }

    fn schedule_block_tick_default(&self, pos: BlockPos, block: BlockRef, delay: i32) -> bool {
        self.scheduled_block_ticks
            .borrow_mut()
            .push(ScheduledBlockTick { pos, block, delay });
        true
    }

    fn schedule_fluid_tick_default(&self, pos: BlockPos, fluid: FluidRef, delay: i32) -> bool {
        self.scheduled_fluid_ticks
            .borrow_mut()
            .push(ScheduledFluidTick { pos, fluid, delay });
        true
    }
}

impl LevelAccessor for TestLevel {
    fn set_block_state(&self, pos: BlockPos, state: BlockStateId, flags: UpdateFlags) -> bool {
        self.set_test_block(pos, state);
        self.placed_blocks
            .borrow_mut()
            .push(PlacedBlockState { pos, state, flags });
        true
    }

    fn destroy_block(&self, pos: BlockPos, _drop_items: bool) -> bool {
        if self.get_block_state(pos).is_air() {
            return false;
        }

        self.set_block_state(
            pos,
            vanilla_blocks::AIR.default_state(),
            UpdateFlags::UPDATE_ALL,
        )
    }

    fn play_block_sound(
        &self,
        sound: SoundEventRef,
        pos: BlockPos,
        volume: f32,
        pitch: f32,
        exclude: Option<i32>,
    ) {
        self.block_sounds.borrow_mut().push(PlayedBlockSound {
            sound,
            pos,
            volume,
            pitch,
            exclude,
        });
    }

    fn game_event(&self, event: GameEventRef, pos: BlockPos, context: &GameEventContext<'_>) {
        self.game_events.borrow_mut().push(RecordedGameEvent {
            event,
            pos,
            source_entity_id: context.source_entity().map(Entity::id),
            affected_state: context.affected_state(),
        });
    }
}

pub(crate) struct TestDomain {
    worlds: WorldMap,
    _history: Arc<DamageHistory>,
}

impl Deref for TestDomain {
    type Target = WorldMap;

    fn deref(&self) -> &Self::Target {
        &self.worlds
    }
}

/// Explicit isolated domain binding, including worlds constructed with the production role.
pub(crate) fn test_domain(domain: &'static str, names: &[&'static str]) -> TestDomain {
    let primary_name = names.first().expect("test domain needs a primary");
    let primary_fixture = fresh_test_world_in_domain(domain, primary_name);
    let primary = &primary_fixture.world;
    let config = ResolvedDomainConfig {
        name: domain.to_owned(),
        default_world: primary.key.clone(),
        worlds: names
            .iter()
            .map(|name| Identifier::new_static(domain, name))
            .collect(),
    };
    let mut worlds = WorldMap::new(domain.to_owned(), &[config], &[]);
    for name in &names[1..] {
        let world_fixture = create_test_world_with_time_source(
            Identifier::new_static(domain, name),
            Difficulty::Normal,
            &vanilla_dimension_types::OVERWORLD,
            GameTimeSource::Derived(Arc::clone(&primary.game_time)),
        );
        let world = &world_fixture.world;
        worlds.insert(world.key.clone(), Arc::clone(world));
    }
    worlds.insert(primary.key.clone(), Arc::clone(primary));
    worlds
        .validate_game_times()
        .expect("test domain must be correctly bound");
    TestDomain {
        worlds,
        _history: Arc::clone(&primary_fixture.history),
    }
}

/// Advances through the same owner operation used before production worker dispatch.
pub(crate) fn advance_test_game_time_to(world: &World, target: i64) {
    let mut level_data = world.level_data.write();
    assert!(
        level_data.owns_game_time(),
        "single-world fixture must own its clock"
    );
    assert!(
        target >= world.game_time(),
        "test clock cannot move backward"
    );
    while world.game_time() < target {
        level_data.advance_game_time();
    }
}

pub(crate) fn tick_test_world(world: &Arc<World>, tick_count: u64, runs_normally: bool) {
    if runs_normally {
        advance_test_game_time_to(world, world.game_time() + 1);
    }
    world.tick_game(tick_count, runs_normally);
}

pub(crate) fn fresh_test_derived_world(primary: &Arc<World>, name: &'static str) -> TestWorld {
    create_test_world_with_time_source(
        Identifier::new(primary.domain().to_owned(), name.to_owned()),
        Difficulty::Normal,
        primary.dimension_type,
        GameTimeSource::Derived(Arc::clone(&primary.game_time)),
    )
}

/// Generated synced data for a test entity, with `health` stored where the
/// living view reads it.
pub(crate) fn synced_with_health<D: VanillaEntityData>(mut data: D, health: f32) -> D {
    if let Some(living) = data.living_entity_layer_mut() {
        living.health.set(health);
    }
    data
}

/// Uses the block at `pos` with an empty main hand, clicking its top face center.
pub(crate) fn use_block(world: &Arc<World>, pos: BlockPos, player: &Player) {
    use steel_utils::{Direction, types::InteractionHand};

    use crate::behavior::{BLOCK_BEHAVIORS, BlockHitResult, InventoryAccess};
    let state = world.get_block_state(pos);
    let hit = BlockHitResult {
        location: pos.get_center(),
        direction: Direction::Up,
        block_pos: pos,
        miss: false,
        inside: false,
        world_border_hit: false,
    };
    let mut inv = InventoryAccess::new(Arc::clone(&player.inventory), InteractionHand::MainHand);
    BLOCK_BEHAVIORS
        .get_behavior(state.get_block())
        .use_without_item(state, world, pos, player, &hit, &mut inv);
}
