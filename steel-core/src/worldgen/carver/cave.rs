//! Cave carver.
//!
//! Mirrors vanilla's `CaveWorldCarver` — also used for `minecraft:nether_cave`,
//! since vanilla merged `NetherWorldCarver` into this same algorithm; only
//! the configured values differ now.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use steel_math::{length_squared, length_squared_2d, trig};
use steel_registry::carver::CaveCarverConfiguration;
use steel_utils::ChunkPos;
use steel_utils::random::{Random, legacy_random::LegacyRandom};

use crate::worldgen::carver::{CarveRun, CarveSkipChecker, can_reach, horizontal_tunnel_radius};

/// Vanilla `WorldCarver.getRange()` — range in chunks. 4 each direction.
const CARVER_RANGE: i32 = 4;
/// Vanilla `SectionPos.sectionToBlockCoord(getRange() * 2 - 1)` = 112.
const MAX_TUNNEL_DISTANCE: i32 = (CARVER_RANGE * 2 - 1) * 16;

/// Position + rotation state that evolves along a tunnel's length.
#[derive(Debug, Clone, Copy)]
struct TunnelState {
    x: f64,
    y: f64,
    z: f64,
    /// Yaw.
    horizontal_rotation: f32,
    /// Pitch.
    vertical_rotation: f32,
}

/// Static per-tunnel configuration passed through `create_tunnel` recursion
/// unchanged between iterations.
#[derive(Debug, Clone, Copy)]
struct TunnelParams {
    tunnel_seed: i64,
    horizontal_radius_multiplier: f64,
    vertical_radius_multiplier: f64,
    thickness: f32,
    step: i32,
    dist: i32,
    y_scale: f64,
}

impl CarveRun<'_> {
    /// Runs one cave-carver pass rooted in `source_pos`. `random` must have
    /// been seeded by the caller via
    /// `LegacyRandom::set_large_feature_seed(seed + carver_index, cx, cz)`
    /// and the `isStartChunk` probability check must have already passed.
    ///
    /// Mirrors vanilla's `CaveWorldCarver.carve`.
    pub fn carve_cave(
        &mut self,
        config: &CaveCarverConfiguration,
        source_pos: ChunkPos,
        random: &mut LegacyRandom,
    ) {
        let cave_count = config.count.sample(random);

        let source_min_x = source_pos.0.x * 16;
        let source_min_z = source_pos.0.y * 16;

        for _ in 0..cave_count {
            let x = f64::from(source_min_x + random.next_i32_bounded(16));
            let y = f64::from(config.base.y.sample(
                random,
                self.ctx.min_y,
                self.ctx.gen_depth,
                self.ctx.sea_level,
            ));
            let z = f64::from(source_min_z + random.next_i32_bounded(16));

            let horizontal_radius_multiplier =
                f64::from(config.horizontal_radius_multiplier.sample(random));
            let vertical_radius_multiplier =
                f64::from(config.vertical_radius_multiplier.sample(random));
            let start_vertical_radius_multiplier =
                f64::from(config.start_vertical_radius_multiplier.sample(random));
            let floor_level = f64::from(config.floor_level.sample(random));

            // Vanilla `CaveWorldCarver.shouldSkip`: skip blocks below the
            // noisy floor OR outside the unit sphere in ellipsoid-local
            // coords (xd²+yd²+zd² ≥ 1). Without the sphere test we'd carve
            // cylinders, not ellipsoids.
            let skip_checker = move |xd: f64, yd: f64, zd: f64, _world_y: i32| {
                yd <= floor_level || length_squared(xd, yd, zd) >= 1.0
            };

            let mut tunnels = 1i32;
            if random.next_i32_bounded(4) == 0 {
                let y_scale = f64::from(config.room_vertical_radius_multiplier.sample(random));
                let thickness = 1.0 + random.next_f32() * 6.0;
                self.create_room(x, y, z, thickness, y_scale, &skip_checker);
                tunnels += random.next_i32_bounded(4);
            }

            for _ in 0..tunnels {
                let state = TunnelState {
                    x,
                    y,
                    z,
                    horizontal_rotation: random.next_f32() * TAU,
                    vertical_rotation: (random.next_f32() - 0.5) / 4.0,
                };
                let tunnel = TunnelParams {
                    tunnel_seed: 0, // filled below to preserve vanilla draw order
                    horizontal_radius_multiplier,
                    vertical_radius_multiplier,
                    thickness: get_thickness(config, random),
                    step: 0,
                    dist: MAX_TUNNEL_DISTANCE - random.next_i32_bounded(MAX_TUNNEL_DISTANCE / 4),
                    y_scale: start_vertical_radius_multiplier,
                };
                // `tunnel_seed = nextLong()` draws 2 i32s — must be last to
                // match vanilla's arg evaluation order.
                let tunnel = TunnelParams {
                    tunnel_seed: random.next_i64(),
                    ..tunnel
                };
                self.create_tunnel(state, tunnel, skip_checker);
            }
        }
    }

    /// Vanilla `CaveWorldCarver.createRoom`. Single ellipsoid at the tunnel
    /// origin, offset by +1 on X.
    fn create_room<S: CarveSkipChecker>(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        thickness: f32,
        y_scale: f64,
        skip_checker: S,
    ) {
        // Vanilla: `1.5 + Mth.sin((float)(Math.PI / 2)) * thickness`. The
        // argument is a float (π/2 cast to f32), looked up in the SIN table;
        // the result equals 1.0f exactly, so the table detour doesn't
        // matter here.
        let horizontal_radius = 1.5 + f64::from(trig::sin(FRAC_PI_2)) * f64::from(thickness);
        let vertical_radius = horizontal_radius * y_scale;
        self.carve_ellipsoid(
            x + 1.0,
            y,
            z,
            horizontal_radius,
            vertical_radius,
            skip_checker,
        );
    }

    /// Vanilla `CaveWorldCarver.createTunnel`. Steps along a curve, carving
    /// an ellipsoid per step, with occasional mid-tunnel splits.
    fn create_tunnel<S>(&mut self, mut state: TunnelState, tunnel: TunnelParams, skip_checker: S)
    where
        S: CarveSkipChecker + Copy,
    {
        // Each step advances horizontally by at most 1 block and split children have
        // smaller thickness (`<= 1.0 < tunnel.thickness`), so if the start is beyond
        // the maximum reachable Euclidean radius, no step or child can touch this chunk.
        let max_hr = (1.5 + f64::from(tunnel.thickness)) * tunnel.horizontal_radius_multiplier;
        let max_reach = f64::from(tunnel.dist - tunnel.step) + 23.0 + 3.0 * max_hr;
        if length_squared_2d(
            state.x - (f64::from(self.chunk_min_x) + 8.0),
            state.z - (f64::from(self.chunk_min_z) + 8.0),
        ) > max_reach * max_reach
        {
            return;
        }

        let mut random = LegacyRandom::from_seed(tunnel.tunnel_seed as u64);
        let split_point = random.next_i32_bounded(tunnel.dist / 2) + tunnel.dist / 4;
        let steep = random.next_i32_bounded(6) == 0;
        let mut y_rota: f32 = 0.0;
        let mut x_rota: f32 = 0.0;

        for current_step in tunnel.step..tunnel.dist {
            let cos_x = trig::cos(state.vertical_rotation);
            state.x += f64::from(trig::cos(state.horizontal_rotation) * cos_x);
            state.y += f64::from(trig::sin(state.vertical_rotation));
            state.z += f64::from(trig::sin(state.horizontal_rotation) * cos_x);
            state.vertical_rotation *= if steep { 0.92 } else { 0.7 };
            state.vertical_rotation += x_rota * 0.1;
            state.horizontal_rotation += y_rota * 0.1;
            x_rota *= 0.9;
            y_rota *= 0.75;
            x_rota += (random.next_f32() - random.next_f32()) * random.next_f32() * 2.0;
            y_rota += (random.next_f32() - random.next_f32()) * random.next_f32() * 4.0;

            if current_step == split_point && tunnel.thickness > 1.0 {
                // Vanilla evaluates args left-to-right: `nextLong()` (seed)
                // is arg 5, `nextFloat() * 0.5 + 0.5` (thickness) is arg 11
                // — so the seed is drawn before the thickness.
                let sub_seed_a = random.next_i64();
                let sub_thickness_a = random.next_f32() * 0.5 + 0.5;
                let sub_state_a = TunnelState {
                    horizontal_rotation: state.horizontal_rotation - FRAC_PI_2,
                    vertical_rotation: state.vertical_rotation / 3.0,
                    ..state
                };
                let sub_seed_b = random.next_i64();
                let sub_thickness_b = random.next_f32() * 0.5 + 0.5;
                let sub_state_b = TunnelState {
                    horizontal_rotation: state.horizontal_rotation + FRAC_PI_2,
                    vertical_rotation: state.vertical_rotation / 3.0,
                    ..state
                };
                let sub_tunnel_a = TunnelParams {
                    tunnel_seed: sub_seed_a,
                    thickness: sub_thickness_a,
                    step: current_step,
                    y_scale: 1.0,
                    ..tunnel
                };
                let sub_tunnel_b = TunnelParams {
                    tunnel_seed: sub_seed_b,
                    thickness: sub_thickness_b,
                    step: current_step,
                    y_scale: 1.0,
                    ..tunnel
                };
                self.create_tunnel(sub_state_a, sub_tunnel_a, skip_checker);
                self.create_tunnel(sub_state_b, sub_tunnel_b, skip_checker);
                return;
            }

            if random.next_i32_bounded(4) == 0 {
                continue;
            }

            if !can_reach(
                self.chunk_min_x,
                self.chunk_min_z,
                state.x,
                state.z,
                current_step,
                tunnel.dist,
                tunnel.thickness,
            ) {
                return;
            }

            // Vanilla: `Mth.sin((float)Math.PI * currentStep / dist) * thickness`.
            let progress_arg = PI * current_step as f32 / tunnel.dist as f32;
            let horizontal_radius = horizontal_tunnel_radius(progress_arg, tunnel.thickness);
            let vertical_radius = horizontal_radius * tunnel.y_scale;

            self.carve_ellipsoid(
                state.x,
                state.y,
                state.z,
                horizontal_radius * tunnel.horizontal_radius_multiplier,
                vertical_radius * tunnel.vertical_radius_multiplier,
                skip_checker,
            );
        }
    }
}

/// Vanilla `CaveWorldCarver.getThickness`.
fn get_thickness(config: &CaveCarverConfiguration, random: &mut LegacyRandom) -> f32 {
    let mut thickness = config.thickness.sample(random);
    if config.weird_thickness_bias && random.next_i32_bounded(10) == 0 {
        thickness *= random.next_f32() * random.next_f32() * 3.0 + 1.0;
    }
    thickness
}
