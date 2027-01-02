use glam::DVec3;

use steel_registry::{init_vanilla_registry, item_stack::ItemStack, vanilla_items};
use steel_utils::random::{Random, legacy_random::LegacyRandom};

use super::{vanilla::fixtures, *};
use crate::{bootstrap::init_globals, test_support::fresh_test_world};

#[test]
fn missing_origin_preserves_the_stack_and_rng() {
    init_vanilla_registry();
    let mut tables = LootTableBehaviorRegistry::new();
    fixtures::register(&mut tables);
    for table in [
        &fixtures::EXPLORATION_DIRECT_DESTINATION,
        &fixtures::EXPLORATION_DESTINATION_LIST,
        &fixtures::EXPLORATION_EMPTY_DESTINATION_LIST,
    ] {
        let mut random = LegacyRandom::from_seed(17);
        let mut untouched = LegacyRandom::from_seed(17);
        let mut context = LootContext::new(&mut random);
        context.tables = Some(&tables);
        let items = table
            .get_random_items(&mut context)
            .expect("map without origin");
        assert_eq!(items, [ItemStack::new(&vanilla_items::MAP)]);
        assert_eq!(random.next_i64(), untouched.next_i64());
    }
}

#[test]
fn a_world_without_structures_discards_the_exploration_map_without_extra_rng() {
    init_globals();
    let fixture = fresh_test_world("exploration_without_structures");
    let table = &vanilla_loot_tables::CHESTS_SHIPWRECK_MAP;
    for seed in 0..16 {
        let mut without_origin = LegacyRandom::from_seed(seed);
        let expected = table
            .get_random_items(&mut LootContext::new(&mut without_origin))
            .expect("missing origin skips lookup");
        let mut without_structures = LegacyRandom::from_seed(seed);
        let mut context = LootContext::new(&mut without_structures)
            .with_world(&fixture.world)
            .with_origin(DVec3::ZERO);
        let actual = table
            .get_random_items(&mut context)
            .expect("empty generator has no targets");
        assert_eq!(actual, expected);
        assert!(
            actual
                .iter()
                .all(|item| !item.is(&vanilla_items::BURIED_TREASURE_MAP))
        );
        assert_eq!(without_origin.next_i64(), without_structures.next_i64());
    }
}
