//! Entity contact with world fluids.

use std::sync::Arc;

use glam::DVec3;

use steel_math::vector;
use steel_registry::fluid::{Fluid, FluidRef, FluidState, FluidStateExt as _};
use steel_registry::{TagQuery, vanilla_fluids};
use steel_utils::{BlockPos, ChunkPos, Direction, SectionPos, WorldAabb, axis::Axis};

use crate::fluid::{get_flow, get_fluid_state, get_height};
use crate::world::{LevelReader, World};

const FLUID_INTERACTION_MARGIN: f64 = 0.001;
const MIN_CURRENT_LENGTH_SQUARED: f32 = 1.0e-5;
const STILL_VELOCITY_LENGTH_SQUARED: f64 = 9.0e-6;
const NEGLIGIBLE_CURRENT_IMPULSE: f64 = 1.0e-5_f32 as f64;
const MIN_STILL_CURRENT_IMPULSE: f64 = 0.004_500_000_000_000_000_5;
const SHALLOW_CURRENT_HEIGHT: f64 = 0.4;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct EntityFluidCurrent {
    accumulated: DVec3,
    count: u32,
}

impl EntityFluidCurrent {
    fn accumulate(&mut self, flow: DVec3) {
        self.accumulated += flow;
        self.count += 1;
    }

    fn impulse(self, is_player: bool, scale: f64) -> DVec3 {
        if self.count == 0
            || self.accumulated.length_squared() < f64::from(MIN_CURRENT_LENGTH_SQUARED)
        {
            return DVec3::ZERO;
        }

        let direction = if is_player {
            self.accumulated * f64::from(self.count).recip()
        } else {
            vector::normalize(self.accumulated)
        };
        direction * scale
    }
}

/// Contact with one fluid.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct FluidTracker {
    height: f64,
    eye_inside: bool,
    current: EntityFluidCurrent,
    touched_while_moving: bool,
}

impl FluidTracker {
    fn accumulate_current(&mut self, mut flow: DVec3) {
        if self.height < SHALLOW_CURRENT_HEIGHT {
            flow *= self.height;
        }
        self.current.accumulate(flow);
    }
}

#[derive(Debug, Clone, Copy)]
struct FluidScanBounds {
    interaction_box: WorldAabb,
    entity_y: f64,
    x0: i32,
    y0: i32,
    z0: i32,
    x1: i32,
    y1: i32,
    z1: i32,
}

/// Water and lava contact, including eye submersion and currents.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EntityFluidContact {
    water: FluidTracker,
    lava: FluidTracker,
}

impl EntityFluidContact {
    #[cfg(test)]
    #[must_use]
    pub(crate) fn from_parts(
        water_height: f64,
        lava_height: f64,
        eye_in_water: bool,
        eye_in_lava: bool,
    ) -> Self {
        Self {
            water: FluidTracker {
                height: water_height,
                eye_inside: eye_in_water,
                ..FluidTracker::default()
            },
            lava: FluidTracker {
                height: lava_height,
                eye_inside: eye_in_lava,
                ..FluidTracker::default()
            },
        }
    }

    /// Scans the world for water/lava touching `bounding_box`.
    #[must_use]
    pub fn scan(world: &Arc<World>, position: DVec3, eye_y: f64, bounding_box: WorldAabb) -> Self {
        Self::scan_with_currents(world, position, eye_y, bounding_box, false)
    }

    /// Scans fluid contact and optionally accumulates vanilla fluid currents.
    #[must_use]
    pub fn scan_with_currents(
        world: &Arc<World>,
        position: DVec3,
        eye_y: f64,
        bounding_box: WorldAabb,
        include_current: bool,
    ) -> Self {
        let Some(bounds) = Self::scan_bounds(bounding_box) else {
            return Self::default();
        };
        if !has_fluid_and_loaded(world, bounds) {
            return Self::default();
        }

        Self::scan_with_bounds(
            bounds,
            DVec3::new(position.x, eye_y, position.z),
            include_current,
            |pos| get_fluid_state(world, pos),
            |pos, fluid_state| get_height(world, pos, fluid_state),
            |pos, fluid_state| get_flow(world, pos, fluid_state),
            |pos| {
                let above = pos.above();
                world.is_face_sturdy(world.get_block_state(above), above, Direction::Down)
            },
        )
    }

    /// Returns the highest water surface above the entity's feet.
    #[must_use]
    pub const fn water_height(self) -> f64 {
        self.water.height
    }

    /// Returns the highest lava surface above the entity's feet.
    #[must_use]
    pub const fn lava_height(self) -> f64 {
        self.lava.height
    }

    /// Returns whether any fluid touches the entity.
    #[must_use]
    pub const fn any_fluid(self) -> bool {
        self.water.height > 0.0 || self.lava.height > 0.0
    }

    /// Returns whether the entity's eyes are currently inside water.
    #[must_use]
    pub const fn eye_in_water(self) -> bool {
        self.water.eye_inside
    }

    /// Returns whether the entity's eyes are currently inside lava.
    #[must_use]
    pub const fn eye_in_lava(self) -> bool {
        self.lava.eye_inside
    }

    fn trackers(self) -> [(FluidRef, FluidTracker); 2] {
        [
            (&vanilla_fluids::WATER, self.water),
            (&vanilla_fluids::LAVA, self.lava),
        ]
    }

    /// Returns the highest surface of the fluids in `tag` above the entity's feet.
    #[must_use]
    pub fn fluid_height(self, tag: &(impl TagQuery<Fluid> + ?Sized)) -> f64 {
        self.trackers()
            .into_iter()
            .filter(|(fluid, tracker)| tracker.height > 0.0 && fluid.has_tag(tag))
            .map(|(_, tracker)| tracker.height)
            .fold(0.0, f64::max)
    }

    /// Returns whether a fluid in `tag` touches the entity.
    #[must_use]
    pub fn is_in_fluid(self, tag: &(impl TagQuery<Fluid> + ?Sized)) -> bool {
        self.fluid_height(tag) > 0.0
    }

    /// Returns whether the entity's eyes are inside a fluid in `tag`.
    #[must_use]
    pub fn is_eye_in_fluid(self, tag: &(impl TagQuery<Fluid> + ?Sized)) -> bool {
        self.trackers()
            .into_iter()
            .any(|(fluid, tracker)| tracker.eye_inside && fluid.has_tag(tag))
    }

    /// Records that the entity passed through `fluid` during its movement,
    /// even if it no longer touches it.
    pub(crate) fn mark_touched_while_moving(&mut self, fluid: FluidRef) {
        if fluid == &vanilla_fluids::WATER {
            self.water.touched_while_moving = true;
        } else if fluid == &vanilla_fluids::LAVA {
            self.lava.touched_while_moving = true;
        }
    }

    /// Returns the lowest fall distance multiplier of the touched fluids.
    ///
    /// Fluids the entity only passed through count when they break falls entirely.
    #[must_use]
    pub fn fall_distance_multiplier(self) -> f32 {
        self.trackers()
            .into_iter()
            .filter(|(fluid, tracker)| {
                tracker.height > 0.0
                    || tracker.touched_while_moving && fluid.fall_distance_multiplier == 0.0
            })
            .map(|(fluid, _)| fluid.fall_distance_multiplier)
            .fold(1.0, f32::min)
    }

    /// Returns the velocity change from the currents of all touched fluids.
    ///
    /// `flow_scale` gives the strength of each fluid's current.
    #[must_use]
    pub fn current_impulse(
        self,
        is_player: bool,
        old_velocity: DVec3,
        flow_scale: impl Fn(FluidRef) -> f64,
    ) -> DVec3 {
        let impulse: DVec3 = self
            .trackers()
            .into_iter()
            .map(|(fluid, tracker)| tracker.current.impulse(is_player, flow_scale(fluid)))
            .sum();

        let new_velocity = old_velocity + impulse;
        let is_nearly_still = new_velocity.x * new_velocity.x + new_velocity.z * new_velocity.z
            < STILL_VELOCITY_LENGTH_SQUARED;
        let impulse_length = impulse.length();
        if is_nearly_still
            && impulse_length > NEGLIGIBLE_CURRENT_IMPULSE
            && impulse_length < MIN_STILL_CURRENT_IMPULSE
        {
            return vector::normalize(impulse) * MIN_STILL_CURRENT_IMPULSE;
        }

        impulse
    }

    #[cfg(test)]
    fn scan_with(
        bounding_box: WorldAabb,
        position: DVec3,
        eye_y: f64,
        fluid_at: impl FnMut(BlockPos) -> FluidState,
        height_at: impl FnMut(BlockPos, FluidState) -> f32,
    ) -> Self {
        Self::scan_with_flow(
            bounding_box,
            position,
            eye_y,
            false,
            fluid_at,
            height_at,
            |_pos, _fluid_state| DVec3::ZERO,
        )
    }

    #[cfg(test)]
    fn scan_with_flow(
        bounding_box: WorldAabb,
        position: DVec3,
        eye_y: f64,
        include_current: bool,
        fluid_at: impl FnMut(BlockPos) -> FluidState,
        height_at: impl FnMut(BlockPos, FluidState) -> f32,
        flow_at: impl FnMut(BlockPos, FluidState) -> DVec3,
    ) -> Self {
        let Some(bounds) = Self::scan_bounds(bounding_box) else {
            return Self::default();
        };

        Self::scan_with_bounds(
            bounds,
            DVec3::new(position.x, eye_y, position.z),
            include_current,
            fluid_at,
            height_at,
            flow_at,
            |_| false,
        )
    }

    fn scan_bounds(bounding_box: WorldAabb) -> Option<FluidScanBounds> {
        let interaction_box = bounding_box.deflate(FLUID_INTERACTION_MARGIN);
        if interaction_box.is_empty() {
            return None;
        }

        let x0 = interaction_box.min(Axis::X).floor() as i32;
        let y0 = interaction_box.min(Axis::Y).floor() as i32;
        let z0 = interaction_box.min(Axis::Z).floor() as i32;
        let x1 = interaction_box.max(Axis::X).ceil() as i32 - 1;
        let y1 = interaction_box.max(Axis::Y).ceil() as i32 - 1;
        let z1 = interaction_box.max(Axis::Z).ceil() as i32 - 1;
        if x0 > x1 || y0 > y1 || z0 > z1 {
            return None;
        }

        Some(FluidScanBounds {
            interaction_box,
            entity_y: bounding_box.min(Axis::Y),
            x0,
            y0,
            z0,
            x1,
            y1,
            z1,
        })
    }

    fn scan_with_bounds(
        bounds: FluidScanBounds,
        eye_pos: DVec3,
        include_current: bool,
        mut fluid_at: impl FnMut(BlockPos) -> FluidState,
        mut height_at: impl FnMut(BlockPos, FluidState) -> f32,
        mut flow_at: impl FnMut(BlockPos, FluidState) -> DVec3,
        mut has_sturdy_ceiling: impl FnMut(BlockPos) -> bool,
    ) -> Self {
        let mut contact = Self::default();
        let eye_block_x = eye_pos.x.floor() as i32;
        let eye_block_z = eye_pos.z.floor() as i32;

        for x in bounds.x0..=bounds.x1 {
            for y in bounds.y0..=bounds.y1 {
                for z in bounds.z0..=bounds.z1 {
                    let pos = BlockPos::new(x, y, z);
                    let fluid_state = fluid_at(pos);
                    if fluid_state.is_empty() {
                        continue;
                    }

                    let fluid_bottom = f64::from(y);
                    let fluid_top = fluid_bottom + f64::from(height_at(pos, fluid_state));
                    if fluid_top < bounds.interaction_box.min(Axis::Y) {
                        continue;
                    }

                    let eye_inside = x == eye_block_x
                        && z == eye_block_z
                        && eye_pos.y >= fluid_bottom
                        && (eye_pos.y <= fluid_top
                            || eye_pos.y <= fluid_bottom + 1.0
                                && fluid_state.is_source()
                                && has_sturdy_ceiling(pos));

                    let height = fluid_top - bounds.entity_y;
                    let tracker = if fluid_state.is_water() {
                        &mut contact.water
                    } else if fluid_state.is_lava() {
                        &mut contact.lava
                    } else {
                        continue;
                    };
                    tracker.height = tracker.height.max(height);
                    tracker.eye_inside |= eye_inside;
                    if include_current {
                        tracker.accumulate_current(flow_at(pos, fluid_state));
                    }
                }
            }
        }

        contact
    }
}

#[expect(
    clippy::similar_names,
    reason = "axis-paired bounds mirror vanilla hasFluidAndLoaded"
)]
fn has_fluid_and_loaded(world: &World, bounds: FluidScanBounds) -> bool {
    let section_x0 = SectionPos::block_to_section_coord(bounds.x0 - 1);
    let section_y0 = SectionPos::block_to_section_coord(bounds.y0);
    let section_z0 = SectionPos::block_to_section_coord(bounds.z0 - 1);
    let section_x1 = SectionPos::block_to_section_coord(bounds.x1 + 1);
    let section_y1 = SectionPos::block_to_section_coord(bounds.y1);
    let section_z1 = SectionPos::block_to_section_coord(bounds.z1 + 1);

    let mut has_fluid = false;
    for chunk_z in section_z0..=section_z1 {
        for chunk_x in section_x0..=section_x1 {
            let Some(chunk_has_fluid) =
                world
                    .chunk_map
                    .with_full_chunk(ChunkPos::new(chunk_x, chunk_z), |chunk| {
                        let min_section_y = SectionPos::block_to_section_coord(chunk.min_y());
                        let sections = &chunk.sections().sections;
                        let mut chunk_has_fluid = false;

                        for section_y in section_y0..=section_y1 {
                            let section_index = section_y - min_section_y;
                            let Ok(section_index) = usize::try_from(section_index) else {
                                continue;
                            };
                            let Some(section) = sections.get(section_index) else {
                                continue;
                            };

                            chunk_has_fluid |= section.read().has_fluid();
                        }

                        chunk_has_fluid
                    })
            else {
                return false;
            };

            has_fluid |= chunk_has_fluid;
        }
    }

    has_fluid
}

#[cfg(test)]
mod tests {
    use steel_registry::fluid::FluidState;
    use steel_registry::init_vanilla_registry;
    use steel_registry::vanilla_fluids;

    use super::*;

    #[test]
    fn scan_reports_fluid_height_above_entity_feet() {
        init_vanilla_registry();
        let bounding_box = WorldAabb::new(0.1, 10.0, 0.1, 0.9, 10.5, 0.9);

        let contact = EntityFluidContact::scan_with(
            bounding_box,
            DVec3::new(0.5, 10.0, 0.5),
            12.0,
            |pos| {
                if pos.y() == 10 {
                    FluidState::source(&vanilla_fluids::WATER)
                } else {
                    FluidState::EMPTY
                }
            },
            |_pos, _fluid_state| 1.0,
        );

        assert!((contact.water_height() - 1.0).abs() < f64::EPSILON);
        assert!(contact.lava_height().abs() < f64::EPSILON);
        assert!(!contact.eye_in_water());
        assert!(!contact.eye_in_lava());
    }

    #[test]
    fn scan_uses_effective_fluid_height() {
        init_vanilla_registry();
        let bounding_box = WorldAabb::new(0.1, 10.0, 0.1, 0.9, 10.5, 0.9);

        let contact = EntityFluidContact::scan_with(
            bounding_box,
            DVec3::new(0.5, 10.0, 0.5),
            12.0,
            |pos| {
                if pos.y() == 10 {
                    FluidState::flowing(&vanilla_fluids::LAVA, 4)
                } else {
                    FluidState::EMPTY
                }
            },
            |_pos, _fluid_state| 4.0 / 9.0,
        );

        assert!(contact.water_height().abs() < f64::EPSILON);
        assert!((contact.lava_height() - 4.0 / 9.0).abs() < 1.0e-7);
        assert!(!contact.eye_in_water());
        assert!(!contact.eye_in_lava());
    }

    #[test]
    fn scan_ignores_fluid_below_interaction_box() {
        init_vanilla_registry();
        let bounding_box = WorldAabb::new(0.1, 10.2, 0.1, 0.9, 10.6, 0.9);

        let contact = EntityFluidContact::scan_with(
            bounding_box,
            DVec3::new(0.5, 10.0, 0.5),
            10.3,
            |pos| {
                if pos.y() == 10 {
                    FluidState::flowing(&vanilla_fluids::WATER, 1)
                } else {
                    FluidState::EMPTY
                }
            },
            |_pos, _fluid_state| 1.0 / 9.0,
        );

        assert_eq!(contact, EntityFluidContact::default());
    }

    #[test]
    fn scan_marks_eye_inside_matching_fluid_column() {
        init_vanilla_registry();
        let bounding_box = WorldAabb::new(0.1, 10.0, 0.1, 0.9, 11.0, 0.9);

        let contact = EntityFluidContact::scan_with(
            bounding_box,
            DVec3::new(0.5, 10.0, 0.5),
            10.8,
            |pos| {
                if pos.y() == 10 {
                    FluidState::source(&vanilla_fluids::WATER)
                } else {
                    FluidState::EMPTY
                }
            },
            |_pos, _fluid_state| 1.0,
        );

        assert!(contact.eye_in_water());
        assert!(!contact.eye_in_lava());
    }

    #[test]
    fn scan_accumulates_player_fluid_current_as_average_flow() {
        init_vanilla_registry();
        let bounding_box = WorldAabb::new(0.1, 10.0, 0.1, 1.9, 10.5, 0.9);

        let contact = EntityFluidContact::scan_with_flow(
            bounding_box,
            DVec3::new(0.5, 10.0, 0.5),
            12.0,
            true,
            |_pos| FluidState::source(&vanilla_fluids::WATER),
            |_pos, _fluid_state| 1.0,
            |pos, _fluid_state| {
                if pos.x() == 0 { DVec3::X } else { DVec3::Z }
            },
        );

        assert_eq!(
            contact.current_impulse(true, DVec3::ZERO, |_| 1.0),
            DVec3::new(0.5, 0.0, 0.5)
        );
    }

    #[test]
    fn scan_accumulates_non_player_fluid_current_as_normalized_flow() {
        init_vanilla_registry();
        let bounding_box = WorldAabb::new(0.1, 10.0, 0.1, 1.9, 10.5, 0.9);

        let contact = EntityFluidContact::scan_with_flow(
            bounding_box,
            DVec3::new(0.5, 10.0, 0.5),
            12.0,
            true,
            |_pos| FluidState::source(&vanilla_fluids::WATER),
            |_pos, _fluid_state| 1.0,
            |pos, _fluid_state| {
                if pos.x() == 0 { DVec3::X } else { DVec3::Z }
            },
        );

        let expected = DVec3::new(1.0, 0.0, 1.0).normalize();
        let impulse = contact.current_impulse(false, DVec3::ZERO, |_| 1.0);
        assert!((impulse - expected).length() < f64::EPSILON);
    }

    #[test]
    fn shallow_current_is_scaled_by_fluid_height() {
        init_vanilla_registry();
        let bounding_box = WorldAabb::new(0.1, 10.0, 0.1, 0.9, 10.5, 0.9);

        let contact = EntityFluidContact::scan_with_flow(
            bounding_box,
            DVec3::new(0.5, 10.0, 0.5),
            12.0,
            true,
            |_pos| FluidState::source(&vanilla_fluids::WATER),
            |_pos, _fluid_state| 0.2,
            |_pos, _fluid_state| DVec3::X,
        );

        let impulse = contact.current_impulse(true, DVec3::ZERO, |_| 1.0);
        assert!((impulse - DVec3::new(0.2, 0.0, 0.0)).length() < 1.0e-7);
    }

    fn contact_with_currents(water: DVec3, lava: DVec3) -> EntityFluidContact {
        let mut contact = EntityFluidContact::from_parts(1.0, 1.0, false, false);
        contact.water.current.accumulate(water);
        contact.lava.current.accumulate(lava);
        contact
    }

    #[test]
    fn weak_current_moves_a_still_entity_at_the_minimum_speed() {
        let contact = contact_with_currents(DVec3::X, DVec3::ZERO);

        let still = contact.current_impulse(false, DVec3::ZERO, |_| 0.002);
        assert!((still.x - MIN_STILL_CURRENT_IMPULSE).abs() < f64::EPSILON);

        let moving = contact.current_impulse(false, DVec3::X, |_| 0.002);
        assert!((moving.x - 0.002).abs() < f64::EPSILON);
    }

    #[test]
    fn opposing_currents_cancel_out_instead_of_reaching_the_minimum_speed() {
        let contact = contact_with_currents(DVec3::X, DVec3::NEG_X);

        assert_eq!(
            contact.current_impulse(false, DVec3::ZERO, |_| 0.002),
            DVec3::ZERO
        );
    }

    #[test]
    fn only_fall_breaking_fluids_count_when_merely_passed_through() {
        let mut lava = EntityFluidContact::default();
        lava.mark_touched_while_moving(&vanilla_fluids::LAVA);
        assert!((lava.fall_distance_multiplier() - 1.0).abs() < f32::EPSILON);

        let mut water = EntityFluidContact::default();
        water.mark_touched_while_moving(&vanilla_fluids::WATER);
        assert!(water.fall_distance_multiplier().abs() < f32::EPSILON);

        let in_lava = EntityFluidContact::from_parts(0.0, 0.5, false, false);
        assert!((in_lava.fall_distance_multiplier() - 0.5).abs() < f32::EPSILON);
    }
}
