//! Startup pregeneration for the server default world.

use std::collections::VecDeque;
use std::env;
use std::io;
use std::sync::Arc;
#[cfg(feature = "slow_chunk_gen")]
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use steel_utils::{ChunkPos, Identifier, SectionPos};

#[cfg(feature = "slow_chunk_gen")]
use crate::chunk::chunk_holder::SLOW_CHUNK_GEN;
use crate::chunk::chunk_pyramid::GENERATION_PYRAMID;
use crate::chunk::chunk_request::{
    ChunkRequest, ChunkRequestHandle, ChunkRequestState, ChunkTicketKind,
};
use crate::chunk::status::ChunkStatus;
use crate::server::Server;
use crate::world::World;

const PREGEN_SIZE_ENV: &str = "PREGEN_SIZE";
const WORLD_IDENTIFIER_ENV: &str = "WORLD_IDENTIFIER";
const PREGEN_WINDOW_SIZE_ENV: &str = "PREGEN_WINDOW_SIZE";
const VANILLA_PLAYER_SPAWN_SIZE_CHUNKS: i32 = 7;
const DEFAULT_PREGEN_WINDOW_SIZE: i32 = 32;
const PREGEN_ACTIVE_WINDOWS: usize = 2;
const PREGEN_MAX_PREFETCH_WINDOWS: usize = PREGEN_ACTIVE_WINDOWS + 1;
const PREGEN_POLL_INTERVAL: Duration = Duration::from_millis(5);
const PREGEN_UNLOAD_BACKPRESSURE_HIGH: usize = 8192;
const PREGEN_UNLOAD_BACKPRESSURE_LOW: usize = 4096;
const FULL_DEPENDENCY_RADIUS: i32 = GENERATION_PYRAMID
    .get_step_to(ChunkStatus::Full)
    .accumulated_dependencies
    .get_radius_of(ChunkStatus::Empty) as i32;

#[derive(Debug, thiserror::Error)]
enum PregenError {
    #[error("cancelled")]
    Cancelled,
    #[error("chunk load failed: {0}")]
    Load(Arc<io::Error>),
}

#[derive(Clone, Copy, Debug)]
struct PregenWindow {
    min_x: i32,
    max_x: i32,
    min_z: i32,
    max_z: i32,
}

impl PregenWindow {
    fn positions(self) -> Vec<ChunkPos> {
        let mut positions = Vec::with_capacity(self.chunk_count());
        for z in self.min_z..=self.max_z {
            for x in self.min_x..=self.max_x {
                positions.push(ChunkPos::new(x, z));
            }
        }
        positions
    }

    const fn chunk_count(self) -> usize {
        (self.width() * self.height()) as usize
    }

    const fn width(self) -> i32 {
        self.max_x - self.min_x + 1
    }

    const fn height(self) -> i32 {
        self.max_z - self.min_z + 1
    }

    const fn protected_rect(self) -> PregenRect {
        PregenRect {
            min_x: self.min_x - FULL_DEPENDENCY_RADIUS,
            max_x: self.max_x + FULL_DEPENDENCY_RADIUS,
            min_z: self.min_z - FULL_DEPENDENCY_RADIUS,
            max_z: self.max_z + FULL_DEPENDENCY_RADIUS,
        }
    }
}

#[derive(Clone, Copy)]
struct PregenRect {
    min_x: i32,
    max_x: i32,
    min_z: i32,
    max_z: i32,
}

impl PregenRect {
    const fn overlaps(self, other: Self) -> bool {
        self.min_x <= other.max_x
            && self.max_x >= other.min_x
            && self.min_z <= other.max_z
            && self.max_z >= other.min_z
    }
}

struct ActivePregenWindow {
    window: PregenWindow,
    handle: ChunkRequestHandle,
    ready_chunks: usize,
    ready: bool,
}

impl ActivePregenWindow {
    fn new(world: &Arc<World>, window: PregenWindow) -> Self {
        let handle = world.chunk_map.request_chunks(ChunkRequest {
            status: ChunkStatus::Full,
            positions: window.positions(),
            ticket_kind: ChunkTicketKind::Pregen,
        });
        Self {
            window,
            handle,
            ready_chunks: 0,
            ready: false,
        }
    }

    const fn unfinished_chunks(&self) -> usize {
        self.window.chunk_count().saturating_sub(self.ready_chunks)
    }

    /// Polls progress and returns `Ok(true)` on the transition to ready, or `Err` on a
    /// persistent chunk load error.
    fn poll(&mut self) -> Result<bool, Arc<io::Error>> {
        // A ready request keeps its chunks loaded until this window releases the handle.
        if self.ready {
            return Ok(false);
        }

        match self.handle.poll_incrementally()? {
            ChunkRequestState::Ready => {
                self.ready_chunks = self.window.chunk_count();
                self.ready = true;
                Ok(true)
            }
            ChunkRequestState::Pending { ready, .. } => {
                self.ready_chunks = ready;
                Ok(false)
            }
            ChunkRequestState::Cancelled => Ok(false),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PregenSize {
    side_length: i32,
    radius: i32,
}

impl PregenSize {
    fn from_side_length(side_length: i32) -> Result<Option<Self>, String> {
        if side_length == 0 {
            return Ok(None);
        }
        if side_length < 0 {
            return Err(format!(
                "{PREGEN_SIZE_ENV} must be 0 or a positive odd integer"
            ));
        }
        if side_length % 2 == 0 {
            return Err(format!(
                "{PREGEN_SIZE_ENV} must be odd so the area has a single center chunk"
            ));
        }

        Ok(Some(Self {
            side_length,
            radius: side_length / 2,
        }))
    }
}

impl Server {
    /// Generates the startup spawn area for the server default world.
    ///
    /// Set `PREGEN_SIZE` to an odd chunk side length, or `0` to skip custom pregen.
    /// Set `WORLD_IDENTIFIER` to pregenerate a specific world instead of the server default world.
    /// Set `PREGEN_WINDOW_SIZE` to override the default 32-chunk window side length.
    /// The configured size must fit the active-window unload-backpressure budget.
    pub async fn prepare_spawn_area(&self) -> bool {
        let overworld = match get_world_identifier() {
            Ok(None) => self.overworld(),
            Ok(Some(identifier)) => {
                let Some(world) = self.worlds.get(&identifier) else {
                    log::error!("{WORLD_IDENTIFIER_ENV} references unknown world {identifier}");
                    return false;
                };
                world
            }
            Err(error) => {
                log::error!("{error}");
                return false;
            }
        };
        let pregen_size = match get_pregen_size() {
            Ok(Some(size)) => size,
            Ok(None) => {
                log::info!("Skipping custom startup spawn-area pregeneration");
                return true;
            }
            Err(error) => {
                log::error!("{error}");
                return false;
            }
        };
        let window_size = match get_pregen_window_size() {
            Ok(window_size) => window_size,
            Err(error) => {
                log::error!("{error}");
                return false;
            }
        };
        let center_chunk = if pregen_size.side_length > VANILLA_PLAYER_SPAWN_SIZE_CHUNKS {
            ChunkPos::new(0, 0)
        } else {
            let spawn_pos = overworld.level_data.read().data().spawn_pos();
            ChunkPos::new(
                SectionPos::block_to_section_coord(spawn_pos.0.x),
                SectionPos::block_to_section_coord(spawn_pos.0.z),
            )
        };

        pregen_overworld(
            overworld,
            center_chunk,
            pregen_size,
            window_size,
            &self.cancel_token,
        )
        .await
    }
}

fn get_pregen_size() -> Result<Option<PregenSize>, String> {
    let side_length = match env::var(PREGEN_SIZE_ENV) {
        Ok(value) => value
            .parse::<i32>()
            .map_err(|e| format!("{PREGEN_SIZE_ENV} must be 0 or a positive odd integer: {e}"))?,
        Err(env::VarError::NotPresent) => return Ok(None),
        Err(env::VarError::NotUnicode(_)) => {
            return Err(format!("{PREGEN_SIZE_ENV} must be valid unicode"));
        }
    };

    PregenSize::from_side_length(side_length)
}

fn get_world_identifier() -> Result<Option<Identifier>, String> {
    match env::var(WORLD_IDENTIFIER_ENV) {
        Ok(value) => value
            .parse::<Identifier>()
            .map(Some)
            .map_err(|e| format!("{WORLD_IDENTIFIER_ENV} must be a valid identifier: {e}")),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => {
            Err(format!("{WORLD_IDENTIFIER_ENV} must be valid unicode"))
        }
    }
}

fn get_pregen_window_size() -> Result<i32, String> {
    match env::var(PREGEN_WINDOW_SIZE_ENV) {
        Ok(value) => parse_pregen_window_size(&value),
        Err(env::VarError::NotPresent) => Ok(DEFAULT_PREGEN_WINDOW_SIZE),
        Err(env::VarError::NotUnicode(_)) => {
            Err(format!("{PREGEN_WINDOW_SIZE_ENV} must be valid unicode"))
        }
    }
}

fn parse_pregen_window_size(value: &str) -> Result<i32, String> {
    let window_size = value
        .parse::<i32>()
        .map_err(|error| format!("{PREGEN_WINDOW_SIZE_ENV} must be a positive integer: {error}"))?;
    if window_size <= 0 {
        return Err(format!(
            "{PREGEN_WINDOW_SIZE_ENV} must be a positive integer"
        ));
    }

    let window_size_as_usize = window_size as usize;
    let Some(active_target_chunks) = window_size_as_usize
        .checked_mul(window_size_as_usize)
        .and_then(|chunk_count| chunk_count.checked_mul(PREGEN_MAX_PREFETCH_WINDOWS))
    else {
        return Err(format!(
            "{PREGEN_WINDOW_SIZE_ENV} is too large for the pregeneration window budget"
        ));
    };
    if active_target_chunks > PREGEN_UNLOAD_BACKPRESSURE_HIGH {
        return Err(format!(
            "{PREGEN_WINDOW_SIZE_ENV} must keep {PREGEN_MAX_PREFETCH_WINDOWS} active windows within the {PREGEN_UNLOAD_BACKPRESSURE_HIGH}-chunk unload-backpressure budget"
        ));
    }

    Ok(window_size)
}

async fn pregen_overworld(
    world: &Arc<World>,
    center_chunk: ChunkPos,
    pregen_size: PregenSize,
    window_size: i32,
    cancel_token: &CancellationToken,
) -> bool {
    let total_chunks = total_chunks(pregen_size.side_length);

    log::info!(
        "Preparing spawn area: {} chunks ({}x{}) around chunk ({}, {})",
        total_chunks,
        pregen_size.side_length,
        pregen_size.side_length,
        center_chunk.0.x,
        center_chunk.0.y,
    );

    #[cfg(feature = "slow_chunk_gen")]
    SLOW_CHUNK_GEN.store(true, Ordering::Relaxed);

    let start = Instant::now();
    let result = generate_pregen(world, center_chunk, pregen_size, window_size, cancel_token).await;
    let elapsed = start.elapsed();

    #[cfg(feature = "slow_chunk_gen")]
    SLOW_CHUNK_GEN.store(false, Ordering::Relaxed);

    let elapsed_secs = elapsed.as_secs_f64();
    let chunks_per_sec = if elapsed_secs > 0.0 {
        total_chunks as f64 / elapsed_secs
    } else {
        0.0
    };
    match &result {
        Ok(()) => log::info!(
            "Spawn area prepared: {total_chunks} chunks in {elapsed_secs:.2}s ({chunks_per_sec:.1} chunks/s)",
        ),
        Err(PregenError::Cancelled) => {
            log::info!("Spawn area preparation cancelled after {elapsed_secs:.2}s");
        }
        Err(error @ PregenError::Load(_)) => {
            log::error!("Spawn area preparation failed after {elapsed_secs:.2}s: {error}");
        }
    }
    result.is_ok()
}

fn build_pregen_windows(
    center_chunk: ChunkPos,
    radius: i32,
    window_size: i32,
) -> VecDeque<PregenWindow> {
    let min_x = center_chunk.0.x - radius;
    let max_x = center_chunk.0.x + radius;
    let min_z = center_chunk.0.y - radius;
    let max_z = center_chunk.0.y + radius;
    let x_ranges = pregen_window_ranges(min_x, max_x, window_size);
    let z_ranges = pregen_window_ranges(min_z, max_z, window_size);
    let mut windows = VecDeque::new();

    // A two-row serpentine keeps the bounded active set spatially local while
    // reusing one of every two dependency boundaries between window rows.
    for (strip_index, z_pair) in z_ranges.chunks(2).enumerate() {
        let mut push_column = |&(window_min_x, window_max_x): &(i32, i32)| {
            for &(window_min_z, window_max_z) in z_pair {
                windows.push_back(PregenWindow {
                    min_x: window_min_x,
                    max_x: window_max_x,
                    min_z: window_min_z,
                    max_z: window_max_z,
                });
            }
        };

        if strip_index % 2 == 0 {
            for x_range in &x_ranges {
                push_column(x_range);
            }
        } else {
            for x_range in x_ranges.iter().rev() {
                push_column(x_range);
            }
        }
    }

    windows
}

fn pregen_window_ranges(min: i32, max: i32, window_size: i32) -> Vec<(i32, i32)> {
    let mut ranges = Vec::new();
    let mut start = min;
    while start <= max {
        let end = start.saturating_add(window_size - 1).min(max);
        ranges.push((start, end));
        start = end + 1;
    }
    ranges
}

async fn generate_pregen(
    world: &Arc<World>,
    center_chunk: ChunkPos,
    pregen_size: PregenSize,
    window_size: i32,
    cancel_token: &CancellationToken,
) -> Result<(), PregenError> {
    let total_chunks = total_chunks(pregen_size.side_length);
    let window_area = (window_size as usize).saturating_mul(window_size as usize);
    let mut pending_windows = build_pregen_windows(center_chunk, pregen_size.radius, window_size);
    let mut active_windows = Vec::with_capacity(PREGEN_MAX_PREFETCH_WINDOWS + 1);
    let mut last_report = Instant::now();
    let mut last_completed = 0usize;
    let mut completed = 0usize;
    let mut unload_backpressure = false;
    let mut peak_unload_backlog = 0usize;

    log::info!(
        "Pregeneration windowing: {window_size}x{window_size} target chunks, up to {PREGEN_MAX_PREFETCH_WINDOWS} active windows, dependency halo {FULL_DEPENDENCY_RADIUS} chunks",
    );

    fill_active_windows(
        world,
        &mut pending_windows,
        &mut active_windows,
        window_area,
    );

    while completed < total_chunks {
        if cancel_token.is_cancelled() {
            release_all_windows(world, &mut active_windows);
            return Err(PregenError::Cancelled);
        }

        step_pregen_scheduling(world, &mut unload_backpressure, &mut peak_unload_backlog);

        for active in &mut active_windows {
            match active.poll() {
                Ok(true) => completed += active.window.chunk_count(),
                Ok(false) => {}
                Err(error) => {
                    release_all_windows(world, &mut active_windows);
                    return Err(PregenError::Load(error));
                }
            }
        }

        let mut windows_changed = false;
        if !unload_backpressure {
            windows_changed |= fill_active_windows(
                world,
                &mut pending_windows,
                &mut active_windows,
                window_area,
            );
        }
        windows_changed |=
            release_unneeded_completed_windows(&mut active_windows, pending_windows.front());

        if windows_changed {
            step_pregen_scheduling(world, &mut unload_backpressure, &mut peak_unload_backlog);
        }

        if completed == total_chunks {
            break;
        }

        if pregen_size.side_length > VANILLA_PLAYER_SPAWN_SIZE_CHUNKS
            && last_report.elapsed() >= Duration::from_secs(5)
        {
            log_pregen_progress(
                &active_windows,
                completed,
                total_chunks,
                &mut last_report,
                &mut last_completed,
            );
        }

        tokio::select! {
            () = cancel_token.cancelled() => {
                release_all_windows(world, &mut active_windows);
                return Err(PregenError::Cancelled);
            }
            () = sleep(PREGEN_POLL_INTERVAL) => {}
        }
    }

    release_all_windows(world, &mut active_windows);
    peak_unload_backlog = peak_unload_backlog.max(pregen_unload_backlog(world));
    log::info!("Pregeneration peak unload backlog: {peak_unload_backlog} chunks");
    Ok(())
}

fn log_pregen_progress(
    active_windows: &[ActivePregenWindow],
    completed: usize,
    total_chunks: usize,
    last_report: &mut Instant,
    last_completed: &mut usize,
) {
    let report_elapsed = last_report.elapsed().as_secs_f64();
    let ready_in_active = active_windows
        .iter()
        .filter(|active| !active.ready)
        .map(|active| active.ready_chunks)
        .sum::<usize>();
    let current_completed = (completed + ready_in_active).min(total_chunks);
    let chunks_per_sec = if report_elapsed > 0.0 {
        (current_completed.saturating_sub(*last_completed)) as f64 / report_elapsed
    } else {
        0.0
    };
    let percent = (current_completed as f64 / total_chunks as f64) * 100.0;
    let remaining = total_chunks.saturating_sub(current_completed);
    if remaining == 0 {
        log::info!(
            "Progress: {current_completed}/{total_chunks} ({percent:.1}%), {chunks_per_sec:.1} chunks/s, ETA: 0s",
        );
    } else if chunks_per_sec > 0.0 {
        let eta = remaining as f64 / chunks_per_sec;
        log::info!(
            "Progress: {current_completed}/{total_chunks} ({percent:.1}%), {chunks_per_sec:.1} chunks/s, ETA: {eta:.0}s",
        );
    } else {
        log::info!(
            "Progress: {current_completed}/{total_chunks} ({percent:.1}%), {chunks_per_sec:.1} chunks/s, ETA: --",
        );
    }
    *last_report = Instant::now();
    *last_completed = current_completed;
}

fn step_pregen_scheduling(
    world: &Arc<World>,
    unload_backpressure: &mut bool,
    peak_unload_backlog: &mut usize,
) {
    world.chunk_map.broadcast_changed_chunks();
    world.chunk_map.advance_scheduling();
    world.process_pending_entity_loads();
    world.process_entity_unloads();
    let unload_backlog = pregen_unload_backlog(world);
    *peak_unload_backlog = (*peak_unload_backlog).max(unload_backlog);
    update_unload_backpressure(unload_backlog, unload_backpressure);
}

fn pregen_unload_backlog(world: &World) -> usize {
    let terrain_backlog = world
        .chunk_map
        .unloading_chunks
        .len()
        .saturating_add(world.chunk_map.storage.queued_saves_len());
    let entity_backlog = world
        .entity_manager()
        .chunks_to_unload_len()
        .saturating_add(world.entity_store.queued_saves_len());
    terrain_backlog.max(entity_backlog)
}

fn update_unload_backpressure(unload_backlog: usize, unload_backpressure: &mut bool) {
    if *unload_backpressure {
        if unload_backlog <= PREGEN_UNLOAD_BACKPRESSURE_LOW {
            *unload_backpressure = false;
            log::info!(
                "Pregen unload backpressure released: unload_backlog={unload_backlog}, low_watermark={PREGEN_UNLOAD_BACKPRESSURE_LOW}",
            );
        }
        return;
    }

    if unload_backlog >= PREGEN_UNLOAD_BACKPRESSURE_HIGH {
        *unload_backpressure = true;
        log::info!(
            "Pregen unload backpressure active: unload_backlog={unload_backlog}, high_watermark={PREGEN_UNLOAD_BACKPRESSURE_HIGH}, low_watermark={PREGEN_UNLOAD_BACKPRESSURE_LOW}",
        );
    }
}

fn total_chunks(side_length: i32) -> usize {
    let side_length = i64::from(side_length);
    (side_length * side_length) as usize
}

fn fill_active_windows(
    world: &Arc<World>,
    pending_windows: &mut VecDeque<PregenWindow>,
    active_windows: &mut Vec<ActivePregenWindow>,
    window_area: usize,
) -> bool {
    let mut activated = false;
    loop {
        let (incomplete_count, unfinished_chunks) = active_windows
            .iter()
            .filter(|active| !active.ready)
            .fold((0usize, 0usize), |(count, unfinished), active| {
                (count + 1, unfinished + active.unfinished_chunks())
            });

        let should_open = incomplete_count < PREGEN_ACTIVE_WINDOWS
            || (incomplete_count < PREGEN_MAX_PREFETCH_WINDOWS && unfinished_chunks < window_area);
        if !should_open {
            break;
        }
        let Some(window) = pending_windows.pop_front() else {
            break;
        };
        active_windows.push(ActivePregenWindow::new(world, window));
        activated = true;
    }
    activated
}

fn release_unneeded_completed_windows(
    active_windows: &mut Vec<ActivePregenWindow>,
    next_pending: Option<&PregenWindow>,
) -> bool {
    let before = active_windows.len();
    let incomplete_windows = active_windows
        .iter()
        .filter(|active| !active.ready)
        .map(|active| active.window)
        .collect::<Vec<_>>();

    active_windows.retain(|active| {
        if !active.ready {
            return true;
        }

        let protected = active.window.protected_rect();

        incomplete_windows
            .iter()
            .chain(next_pending)
            .any(|window| protected.overlaps(window.protected_rect()))
    });

    active_windows.len() != before
}

fn release_all_windows(world: &Arc<World>, active_windows: &mut Vec<ActivePregenWindow>) {
    active_windows.clear();
    world.chunk_map.advance_scheduling();
    world.process_pending_entity_loads();
    world.process_entity_unloads();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pregen_size_accepts_zero_as_disabled() {
        assert_eq!(PregenSize::from_side_length(0), Ok(None));
    }

    #[test]
    fn pregen_size_accepts_odd_side_lengths() {
        assert_eq!(
            PregenSize::from_side_length(7),
            Ok(Some(PregenSize {
                side_length: 7,
                radius: 3,
            }))
        );
    }

    #[test]
    fn pregen_size_rejects_even_side_lengths() {
        assert!(PregenSize::from_side_length(2).is_err());
    }

    #[test]
    fn pregen_size_rejects_negative_side_lengths() {
        assert!(PregenSize::from_side_length(-1).is_err());
    }

    #[test]
    fn pregen_window_order_keeps_consecutive_dependency_areas_local() {
        let radius = DEFAULT_PREGEN_WINDOW_SIZE * 2;
        let windows = build_pregen_windows(ChunkPos::new(0, 0), radius, DEFAULT_PREGEN_WINDOW_SIZE);

        assert_eq!(windows.len(), 25);
        assert_eq!(
            windows
                .iter()
                .map(|window| window.chunk_count())
                .sum::<usize>(),
            total_chunks(radius * 2 + 1)
        );
        assert!(
            windows
                .iter()
                .zip(windows.iter().skip(1))
                .all(|(current, next)| current.protected_rect().overlaps(next.protected_rect()))
        );
    }

    #[test]
    fn pregen_window_size_requires_a_positive_integer() {
        assert_eq!(parse_pregen_window_size("1"), Ok(1));
        assert_eq!(parse_pregen_window_size("52"), Ok(52));
        assert!(parse_pregen_window_size("0").is_err());
        assert!(parse_pregen_window_size("-1").is_err());
        assert!(parse_pregen_window_size("wide").is_err());
    }

    #[test]
    fn pregen_window_size_must_fit_unload_backpressure_budget() {
        assert!(parse_pregen_window_size("53").is_err());
        assert!(parse_pregen_window_size(&i32::MAX.to_string()).is_err());
    }

    #[test]
    fn pregen_scheduling_drains_entity_loads_and_unloads_released_windows() {
        use std::{
            fs, process,
            sync::atomic::{AtomicU64, Ordering},
            thread,
        };

        use glam::DVec3;

        use steel_registry::{init_vanilla_registry, vanilla_entities};

        use crate::{
            behavior::init_behaviors,
            entity::{
                RemovalReason, SharedEntity, entities::PigEntity, init_entities, next_entity_id,
                prelude::*,
            },
            test_support::{fresh_disk_test_world, save_and_close_world},
        };

        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        init_vanilla_registry();
        init_behaviors();
        init_entities();

        let dir = env::temp_dir().join(format!(
            "steel-pregen-entity-unload-{}-{}",
            process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let world =
            fresh_disk_test_world("pregen_entity_unload", dir.to_string_lossy().into_owned());
        let pos = ChunkPos::new(0, 0);
        let window = PregenWindow {
            min_x: pos.0.x,
            max_x: pos.0.x,
            min_z: pos.0.y,
            max_z: pos.0.y,
        };
        let mut active_windows = vec![ActivePregenWindow::new(&world, window)];
        let mut unload_backpressure = false;
        let mut peak_unloading_chunks = 0usize;

        for _ in 0..5_000 {
            step_pregen_scheduling(&world, &mut unload_backpressure, &mut peak_unloading_chunks);
            if active_windows[0]
                .poll()
                .expect("pregen window should load without error")
            {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(active_windows[0].ready, "pregen window should reach Full");

        let pig: SharedEntity = PigEntity::new(
            &vanilla_entities::PIG,
            next_entity_id(),
            DVec3::new(4.5, 64.0, 4.5),
            Arc::downgrade(&world),
        );
        let pig_uuid = pig.uuid();
        world
            .try_add_entity(Arc::clone(&pig))
            .expect("pig should register in pregenerated chunk");

        release_all_windows(&world, &mut active_windows);
        for _ in 0..5_000 {
            if pig.is_removed() && world.entity_manager().chunks_to_unload_len() == 0 {
                break;
            }
            step_pregen_scheduling(&world, &mut unload_backpressure, &mut peak_unloading_chunks);
            thread::sleep(Duration::from_millis(1));
        }

        assert!(
            pig.is_removed(),
            "released pregen window mob must be unloaded during pregeneration"
        );
        assert_eq!(pig.removal_reason(), Some(RemovalReason::UnloadedToChunk));
        assert!(world.get_entity_by_uuid(&pig_uuid).is_none());
        assert_eq!(world.entity_manager().count(), 0);
        assert_eq!(world.entity_manager().chunks_to_unload_len(), 0);

        let mut reloaded_windows = vec![ActivePregenWindow::new(&world, window)];
        for _ in 0..5_000 {
            step_pregen_scheduling(&world, &mut unload_backpressure, &mut peak_unloading_chunks);
            let _ = reloaded_windows[0]
                .poll()
                .expect("reopened pregen window should load without error");
            if reloaded_windows[0].ready && world.entity_manager().is_chunk_loaded(pos) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }

        assert!(
            world.get_entity_by_uuid(&pig_uuid).is_some(),
            "unloaded pregen mob must persist to entity storage and reload via pregen scheduling"
        );

        release_all_windows(&world, &mut reloaded_windows);
        world
            .chunk_map
            .chunk_runtime
            .block_on(save_and_close_world(&world));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pregen_unload_backlog_counts_queued_terrain_and_entity_saves() {
        use std::{
            fs, process,
            sync::atomic::{AtomicU64, Ordering},
        };

        use steel_utils::version::DATA_VERSION;

        use crate::{
            chunk_saver::{
                PersistentChunk, PersistentEntity, PersistentLightData, PreparedChunkSave,
            },
            test_support::{fresh_disk_test_world, save_and_close_world},
        };

        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        let dir = env::temp_dir().join(format!(
            "steel-pregen-queued-backlog-{}-{}",
            process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let world =
            fresh_disk_test_world("pregen_queued_backlog", dir.to_string_lossy().into_owned());
        let terrain_pos = ChunkPos::new(0, 0);
        let entity_pos_a = ChunkPos::new(1, 0);
        let entity_pos_b = ChunkPos::new(2, 0);

        assert_eq!(pregen_unload_backlog(&world), 0);

        world.chunk_map.storage.queue_save(PreparedChunkSave {
            pos: terrain_pos,
            status: ChunkStatus::StructureStarts,
            persistent: PersistentChunk {
                data_version: DATA_VERSION,
                structure_starts: Vec::new(),
                inhabited_time: 0,
                block_states: Vec::new(),
                biomes: Vec::new(),
                sections: Vec::new(),
                noise_biomes: Vec::new(),
                block_entities: Vec::new(),
                entities: Vec::new(),
                block_ticks: Vec::new(),
                fluid_ticks: Vec::new(),
                heightmaps: Vec::new(),
                light: PersistentLightData::default(),
                postprocessing: Vec::new(),
                structure_references: Vec::new(),
            },
        });
        assert!(world.chunk_map.unloading_chunks.is_empty());
        assert_eq!(pregen_unload_backlog(&world), 1);

        let sample_entity = |uuid_byte| PersistentEntity {
            entity_type: Identifier::vanilla_static("pig"),
            uuid: [uuid_byte; 16],
            pos: [0.5, 64.0, 0.5],
            nbt_data: Vec::new(),
            passengers: Vec::new(),
        };
        assert!(
            world
                .entity_store
                .queue_save(entity_pos_a, vec![sample_entity(1)])
        );
        assert!(
            world
                .entity_store
                .queue_save(entity_pos_b, vec![sample_entity(2)])
        );
        assert_eq!(world.entity_manager().chunks_to_unload_len(), 0);
        assert_eq!(pregen_unload_backlog(&world), 2);

        world
            .entity_store
            .write_queued_sync(entity_pos_a)
            .expect("first entity column should write");
        world
            .entity_store
            .write_queued_sync(entity_pos_b)
            .expect("second entity column should write");
        assert_eq!(pregen_unload_backlog(&world), 1);

        world
            .chunk_map
            .storage
            .write_queued_sync(terrain_pos)
            .expect("terrain chunk should write");
        assert_eq!(pregen_unload_backlog(&world), 0);

        world
            .chunk_map
            .chunk_runtime
            .block_on(save_and_close_world(&world));
        let _ = fs::remove_dir_all(&dir);
    }
}
