//! Vanilla `/save-all [flush]`, coordinated on the tick thread and written off it.
//!
//! Chunks, entities, and players are captured together on one tick, so an item moving between
//! them is saved exactly once. Disk writes and fsync run off the tick thread,
//! and success is reported only after every write finishes. See [`SaveDurability`].

use std::sync::Arc;

use rustc_hash::FxHashSet;
use text_components::TextComponent;
use tokio::sync::oneshot;

use steel_utils::{ChunkPos, Identifier, translations};

use crate::command::{
    brigadier::{CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandResultSuspension, CommandResultSuspensionPoll, CommandSource,
        CommandSuspensionOrder, SteelCommandContext, SteelCommandRuntime, literal,
    },
    registration::CommandRegistration,
};
use crate::save::SaveDurability;
use crate::server::Server;
use crate::world::{CapturedWorldSave, World};

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("save-all"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("save-all")
        .executes_suspended(|context| start_save_all(context, SaveDurability::Written))
        .then(
            literal("flush")
                .executes_suspended(|context| start_save_all(context, SaveDurability::Synced)),
        )
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Command executors use a shared fallible callback signature."
)]
fn start_save_all(
    context: &SteelCommandContext<CommandSource>,
    durability: SaveDurability,
) -> Result<SaveAllCommandSuspension, CommandSyntaxError> {
    let source = context.source().clone();
    source.send_success(
        &TextComponent::from(&translations::COMMANDS_SAVE_SAVING),
        false,
    );

    let server = Arc::clone(source.server());
    let worlds = server
        .worlds
        .values()
        .map(|world| WorldEntitySaveState {
            world: Arc::clone(world),
            failed_columns: FxHashSet::default(),
        })
        .collect();

    let mut suspension = SaveAllCommandSuspension {
        source,
        server,
        durability,
        worlds,
        phase: SaveAllPhase::Capturing,
    };
    suspension.try_capture_on_tick();
    Ok(suspension)
}

struct WorldEntitySaveState {
    world: Arc<World>,
    /// Columns whose stored entities could not be read. They are left out of the save so the
    /// stored copy is not overwritten.
    failed_columns: FxHashSet<ChunkPos>,
}

/// One world's entity columns that must load before the save can capture anything.
struct PendingColumnLoads {
    /// Index into [`SaveAllCommandSuspension::worlds`].
    world_index: usize,
    world: Arc<World>,
    /// Columns this save has to read itself.
    needs_load: Vec<ChunkPos>,
    /// Every column to wait for, including ones another reader is already loading.
    pending: FxHashSet<ChunkPos>,
}

/// Columns that failed to load, by index into [`SaveAllCommandSuspension::worlds`].
type FailedColumnLoads = Vec<(usize, FxHashSet<ChunkPos>)>;

enum SaveAllPhase {
    Capturing,
    LoadingEntityColumns {
        receiver: oneshot::Receiver<FailedColumnLoads>,
    },
    Writing {
        receiver: oneshot::Receiver<bool>,
    },
}

struct SaveAllCommandSuspension {
    source: CommandSource,
    server: Arc<Server>,
    durability: SaveDurability,
    worlds: Vec<WorldEntitySaveState>,
    phase: SaveAllPhase,
}

impl SaveAllCommandSuspension {
    /// Captures all chunks, entities, and players and starts writing them, or starts loading the
    /// entity columns that must be merged first.
    ///
    /// Nothing is captured until every world is ready. Capturing over several ticks would let
    /// an item move between a chunk, an entity column, a player, or another world in between and
    /// be saved twice or not at all.
    fn try_capture_on_tick(&mut self) {
        let Some(save_guard) = self.server.try_begin_live_save() else {
            return;
        };
        let mut barriers = Vec::with_capacity(self.worlds.len());
        for state in &self.worlds {
            let lifecycle = Arc::clone(&state.world.loot_lifecycle.read());
            let Some(barrier) = lifecycle.try_save_barrier() else {
                return;
            };
            barriers.push(barrier);
        }

        let mut loads = Vec::new();
        for (world_index, state) in self.worlds.iter().enumerate() {
            let (needs_load, pending) = state
                .world
                .request_entity_loads_for_save(&state.failed_columns);
            if !pending.is_empty() {
                loads.push(PendingColumnLoads {
                    world_index,
                    world: Arc::clone(&state.world),
                    needs_load,
                    pending,
                });
            }
        }
        if !loads.is_empty() {
            self.start_loading(loads);
            return;
        }

        if !self
            .worlds
            .iter()
            .all(|state| state.world.chunk_map.try_ready_for_save_capture())
        {
            return;
        }

        let worlds = self
            .worlds
            .iter()
            .map(|state| {
                state.world.capture_entities_for_save(&state.failed_columns);
                let captured = CapturedWorldSave {
                    chunks: state.world.chunk_map.capture_chunks_for_save(),
                    entities_complete: state.failed_columns.is_empty(),
                };
                (Arc::clone(&state.world), captured)
            })
            .collect();
        let players = self.server.snapshot_online_players();
        drop(barriers);

        let server = Arc::clone(&self.server);
        let durability = self.durability;
        let (sender, receiver) = oneshot::channel();
        tokio::spawn(async move {
            let outcome = server
                .save_captured(save_guard, players, worlds, durability)
                .await;
            let _ = sender.send(outcome.succeeded());
        });
        self.phase = SaveAllPhase::Writing { receiver };
    }

    fn start_loading(&mut self, loads: Vec<PendingColumnLoads>) {
        let tokens: Vec<_> = loads
            .iter()
            .map(|load| load.world.chunk_map.task_tracker.token())
            .collect();
        let (sender, receiver) = oneshot::channel();
        tokio::spawn(async move {
            let _tokens = tokens;
            let mut failed = Vec::new();
            for load in loads {
                let outcome = load
                    .world
                    .load_pending_entity_columns(load.needs_load, &load.pending)
                    .await;
                if let Some(error) = outcome.first_error {
                    tracing::error!(
                        world = %load.world.key,
                        "Failed to load pending entity columns for /save-all: {error}"
                    );
                }
                if !outcome.failed_chunks.is_empty() {
                    failed.push((load.world_index, outcome.failed_chunks));
                }
            }
            let _ = sender.send(failed);
        });
        self.phase = SaveAllPhase::LoadingEntityColumns { receiver };
    }

    fn failed() -> CommandResultSuspensionPoll {
        CommandResultSuspensionPoll::Ready(Err(CommandSyntaxError::dynamic(TextComponent::from(
            &translations::COMMANDS_SAVE_FAILED,
        ))))
    }
}

impl CommandResultSuspension for SaveAllCommandSuspension {
    fn order(&self) -> CommandSuspensionOrder {
        CommandSuspensionOrder::Source
    }

    fn poll(&mut self) -> CommandResultSuspensionPoll {
        if let SaveAllPhase::LoadingEntityColumns { receiver } = &mut self.phase {
            match receiver.try_recv() {
                Ok(failed) => {
                    for (index, columns) in failed {
                        self.worlds[index].failed_columns.extend(columns);
                    }
                    self.phase = SaveAllPhase::Capturing;
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    return CommandResultSuspensionPoll::Pending;
                }
                Err(oneshot::error::TryRecvError::Closed) => return Self::failed(),
            }
        }

        if matches!(self.phase, SaveAllPhase::Capturing) {
            self.try_capture_on_tick();
        }

        let SaveAllPhase::Writing { receiver } = &mut self.phase else {
            return CommandResultSuspensionPoll::Pending;
        };
        match receiver.try_recv() {
            Ok(true) => {
                self.source.send_success(
                    &TextComponent::from(&translations::COMMANDS_SAVE_SUCCESS),
                    true,
                );
                CommandResultSuspensionPoll::Ready(Ok(1))
            }
            Err(oneshot::error::TryRecvError::Empty) => CommandResultSuspensionPoll::Pending,
            Ok(false) | Err(oneshot::error::TryRecvError::Closed) => Self::failed(),
        }
    }

    fn cancel(&mut self) {
        // Detach without aborting any in-flight write task so disk writes finish cleanly;
        // shutdown synchronizes on `Server::save_lock`.
    }
}
