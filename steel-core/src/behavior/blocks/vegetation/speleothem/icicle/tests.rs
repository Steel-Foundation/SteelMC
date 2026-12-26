use steel_registry::item_stack::ItemStack;
use steel_registry::{vanilla_blocks, vanilla_items};
use steel_utils::types::UpdateFlags;

use super::*;
use crate::behavior::blocks::vegetation::speleothem::VERTICAL_DIRECTION;
use crate::behavior::{BLOCK_BEHAVIORS, BlockItem, InteractionResult};
use crate::bootstrap::init_globals;
use crate::test_support::{fresh_loaded_test_world, tick_test_world};

#[test]
fn attached_icicle_survives_heat_and_falls_after_support_loss() {
    init_globals();
    let fixture = fresh_loaded_test_world("icicle_attachment");
    let world = &fixture.world;
    let base = BlockPos::new(8, 70, 8);
    let tip = base.below();
    let support = base.above();
    let block = &vanilla_blocks::ICICLE;
    let ice = vanilla_blocks::PACKED_ICE.default_state();
    let item = BlockItem::new(block);
    assert!(world.set_block(support, ice, UpdateFlags::UPDATE_NONE));

    for (pos, attached) in [(base, true), (tip, false)] {
        let mut stack = ItemStack::new(&vanilla_items::ICICLE);
        let context =
            BlockPlaceContext::directional(world, pos, Direction::Up, &mut stack, Direction::Down);
        assert_eq!(item.place(context), InteractionResult::Success);
        assert_eq!(world.get_block_state(pos).get_value(ATTACHED), attached);
    }

    let magma = vanilla_blocks::MAGMA_BLOCK.default_state();
    assert!(world.set_block(tip.below(), magma, UpdateFlags::UPDATE_NONE));
    let behavior = BLOCK_BEHAVIORS.get_behavior(block);
    behavior.random_tick(world.get_block_state(base), world, base);
    behavior.random_tick(world.get_block_state(tip), world, tip);
    assert_eq!(world.get_block_state(base).get_block(), block);
    assert!(world.get_block_state(tip).is_air());

    let air = vanilla_blocks::AIR.default_state();
    assert!(world.set_block(support, air, UpdateFlags::UPDATE_ALL));
    tick_test_world(world, 1, true);
    assert_eq!(world.get_block_state(base).get_block(), block);
    tick_test_world(world, 2, true);
    assert!(world.get_block_state(base).is_air());
}

#[test]
fn natural_icicle_growth_stops_at_five_segments() {
    init_globals();
    let fixture = fresh_loaded_test_world("icicle_growth");
    let world = &fixture.world;
    let root = BlockPos::new(8, 71, 8);
    let block = &vanilla_blocks::ICICLE;
    let behavior = IcicleBlock::new(block);
    let ice = vanilla_blocks::PACKED_ICE.default_state();
    let tip = block
        .default_state()
        .set_value(VERTICAL_DIRECTION, Direction::Down);
    assert!(world.set_block(root.above(), ice, UpdateFlags::UPDATE_NONE));
    assert!(world.set_block(root, tip, UpdateFlags::UPDATE_NONE));

    let mut random = rand::rng();
    for _ in 0..5 {
        behavior
            .speleothem
            .grow_stalactite_or_stalagmite_if_possible(
                world.get_block_state(root),
                world,
                root,
                &mut random,
            );
    }

    assert_eq!(world.get_block_state(root.below_n(4)), tip);
    assert!(world.get_block_state(root.below_n(5)).is_air());
}
