//! TNT block behavior and priming entry points.

use std::sync::Arc;

use text_components::TextComponent;

use steel_macros::block_behavior;
use steel_protocol::packets::game::SoundSource;
use steel_registry::blocks::BlockRef;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::BlockStateProperties;
use steel_registry::stat::vanilla_stat_types;
use steel_registry::vanilla_game_rules::TNT_EXPLODES;
use steel_registry::{
    sound_events, vanilla_blocks, vanilla_entities, vanilla_game_events, vanilla_items,
};
use steel_utils::types::{GameType, InteractionHand, UpdateFlags};
use steel_utils::{BlockPos, BlockStateId, translations};

use crate::behavior::items::{FireChargeItem, FlintAndSteelItem};
use crate::behavior::{
    BlockBehavior, BlockHitResult, BlockPlaceContext, InteractionResult, InventoryAccess,
};
use crate::entity::EntityCast;
use crate::entity::Living;
use crate::entity::projectile::Projectile;
use crate::entity::{Entity, EntityMethods as _, entities::PrimedTntEntity, next_entity_id};
use crate::player::Player;
use crate::player::game_mode::can_break;
use crate::world::game_event::GameEventContext;
use crate::world::{ClipHitResult, Explosion, SignalGetter as _, World};

/// Vanilla TNT block behavior.
#[block_behavior]
pub struct TntBlock {
    block: BlockRef,
}

impl TntBlock {
    /// Creates TNT block behavior.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    fn primed_entity(
        world: &Arc<World>,
        pos: BlockPos,
        owner: Option<&dyn Entity>,
    ) -> Arc<PrimedTntEntity> {
        PrimedTntEntity::primed(
            &vanilla_entities::TNT,
            next_entity_id(),
            pos.get_bottom_center(),
            world,
            owner,
        )
    }

    /// Primes TNT at `pos` without a source, returning whether a primed entity was added.
    ///
    /// This is crate-visible so shared fire burn ticking can call the same entry point when that
    /// foundation is implemented.
    pub(crate) fn prime(world: &Arc<World>, pos: BlockPos) -> bool {
        Self::prime_with_source(world, pos, None, || false)
    }

    /// Primes TNT for `owner`. An Adventure-mode player also needs `can_break_in_adventure`,
    /// which checks the igniting stack's `can_break` predicate.
    fn prime_with_source(
        world: &Arc<World>,
        pos: BlockPos,
        owner: Option<&dyn Entity>,
        can_break_in_adventure: impl FnOnce() -> bool,
    ) -> bool {
        if !world.get_game_rule(&TNT_EXPLODES) {
            return false;
        }
        if owner
            .and_then(EntityCast::cast::<Player>)
            .is_some_and(|player| player.game_mode() == GameType::Adventure)
            && !can_break_in_adventure()
        {
            return false;
        }

        let entity = Self::primed_entity(world, pos, owner);
        let position = entity.position();
        if let Err(error) = world.try_add_entity(entity) {
            log::debug!("failed to add primed TNT: {error}");
            return false;
        }
        world.play_sound_at(
            &sound_events::ENTITY_TNT_PRIMED,
            SoundSource::Blocks,
            position,
            1.0,
            1.0,
            None,
        );
        world.game_event(
            &vanilla_game_events::PRIME_FUSE,
            pos,
            &GameEventContext::new(owner, None),
        );
        true
    }

    fn send_disabled_message(player: &Player) {
        player.send_overlay_message(&TextComponent::translated(
            translations::BLOCK_MINECRAFT_TNT_DISABLED.msg(),
        ));
    }
}

impl BlockBehavior for TntBlock {
    fn get_state_for_placement(&self, _context: &BlockPlaceContext<'_>) -> Option<BlockStateId> {
        Some(self.block.default_state())
    }

    fn on_place(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        old_state: BlockStateId,
        _moved_by_piston: bool,
    ) {
        if old_state.get_block() != state.get_block()
            && world.has_neighbor_signal(pos)
            && Self::prime(world, pos)
        {
            world.remove_block(pos, false);
        }
    }

    fn handle_neighbor_changed(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        _source_block: BlockRef,
        _moved_by_piston: bool,
    ) {
        if world.has_neighbor_signal(pos) && Self::prime(world, pos) {
            world.remove_block(pos, false);
        }
    }

    fn player_will_destroy(
        &self,
        state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
    ) -> BlockStateId {
        if !player.has_infinite_materials() && state.get_value(&BlockStateProperties::UNSTABLE) {
            Self::prime(world, pos);
        }
        state
    }

    fn was_exploded(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        explosion: &dyn Explosion,
    ) {
        if !world.get_game_rule(&TNT_EXPLODES) {
            return;
        }

        let entity = Self::primed_entity(world, pos, explosion.indirect_source_entity());
        entity.set_fuse(PrimedTntEntity::random_short_fuse(entity.fuse()));
        if let Err(error) = world.try_add_entity(entity) {
            log::debug!("failed to add primed TNT: {error}");
        }
    }

    fn use_item_on(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        pos: BlockPos,
        player: &Player,
        _hand: InteractionHand,
        _hit_result: &BlockHitResult,
        inv: &mut InventoryAccess,
    ) -> InteractionResult {
        let (is_flint_and_steel, is_fire_charge) = inv.with_item(|item| {
            (
                item.is(&vanilla_items::FLINT_AND_STEEL),
                item.is(&vanilla_items::FIRE_CHARGE),
            )
        });
        if !is_flint_and_steel && !is_fire_charge {
            return InteractionResult::TryEmptyHandInteraction;
        }

        if !Self::prime_with_source(world, pos, Some(player), || {
            inv.with_item(|item| can_break(item, world, pos))
        }) {
            if !world.get_game_rule(&TNT_EXPLODES) {
                Self::send_disabled_message(player);
                return InteractionResult::Pass;
            }
            return InteractionResult::Success;
        }

        world.set_block(
            pos,
            vanilla_blocks::AIR.default_state(),
            UpdateFlags::UPDATE_ALL_IMMEDIATE,
        );
        if is_flint_and_steel {
            FlintAndSteelItem::play_sound(world, pos, player.sound_source());
        } else {
            FireChargeItem::play_sound(world, pos);
        }
        let has_infinite_materials = player.has_infinite_materials();
        let used_item = inv.with_item(|item| {
            let used_item = item.item();
            if is_flint_and_steel {
                item.hurt_and_break(1, has_infinite_materials);
            } else {
                item.consume_one(has_infinite_materials);
            }
            used_item
        });
        player.award_stat(&vanilla_stat_types::ITEM_USED, used_item);
        InteractionResult::Success
    }

    fn on_projectile_hit(
        &self,
        _state: BlockStateId,
        world: &Arc<World>,
        hit: &ClipHitResult,
        projectile: &Projectile<'_>,
    ) {
        if !projectile.is_on_fire() || !projectile.may_interact(world, hit.block_pos) {
            return;
        }

        let owner = projectile.owner();
        let living_owner = owner
            .as_deref()
            .filter(|owner| owner.is_type::<Living<'_>>());
        if Self::prime_with_source(world, hit.block_pos, living_owner, || {
            projectile.can_break_block(world, hit.block_pos)
        }) {
            world.remove_block(hit.block_pos, false);
        }
    }

    fn drop_from_explosion(&self, _explosion: &dyn Explosion) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "tnt_block/tests.rs"]
mod tests;
