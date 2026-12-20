use std::sync::Arc;

use steel_macros::block_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::particle_type::{ParticleData, TrailParticleOption};
use steel_registry::sound_event::SoundEventRef;
use steel_registry::vanilla_block_tags::BlockTag;
use steel_registry::{
    sound_events, vanilla_blocks, vanilla_environment_attributes, vanilla_game_events,
    vanilla_particle_types,
};
use steel_utils::types::UpdateFlags;
use steel_utils::{BlockPos, BlockStateId, ChunkPos, RgbColor};

use super::{BlockRef, default_surviving_state, survives_on_tag};
use crate::behavior::block::BlockBehavior;
use crate::behavior::context::BlockPlaceContext;
use crate::world::game_event::GameEventContext;
use crate::world::{LevelReader, World};

/// Vanilla search extents around a transforming eyeblossom.
const XZ_RANGE: i32 = 3;
const Y_RANGE: i32 = 2;

/// Packed RGB particle colors of the open and closed blossom, as vanilla's
/// `EyeblossomBlock.Type` constants.
const OPEN_PARTICLE_COLOR: i32 = 16_545_810;
const CLOSED_PARTICLE_COLOR: i32 = 6_250_335;

/// Scheduled tick delay range, in ticks per block of distance to the
/// transforming blossom.
const MIN_RESCHEDULE_DELAY_PER_BLOCK: f64 = 5.0;
const MAX_RESCHEDULE_DELAY_PER_BLOCK: f64 = 10.0;

#[derive(Clone, Copy)]
/// Vanilla open/closed eyeblossom type from `classes.json`.
pub enum EyeblossomType {
    /// Emits open-eyeblossom effects and transforms closed at daytime.
    Open,
    /// Emits closed-eyeblossom effects and transforms open at nighttime.
    Closed,
}

impl EyeblossomType {
    const fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }

    const fn transform(self) -> Self {
        match self {
            Self::Open => Self::Closed,
            Self::Closed => Self::Open,
        }
    }

    fn state(self) -> BlockStateId {
        match self {
            Self::Open => vanilla_blocks::OPEN_EYEBLOSSOM.default_state(),
            Self::Closed => vanilla_blocks::CLOSED_EYEBLOSSOM.default_state(),
        }
    }

    const fn particle_color(self) -> i32 {
        match self {
            Self::Open => OPEN_PARTICLE_COLOR,
            Self::Closed => CLOSED_PARTICLE_COLOR,
        }
    }

    const fn long_switch_sound(self) -> SoundEventRef {
        match self {
            Self::Open => &sound_events::BLOCK_EYEBLOSSOM_OPEN_LONG,
            Self::Closed => &sound_events::BLOCK_EYEBLOSSOM_CLOSE_LONG,
        }
    }

    const fn short_switch_sound(self) -> SoundEventRef {
        match self {
            Self::Open => &sound_events::BLOCK_EYEBLOSSOM_OPEN,
            Self::Closed => &sound_events::BLOCK_EYEBLOSSOM_CLOSE,
        }
    }
}

/// Vanilla `EyeblossomBlock` survival and day/night transform.
#[block_behavior]
pub struct EyeblossomBlock {
    block: BlockRef,
    #[json_arg(r#enum = "EyeblossomType", json = "type")]
    eyeblossom_type: EyeblossomType,
}

impl EyeblossomBlock {
    /// Creates a new eyeblossom behavior.
    #[must_use]
    pub const fn new(block: BlockRef, eyeblossom_type: EyeblossomType) -> Self {
        Self {
            block,
            eyeblossom_type,
        }
    }

    /// Switches to the type the environment asks for, rescheduling nearby
    /// blossoms of the old state. Returns whether it switched.
    fn try_changing_state(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) -> bool {
        let should_be_open = world
            .environment_attributes()
            .get_value(&vanilla_environment_attributes::EYEBLOSSOM_OPEN, pos)
            .to_boolean(self.eyeblossom_type.is_open());
        if should_be_open == self.eyeblossom_type.is_open() {
            return false;
        }

        let new_type = self.eyeblossom_type.transform();
        world.set_block(pos, new_type.state(), UpdateFlags::UPDATE_ALL);
        world.game_event(
            &vanilla_game_events::BLOCK_CHANGE,
            pos,
            &GameEventContext::new(None, Some(state)),
        );
        new_type.spawn_transform_particle(world, pos);

        let min = pos.offset(-XZ_RANGE, -Y_RANGE, -XZ_RANGE);
        let max = pos.offset(XZ_RANGE, Y_RANGE, XZ_RANGE);
        for x in min.x()..=max.x() {
            for y in min.y()..=max.y() {
                for z in min.z()..=max.z() {
                    let nearby_pos = BlockPos::new(x, y, z);
                    if !world.has_full_chunk(ChunkPos::from_block_pos(nearby_pos))
                        || world.get_block_state(nearby_pos) != state
                    {
                        continue;
                    }
                    let dx = f64::from(pos.x() - x);
                    let dy = f64::from(pos.y() - y);
                    let dz = f64::from(pos.z() - z);
                    let distance = (dx * dx + dy * dy + dz * dz).sqrt();
                    let min_delay = (distance * MIN_RESCHEDULE_DELAY_PER_BLOCK) as i32;
                    let max_delay = (distance * MAX_RESCHEDULE_DELAY_PER_BLOCK) as i32;
                    let delay = rand::random_range(min_delay..=max_delay);
                    world.schedule_block_tick_default(nearby_pos, state.get_block(), delay);
                }
            }
        }
        true
    }
}

impl EyeblossomType {
    /// Vanilla `Type.spawnTransformParticle`, a server-sent trail particle.
    fn spawn_transform_particle(self, world: &Arc<World>, pos: BlockPos) {
        let start = pos.get_center();
        let lifetime = 0.5 + rand::random::<f64>();
        let velocity = glam::DVec3::new(
            rand::random::<f64>() - 0.5,
            rand::random::<f64>() + 1.0,
            rand::random::<f64>() - 0.5,
        );
        let target = start + velocity * lifetime;
        let particle = ParticleData::new(
            &vanilla_particle_types::TRAIL,
            TrailParticleOption::new(
                target,
                RgbColor::new(self.particle_color()),
                (20.0 * lifetime) as i32,
            ),
        );
        world.send_particles(particle, start, 1, glam::DVec3::ZERO, 0.0);
    }
}

impl BlockBehavior for EyeblossomBlock {
    fn can_survive(&self, _state: BlockStateId, world: &dyn LevelReader, pos: BlockPos) -> bool {
        survives_on_tag(world, pos, BlockTag::SUPPORTS_VEGETATION)
    }

    fn get_state_for_placement(&self, context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        default_surviving_state(self.block, self, context)
    }

    fn random_tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        if self.try_changing_state(state, world, pos) {
            world.play_sound(
                self.eyeblossom_type.transform().long_switch_sound(),
                SoundSource::Blocks,
                pos,
                1.0,
                1.0,
                None,
            );
        }
    }

    fn tick(&self, state: BlockStateId, world: &Arc<World>, pos: BlockPos) {
        if self.try_changing_state(state, world, pos) {
            world.play_sound(
                self.eyeblossom_type.transform().short_switch_sound(),
                SoundSource::Blocks,
                pos,
                1.0,
                1.0,
                None,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, vanilla_blocks};
    use steel_utils::BlockPos;

    use super::*;
    use crate::test_support::TestLevel;

    fn level_with_support(support: BlockRef) -> TestLevel {
        TestLevel::default().with_block(BlockPos::new(0, 63, 0), support.default_state())
    }

    #[test]
    fn eyeblossom_requires_vegetation_support() {
        init_vanilla_registry();
        let behavior =
            EyeblossomBlock::new(&vanilla_blocks::CLOSED_EYEBLOSSOM, EyeblossomType::Closed);
        let pos = BlockPos::new(0, 64, 0);
        let state = vanilla_blocks::CLOSED_EYEBLOSSOM.default_state();

        assert!(behavior.can_survive(state, &level_with_support(&vanilla_blocks::DIRT), pos));
        assert!(!behavior.can_survive(state, &level_with_support(&vanilla_blocks::AIR), pos));
    }
}
