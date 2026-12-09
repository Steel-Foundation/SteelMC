use steel_registry::{
    data_components::vanilla_components::ADDITIONAL_TRADE_COST, enchantment::EnchantmentRef,
    item_stack::ItemStack, vanilla_items,
};
use steel_utils::random::Random;

use crate::enchantment_helper::{EnchantmentInstance, select_enchantment};

const BASE_ADDITIONAL_TRADE_COST: i32 = 2;
const ADDITIONAL_TRADE_COST_PER_LEVEL: i32 = 3;
const BASE_TRADE_COST_RANDOM_BOUND: i32 = 5;
const TRADE_COST_RANDOM_BOUND_PER_LEVEL: i32 = 10;

pub(super) fn enchant_randomly(
    random: &mut impl Random,
    item: &mut ItemStack,
    options: impl Iterator<Item = EnchantmentRef>,
    only_compatible: bool,
    include_additional_cost: bool,
) {
    let check_compatibility = only_compatible && !item.is(&vanilla_items::BOOK);
    let candidates: Vec<_> = options
        .filter(|enchantment| !check_compatibility || enchantment.can_enchant(item.item()))
        .collect();
    if candidates.is_empty() {
        log::warn!(
            "Couldn't find a compatible enchantment for {}",
            item.item().key
        );
        return;
    }

    let enchantment = candidates[random.next_i32_bounded(candidates.len() as i32) as usize];
    let max_level = enchantment.max_level as i32;
    let level = if max_level <= 1 {
        1
    } else {
        random.next_i32_between(1, max_level)
    };
    apply_enchantments(
        item,
        [EnchantmentInstance {
            enchantment,
            level: level as u32,
        }],
    );
    if include_additional_cost {
        let random_bound = BASE_TRADE_COST_RANDOM_BOUND + level * TRADE_COST_RANDOM_BOUND_PER_LEVEL;
        let cost = BASE_ADDITIONAL_TRADE_COST
            + random.next_i32_bounded(random_bound)
            + level * ADDITIONAL_TRADE_COST_PER_LEVEL;
        item.set(ADDITIONAL_TRADE_COST, cost);
    }
}

pub(super) fn enchant_with_levels(
    random: &mut impl Random,
    item: &mut ItemStack,
    levels: i32,
    options: impl Iterator<Item = EnchantmentRef>,
    include_additional_cost: bool,
) {
    let enchantments = select_enchantment(random, item, levels, options);
    apply_enchantments(item, enchantments);
    if include_additional_cost && !item.is_empty() && levels > 0 {
        item.set(ADDITIONAL_TRADE_COST, levels);
    }
}

fn apply_enchantments(
    item: &mut ItemStack,
    enchantments: impl IntoIterator<Item = EnchantmentInstance>,
) {
    if item.is(&vanilla_items::BOOK) {
        *item = ItemStack::new(&vanilla_items::ENCHANTED_BOOK);
    }
    if item.get_enchantments_for_crafting().is_some() {
        for EnchantmentInstance { enchantment, level } in enchantments {
            item.upgrade_enchantment(enchantment.key.clone(), level);
        }
    }
}
