//! Vanilla `/save-all [flush]`, coordinated on the tick thread and written off it.
//!
//! Entity and player snapshots are taken on the tick thread so live entity movement and
//! tracking never race with serialization. Disk writes and fsync run off the tick thread,
//! and success is reported only after every write finishes. See [`SaveDurability`].

use std::{mem, sync::Arc};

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
use crate::world::World;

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
    let worlds: Vec<WorldEntitySaveState> = server
        .worlds
        .values()
        .map(|world| WorldEntitySaveState {
            world: Arc::clone(world),
            remaining: None,
            done: false,
        })
        .collect();

    let mut suspension = SaveAllCommandSuspension {
        source,
        server,
        durability,
        phase: SaveAllPhase::SnapshottingEntities {
            worlds,
            entity_snapshot_ok: true,
        },
    };
    suspension.advance_entity_snapshots_on_tick();
    Ok(suspension)
}

struct WorldEntitySaveState {
    world: Arc<World>,
    remaining: Option<FxHashSet<ChunkPos>>,
    done: bool,
}

struct EntityColumnLoadBatchResult {
    ok: bool,
    failed_by_world: Vec<(usize, FxHashSet<ChunkPos>)>,
}

enum SaveAllPhase {
    SnapshottingEntities {
        worlds: Vec<WorldEntitySaveState>,
        entity_snapshot_ok: bool,
    },
    LoadingEntityColumns {
        worlds: Vec<WorldEntitySaveState>,
        entity_snapshot_ok: bool,
        receiver: oneshot::Receiver<EntityColumnLoadBatchResult>,
    },
    Writing {
        receiver: oneshot::Receiver<bool>,
    },
}

struct SaveAllCommandSuspension {
    source: CommandSource,
    server: Arc<Server>,
    durability: SaveDurability,
    phase: SaveAllPhase,
}

impl SaveAllCommandSuspension {
    /// Runs non-blocking tick-thread entity snapshot passes across all worlds.
    ///
    /// Transitions to [`SaveAllPhase::Writing`] immediately once every world's entity columns
    /// are snapshotted, or to [`SaveAllPhase::LoadingEntityColumns`] if any column must load
    /// from disk first.
    fn advance_entity_snapshots_on_tick(&mut self) {
        let SaveAllPhase::SnapshottingEntities {
            worlds,
            entity_snapshot_ok,
        } = &mut self.phase
        else {
            return;
        };

        let mut loads_needed = Vec::new();
        let mut blocked_by_loot = false;

        for (world_index, state) in worlds.iter_mut().enumerate() {
            if state.done {
                continue;
            }
            let Some(pass) = state.world.try_run_entity_save_pass(&mut state.remaining) else {
                blocked_by_loot = true;
                continue;
            };
            if pass.still_pending.is_empty() {
                state.done = true;
            } else {
                let token = state.world.chunk_map.task_tracker.token();
                loads_needed.push((
                    world_index,
                    Arc::clone(&state.world),
                    pass.needs_load,
                    pass.still_pending.clone(),
                    token,
                ));
                state.remaining = Some(pass.still_pending);
            }
        }

        if !loads_needed.is_empty() {
            let (sender, receiver) = oneshot::channel();
            tokio::spawn(async move {
                let mut ok = true;
                let mut failed_by_world = Vec::new();
                for (world_index, world, needs_load, still_pending, _token) in loads_needed {
                    let outcome = world
                        .load_pending_entity_columns(needs_load, &still_pending)
                        .await;
                    if let Some(error) = outcome.first_error {
                        tracing::error!(
                            world = %world.key,
                            "Failed to load pending entity columns for /save-all: {error}"
                        );
                        ok = false;
                    }
                    if !outcome.failed_chunks.is_empty() {
                        failed_by_world.push((world_index, outcome.failed_chunks));
                    }
                }
                let _ = sender.send(EntityColumnLoadBatchResult {
                    ok,
                    failed_by_world,
                });
            });

            let old_phase = mem::replace(
                &mut self.phase,
                SaveAllPhase::LoadingEntityColumns {
                    worlds: Vec::new(),
                    entity_snapshot_ok: true,
                    receiver,
                },
            );
            if let SaveAllPhase::SnapshottingEntities {
                worlds,
                entity_snapshot_ok,
            } = old_phase
                && let SaveAllPhase::LoadingEntityColumns {
                    worlds: target_worlds,
                    entity_snapshot_ok: target_ok,
                    ..
                } = &mut self.phase
            {
                *target_worlds = worlds;
                *target_ok = entity_snapshot_ok;
            }
            return;
        }

        if blocked_by_loot {
            return;
        }

        // All worlds have cleanly snapshotted their entity columns on the tick thread.
        let snapshot_ok = *entity_snapshot_ok;
        let players = self.server.snapshot_online_players();
        let server = Arc::clone(&self.server);
        let durability = self.durability;
        let (sender, receiver) = oneshot::channel();
        tokio::spawn(async move {
            let outcome = server
                .save_everything_with_prepared_entities(players, durability, snapshot_ok)
                .await;
            let _ = sender.send(outcome.succeeded());
        });
        self.phase = SaveAllPhase::Writing { receiver };
    }
}

impl CommandResultSuspension for SaveAllCommandSuspension {
    fn order(&self) -> CommandSuspensionOrder {
        CommandSuspensionOrder::Source
    }

    fn poll(&mut self) -> CommandResultSuspensionPoll {
        loop {
            match &mut self.phase {
                SaveAllPhase::SnapshottingEntities { .. } => {
                    self.advance_entity_snapshots_on_tick();
                    if matches!(self.phase, SaveAllPhase::Writing { .. }) {
                        continue;
                    }
                    return CommandResultSuspensionPoll::Pending;
                }
                SaveAllPhase::LoadingEntityColumns { receiver, .. } => match receiver.try_recv() {
                    Ok(batch_result) => {
                        let old_phase = mem::replace(
                            &mut self.phase,
                            SaveAllPhase::SnapshottingEntities {
                                worlds: Vec::new(),
                                entity_snapshot_ok: true,
                            },
                        );
                        if let SaveAllPhase::LoadingEntityColumns {
                            mut worlds,
                            entity_snapshot_ok,
                            ..
                        } = old_phase
                        {
                            for (world_index, failed_chunks) in batch_result.failed_by_world {
                                if let Some(state) = worlds.get_mut(world_index)
                                    && let Some(remaining) = state.remaining.as_mut()
                                {
                                    for pos in failed_chunks {
                                        remaining.remove(&pos);
                                    }
                                    if remaining.is_empty() {
                                        state.remaining = None;
                                        state.done = true;
                                    }
                                }
                            }
                            self.phase = SaveAllPhase::SnapshottingEntities {
                                worlds,
                                entity_snapshot_ok: entity_snapshot_ok && batch_result.ok,
                            };
                        }
                    }
                    Err(oneshot::error::TryRecvError::Empty) => {
                        return CommandResultSuspensionPoll::Pending;
                    }
                    Err(oneshot::error::TryRecvError::Closed) => {
                        return CommandResultSuspensionPoll::Ready(Err(
                            CommandSyntaxError::dynamic(TextComponent::from(
                                &translations::COMMANDS_SAVE_FAILED,
                            )),
                        ));
                    }
                },
                SaveAllPhase::Writing { receiver } => match receiver.try_recv() {
                    Ok(true) => {
                        self.source.send_success(
                            &TextComponent::from(&translations::COMMANDS_SAVE_SUCCESS),
                            true,
                        );
                        return CommandResultSuspensionPoll::Ready(Ok(1));
                    }
                    Ok(false) | Err(oneshot::error::TryRecvError::Closed) => {
                        return CommandResultSuspensionPoll::Ready(Err(
                            CommandSyntaxError::dynamic(TextComponent::from(
                                &translations::COMMANDS_SAVE_FAILED,
                            )),
                        ));
                    }
                    Err(oneshot::error::TryRecvError::Empty) => {
                        return CommandResultSuspensionPoll::Pending;
                    }
                },
            }
        }
    }

    fn cancel(&mut self) {
        // Detach without aborting any in-flight write task so disk writes finish cleanly;
        // shutdown synchronizes on `Server::save_lock`.
    }
}
