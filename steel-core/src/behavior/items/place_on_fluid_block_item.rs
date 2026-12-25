use steel_macros::item_behavior;
use steel_registry::blocks::BlockRef;
use steel_registry::stat::vanilla_stat_types;

use crate::behavior::item_utils::get_player_pov_hit_result;
use crate::behavior::{BlockItem, InteractionResult, ItemBehavior, UseItemContext, UseOnContext};
use crate::world::ClipFluid;

/// Block item placed on top of a fluid source, such as lily pads and frogspawn.
#[item_behavior]
pub struct PlaceOnFluidBlockItem {
    /// The block this item places.
    #[json_arg(vanilla_blocks, json = "block")]
    pub base: BlockItem,
}

impl PlaceOnFluidBlockItem {
    /// New block item behavior
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self {
            base: BlockItem::new(block),
        }
    }
}

impl ItemBehavior for PlaceOnFluidBlockItem {
    fn use_on(&self, _context: &mut UseOnContext) -> InteractionResult {
        InteractionResult::Pass
    }
    fn use_item(&self, context: &mut UseItemContext) -> InteractionResult {
        let mut hit_result =
            get_player_pov_hit_result(context.world, context.player, ClipFluid::SourceOnly);
        if hit_result.miss {
            return self.base.use_item(context);
        }

        // Placing the last item empties the stack, so remember what was used.
        let item = context.inv.with_item(|stack| stack.item());
        let place_at = hit_result.block_pos.above();
        hit_result.block_pos = place_at;
        let result = self.base.use_on(&mut UseOnContext {
            player: context.player,
            hand: context.hand,
            hit_result,
            world: context.world,
            inv: context.inv.clone(),
        });

        let max_y = context.world.get_max_y();
        if result.should_apply_item_use_side_effects() {
            context
                .player
                .award_stat(&vanilla_stat_types::ITEM_USED, item);
        } else if matches!(result, InteractionResult::Fail) && place_at.y() > max_y {
            context.player.send_build_limit_too_high_message(max_y);
        }

        result
    }
}
