use steel_registry::blocks::properties::SpeleothemThickness;

use super::*;
use crate::bootstrap::init_globals;
use crate::test_support::{advance_test_game_time_to, fresh_loaded_test_world};

const TIP_POS: BlockPos = BlockPos::new(8, 64, 8);
const DRIP_ARRIVAL_TICK: u32 = 51;

fn drip(world: &Arc<World>, source: BlockStateId, roll: f32) {
    let block = &vanilla_blocks::POINTED_DRIPSTONE;
    let tip = block
        .default_state()
        .set_value(VERTICAL_DIRECTION, Direction::Down)
        .set_value(
            &BlockStateProperties::SPELEOTHEM_THICKNESS,
            SpeleothemThickness::Tip,
        );
    for (pos, state) in [
        (TIP_POS, tip),
        (
            TIP_POS.above(),
            vanilla_blocks::DRIPSTONE_BLOCK.default_state(),
        ),
        (TIP_POS.above_n(2), source),
    ] {
        assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));
    }
    PointedDripstoneBlock::new(block)
        .speleothem
        .maybe_transfer_fluid(tip, world, TIP_POS, roll);
}

#[test]
fn stalactite_drip_converts_mud_to_clay() {
    init_globals();
    let fixture = fresh_loaded_test_world("mud_to_clay");
    let world = &fixture.world;
    drip(world, vanilla_blocks::MUD.default_state(), 0.0);
    assert_eq!(
        world.get_block_state(TIP_POS.above_n(2)).get_block(),
        &vanilla_blocks::CLAY
    );
}

#[test]
fn stalactite_drips_fill_eligible_cauldrons() {
    init_globals();
    let water = vanilla_blocks::WATER.default_state();
    let lava = vanilla_blocks::LAVA.default_state();
    let empty = vanilla_blocks::CAULDRON.default_state();
    let lava_cauldron = vanilla_blocks::LAVA_CAULDRON.default_state();
    let water_cauldron = |level| {
        vanilla_blocks::WATER_CAULDRON
            .default_state()
            .set_value(LEVEL_CAULDRON, level)
    };
    let single = water_cauldron(1);
    let full = water_cauldron(LEVEL_CAULDRON.max);
    let water_miss = WATER_TRANSFER_PROBABILITY_PER_RANDOM_TICK + 0.01;
    let lava_miss = LAVA_TRANSFER_PROBABILITY_PER_RANDOM_TICK + 0.01;

    for (case, source, before, roll, after) in [
        ("empty_under_water", water, empty, 0.0, single),
        (
            "water_level_increases",
            water,
            single,
            0.0,
            water_cauldron(2),
        ),
        ("full_under_water", water, full, 0.0, full),
        ("empty_under_lava", lava, empty, 0.0, lava_cauldron),
        ("full_under_lava", lava, lava_cauldron, 0.0, lava_cauldron),
        ("water_roll_misses", water, empty, water_miss, empty),
        ("lava_roll_misses", lava, empty, lava_miss, empty),
    ] {
        let fixture = fresh_loaded_test_world(case);
        let world = &fixture.world;
        let pos = TIP_POS.below();
        assert!(world.set_block(pos, before, UpdateFlags::UPDATE_NONE));
        drip(world, source, roll);
        assert_eq!(
            world.has_scheduled_block_tick(pos, before.get_block()),
            before != after,
            "{case}"
        );
        advance_test_game_time_to(world, i64::from(DRIP_ARRIVAL_TICK));
        world
            .chunk_map
            .tick_game(world, u64::from(DRIP_ARRIVAL_TICK), 0, true);
        assert_eq!(world.get_block_state(pos), after, "{case}");
    }
}
