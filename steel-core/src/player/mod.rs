//! This module contains all things player-related.
mod abilities;
pub mod advancement;
pub mod chat;
pub mod chunk_sender;
/// This module contains the `PlayerConnection` trait that abstracts network connections.
pub mod connection;
mod container_counter;
mod entity_state;
/// Experience System
pub mod experience;
pub mod food_data;
/// Game mode specific logic for player interactions.
pub mod game_mode;
mod health_sync;
mod item_cooldowns;
mod lifecycle;
pub mod movement;
mod permissions;
pub mod player_data;
pub mod player_data_storage;
pub mod player_inventory;
mod profile;
mod session;
mod sleep;
mod sleep_state;
mod spam_throttler;
pub mod stats_counter;
mod tick_state;
mod title;

use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use glam::DVec3;
use simdnbt::owned::{NbtCompound, NbtList, NbtTag};
use text_components::resolving::TextResolutor;
use text_components::{
    Modifier as _, TextComponent,
    interactivity::{ClickEvent, HoverEvent},
};
use text_components::{content::Resolvable, custom::CustomData};
use uuid::Uuid;

use steel_math::{RAD_TO_DEG_F64, round_f32, round_f64, trig};
use steel_protocol::packets::game::{
    CEntityEvent, CHurtAnimation, CPlayerCombatEnd, CPlayerCombatEnter, CPlayerCombatKill,
    CPlayerLookAt, CRespawn, CSetDefaultSpawnPosition, CSetHealth, CSetHeldSlot, CSetPassengers,
    CTakeItemEntity, ClientCommandAction, LookAtAnchor, RelativeMovement, SoundSource,
};
use steel_protocol::packets::game::{CLevelEvent, CSetEntityData, CSetExperience};
use steel_protocol::packets::{
    common::SCustomPayload,
    game::{CContainerClose, CGameEvent, CSystemChat, GameEventType},
};
use steel_registry::RegistryEntry;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::data_components::vanilla_components::{BLOCKS_ATTACKS, KINETIC_WEAPON};
use steel_registry::entity_data::{EntityPose, HumanoidArm, ParticleList};
use steel_registry::entity_type::{EntityDimensions, EntityTypeRef};
use steel_registry::game_rules::GameRuleRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::sound_event::SoundEventRef;
use steel_registry::stat::vanilla_stat_types;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::vanilla_damage_types;
use steel_registry::vanilla_entity_data::PlayerEntityData;
use steel_registry::vanilla_game_rules::{
    DROWNING_DAMAGE, FALL_DAMAGE, FIRE_DAMAGE, FORGIVE_DEAD_PLAYERS, FREEZE_DAMAGE,
    IMMEDIATE_RESPAWN, KEEP_INVENTORY, PVP, SHOW_DEATH_MESSAGES,
};
use steel_registry::{
    level_events, sound_events, vanilla_attributes, vanilla_custom_stats, vanilla_damage_type_tags,
    vanilla_entities, vanilla_game_events, vanilla_items,
};
use steel_utils::WorldAabb;
use steel_utils::locks::SyncMutex;
use steel_utils::types::{Difficulty, GameType, InteractionHand};
use steel_utils::{
    BlockPos, BlockStateId, ChunkPos, DowncastType, DowncastTypeKey, Identifier, UuidExt as _,
};
use steel_utils::{entity_events::EntityStatus, locks::Shared, translations};

use crate::behavior::{
    BlockStateBehaviorExt as _, ITEM_BEHAVIORS, InteractionResult, InventoryTickContext,
    ItemBehavior, apply_use_remainder, tick_consumable_use,
};
use crate::chunk::chunk_request::{ChunkRequestHandle, ChunkRequestState};
use crate::config::RuntimeConfig;
use crate::enchantment_helper;
use crate::entity::LivingEntityRef;
use crate::entity::blocks_attacks;
use crate::entity::damage::DamageSource;
use crate::entity::entities::ExperienceOrbEntity;
use crate::entity::{
    ActiveItemUseState, DEATH_DURATION, Entity, EntityAnchor, EntityBase, EntityEventSource,
    EntityMoveError, EntityMovementEmission, EntitySyncedData, LivingEntity, LivingEntityBase,
    LivingEntitySyncedData, MobEffectInstance, MobEffectSyncChange, MobEffectSyncPacket,
    RemovalReason, RiderMove, SharedEntity, apply_entity_look_at, get_kill_credit,
    start_riding_entities,
};
use crate::fluid::get_fluid_state;
use crate::inventory::container::Container;
use crate::inventory::equipment::{EntityEquipment, EquipmentSlot};
use crate::inventory::lock::{ContainerLockGuard, ContainerRef};
use crate::inventory::menu::Menu;
use crate::inventory::menu::kinds::inventory_menu;
use crate::level_data::RespawnData;
use crate::permission::{
    PermissionContext, PermissionExpr, PermissionMetadataSet, PermissionMetadataValue,
    PermissionSet, PermissionState,
};
use crate::physics::MoveResult;
use crate::player::experience::Experience;
use crate::player::player_data::{PersistentEnderPearl, PersistentRootVehicle};
use crate::player::player_inventory::Prediction;
use crate::player::player_inventory::{
    MenuItemDisposition, MenuRemovalStatus, PlayerInventory, PlayerInventorySyncState,
};
use crate::server::{
    PlayerPacketTransition, Server,
    jobs::{JobPoll, ServerJob, ServerJobContext},
};
use crate::world::player_spawn_finder::{
    POLL_TIME_BUDGET, PlayerSpawnSearch, PlayerSpawnSearchPoll,
};
pub use abilities::{Abilities, DEFAULT_FLYING_SPEED};
use chat::ChatState;
pub use chat::{LastSeen, LastSeenMessagesValidator, MessageCache};
use connection::NetworkConnection as _;
pub use connection::{ClientInformation, PlayerConnection};
use container_counter::ContainerCounter;
use food_data::{FoodData, food_constants};
use game_mode::{BlockBreakingManager, PlayerGameModeState};
use health_sync::HealthSyncState;
use item_cooldowns::ItemCooldowns;
use lifecycle::PlayerLifecycleState;
pub use lifecycle::PlayerRespawnConfig;
pub(crate) use lifecycle::ResetReason;
pub use movement::PlayerInput;
use movement::{MovementState, TeleportState};
use permissions::PlayerPermissionState;
pub(crate) use profile::{GAME_PROFILE_CACHE_LIMIT, KnownPlayerNameLookup, lookup_online_profile};
pub use profile::{
    GameProfile, KnownPlayer, KnownPlayers, ProfileLookupError, is_valid_player_name, offline_uuid,
};
pub use session::PlayerSession;
pub(crate) use session::PlayerSessionId;
use sleep_state::PlayerSleepState;
use tick_state::PlayerTickState;

const HAT_MODEL_PART_MASK: i8 = 0b0100_0000;

/// Search box used to notify nearby neutral mobs when a player dies.
const NEUTRAL_MOB_FORGIVENESS_RADIUS_XZ: f64 = 32.0;
const NEUTRAL_MOB_FORGIVENESS_RADIUS_Y: f64 = 10.0;

const DROP_SPAM_THROTTLER_INCREMENT_STEP: i32 = 20;
const DROP_SPAM_THROTTLER_THRESHOLD: i32 = 1480;

use crate::chunk::player_chunk_view::PlayerChunkView;
use crate::entity::entities::objects::projectiles::FishingHookEntity;
use crate::inventory::ender_chest::{PlayerEnderChestContainer, SyncPlayerEnderChest};
use crate::player::advancement::PlayerAdvancement;
use crate::player::chunk_sender::ChunkSender;
use crate::player::stats_counter::StatsCounter;
use crate::portal::{
    PortalTicketTarget, TeleportPostAction, TeleportPostTransition, TeleportTransition,
};
use crate::world::World;

/// A struct representing a player.
pub struct Player {
    /// The player's game profile.
    pub gameprofile: GameProfile,
    /// The player's connection (abstracted for testing).
    pub connection: Arc<PlayerConnection>,
    /// Stable connection session shared by every incarnation of this player.
    pub(crate) session: Arc<PlayerSession>,

    /// The world the player is in.
    pub world: ArcSwap<World>,

    /// Reference to the server (for entity ID generation, etc.).
    pub(crate) server: Weak<Server>,
    /// Runtime configuration shared with the server.
    pub(crate) config: Arc<RuntimeConfig>,

    /// Common entity fields (id, uuid, position, rotation, removal, callback).
    base: EntityBase,

    /// Client lifecycle flags.
    lifecycle: SyncMutex<PlayerLifecycleState>,

    /// Movement tracking state
    pub(crate) movement: SyncMutex<MovementState>,

    /// Synchronized entity data (health, pose, flags, etc.) for network sync.
    entity_data: SyncMutex<PlayerEntityData>,

    /// The last chunk position of the player.
    pub last_chunk_pos: SyncMutex<ChunkPos>,
    /// The last chunk tracking view of the player.
    pub last_tracking_view: SyncMutex<Option<PlayerChunkView>>,
    /// The client's settings/information (language, view distance, chat visibility, etc.).
    /// Updated when the client sends `SClientInformation` during config or play phase.
    client_information: SyncMutex<ClientInformation>,

    /// Current and previous game mode.
    game_modes: SyncMutex<PlayerGameModeState>,

    /// The player's inventory container (shared with `inventory_menu`).
    pub inventory: Shared<PlayerInventory>,

    /// Logical inventory slots that must be resent directly to this player's client.
    inventory_sync: SyncMutex<PlayerInventorySyncState>,

    /// The player's ender chest inventory.
    pub ender_chest_inventory: SyncPlayerEnderChest,

    /// Last main-hand stack used for vanilla attack-strength reset checks.
    last_item_in_main_hand: SyncMutex<ItemStack>,

    /// The player's inventory menu (always open, even when `container_id` is 0).
    inventory_menu: SyncMutex<Menu>,

    /// The currently open menu (None if player inventory is open).
    /// This is separate from `inventory_menu` which is always present.
    open_menu: SyncMutex<player_inventory::OpenMenuState>,

    /// Counter for generating container IDs (1-100, wraps around).
    container_counter: SyncMutex<ContainerCounter>,

    /// Pending server-initiated teleport state (ID, position, timeout).
    teleport_state: SyncMutex<TeleportState>,
    /// Vanilla item use cooldown groups.
    item_cooldowns: SyncMutex<ItemCooldowns>,

    /// Local tick and once-per-tick packet state.
    tick_state: SyncMutex<PlayerTickState>,
    /// Vanilla sleep/wake animation counter.
    sleep_state: SyncMutex<PlayerSleepState>,
    /// Persisted personal bed or respawn-anchor target.
    respawn_config: SyncMutex<Option<PlayerRespawnConfig>>,

    /// Player abilities (flight, invulnerability, build permissions, speeds, etc.)
    pub abilities: SyncMutex<Abilities>,

    /// Block breaking state machine.
    pub block_breaking: SyncMutex<BlockBreakingManager>,

    /// Shared living-entity runtime fields (attributes, speed, damage/death state).
    /// Vanilla: `LivingEntity` (L230-232) + `Entity.invulnerableTime` (L256).
    living_base: LivingEntityBase,

    /// Player food/hunger state (food level, saturation, exhaustion).
    pub food_data: SyncMutex<FoodData>,

    /// Delta-tracking state for `CSetHealth` deduplication.
    health_sync: SyncMutex<HealthSyncState>,

    /// The Player's Experience
    pub experience: SyncMutex<Experience>,

    /// Assigned groups, direct overrides, and the effective permission set.
    permissions: SyncMutex<PlayerPermissionState>,

    /// Whether the player has completed the vanilla End credits flow.
    seen_credits: SyncMutex<bool>,

    /// Vanilla `ServerPlayer.wonGame`; transient while the End credits screen is open.
    won_game: SyncMutex<bool>,

    /// Monotonic counter bumped on world teleport/reset. The chunk sending tick
    /// snapshots this before encoding and compares after to detect stale batches.
    pub chunk_send_epoch: SyncMutex<u32>,

    /// Domain-residence identity and persisted entities awaiting restoration.
    residence: SyncMutex<PlayerResidenceState>,
    /// In-flight ender pearls thrown by this player, kept weakly so they persist
    /// with the player and re-spawn on login (vanilla `ServerPlayer.enderPearls`).
    ender_pearls: SyncMutex<Vec<Weak<dyn Entity>>>,

    /// Active fishing hook, kept weakly because the world owns live entities.
    pub(crate) fishing: SyncMutex<Option<Weak<FishingHookEntity>>>,

    /// The counter keeping track of this player's statistics.
    stats: SyncMutex<StatsCounter>,

    /// The last action time of this player.
    last_action_time: SyncMutex<Instant>,

    /// Manage the advancements of the player
    pub advancements: SyncMutex<PlayerAdvancement>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `Player`.
unsafe impl DowncastType for Player {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:entity/player");
}

#[derive(Clone)]
struct PendingRootVehicleRestore {
    world: Identifier,
    root_vehicle: PersistentRootVehicle,
}

/// Runtime identity for one continuous stay in a Steel domain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DomainResidenceToken(u64);

#[derive(Clone)]
struct PlayerResidenceState {
    token: DomainResidenceToken,
    pending_root_vehicle: Option<PendingRootVehicleRestore>,
    pending_ender_pearls: Vec<PersistentEnderPearl>,
}

impl PlayerResidenceState {
    const fn new() -> Self {
        Self {
            token: DomainResidenceToken(1),
            pending_root_vehicle: None,
            pending_ender_pearls: Vec::new(),
        }
    }

    fn advance(&mut self) -> DomainResidenceToken {
        let Some(next_token) = self.token.0.checked_add(1) else {
            panic!("domain residence token space exhausted");
        };
        self.token = DomainResidenceToken(next_token);
        self.pending_root_vehicle = None;
        self.pending_ender_pearls.clear();
        self.token
    }
}

impl Player {
    const USING_ITEM_FLAG: i8 = 1;
    const OFF_HAND_ACTIVE_ITEM_FLAG: i8 = 1 << 1;

    /// Returns the chunk sender owned by this player's connection session.
    pub(crate) fn chunk_sender(&self) -> &SyncMutex<ChunkSender> {
        &self.session.chunk_sender
    }

    /// Returns chat protocol state owned by this connection session.
    pub(crate) fn chat(&self) -> &SyncMutex<ChatState> {
        &self.session.chat
    }

    /// Returns the hand currently driving active item use.
    #[must_use]
    pub fn active_item_use_hand(&self) -> Option<InteractionHand> {
        self.living_base
            .active_item_use()
            .map(|active| active.hand())
    }

    /// Starts using the item currently held in `hand`.
    pub fn start_using_item(&self, hand: InteractionHand) {
        let item = {
            let inventory = self.inventory.lock();
            let item = inventory.get_item_in_hand(hand);
            item.clone()
        };
        let duration = ITEM_BEHAVIORS
            .get_behavior(item.item())
            .get_use_duration(&item, self);
        if self.living_base.start_using_item(hand, &item, duration) {
            self.inventory.lock().adopt_use_item(hand);
            let mut entity_data = self.entity_data.lock();
            let flags = entity_data.living_entity().living_entity_flags.get();
            let mut flags = *flags | Self::USING_ITEM_FLAG;
            if hand == InteractionHand::OffHand {
                flags |= Self::OFF_HAND_ACTIVE_ITEM_FLAG;
            } else {
                flags &= !Self::OFF_HAND_ACTIVE_ITEM_FLAG;
            }
            entity_data
                .living_entity_mut()
                .living_entity_flags
                .set(flags);
        }
    }

    /// Releases the currently used item and invokes its release hook.
    pub fn release_using_item(&self, entity: &SharedEntity) {
        let Some(active) = self.living_base.active_item_use() else {
            return;
        };
        let behavior = ITEM_BEHAVIORS.get_behavior(active.item());
        self.release_using_item_with_behavior(entity, behavior, active);
    }

    fn release_using_item_with_behavior(
        &self,
        entity: &SharedEntity,
        behavior: &dyn ItemBehavior,
        active: ActiveItemUseState,
    ) {
        let hand = active.hand();
        let Some(mut item) = self.adopt_use_item(hand, active) else {
            self.stop_using_item();
            return;
        };
        let stack_before_using = item.clone();
        let world = self.get_world();
        let Some(user) = LivingEntityRef::new(entity) else {
            self.stop_using_item();
            return;
        };
        let apply_side_effects =
            behavior.release_using(&mut item, &world, user, active.remaining_ticks());
        let use_on_release = behavior.use_on_release(&item);
        let result = if apply_side_effects {
            self.apply_item_use_cooldown(&stack_before_using);
            apply_use_remainder(&stack_before_using, item.clone(), user.living())
        } else {
            item.clone()
        };
        self.inventory.lock().write_use_result(hand, item, result);
        // we re-read active here since behavior.release_using might have already ended the use
        if use_on_release && let Some(active) = self.living_base.active_item_use() {
            self.tick_active_item_use_with_behavior(entity, behavior, active);
        }
        self.stop_using_item();
    }

    /// Resolves the ammo stack for `held_weapon`, plus the inventory slot it came
    /// from (or `None` for the creative-mode arrow).
    ///
    /// Returns `None` when `held_weapon` is not a projectile weapon.
    pub fn get_ammo(&self, held_weapon: &ItemStack) -> Option<(ItemStack, Option<usize>)> {
        let weapon = ITEM_BEHAVIORS
            .get_behavior(held_weapon.item())
            .as_projectile_weapon()?;

        let inventory = self.inventory.lock();
        let selected_slot = usize::from(inventory.get_selected_slot());
        for slot in [PlayerInventory::SLOT_OFFHAND, selected_slot] {
            let stack = inventory.get_item(slot);
            if weapon.is_supported_held_ammo(stack) {
                return Some((stack.clone(), Some(slot)));
            }
        }

        for slot in 0..inventory.get_container_size() {
            let stack = inventory.get_item(slot);
            if weapon.is_supported_ammo(stack) {
                return Some((stack.clone(), Some(slot)));
            }
        }
        drop(inventory);

        self.has_infinite_materials()
            .then(|| (ItemStack::new(&vanilla_items::ARROW), None))
    }

    /// Broadcasts the take-item animation for pickable entities and refreshes the
    /// inventory menu.
    pub fn take(&self, entity: &dyn Entity, org_count: i32) {
        if !entity.is_removed() && entity.is_takeable() {
            self.get_world().broadcast_to_entity_trackers(
                entity.id(),
                CTakeItemEntity::new(entity.id(), self.id(), org_count),
                None,
            );
        }
        self.broadcast_inventory_changes();
    }

    /// Vanilla `isSameItem(getItemInHand(hand), useItem)` followed by `useItem = getItemInHand(hand)`.
    fn adopt_use_item(
        &self,
        hand: InteractionHand,
        active: ActiveItemUseState,
    ) -> Option<ItemStack> {
        let mut inventory = self.inventory.lock();
        let item = inventory.get_item_in_hand(hand).clone();
        if item.item() != active.item() {
            return None;
        }
        inventory.adopt_use_item(hand);
        Some(item)
    }

    fn tick_active_item_use(&self, entity: &SharedEntity) {
        let Some(active) = self.living_base.active_item_use() else {
            return;
        };
        let behavior = ITEM_BEHAVIORS.get_behavior(active.item());
        self.tick_active_item_use_with_behavior(entity, behavior, active);
    }

    fn tick_active_item_use_with_behavior(
        &self,
        entity: &SharedEntity,
        behavior: &dyn ItemBehavior,
        active: ActiveItemUseState,
    ) {
        let hand = active.hand();
        let Some(mut item) = self.adopt_use_item(hand, active) else {
            self.stop_using_item();
            return;
        };
        let world = self.get_world();
        tick_consumable_use(&item, self, active.remaining_ticks());
        let use_on_release = if let Some(kinetic_weapon) = item.get(KINETIC_WEAPON) {
            let ticks_used = behavior.get_use_duration(&item, self) - active.remaining_ticks();
            if let Some(player) = world.players.get_by_entity_id(self.id()) {
                player.kinetic_damage_entities(kinetic_weapon, &item, hand, ticks_used);
            }
            {
                let mut inventory = self.inventory.lock();
                if inventory.get_item_in_hand(hand).item() != active.item() {
                    drop(inventory);
                    self.stop_using_item();

                    return;
                }

                inventory.adopt_use_item(hand);
            }
            behavior.use_on_release(&item)
        } else {
            let Some(user) = LivingEntityRef::new(entity) else {
                panic!("active item use requires a living entity");
            };
            behavior.on_use_tick(&world, user, &mut item, active.remaining_ticks());
            let use_on_release = behavior.use_on_release(&item);
            self.inventory.lock().write_use_item(hand, item);
            use_on_release
        };

        let Some(current) = self.living_base.decrement_active_item_use() else {
            return;
        };
        if current.remaining_ticks() != 0 || use_on_release {
            return;
        }
        let behavior = if current.item() == active.item() {
            behavior
        } else {
            ITEM_BEHAVIORS.get_behavior(current.item())
        };
        let hand = active.hand();
        let mut item = {
            let inventory = self.inventory.lock();
            if !inventory.holds_use_item(hand) {
                drop(inventory);
                self.release_using_item(entity);
                return;
            }
            inventory.get_item_in_hand(hand).clone()
        };
        if item.is_empty() {
            return;
        }
        let Some(user) = LivingEntityRef::new(entity) else {
            panic!("active item use requires a living entity");
        };
        let stack_before_finish = item.clone();
        let result = behavior.finish_using(&mut item, &self.get_world(), user);
        self.apply_item_use_cooldown(&stack_before_finish);
        self.inventory.lock().write_use_result(hand, item, result);
        self.stop_using_item();
    }

    /// Returns the player's configured main arm.
    #[must_use]
    pub fn main_arm(&self) -> HumanoidArm {
        self.client_information.lock().main_hand
    }

    #[must_use]
    pub(crate) fn shows_hat(&self) -> bool {
        let model_customization = *self
            .entity_data
            .lock()
            .avatar()
            .player_mode_customization
            .get();
        model_customization & HAT_MODEL_PART_MASK != 0
    }

    fn apply_client_information_to_entity_data(
        data: &mut PlayerEntityData,
        client_information: &ClientInformation,
    ) {
        let avatar = data.avatar_mut();
        avatar.player_main_hand.set(client_information.main_hand);
        avatar
            .player_mode_customization
            .set(client_information.model_customization.cast_signed());
    }

    /// Computes the start (eye position) and end positions for a raytrace.
    pub fn get_ray_endpoints(&self) -> (DVec3, DVec3) {
        let pos = self.position();
        let start_pos = DVec3::new(pos.x, self.get_eye_y(), pos.z);
        let block_interaction_range = self.block_interaction_range();
        let direction = self.look_angle() * block_interaction_range;

        let end_pos = start_pos + direction;
        (start_pos, end_pos)
    }

    /// Returns the player's current game mode.
    #[must_use]
    pub fn game_mode(&self) -> GameType {
        self.game_modes.lock().current()
    }

    /// Returns the player's previous game mode.
    #[must_use]
    pub fn previous_game_mode(&self) -> Option<GameType> {
        self.game_modes.lock().previous()
    }

    /// Restores current and previous game mode from persistent player data.
    pub(crate) fn restore_game_modes(&self, current: GameType, previous: Option<GameType>) {
        self.game_modes.lock().set_pair(current, previous);
    }

    /// Changes the current game mode and records the old current mode as previous.
    fn change_game_mode_state(&self, game_mode: GameType) -> bool {
        self.game_modes.lock().change_current(game_mode)
    }

    /// Creates a new player.
    #[expect(
        clippy::too_many_arguments,
        reason = "player construction requires explicit connection, session, world, and identity owners"
    )]
    pub fn new(
        gameprofile: GameProfile,
        connection: Arc<PlayerConnection>,
        session: Arc<PlayerSession>,
        world: Arc<World>,
        server: Weak<Server>,
        config: Arc<RuntimeConfig>,
        entity_id: i32,
        client_information: ClientInformation,
    ) -> Self {
        // Create a single shared inventory container used by both the player and inventory menu
        let inventory = Arc::new(SyncMutex::new(PlayerInventory::new()));
        let ender_chest_inventory = Arc::new(SyncMutex::new(PlayerEnderChestContainer::new()));

        let pos = DVec3::new(0.0, 0.0, 0.0);

        let equipment = Arc::clone(&inventory);
        let living_base = LivingEntityBase::with_equipment(&vanilla_entities::PLAYER, equipment);
        let player_uuid = gameprofile.id();
        let world_ref = Arc::downgrade(&world);
        Self {
            gameprofile,
            connection,
            session,

            world: ArcSwap::new(world),
            server,
            config,
            base: EntityBase::with_uuid(
                entity_id,
                player_uuid,
                pos,
                Self::dimensions_for_pose(EntityPose::Standing),
                world_ref,
            ),
            lifecycle: SyncMutex::new(PlayerLifecycleState::default()),
            movement: SyncMutex::new(MovementState::new()),
            entity_data: SyncMutex::new({
                let mut data = PlayerEntityData::new();
                living_base.initialize_synced_data(&mut data);
                Self::apply_client_information_to_entity_data(&mut data, &client_information);
                data
            }),
            last_chunk_pos: SyncMutex::new(ChunkPos::new(0, 0)),
            last_tracking_view: SyncMutex::new(None),
            client_information: SyncMutex::new(client_information),
            game_modes: SyncMutex::new(PlayerGameModeState::new(GameType::Survival)),
            inventory: Arc::clone(&inventory),
            inventory_sync: SyncMutex::new(PlayerInventorySyncState::new()),
            ender_chest_inventory,
            last_item_in_main_hand: SyncMutex::new(ItemStack::empty()),
            inventory_menu: SyncMutex::new(inventory_menu(inventory)),
            open_menu: SyncMutex::new(player_inventory::OpenMenuState::new()),
            container_counter: SyncMutex::new(ContainerCounter::new()),
            teleport_state: SyncMutex::new(TeleportState::new()),
            item_cooldowns: SyncMutex::new(ItemCooldowns::default()),
            tick_state: SyncMutex::new(PlayerTickState::new()),
            sleep_state: SyncMutex::new(PlayerSleepState::new()),
            respawn_config: SyncMutex::new(None),
            abilities: SyncMutex::new(Abilities::default()),
            block_breaking: SyncMutex::new(BlockBreakingManager::new()),
            living_base,
            food_data: SyncMutex::new(FoodData::new()),
            health_sync: SyncMutex::new(HealthSyncState::new()),
            experience: SyncMutex::new(Experience::default()),
            permissions: SyncMutex::new(PlayerPermissionState::default()),
            seen_credits: SyncMutex::new(false),
            won_game: SyncMutex::new(false),
            chunk_send_epoch: SyncMutex::new(0),
            residence: SyncMutex::new(PlayerResidenceState::new()),
            ender_pearls: SyncMutex::new(Vec::new()),
            fishing: SyncMutex::new(None),
            stats: SyncMutex::new(StatsCounter::new()),
            last_action_time: SyncMutex::new(Instant::now()),
            advancements: SyncMutex::new(PlayerAdvancement::default()), // TODO save the advancement
        }
    }

    /// Returns the active fishing hook, clearing a stale reference after removal.
    pub fn fishing_hook(&self) -> Option<Arc<FishingHookEntity>> {
        let mut fishing = self.fishing.lock();
        let hook = fishing.as_ref().and_then(Weak::upgrade);
        if hook.is_none() {
            *fishing = None;
        }
        hook
    }

    /// Records the hook currently owned by this player.
    pub fn set_fishing_hook(&self, hook: &Arc<FishingHookEntity>) {
        *self.fishing.lock() = Some(Arc::downgrade(hook));
    }

    /// Clears `hook` if it is still this player's active fishing hook.
    pub fn clear_fishing_hook(&self, hook: &FishingHookEntity) {
        let mut fishing = self.fishing.lock();
        if fishing
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|active| ptr::eq(active.as_ref(), hook))
        {
            *fishing = None;
        }
    }

    fn send_experience_packet_if_dirty(&self) {
        let experience_packet = {
            let mut experience = self.experience.lock();
            if experience.dirty {
                experience.dirty = false;
                Some(CSetExperience {
                    progress: experience.progress(),
                    level: experience.level(),
                    total_experience: experience.total_points(),
                })
            } else {
                None
            }
        };
        if let Some(packet) = experience_packet {
            self.send_packet(packet);
        }
    }

    /// Ticks the death animation timer.
    /// Vanilla: `LivingEntity.tickDeath()` (not overridden by `ServerPlayer`).
    fn tick_death(&self) {
        let death_time = self.living_base.increment_death_time();

        if death_time >= DEATH_DURATION && !self.is_removed() {
            let world = self.get_world();
            let chunk_pos = *self.last_chunk_pos.lock();
            world.broadcast_to_nearby(
                chunk_pos,
                CEntityEvent {
                    entity_id: self.id(),
                    event: EntityStatus::Poof,
                },
                None,
            );

            world.unregister_player_entity(self);
            world.chunk_map.remove_player(self);
            world.entity_tracker().on_player_leave(self);
            world.player_area_map.remove_by_entity_id(self.id());
            self.set_removed(RemovalReason::Killed);
            assert_eq!(
                self.remove_all_menus_with_disposition(MenuItemDisposition::Drop),
                MenuRemovalStatus::Complete,
                "death removal menu cleanup must run outside a menu callback"
            );
        }
    }

    /// Ticks to award stats that are awarded based on ticks.
    fn tick_stats(&self) {
        // These stats are expressed in ticks.
        // We batch the stats so that the mutex for stats is only
        // locked once.
        let mut stats = self.stats.lock();
        stats.increment(
            vanilla_stat_types::CUSTOM.get(&vanilla_custom_stats::PLAY_TIME),
            1,
        );
        stats.increment(
            vanilla_stat_types::CUSTOM.get(&vanilla_custom_stats::TOTAL_WORLD_TIME),
            1,
        );

        if Entity::is_alive(self) {
            stats.increment(
                vanilla_stat_types::CUSTOM.get(&vanilla_custom_stats::TIME_SINCE_DEATH),
                1,
            );
        }
        if self.is_discrete() {
            stats.increment(
                vanilla_stat_types::CUSTOM.get(&vanilla_custom_stats::SNEAK_TIME),
                1,
            );
        }
        if !self.is_sleeping() {
            stats.increment(
                vanilla_stat_types::CUSTOM.get(&vanilla_custom_stats::TIME_SINCE_REST),
                1,
            );
        }
    }

    /// Restores saved effects and the remaining absorption hearts before spawn.
    fn restore_effect_state(&self, effects: &[MobEffectInstance], absorption: f32) {
        self.entity_data.lock().player_absorption.set(absorption);
        self.living_base.restore_player_mob_effects(effects);
    }

    /// Immediately flushes dirty player entity data to tracking players and self.
    fn sync_entity_data(&self) {
        let dirty_values = self.entity_data.lock().pack_dirty();
        if let Some(dirty_values) = dirty_values {
            let packet = CSetEntityData::new(self.id(), dirty_values);
            self.get_world()
                .broadcast_to_entity_trackers(self.id(), packet.clone(), None);
            self.send_packet(packet);
        }
    }

    /// Handles a custom payload packet.
    #[expect(clippy::unused_self, reason = "this is an api function")]
    pub fn handle_custom_payload(&self, _packet: SCustomPayload) {}

    /// Handles the end of a client tick.
    pub fn handle_client_tick_end(&self) {
        self.movement.lock().finish_client_tick();
    }

    /// Returns whether this player and `target` may damage each other.
    #[must_use]
    pub fn can_harm_player(&self, _target: &Player) -> bool {
        // TODO: Check scoreboard team friendly fire once teams exist.
        self.get_world().get_game_rule(&PVP)
    }

    /// Main entry point for dealing damage. Returns `true` if damage was applied.
    ///
    /// `world` is vanilla's explicit `ServerLevel` argument and controls
    /// difficulty scaling and damage gamerules.
    pub fn hurt(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        if LivingEntity::is_invulnerable_to(self, world, source) {
            return false;
        }

        // TODO: Also reject arrows owned by players that cannot harm this player.
        if let Some(attacker) = source
            .causing_entity()
            .and_then(|entity| entity.as_player())
            && !self.can_harm_player(attacker)
        {
            return false;
        }

        {
            let abilities = self.abilities.lock();
            if abilities.invulnerable && !source.bypasses_invulnerability() {
                return false;
            }
        }

        // TODO: reset player noActionTime and remove shoulder entities.
        if self.get_health() <= 0.0 {
            return false;
        }

        // Difficulty scaling (vanilla: Player.hurtServer)
        let mut amount = amount;
        if source.scales_with_difficulty() {
            let difficulty = world.level_data.read().data().difficulty;
            match difficulty {
                Difficulty::Peaceful => {
                    amount = 0.0;
                }
                Difficulty::Easy => {
                    amount = (amount / 2.0 + 1.0).min(amount);
                }
                Difficulty::Hard => {
                    amount = amount * 3.0 / 2.0;
                }
                Difficulty::Normal => {}
            }
        }

        if amount == 0.0 {
            return false;
        }

        LivingEntity::hurt_server(self, world, source, amount)
    }

    fn disabled_damage_game_rule(source: &DamageSource) -> Option<GameRuleRef<bool>> {
        if source.is(vanilla_damage_type_tags::DamageTypeTag::IS_DROWNING) {
            Some(&DROWNING_DAMAGE)
        } else if source.is(vanilla_damage_type_tags::DamageTypeTag::IS_FALL) {
            Some(&FALL_DAMAGE)
        } else if source.is(vanilla_damage_type_tags::DamageTypeTag::IS_FIRE) {
            Some(&FIRE_DAMAGE)
        } else if source.is(vanilla_damage_type_tags::DamageTypeTag::IS_FREEZING) {
            Some(&FREEZE_DAMAGE)
        } else {
            None
        }
    }

    /// Applies vanilla player damage reductions and health loss.
    fn actually_hurt(&self, world: &World, source: &DamageSource, amount: f32) {
        if LivingEntity::is_invulnerable_to(self, world, source) {
            return;
        }

        let damage = LivingEntity::get_damage_after_armor_absorb(self, source, amount);
        let damage = LivingEntity::get_damage_after_magic_absorb(self, source, damage);
        let original_damage = damage;
        let damage = (damage - self.get_absorption_amount()).max(0.0);
        self.set_absorption_amount(self.get_absorption_amount() - (original_damage - damage));

        let absorbed_damage = original_damage - damage;
        if (0.0..f32::MAX).contains(&absorbed_damage) {
            self.award_custom_stat_with_count(
                &vanilla_custom_stats::DAMAGE_ABSORBED,
                round_f32(absorbed_damage * 10.0),
            );
        }

        if damage != 0.0 {
            self.cause_food_exhaustion(source.damage_type.exhaustion);
            self.record_combat_damage(source, damage);
            self.set_health(self.get_health() - damage);
            if damage < f32::MAX {
                self.award_custom_stat_with_count(
                    &vanilla_custom_stats::DAMAGE_TAKEN,
                    round_f32(damage * 10.0),
                );
            }
            self.game_event(&vanilla_game_events::ENTITY_DAMAGE);
        }
    }

    /// Sends vanilla `ClientboundPlayerCombatEnterPacket`.
    fn on_enter_combat(&self) {
        self.send_packet(CPlayerCombatEnter);
    }

    /// Sends vanilla `ClientboundPlayerCombatEndPacket`.
    fn on_leave_combat(&self) {
        self.send_packet(CPlayerCombatEnd {
            duration: self.combat_duration(),
        });
    }

    /// Vanilla: `ServerPlayer.die()` (does NOT call `super.die()`).
    fn die(&self, source: &DamageSource) {
        if self.is_removed() {
            return;
        }
        if !self.living_base.mark_death_processed() {
            return;
        }

        self.game_event(&vanilla_game_events::ENTITY_DIE);

        self.sync_entity_data();

        // NOTE: Vanilla `ServerPlayer.die()` does NOT set Pose::Dying — only
        // `LivingEntity.die()` does (which ServerPlayer never calls via super).
        // The death screen covers the player model, so the pose is irrelevant.

        let world = self.get_world();

        // Broadcast entity event 3 (death sound) to all nearby players.
        let chunk_pos = *self.last_chunk_pos.lock();
        world.broadcast_to_nearby(
            chunk_pos,
            CEntityEvent {
                entity_id: self.id(),
                event: EntityStatus::Death,
            },
            None,
        );

        let show_death_messages = world.get_game_rule(&SHOW_DEATH_MESSAGES);

        let death_message = self.get_death_message();

        self.send_packet(CPlayerCombatKill {
            player_id: self.id(),
            message: if show_death_messages {
                death_message.clone()
            } else {
                TextComponent::const_plain("")
            },
        });

        // TODO: team death message visibility (ALWAYS / HIDE_FOR_OTHER_TEAMS / HIDE_FOR_OWN_TEAM)
        if show_death_messages {
            world.broadcast_system_chat(CSystemChat {
                content: death_message,
                overlay: false,
            });
        }

        if world.get_game_rule(&FORGIVE_DEAD_PLAYERS) {
            let pos = self.block_position();
            let aabb = WorldAabb::new(
                f64::from(pos.x()),
                f64::from(pos.y()),
                f64::from(pos.z()),
                f64::from(pos.x()) + 1.0,
                f64::from(pos.y()) + 1.0,
                f64::from(pos.z()) + 1.0,
            )
            .inflate_xyz(
                NEUTRAL_MOB_FORGIVENESS_RADIUS_XZ,
                NEUTRAL_MOB_FORGIVENESS_RADIUS_Y,
                NEUTRAL_MOB_FORGIVENESS_RADIUS_XZ,
            );
            for entity in world.get_entities_of_class_matching(&aabb, |entity| {
                !entity.is_spectator() && entity.as_neutral_mob().is_some()
            }) {
                if let Some(neutral) = entity.as_neutral_mob() {
                    neutral.player_died(world.as_ref(), self);
                }
            }
        }

        if !world.get_game_rule(&KEEP_INVENTORY) && self.game_mode() != GameType::Spectator {
            let drops = self.inventory.lock().take_death_drops();
            for item in drops {
                let _ = self.spawn_dropped_item(item, true, false);
            }

            let reward = self.experience.lock().death_xp_reward();
            if reward > 0 {
                ExperienceOrbEntity::award(&world, self.position(), reward);
            }
        }

        // TODO: Increment DEATH_COUNT objective criterion
        if let Some(killer) = get_kill_credit(self, world.as_ref()) {
            self.award_stat(&vanilla_stat_types::ENTITY_KILLED_BY, killer.entity_type());
            killer.award_kill_score(self, source);
            // TODO: Create wither rose
        }

        self.award_custom_stat(&vanilla_custom_stats::DEATHS);
        self.reset_custom_stat(&vanilla_custom_stats::TIME_SINCE_DEATH);
        self.reset_custom_stat(&vanilla_custom_stats::TIME_SINCE_REST);

        self.clear_fire();
        self.set_ticks_frozen(0);
        self.recheck_combat_status();

        if world.get_game_rule(&IMMEDIATE_RESPAWN) {
            self.respawn();
        }
    }

    /// Returns whether the Player can eat
    pub fn can_eat(&self, can_always_eat: bool) -> bool {
        let invulnerable = { self.abilities.lock().invulnerable };
        let needs_foods = { self.food_data.lock().needs_food() };
        invulnerable || can_always_eat || needs_foods
    }

    /// Cleans up player resources.
    #[expect(clippy::unused_self, reason = "this is an api function")]
    pub const fn cleanup(&self) {}

    /// Returns the world the player is currently in.
    pub fn get_world(&self) -> Arc<World> {
        self.world.load_full()
    }

    /// Returns the server this player belongs to.
    pub(crate) fn server(&self) -> Arc<Server> {
        self.server
            .upgrade()
            .expect("player must not outlive server")
    }

    /// Returns the identity of the player's current continuous domain stay.
    pub(crate) fn domain_residence_token(&self) -> DomainResidenceToken {
        self.residence.lock().token
    }

    /// Starts a new continuous domain stay and invalidates old restore work.
    pub(crate) fn advance_domain_residence(&self) -> DomainResidenceToken {
        self.residence.lock().advance()
    }

    /// Returns whether delayed work still belongs to the current domain stay.
    pub(crate) fn is_domain_residence_current(&self, token: DomainResidenceToken) -> bool {
        self.residence.lock().token == token
    }

    /// Installs both persisted restore payloads for a token-owned domain stay.
    pub(crate) fn install_pending_domain_restores(
        &self,
        token: DomainResidenceToken,
        world: &World,
        root_vehicle: Option<PersistentRootVehicle>,
        ender_pearls: Vec<PersistentEnderPearl>,
    ) -> bool {
        let mut residence = self.residence.lock();
        if residence.token != token {
            return false;
        }

        residence.pending_root_vehicle =
            root_vehicle.map(|root_vehicle| PendingRootVehicleRestore {
                world: world.key.clone(),
                root_vehicle,
            });
        residence.pending_ender_pearls = ender_pearls;
        true
    }

    pub(crate) fn pending_root_vehicle_for_current_world(&self) -> Option<PersistentRootVehicle> {
        let world_key = self.get_world().key.clone();
        self.residence
            .lock()
            .pending_root_vehicle
            .as_ref()
            .filter(|pending| pending.world == world_key)
            .map(|pending| pending.root_vehicle.clone())
    }

    pub(crate) fn take_matching_pending_root_vehicle(
        &self,
        token: DomainResidenceToken,
        world: &World,
        attach: [u8; 16],
        root_uuid: [u8; 16],
    ) -> Option<PersistentRootVehicle> {
        let mut residence = self.residence.lock();
        if residence.token != token {
            return None;
        }
        let matches = residence
            .pending_root_vehicle
            .as_ref()
            .is_some_and(|pending| {
                pending.world == world.key
                    && pending.root_vehicle.attach == attach
                    && pending.root_vehicle.entity.uuid == root_uuid
            });
        if matches {
            residence
                .pending_root_vehicle
                .take()
                .map(|pending| pending.root_vehicle)
        } else {
            None
        }
    }

    pub(crate) fn pending_ender_pearls(&self) -> Vec<PersistentEnderPearl> {
        self.residence.lock().pending_ender_pearls.clone()
    }

    pub(crate) fn remove_pending_ender_pearl(&self, uuid: Uuid) {
        self.residence
            .lock()
            .pending_ender_pearls
            .retain(|pearl| Uuid::from_bytes(pearl.entity.uuid) != uuid);
    }

    pub(crate) fn discard_pending_ender_pearl(
        &self,
        token: DomainResidenceToken,
        uuid: Uuid,
    ) -> bool {
        let mut residence = self.residence.lock();
        if residence.token != token {
            return false;
        }
        let old_len = residence.pending_ender_pearls.len();
        residence
            .pending_ender_pearls
            .retain(|pearl| Uuid::from_bytes(pearl.entity.uuid) != uuid);
        residence.pending_ender_pearls.len() != old_len
    }

    pub(crate) fn take_matching_pending_ender_pearl(
        &self,
        token: DomainResidenceToken,
        world: &World,
        uuid: Uuid,
    ) -> Option<PersistentEnderPearl> {
        let mut residence = self.residence.lock();
        if residence.token != token {
            return None;
        }
        let world_key = world.key.to_string();
        let index = residence.pending_ender_pearls.iter().position(|pearl| {
            pearl.world == world_key && Uuid::from_bytes(pearl.entity.uuid) == uuid
        })?;
        Some(residence.pending_ender_pearls.remove(index))
    }

    /// Registers a thrown ender pearl so it persists with this player and
    /// re-spawns on login (vanilla `ServerPlayer.registerEnderPearl`).
    pub fn register_ender_pearl(&self, pearl: &SharedEntity) {
        let uuid = pearl.uuid();
        let mut pearls = self.ender_pearls.lock();
        pearls.retain(|weak| {
            weak.upgrade()
                .is_some_and(|p| !p.is_removed() && p.uuid() != uuid)
        });
        pearls.push(Arc::downgrade(pearl));
        drop(pearls);
        self.remove_pending_ender_pearl(uuid);
    }

    /// Deregisters a thrown ender pearl once it hits, teleports, or is discarded
    /// (vanilla `ServerPlayer.deregisterEnderPearl`).
    pub fn deregister_ender_pearl(&self, uuid: Uuid) {
        self.ender_pearls
            .lock()
            .retain(|weak| weak.upgrade().is_some_and(|p| p.uuid() != uuid));
    }

    /// Returns this player's live, in-flight ender pearls, pruning dead entries.
    #[must_use]
    pub fn ender_pearls(&self) -> Vec<SharedEntity> {
        let mut pearls = self.ender_pearls.lock();
        pearls.retain(|weak| weak.upgrade().is_some_and(|p| !p.is_removed()));
        pearls.iter().filter_map(Weak::upgrade).collect()
    }

    /// Rebinds live pearls to a fresh respawn incarnation with the same player UUID.
    pub(crate) fn rebind_ender_pearls_to(&self, replacement: &Arc<Self>) {
        debug_assert_eq!(self.gameprofile.id(), replacement.gameprofile.id());
        let replacement_entity: SharedEntity = Arc::<Player>::clone(replacement);
        for pearl in self.ender_pearls() {
            if pearl.projectile_owner_uuid() == Some(self.gameprofile.id()) {
                pearl.restore_owner_reference(&replacement_entity);
            }
        }
    }

    /// Appends vanilla-shaped player state used by command NBT predicates.
    pub(crate) fn save_command_nbt(&self, nbt: &mut NbtCompound) {
        {
            let inventory = self.inventory.lock();
            nbt.insert("Inventory", inventory.to_vanilla_inventory_nbt());
            nbt.insert("SelectedItemSlot", i32::from(inventory.get_selected_slot()));
        }

        {
            let experience = self.experience.lock();
            nbt.insert("XpP", experience.progress());
            nbt.insert("XpLevel", experience.level());
            nbt.insert("XpTotal", experience.total_points());
            nbt.insert("XpSeed", experience.enchantment_seed());
        }
        nbt.insert("Score", self.score());

        {
            let food = self.food_data.lock();
            nbt.insert("foodLevel", food.food_level);
            nbt.insert("foodTickTimer", food.tick_timer);
            nbt.insert("foodSaturationLevel", food.saturation_level);
            nbt.insert("foodExhaustionLevel", food.exhaustion_level);
        }

        {
            let abilities = self.abilities.lock();
            let mut abilities_nbt = NbtCompound::new();
            abilities_nbt.insert(
                "invulnerable",
                NbtTag::Byte(i8::from(abilities.invulnerable)),
            );
            abilities_nbt.insert("flying", NbtTag::Byte(i8::from(abilities.flying)));
            abilities_nbt.insert("mayfly", NbtTag::Byte(i8::from(abilities.may_fly)));
            abilities_nbt.insert("instabuild", NbtTag::Byte(i8::from(abilities.instabuild)));
            abilities_nbt.insert("mayBuild", NbtTag::Byte(i8::from(abilities.may_build)));
            abilities_nbt.insert("flySpeed", abilities.flying_speed);
            abilities_nbt.insert("walkSpeed", abilities.walking_speed);
            nbt.insert("abilities", NbtTag::Compound(abilities_nbt));
        }

        nbt.insert("playerGameType", self.game_mode() as i32);
        if let Some(previous_game_mode) = self.previous_game_mode() {
            nbt.insert("previousPlayerGameType", previous_game_mode as i32);
        }
        nbt.insert(
            "seenCredits",
            NbtTag::Byte(i8::from(self.has_seen_credits())),
        );
        nbt.insert("Dimension", self.get_world().key.to_string());

        if let Some(vehicle) = self.vehicle()
            && let Some(root_vehicle) = self.root_vehicle()
            && root_vehicle.id() != self.id()
            && root_vehicle.has_exactly_one_player_passenger()
            && let Some(entity_nbt) = root_vehicle.nbt_for_passenger_save()
        {
            let mut root_vehicle_nbt = NbtCompound::new();
            root_vehicle_nbt.insert(
                "Attach",
                NbtTag::IntArray(vehicle.uuid().to_int_array().to_vec()),
            );
            root_vehicle_nbt.insert("Entity", NbtTag::Compound(entity_nbt));
            nbt.insert("RootVehicle", NbtTag::Compound(root_vehicle_nbt));
        }

        let ender_pearls = self
            .ender_pearls()
            .into_iter()
            .filter_map(|pearl| {
                let world = pearl.level()?;
                let mut pearl_nbt = pearl.nbt_for_passenger_save()?;
                pearl_nbt.insert("ender_pearl_dimension", world.key.to_string());
                Some(pearl_nbt)
            })
            .collect::<Vec<_>>();
        if !ender_pearls.is_empty() {
            nbt.insert("ender_pearls", NbtList::Compound(ender_pearls));
        }
    }

    /// Marks live ender pearls as stored with this player so chunk saves remove
    /// them from world storage and player data remains the sole owner.
    pub fn store_ender_pearls_with_player(&self) {
        for pearl in self.ender_pearls() {
            let world = pearl.level();
            let chunk = ChunkPos::from_entity_pos(pearl.position());
            pearl.set_removed(RemovalReason::StoredWithPlayer);
            if let Some(world) = world {
                world.mark_chunk_dirty(chunk);
            }
        }
    }

    /// Returns this player's local server tick count.
    #[must_use]
    pub fn tick_count(&self) -> i32 {
        self.tick_state.lock().tick_count()
    }

    #[must_use]
    pub(crate) fn take_xp_delay(&self) -> i32 {
        self.tick_state.lock().take_xp_delay()
    }

    pub(crate) fn set_take_xp_delay(&self, delay: i32) {
        self.tick_state.lock().set_take_xp_delay(delay);
    }

    fn primary_step_sound_block_pos(&self, affecting_pos: BlockPos) -> BlockPos {
        let above_pos = affecting_pos.above();
        let above_state = self.get_world().get_block_state(above_pos);
        let above_block = above_state.get_block();

        if above_block.has_tag(BlockTag::INSIDE_STEP_SOUND_BLOCKS)
            || above_block.has_tag(BlockTag::COMBINATION_STEP_SOUND_BLOCKS)
        {
            above_pos
        } else {
            affecting_pos
        }
    }

    /// Resets the last action time of the player (to the current time).
    pub fn reset_last_action_time(&self) {
        *self.last_action_time.lock() = Instant::now();
    }

    fn check_idle_timeout(&self) {
        if let Some(server) = self.server.upgrade() {
            let player_idle_timeout = server.player_idle_timeout.load(Ordering::Relaxed);
            if player_idle_timeout > 0
                && Instant::now().duration_since(*self.last_action_time.lock())
                    > Duration::from_mins(player_idle_timeout as u64)
                && !self.has_won_game()
            {
                self.disconnect(translations::MULTIPLAYER_DISCONNECT_IDLING.msg());
            }
        }
    }
}

impl Entity for Player {
    fn is_hard_collision_relevant(&self) -> bool {
        false
    }

    fn base(&self) -> &EntityBase {
        &self.base
    }

    fn entity_type(&self) -> EntityTypeRef {
        &vanilla_entities::PLAYER
    }

    fn base_tick(&self) {
        LivingEntity::base_tick_living_entity(self);
    }

    fn do_water_splash_effect(&self) {
        if !self.is_spectator() {
            self.default_do_water_splash_effect();
        }
    }

    fn swim_splash_sound(&self) -> SoundEventRef {
        &sound_events::ENTITY_PLAYER_SPLASH
    }

    fn swim_high_speed_splash_sound(&self) -> SoundEventRef {
        &sound_events::ENTITY_PLAYER_SPLASH_HIGH_SPEED
    }

    /// Wind charge bursts spare fall damage down to the height the player was launched from.
    // TODO: Track `currentExplosionImpactPos`/`currentExplosionCause` for the
    // `fall_after_explosion` advancement trigger.
    fn on_explosion_hit(&self, explosion_source: Option<&dyn Entity>) {
        let caused_by_wind_charge = explosion_source
            .is_some_and(|source| source.entity_type() == &vanilla_entities::WIND_CHARGE);
        self.set_ignore_fall_damage_from_current_impulse(caused_by_wind_charge, self.position());
    }

    fn scoreboard_name(&self) -> String {
        self.gameprofile.name().to_owned()
    }

    fn name(&self) -> TextComponent {
        TextComponent::plain(self.gameprofile.name().to_owned())
    }

    fn display_name(&self) -> TextComponent {
        self.name()
            .click_event(ClickEvent::suggest_command(format!(
                "/tell {} ",
                self.gameprofile.name()
            )))
            .hover_event(HoverEvent::show_entity(
                "minecraft:player",
                self.uuid(),
                Some(self.name()),
            ))
            .insertion(self.gameprofile.name().to_owned())
    }

    fn plain_text_name(&self) -> String {
        self.gameprofile.name().to_owned()
    }

    fn look_at(&self, from_anchor: EntityAnchor, target: DVec3) {
        apply_entity_look_at(self, from_anchor, target);
        self.send_packet(CPlayerLookAt::position(
            protocol_look_at_anchor(from_anchor),
            target,
        ));
    }

    fn look_at_entity(
        &self,
        from_anchor: EntityAnchor,
        target: &dyn Entity,
        target_anchor: EntityAnchor,
    ) {
        let target_position = target_anchor.position(target);
        apply_entity_look_at(self, from_anchor, target_position);
        self.send_packet(CPlayerLookAt::entity(
            protocol_look_at_anchor(from_anchor),
            target_position,
            target.id(),
            protocol_look_at_anchor(target_anchor),
        ));
    }

    fn is_always_ticking(&self) -> bool {
        true
    }

    fn update_swimming(&self) {
        if self.is_flying() {
            self.set_shared_swimming(false);
        } else {
            self.default_update_swimming();
        }
    }

    fn ride_tick(self: Arc<Self>) {
        let pre = self.position();
        if self.wants_to_stop_riding() && self.is_passenger() {
            self.stop_riding();
        } else {
            Arc::clone(&self).default_ride_tick();
            self.reset_fall_distance();
        }
        self.check_riding_statistics(self.position() - pre);
    }

    fn stop_riding(&self) {
        let old_vehicle = self.vehicle();
        self.base().stop_riding();
        self.base.set_boarding_cooldown(0);
        let Some(old_vehicle) = old_vehicle else {
            return;
        };

        self.remove_active_effects_for_vehicle(old_vehicle.as_ref());
        self.send_packet(CSetPassengers::new(
            old_vehicle.id(),
            Self::passenger_ids_for_packet(old_vehicle.as_ref()),
        ));
    }

    fn teleport_to(&self, pos: DVec3) -> Result<(), EntityMoveError> {
        let (yaw, pitch) = self.rotation();
        self.teleport(pos, yaw, pitch)
    }

    fn start_riding(&self, entity_to_ride: &SharedEntity) -> bool {
        let Some(world) = self.level() else {
            return false;
        };
        let Some(passenger) = world.get_entity_by_id(self.id()) else {
            return false;
        };
        if !start_riding_entities(&passenger, entity_to_ride) {
            return false;
        }

        entity_to_ride.position_rider(self.as_entity_event_source(), RiderMove::SetPosition);
        let position = self.position();
        let (yaw, pitch) = self.rotation();
        if let Err(error) = self.teleport(position, yaw, pitch) {
            panic!(
                "failed to synchronize player {} mounted position: {error}",
                self.id()
            );
        }
        self.send_active_effects_for_vehicle(entity_to_ride.as_ref());
        self.send_packet(CSetPassengers::new(
            entity_to_ride.id(),
            Self::passenger_ids_for_packet(entity_to_ride.as_ref()),
        ));
        true
    }

    fn broadcast_to_player(&self, player: &Player) -> bool {
        if player.is_spectator() {
            true
        } else {
            !self.is_spectator()
        }
    }

    fn fall_sounds(&self) -> (SoundEventRef, SoundEventRef) {
        (
            &sound_events::ENTITY_PLAYER_SMALL_FALL,
            &sound_events::ENTITY_PLAYER_BIG_FALL,
        )
    }

    fn is_alive(&self) -> bool {
        !self.is_removed() && self.get_health() > 0.0
    }

    fn is_pickable(&self) -> bool {
        !self.is_spectator() && !self.is_removed()
    }

    fn is_pushable(&self) -> bool {
        self.get_health() > 0.0 && !self.is_spectator() && !self.on_climbable()
    }

    fn on_climbable(&self) -> bool {
        Player::on_climbable(self)
    }

    fn is_spectator(&self) -> bool {
        self.game_mode() == GameType::Spectator
    }

    fn is_flying_player(&self) -> bool {
        self.is_flying()
    }

    fn fire_immune_ticks(&self) -> i32 {
        20
    }

    fn remaining_fire_ticks_cap(&self) -> Option<i32> {
        self.abilities.lock().invulnerable.then_some(1)
    }

    fn get_default_gravity(&self) -> f64 {
        LivingEntity::get_attribute_gravity(self)
    }

    fn fire_ignite_extra_ticks(&self) -> i32 {
        rand::random_range(1..=2)
    }

    fn can_freeze(&self) -> bool {
        if self.is_spectator() {
            return false;
        }

        self.default_living_can_freeze()
    }

    fn make_stuck_in_block(&self, state: BlockStateId, speed_multiplier: DVec3) {
        if !self.is_flying() {
            self.default_make_stuck_in_block(state, speed_multiplier);
        }

        // TODO: Reset current impulse context once vehicle/player impulse contexts exist.
    }

    fn can_be_hit_by_projectile(&self) -> bool {
        self.get_health() > 0.0 && self.is_pickable()
    }

    fn uses_client_movement_packets(&self) -> bool {
        true
    }

    fn can_simulate_movement(&self) -> bool {
        true
    }

    fn is_effective_ai(&self) -> bool {
        true
    }

    fn known_movement(&self) -> DVec3 {
        if let Some(vehicle) = self.vehicle()
            && vehicle
                .controlling_passenger()
                .is_none_or(|controller| controller.id() != self.id())
        {
            return vehicle.known_movement();
        }

        self.movement.lock().last_known_client_movement()
    }

    fn known_speed(&self) -> DVec3 {
        if let Some(vehicle) = self.vehicle()
            && vehicle
                .controlling_passenger()
                .is_none_or(|controller| controller.id() != self.id())
        {
            return vehicle.known_speed();
        }

        self.movement.lock().last_known_client_movement()
    }

    fn is_suppressing_bounce(&self) -> bool {
        self.is_crouching()
    }

    fn cause_fall_damage(
        self: Arc<Self>,
        fall_distance: f64,
        damage_modifier: f32,
        source: &DamageSource,
    ) -> bool {
        if self.abilities.lock().may_fly {
            return false;
        }

        if fall_distance >= 2.0 {
            self.award_custom_stat_with_count(
                &vanilla_custom_stats::FALL_ONE_CM,
                round_f64(fall_distance * 100.0) as i32,
            );
        }

        LivingEntity::cause_living_fall_damage(
            self.as_ref(),
            fall_distance,
            damage_modifier,
            source,
        )
    }

    fn synced_data(&self) -> Option<&dyn EntitySyncedData> {
        Some(&self.entity_data)
    }

    fn update_data_before_sync(&self) {
        if !self.living_base.take_effects_dirty() {
            return;
        }

        let mut display = self.living_base.mob_effect_display_state();
        if self.game_mode() == GameType::Spectator {
            display.particles = ParticleList::default();
            display.invisible = true;
        }

        {
            let mut entity_data = self.entity_data.lock();
            let living = entity_data.living_entity_mut();
            living.effect_particles.set(display.particles);
            living.effect_ambience.set(display.ambient);
        }

        self.entity_data.set_base_invisible_flag(display.invisible);
        self.entity_data
            .set_base_glowing_flag(self.has_glowing_tag() || display.glowing);
    }

    fn max_up_step(&self) -> f32 {
        self.attributes()
            .lock()
            .get_value(vanilla_attributes::STEP_HEIGHT)
            .unwrap_or(0.6) as f32
    }

    fn backs_off_from_edge(&self) -> bool {
        self.is_crouching() && !self.is_flying()
    }

    fn is_pushed_by_fluid(&self) -> bool {
        !self.is_flying()
    }

    fn is_crouching(&self) -> bool {
        Player::is_crouching(self)
    }

    fn may_interact(&self, world: &World, pos: BlockPos) -> bool {
        world.may_interact(self, pos)
    }

    fn is_swimming(&self) -> bool {
        Player::is_swimming(self)
    }

    fn sound_source(&self) -> SoundSource {
        SoundSource::Players
    }

    /// Matches vanilla `Player.playSound`, which excludes the source player.
    fn play_sound(&self, sound: SoundEventRef, volume: f32, pitch: f32) {
        if let Some(world) = self.level() {
            world.play_sound_at(
                sound,
                self.sound_source(),
                self.position(),
                volume,
                pitch,
                Some(self.id()),
            );
        }
    }

    fn swim_sound(&self) -> SoundEventRef {
        &sound_events::ENTITY_PLAYER_SWIM
    }

    fn play_step_sound(&self, on_pos: BlockPos, on_state: BlockStateId) {
        if self.is_in_water() {
            self.water_swim_sound();
            self.play_muffled_step_sound(on_state);
            return;
        }

        let primary_step_sound_pos = self.primary_step_sound_block_pos(on_pos);
        if primary_step_sound_pos == on_pos {
            self.play_block_step_sound(on_state);
        } else {
            let primary_state = self.get_world().get_block_state(primary_step_sound_pos);
            if primary_state
                .get_block()
                .has_tag(BlockTag::COMBINATION_STEP_SOUND_BLOCKS)
            {
                self.play_combination_step_sounds(primary_state, on_state);
            } else {
                self.play_block_step_sound(primary_state);
            }
        }
    }

    fn movement_emission(&self) -> EntityMovementEmission {
        if self.is_flying() || self.on_ground() && self.is_discrete() {
            EntityMovementEmission::None
        } else {
            EntityMovementEmission::All
        }
    }

    fn on_below_world(&self) {
        let world = self.get_world();
        self.hurt(
            &world,
            &DamageSource::environment(&vanilla_damage_types::OUT_OF_WORLD),
            4.0,
        );
    }

    fn dimensions_for_pose(&self, pose: EntityPose) -> EntityDimensions {
        let dimensions = Player::dimensions_for_pose(pose);
        if pose == EntityPose::Sleeping || self.entity_type().fixed {
            dimensions
        } else {
            dimensions.scale(LivingEntity::get_scale(self))
        }
    }

    fn hurt(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        // Delegates to Player's inherent hurt method which handles
        // player-specific prechecks before the shared living hurt path.
        Player::hurt(self, world, source, amount)
    }

    fn killed_entity(
        &self,
        _world: &World,
        entity: &dyn LivingEntity,
        _source: &DamageSource,
    ) -> bool {
        log::debug!("1");
        self.award_stat(&vanilla_stat_types::ENTITY_KILLED, entity.entity_type());
        true
    }

    fn award_kill_score(&self, victim: &dyn Entity, _killing_blow: &DamageSource) {
        if self.id() != victim.id() {
            // TODO: Trigger advancement criteria.
            // TODO: Increment the score of some objectives of this player.
            self.award_custom_stat(if victim.as_player().is_some() {
                &vanilla_custom_stats::PLAYER_KILLS
            } else {
                &vanilla_custom_stats::MOB_KILLS
            });
            // TODO: Handle team kill
        }
    }
}

const fn protocol_look_at_anchor(anchor: EntityAnchor) -> LookAtAnchor {
    match anchor {
        EntityAnchor::Feet => LookAtAnchor::Feet,
        EntityAnchor::Eyes => LookAtAnchor::Eyes,
    }
}

impl LivingEntity for Player {
    fn living_synced_data(&self) -> Option<&dyn LivingEntitySyncedData> {
        Some(&self.entity_data)
    }

    fn indicate_damage(&self, xd: f64, zd: f64) {
        let (y_rot, _) = self.rotation();
        let hurt_dir = trig::atan2(zd, xd) * RAD_TO_DEG_F64 - f64::from(y_rot);
        self.send_packet(CHurtAnimation {
            entity_id: self.id(),
            yaw: hurt_dir as f32,
        });
    }

    fn tick_living_entity(&self, entity: &SharedEntity) {
        self.advance_tick();
        self.tick_item_cooldowns();
        self.tick_attack_strength();
        self.tick_throttlers();
        self.check_idle_timeout();
        self.tick_client_load_timeout();
        self.tick_sleep_counter();
        if self.is_sleeping() {
            let world = self.get_world();
            let state = self.sleeping_pos().map(|pos| world.get_block_state(pos));
            if state.is_some_and(|state| {
                !self.bed_rule_value_allows(Self::bed_rule_for(&world, state).can_sleep)
            }) {
                self.stop_sleep_in_bed(false, true);
            } else if !self.can_interact_with_level()
                || self
                    .sleeping_pos()
                    .is_none_or(|pos| !world.get_block_state(pos).is_bed())
            {
                self.stop_sleep_in_bed(true, true);
            }
        }

        self.set_no_physics(self.is_spectator());
        if self.is_spectator() || self.is_passenger() {
            self.set_on_ground(false);
        }

        let tick_position = self.position();

        self.movement.lock().reset_for_tick(tick_position);
        self.set_old_position_to_current();
        self.reset_vehicle_movement_for_tick();

        self.default_tick();
        self.tick_stuck_arrow_count();
        self.detect_equipment_updates();
        if !self.is_removed() {
            self.ai_step(entity);
        }

        // Vanilla snaps the player back to firstGood after ServerPlayer.doTick().
        if let Err(error) = self.try_set_position(tick_position) {
            panic!(
                "failed to restore player {} tick position after ai_step: {error}",
                self.id()
            );
        }
        self.refresh_fluid_contact();

        self.tick_ack_block_changes();

        self.living_base.decrement_invulnerable_time();
        self.tick_mob_effects();
        self.tick_active_item_use(entity);
        self.tick_stats();

        if self.get_health() <= 0.0 {
            self.tick_death();
            self.tick_food_data();
        } else {
            let world = self.get_world();
            self.block_breaking.lock().tick(self, &world);

            self.update_player_attributes();
            self.advancements.lock().flush_dirty(self, true);
            self.living_base.refresh_speed_from_attributes();
            self.tick_food_data();
        }

        if self.disconnect_if_floating_too_long() {
            return;
        }
        if self.disconnect_if_vehicle_floating_too_long() {
            return;
        }

        self.tick_living_state();

        self.tick_open_menu();
        self.synchronize_special_item_updates();
        self.flush_inventory_resync();
        self.broadcast_inventory_changes();
        self.update_pose();

        {
            let health = self.get_health();
            let (food, saturation) = {
                let food_data = self.food_data.lock();
                (food_data.food_level, food_data.saturation_level)
            };

            let saturation_zero = saturation == 0.0;

            let mut sync = self.health_sync.lock();
            if sync.needs_update(health, food, saturation_zero) {
                self.send_packet(CSetHealth {
                    health,
                    food,
                    food_saturation: saturation,
                });
                sync.record_sent(health, food, saturation_zero);
            }
        }

        self.send_experience_packet_if_dirty();

        self.connection.tick();
    }

    fn get_health(&self) -> f32 {
        *self.entity_data.lock().living_entity().health.get()
    }

    fn set_health(&self, health: f32) {
        let max_health = self.get_max_health();
        let clamped = health.clamp(0.0, max_health);
        self.entity_data
            .lock()
            .living_entity_mut()
            .health
            .set(clamped);
    }

    fn living_base(&self) -> &LivingEntityBase {
        &self.living_base
    }

    fn is_using_item(&self) -> bool {
        self.living_base.is_using_item()
    }

    fn stop_using_item(&self) {
        self.living_base.stop_using_item();
        let mut entity_data = self.entity_data.lock();
        let flags = *entity_data.living_entity().living_entity_flags.get();
        entity_data
            .living_entity_mut()
            .living_entity_flags
            .set(flags & !Self::USING_ITEM_FLAG);
    }

    fn block_using_item(
        &self,
        world: &World,
        attacker: &dyn LivingEntity,
        source: &DamageSource,
        damage: f32,
        fully_blocked: bool,
    ) {
        attacker.blocked_by_item(self, source, damage, fully_blocked);
        let Some((_, blocking_with)) = self.get_item_blocking_with() else {
            return;
        };
        let Some(blocks_attacks) = blocking_with.get(BLOCKS_ATTACKS) else {
            return;
        };
        let seconds_to_disable_blocking = attacker.get_seconds_to_disable_blocking();
        if seconds_to_disable_blocking > 0.0 {
            blocks_attacks::disable(
                blocks_attacks,
                world,
                self,
                seconds_to_disable_blocking,
                &blocking_with,
            );
        }
    }

    fn get_luck(&self) -> f32 {
        self.attributes()
            .lock()
            .required_value(vanilla_attributes::LUCK) as f32
    }

    fn can_be_seen_as_enemy(&self) -> bool {
        !self.abilities.lock().invulnerable
            && !self.is_invulnerable()
            && self.can_be_seen_by_anyone()
    }

    fn is_invulnerable_to(&self, world: &World, source: &DamageSource) -> bool {
        if self.default_is_invulnerable_to(source)
            || enchantment_helper::is_immune_to_damage(self, source)
        {
            return true;
        }

        if let Some(rule) = Self::disabled_damage_game_rule(source) {
            return !world.get_game_rule(rule);
        }

        !self.has_client_loaded()
    }

    fn hurt_armor(&self, source: &DamageSource, damage: f32) {
        self.do_hurt_equipment(
            source,
            damage,
            &[
                EquipmentSlot::Feet,
                EquipmentSlot::Legs,
                EquipmentSlot::Chest,
                EquipmentSlot::Head,
            ],
        );
    }

    fn hurt_helmet(&self, source: &DamageSource, damage: f32) {
        self.do_hurt_equipment(source, damage, &[EquipmentSlot::Head]);
    }

    fn actually_hurt(&self, world: &World, source: &DamageSource, amount: f32) {
        Player::actually_hurt(self, world, source, amount);
    }

    fn on_enter_combat(&self) {
        Player::on_enter_combat(self);
    }

    fn on_leave_combat(&self) {
        Player::on_leave_combat(self);
    }

    fn hurt_broadcast_chunk(&self) -> ChunkPos {
        *self.last_chunk_pos.lock()
    }

    fn die(&self, source: &DamageSource) {
        Player::die(self, source);
    }

    fn tick_equipment(&self) {
        // skip main hand because its already being ticked through player inventory
        InventoryTickContext::tick_equipment(
            &self.get_world(),
            self,
            EquipmentSlot::ALL
                .into_iter()
                .filter(|slot| *slot != EquipmentSlot::MainHand),
        );
    }

    fn with_equipment_slot(&self, slot: EquipmentSlot, visitor: &mut dyn FnMut(&ItemStack)) {
        let inventory = self.inventory.lock();
        visitor(inventory.get_ref(slot));
    }

    fn with_equipment_slot_mut(
        &self,
        slot: EquipmentSlot,
        visitor: &mut dyn FnMut(&mut ItemStack),
    ) {
        let mut inventory = self.inventory.lock();
        inventory.with_equipment_item_mut(slot, visitor);
    }

    fn interact_living_entity_with_equippable(
        &self,
        player: &Player,
        hand: InteractionHand,
    ) -> InteractionResult {
        let item_stack = {
            let inventory = player.inventory.lock();
            let item_stack = inventory.get_item_in_hand(hand);
            item_stack.clone()
        };
        let Some(equippable) = item_stack.get_equippable() else {
            return InteractionResult::Pass;
        };
        if !equippable.equip_on_interact {
            return InteractionResult::Pass;
        }

        let slot = equippable.slot;
        let can_equip = |stack: &ItemStack| {
            stack.get_equippable().is_some_and(|equippable| {
                equippable.equip_on_interact
                    && equippable.slot == slot
                    && self.is_equippable_in_slot(stack, slot)
            })
        };
        if !can_equip(&item_stack) || !Entity::is_alive(self) {
            return InteractionResult::Pass;
        }

        let source_ref = ContainerRef::from(Arc::clone(&player.inventory));
        let target_ref = ContainerRef::from(Arc::clone(&self.inventory));
        let source_id = source_ref.container_id();
        let target_id = target_ref.container_id();
        let mut guard = ContainerLockGuard::lock_storage(&[source_ref, target_ref]);
        let source_slot = match hand {
            InteractionHand::MainHand => EquipmentSlot::MainHand,
            InteractionHand::OffHand => EquipmentSlot::OffHand,
        };

        let equipped = if source_id == target_id {
            let Some(inventory) = guard.get_typed_mut::<PlayerInventory>(source_id) else {
                unreachable!("player inventory container retains its concrete type");
            };
            if !can_equip(inventory.get_item_in_hand(hand)) || !inventory.get_ref(slot).is_empty() {
                return InteractionResult::Pass;
            }

            let equipped = inventory.get_mut(source_slot).split(1);
            if equipped.is_empty() {
                return InteractionResult::Pass;
            }
            let equipped_for_effects = equipped.copy_with_count(1);
            *inventory.get_mut(slot) = equipped;
            equipped_for_effects
        } else {
            let Some((source_inventory, target_inventory)) =
                guard.get_two_typed_mut::<PlayerInventory, PlayerInventory>(source_id, target_id)
            else {
                unreachable!("player inventory containers retain their concrete type");
            };
            if !can_equip(source_inventory.get_item_in_hand(hand))
                || !target_inventory.get_ref(slot).is_empty()
            {
                return InteractionResult::Pass;
            }

            let equipped = source_inventory.get_mut(source_slot).split(1);
            if equipped.is_empty() {
                return InteractionResult::Pass;
            }
            let equipped_for_effects = equipped.copy_with_count(1);
            *target_inventory.get_mut(slot) = equipped;
            equipped_for_effects
        };
        drop(guard);

        player.inventory.lock().set_changed();
        if source_id != target_id {
            self.inventory.lock().set_changed();
        }

        self.on_equip_item(slot, &ItemStack::empty(), &equipped);
        // TODO: Emit EQUIP game event once game-event dispatch is implemented.
        InteractionResult::Success
    }

    fn has_infinite_materials(&self) -> bool {
        Player::has_infinite_materials(self)
    }

    fn handle_extra_items_created_on_use(&self, extra: ItemStack) {
        let leftover = self.inventory.lock().add_or_return(extra);
        if !leftover.is_empty() {
            let _ = self.drop_item(leftover, false, Prediction::Predicted);
        }
    }

    fn get_absorption_amount(&self) -> f32 {
        *self.entity_data.lock().player_absorption.get()
    }

    fn set_absorption_amount(&self, amount: f32) {
        let max_absorption = self
            .living_base
            .attributes()
            .lock()
            .required_value(vanilla_attributes::MAX_ABSORPTION) as f32;
        self.entity_data
            .lock()
            .player_absorption
            .set(amount.clamp(0.0, max_absorption));
    }

    fn is_affected_by_fluids(&self) -> bool {
        !self.is_flying()
    }

    fn can_glide(&self) -> bool {
        !self.is_flying() && self.default_can_glide()
    }

    fn is_immobile(&self) -> bool {
        self.default_is_immobile() || self.is_sleeping()
    }

    fn stop_sleeping(&self) {
        self.stop_sleep_in_bed(true, true);
    }

    fn jump_from_ground(&self) {
        self.default_jump_from_ground();
        self.award_custom_stat(&vanilla_custom_stats::JUMP);
        if self.is_sprinting() {
            self.cause_food_exhaustion(food_constants::EXHAUSTION_SPRINT_JUMP);
        } else {
            self.cause_food_exhaustion(food_constants::EXHAUSTION_JUMP);
        }
    }

    fn ai_step(&self, entity: &SharedEntity) -> Option<MoveResult> {
        self.tick_regeneration();
        InventoryTickContext::tick_player_inventory(&self.get_world(), self);
        if self.is_flying() && !self.is_passenger() {
            self.reset_fall_distance();
        }

        let result = self.default_ai_step(entity);
        self.set_y_head_rot(self.rotation().0);
        // Pickup uses the simulated position; `tick_living_entity` restores the
        // authoritative tick position after this returns.
        if self.get_health() > 0.0 {
            self.touch_nearby_items();
        }
        result
    }

    fn travel(&self, entity: &SharedEntity, input: DVec3) -> Option<MoveResult> {
        if self.is_passenger() {
            return self.default_travel(entity, input);
        }

        if self.is_swimming() {
            let look_angle_y = self.look_angle().y;
            let multiplier = if look_angle_y < -0.2 { 0.085 } else { 0.06 };
            let has_fluid_above = self.level().is_some_and(|world| {
                let position = self.position();
                let pos = BlockPos::containing(position.x, position.y + 0.9, position.z);
                !get_fluid_state(&world, pos).is_empty()
            });
            if look_angle_y <= 0.0 || self.is_jumping() || has_fluid_above {
                let velocity = self.velocity();
                self.set_velocity(
                    velocity + DVec3::new(0.0, (look_angle_y - velocity.y) * multiplier, 0.0),
                );
            }
        }

        if self.is_flying() {
            let original_movement_y = self.velocity().y;
            let result = self.default_travel(entity, input);
            let velocity = self.velocity();
            self.set_velocity(DVec3::new(
                velocity.x,
                original_movement_y * 0.6,
                velocity.z,
            ));
            result
        } else {
            self.default_travel(entity, input)
        }
    }

    fn get_flying_speed(&self) -> f32 {
        if self.is_flying() && !self.is_passenger() {
            let flying_speed = self.abilities.lock().flying_speed;
            if self.is_sprinting() {
                flying_speed * 2.0
            } else {
                flying_speed
            }
        } else if self.is_sprinting() {
            0.025_999_999
        } else {
            0.02
        }
    }

    fn on_equipped_item_broken(&self, item: ItemRef, slot: EquipmentSlot) {
        self.broadcast_entity_event(slot.into());
        self.living_base.remove_equipment_attribute_modifiers(slot);
        self.award_stat(&vanilla_stat_types::ITEM_BROKEN, item);
    }
}

impl TextResolutor for Player {
    fn resolve_content(&self, _resolvable: &Resolvable) -> TextComponent {
        TextComponent::new()
    }

    fn resolve_custom(&self, _data: &CustomData) -> Option<TextComponent> {
        None
    }

    fn translate(&self, _key: &str) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests;
