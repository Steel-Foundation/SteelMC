//! World carving: marks the blocks that configured carvers remove from one chunk.

use std::sync::LazyLock;

use steel_math::{fast_floor, length_squared_2d, trig};
use steel_registry::biome::BiomeRef;
use steel_registry::carver::{ConfiguredCarver, ConfiguredCarverKind};
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::{REGISTRY, RegistryExt as _};
use steel_utils::random::{Random as _, legacy_random::LegacyRandom};
use steel_utils::{BlockStateId, ChunkPos};

pub mod canyon;
pub mod cave;
mod mask;

pub use mask::CarvingMask;

/// A source chunk's position and carver-list biome.
#[derive(Debug, Clone, Copy)]
pub struct SourceChunk {
    /// Chunk position of the carver's origin.
    pub pos: ChunkPos,
    /// Biome providing the source chunk's carver list.
    pub biome: BiomeRef,
}

/// Dimension values that carver configurations are resolved against.
#[derive(Debug, Clone, Copy)]
pub struct CarvingContext {
    /// Dimension minimum Y (inclusive).
    pub min_y: i32,
    /// Dimension vertical extent in blocks (`max_y = min_y + gen_depth - 1`).
    pub gen_depth: i32,
    /// Dimension sea level used by relative vertical anchors.
    pub sea_level: i32,
}

/// Membership in [`BlockTag::UNCARVABLE`] by block state, resolved once for the terrain loop.
static UNCARVABLE_STATES: LazyLock<Box<[bool]>> = LazyLock::new(|| {
    REGISTRY
        .blocks
        .state_to_block_lookup
        .iter()
        .map(|&block| block.has_tag(BlockTag::UNCARVABLE))
        .collect()
});

/// Returns whether carvers must leave the block in place.
#[must_use]
pub fn is_uncarvable(state: BlockStateId) -> bool {
    UNCARVABLE_STATES
        .get(usize::from(state.0))
        .copied()
        .unwrap_or(false)
}

/// Predicate called inside the carver's Y scan to decide whether a block is
/// outside the carved shape for a given ellipsoid (cave floor cutoff, canyon
/// width-by-height, etc). Matches vanilla's `WorldCarver.CarveSkipChecker`.
pub trait CarveSkipChecker {
    /// `xd`, `yd`, `zd` are the ellipsoid-normalized offsets from the carver
    /// origin to this block's center (see `CarveRun::carve_ellipsoid`);
    /// `world_y` is the absolute Y coordinate of the current block.
    fn should_skip(&mut self, xd: f64, yd: f64, zd: f64, world_y: i32) -> bool;
}

impl<F: FnMut(f64, f64, f64, i32) -> bool> CarveSkipChecker for F {
    fn should_skip(&mut self, xd: f64, yd: f64, zd: f64, world_y: i32) -> bool {
        self(xd, yd, zd, world_y)
    }
}

/// Vanilla cave/canyon tunnel radius calculation.
#[inline]
#[must_use]
pub(super) fn horizontal_tunnel_radius(progress_arg: f32, thickness: f32) -> f64 {
    let radius_offset = trig::sin(progress_arg) * thickness;
    1.5 + f64::from(radius_offset)
}

/// Carving of one chunk.
pub struct CarveRun<'a> {
    /// Dimension bounds and sea level.
    pub ctx: CarvingContext,
    /// Chunk NW block X.
    pub chunk_min_x: i32,
    /// Chunk NW block Z.
    pub chunk_min_z: i32,
    /// Receives the carved positions.
    pub mask: &'a mut CarvingMask,
}

impl CarveRun<'_> {
    /// Runs every carver of every source chunk that passes its probability check.
    ///
    /// # Panics
    ///
    /// Panics if a biome references an unknown configured carver.
    pub fn run_all(&mut self, sources: impl IntoIterator<Item = SourceChunk>, seed: i64) {
        // Every carver reseeds this before its first draw.
        let mut random = LegacyRandom::from_seed(0);
        for source in sources {
            for (index, carver_key) in source.biome.carvers.iter().enumerate() {
                let Some(carver) = REGISTRY.configured_carvers.by_key(carver_key) else {
                    panic!(
                        "biome {} references unknown configured carver {}",
                        source.biome.key, carver_key
                    );
                };
                random.set_large_feature_seed(
                    seed.wrapping_add(index as i64),
                    source.pos.0.x,
                    source.pos.0.y,
                );

                let probability = carver.base().probability;
                if random.next_f32() > probability {
                    continue;
                }

                match &carver.kind {
                    ConfiguredCarverKind::Cave(cfg) => {
                        self.carve_cave(cfg, source.pos, &mut random);
                    }
                    ConfiguredCarverKind::Canyon(cfg) => {
                        self.carve_canyon(cfg, source.pos, &mut random);
                    }
                }
            }
        }
    }

    /// Runs a pre-resolved uniform carver list across `sources` without per-chunk registry lookups.
    pub fn run_uniform(
        &mut self,
        carvers: &[&ConfiguredCarver],
        sources: impl IntoIterator<Item = ChunkPos>,
        seed: i64,
    ) {
        let mut random = LegacyRandom::from_seed(0);
        for source_pos in sources {
            for (index, carver) in carvers.iter().enumerate() {
                random.set_large_feature_seed(
                    seed.wrapping_add(index as i64),
                    source_pos.0.x,
                    source_pos.0.y,
                );
                if random.next_f32() > carver.base().probability {
                    continue;
                }
                match &carver.kind {
                    ConfiguredCarverKind::Cave(cfg) => {
                        self.carve_cave(cfg, source_pos, &mut random);
                    }
                    ConfiguredCarverKind::Canyon(cfg) => {
                        self.carve_canyon(cfg, source_pos, &mut random);
                    }
                }
            }
        }
    }

    /// Carve every block inside the given ellipsoid that falls in this chunk.
    ///
    /// Returns `true` if at least one block was carved.
    #[expect(
        clippy::similar_names,
        reason = "min_x_idx / min_z_idx / max_x_idx / max_z_idx mirror vanilla"
    )]
    pub fn carve_ellipsoid<S: CarveSkipChecker>(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        horizontal_radius: f64,
        vertical_radius: f64,
        mut skip_checker: S,
    ) -> bool {
        let middle_x = f64::from(self.chunk_min_x) + 8.0;
        let middle_z = f64::from(self.chunk_min_z) + 8.0;
        let max_delta = 16.0 + horizontal_radius * 2.0;
        if (x - middle_x).abs() > max_delta || (z - middle_z).abs() > max_delta {
            return false;
        }

        let min_x_idx = (fast_floor(x - horizontal_radius) - self.chunk_min_x - 1).max(0);
        let max_x_idx = (fast_floor(x + horizontal_radius) - self.chunk_min_x).min(15);
        if min_x_idx > max_x_idx {
            return false;
        }
        let min_z_idx = (fast_floor(z - horizontal_radius) - self.chunk_min_z - 1).max(0);
        let max_z_idx = (fast_floor(z + horizontal_radius) - self.chunk_min_z).min(15);
        if min_z_idx > max_z_idx {
            return false;
        }
        let min_y = (fast_floor(y - vertical_radius) - 1).max(self.ctx.min_y + 1);
        // Vanilla: `chunk.isUpgrading() ? 0 : 7`. No chunk upgrade path yet,
        // so always 7 — matches extractor config.
        let protected_blocks_on_top = 7;
        let max_y = (fast_floor(y + vertical_radius) + 1)
            .min(self.ctx.min_y + self.ctx.gen_depth - 1 - protected_blocks_on_top);
        let start_y = min_y + 1;
        if start_y > max_y {
            return false;
        }

        // Precompute exact per-Y normalized distances once per ellipsoid instead of
        // repeating the f64 division for every `(x, z)` column inside the horizontal disk.
        let y_count = (max_y - start_y + 1) as usize;
        let mut yd_stack = [0.0_f64; 32];
        let mut yd_vec = Vec::new();
        let yd_table: &mut [f64] = if y_count <= yd_stack.len() {
            &mut yd_stack[..y_count]
        } else {
            yd_vec.resize(y_count, 0.0);
            &mut yd_vec
        };
        for (i, slot) in yd_table.iter_mut().enumerate() {
            let world_y = start_y + i as i32;
            *slot = (f64::from(world_y) - 0.5 - y) / vertical_radius;
        }

        let mut carved = false;

        for x_idx in min_x_idx..=max_x_idx {
            let world_x = self.chunk_min_x + x_idx;
            let xd = (f64::from(world_x) + 0.5 - x) / horizontal_radius;

            for z_idx in min_z_idx..=max_z_idx {
                let world_z = self.chunk_min_z + z_idx;
                let zd = (f64::from(world_z) + 0.5 - z) / horizontal_radius;
                if length_squared_2d(xd, zd) >= 1.0 {
                    continue;
                }

                // Scan top-down; range is exclusive of min_y (matches vanilla's
                // `worldY > minY`).
                for (i, &yd) in yd_table.iter().enumerate().rev() {
                    let world_y = start_y + i as i32;
                    if skip_checker.should_skip(xd, yd, zd, world_y) {
                        continue;
                    }
                    self.mask.set(x_idx, world_y, z_idx);
                    carved = true;
                }
            }
        }

        carved
    }
}

/// Vanilla's `WorldCarver.canReach` — prunes carver steps that can't touch
/// any block in the given chunk (used by cave/canyon tunnel loops before
/// carving an ellipsoid).
#[must_use]
pub fn can_reach(
    chunk_min_x: i32,
    chunk_min_z: i32,
    x: f64,
    z: f64,
    current_step: i32,
    total_steps: i32,
    thickness: f32,
) -> bool {
    let x_mid = f64::from(chunk_min_x) + 8.0;
    let z_mid = f64::from(chunk_min_z) + 8.0;
    let xd = x - x_mid;
    let zd = z - z_mid;
    let remaining = f64::from(total_steps - current_step);
    let rr = f64::from(thickness + 2.0_f32 + 16.0_f32);
    length_squared_2d(xd, zd) - remaining * remaining <= rr * rr
}
