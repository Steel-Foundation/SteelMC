//! Fluid behavior trait and related types.
//! Fluids like `WaterFluid` and `LavaFluid` implement this trait to inherit behavior.
use std::sync::Arc;

use glam::DVec3;

use steel_registry::blocks::properties::Direction;
use steel_registry::fluid::{FluidRef, FluidState};
use steel_registry::items::ItemRef;
use steel_registry::sound_event::SoundEventRef;
use steel_utils::{BlockPos, BlockStateId};

use crate::entity::{Entity, InsideBlockEffectCollector};
use crate::world::World;

/// Trait for fluid behavior implementations.
/// Conceptual equivalent of Minecraft's `Fluid` class.
pub trait FluidBehavior: Send + Sync {
    /// Gets the fluid type for this behavior.
    fn fluid_type(&self) -> FluidRef;

    /// Creates the block state that holds `fluid_state` on its own.
    fn create_legacy_block(&self, fluid_state: FluidState) -> BlockStateId;

    /// The filled bucket of this fluid, or air if it has none.
    fn bucket(&self) -> ItemRef;

    /// Checks if this fluid is the same type as another fluid ref.
    ///
    /// Used to determine if fluids can flow into each other.
    fn is_same(&self, other: FluidRef) -> bool {
        self.fluid_type() == other
    }

    /// Gets the number of ticks between fluid updates.
    fn tick_delay(&self, world: &Arc<World>) -> i32;
    /// Gets the amount of fluid level drop per horizontal block.
    /// Takes `world` because some fluids (lava) differ by dimension.
    fn drop_off(&self, world: &Arc<World>) -> u8;
    /// Gets the slope-search distance for horizontal spread.
    /// Takes `world` because some fluids (lava) differ by dimension.
    fn slope_find_distance(&self, world: &Arc<World>) -> u8;

    /// Called every tick for fluid blocks.
    ///
    /// The block and fluid states are the live states validated by the tick caller.
    fn tick(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        block_state: BlockStateId,
        fluid_state: FluidState,
    );
    /// Called to calculate fluid spreading each tick.
    fn spread(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        block_state: BlockStateId,
        fluid_state: FluidState,
    );

    /// Checks if this fluid can be replaced by another fluid.
    /// This is used to determine if a fluid can flow into a block occupied by another fluid.
    fn can_be_replaced_with(
        &self,
        fluid_state: FluidState,
        world: &Arc<World>,
        pos: BlockPos,
        other_fluid: FluidState,
        direction: Direction,
    ) -> bool;

    /// Called before a block is destroyed by this fluid.
    fn before_destroying_block(
        &self,
        _world: &Arc<World>,
        _pos: BlockPos,
        _replaced: BlockStateId,
    ) {
        // default: do nothing
    }

    /// Checks if this fluid can convert to a source block at the given position.
    fn can_convert_to_source(&self, _world: &Arc<World>) -> bool {
        false
    }

    /// Called when an entity is inside this fluid.
    #[expect(
        unused_variables,
        reason = "default trait implementation ignores all params"
    )]
    fn entity_inside(
        &self,
        world: &Arc<World>,
        pos: BlockPos,
        entity: &dyn Entity,
        effect_collector: &mut InsideBlockEffectCollector,
    ) {
    }

    /// How strongly this fluid's current pushes entities.
    fn entity_flow_scale(&self, _world: &Arc<World>) -> f64 {
        0.0
    }

    /// Gets the explosion resistance of this fluid.
    fn explosion_resistance(&self) -> f32 {
        0.0
    }

    /// The sound of picking this fluid up with a bucket.
    fn pickup_sound(&self) -> Option<SoundEventRef> {
        None
    }

    /// Called on random tick for this fluid's block.
    /// Used for lava fire spread.
    #[expect(
        unused_variables,
        reason = "default trait implementation ignores all params"
    )]
    fn random_tick(&self, world: &Arc<World>, pos: BlockPos) {}

    /// Returns the tick delay to use when scheduling a newly-spread block,
    /// taking into account the old and new fluid states.
    #[expect(
        unused_variables,
        reason = "default implementation only uses world and tick_delay; old/new states are available for overrides"
    )]
    fn get_spread_delay(
        &self,
        world: &Arc<World>,
        _pos: BlockPos,
        old_state: FluidState,
        new_state: FluidState,
    ) -> i32 {
        self.tick_delay(world)
    }

    /// Returns this fluid state's flow vector at a position.
    #[expect(
        unused_variables,
        reason = "default implementation is used by empty/non-flowing fluids"
    )]
    fn get_flow(&self, world: &Arc<World>, pos: BlockPos, fluid_state: FluidState) -> DVec3 {
        DVec3::ZERO
    }
}
