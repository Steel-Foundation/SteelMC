use steel_registry::{
    data_components::{
        components::ItemEnchantments,
        vanilla_components::{ADDITIONAL_TRADE_COST, STORED_ENCHANTMENTS},
    },
    vanilla_enchantments, vanilla_items,
};
use steel_utils::random::Random;

use super::{LootContext, fixtures, random, tables};

// Item results and next RNG values were checked against Minecraft 26.3's Java implementation.
const SEED: u64 = 12_345;

#[test]
fn enchant_randomly_matches_vanilla_selection_and_rng() {
    let tables = tables();
    for (allow_trade_cost, trade_cost, sharpness, next_random) in [
        (false, None, 2, -3_078_921_119_283_744_887),
        (true, Some(15), 4, 694_943_615_613_659_775),
    ] {
        let mut rng = random(SEED);
        let mut context = LootContext::new(&mut rng);
        context.tables = Some(&tables);
        context.additional_cost_component_allowed = allow_trade_cost;
        let items = fixtures::ENCHANT_RANDOMLY
            .get_random_items(&mut context)
            .expect("randomly enchanted loot");
        let [book, axe, sword, plain_book] = items.as_slice() else {
            panic!("expected one stack per pool");
        };

        assert!(book.is(&vanilla_items::ENCHANTED_BOOK));
        assert_eq!(book.count(), 1);
        assert_eq!(book.get(ADDITIONAL_TRADE_COST).copied(), trade_cost);
        let stored = book.get(STORED_ENCHANTMENTS).expect("stored enchantments");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored.get_level(&vanilla_enchantments::MENDING.key), 1);

        let axe_enchantments = axe.get_enchantments().expect("axe enchantments");
        assert_eq!(axe_enchantments.len(), 1);
        assert_eq!(
            axe_enchantments.get_level(&vanilla_enchantments::SHARPNESS.key),
            sharpness
        );
        assert_eq!(
            sword.get_enchantment_level(&vanilla_enchantments::AQUA_AFFINITY.key),
            1
        );
        assert!(plain_book.is(&vanilla_items::BOOK));
        assert_eq!(rng.next_i64(), next_random);
    }
}

#[test]
fn enchant_with_levels_matches_vanilla_weighted_roll_and_rng() {
    let tables = tables();
    let mut rng = random(SEED);
    let mut context = LootContext::new(&mut rng);
    context.tables = Some(&tables);
    context.additional_cost_component_allowed = true;
    let items = fixtures::ENCHANT_WITH_LEVELS
        .get_random_items(&mut context)
        .expect("level-based enchanted loot");
    let [book, book_without_options] = items.as_slice() else {
        panic!("expected one stack per pool");
    };

    let stored = book.get(STORED_ENCHANTMENTS).expect("stored enchantments");
    let expected = [
        (&vanilla_enchantments::BLAST_PROTECTION, 4),
        (&vanilla_enchantments::DEPTH_STRIDER, 3),
        (&vanilla_enchantments::EFFICIENCY, 4),
    ];
    assert_eq!(stored.len(), expected.len());
    for (enchantment, level) in expected {
        assert_eq!(stored.get_level(&enchantment.key), level);
    }
    assert_eq!(book.get(ADDITIONAL_TRADE_COST).copied(), Some(30));
    assert!(book_without_options.is(&vanilla_items::ENCHANTED_BOOK));
    assert_eq!(book_without_options.count(), 1);
    assert!(
        book_without_options
            .get(STORED_ENCHANTMENTS)
            .is_some_and(ItemEnchantments::is_empty)
    );
    assert_eq!(rng.next_i64(), 2_132_282_762_986_792_902);
}
