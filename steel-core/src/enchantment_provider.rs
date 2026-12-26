use steel_registry::enchantment::EnchantmentRef;
use steel_registry::item_stack::ItemStack;
use steel_registry::vanilla_enchantments;

const MIN_ENCHANTMENT_LEVEL: u32 = 1;
const ENDERMAN_LOOT_SILK_TOUCH_LEVEL: u32 = 1;

/// Applies one enchantment at a fixed level.
pub(crate) struct SingleEnchantmentProvider {
    enchantment: EnchantmentRef,
    level: u32,
}

impl SingleEnchantmentProvider {
    const fn new(enchantment: EnchantmentRef, level: u32) -> Self {
        Self { enchantment, level }
    }

    pub(crate) fn enchant(&self, item: &mut ItemStack) {
        let level = self
            .level
            .clamp(MIN_ENCHANTMENT_LEVEL, self.enchantment.max_level);
        item.upgrade_enchantment(self.enchantment.key.clone(), level);
    }
}

/// Silk Touch I applied to blocks dropped by an enderman.
pub(crate) static ENDERMAN_LOOT_DROP: SingleEnchantmentProvider = SingleEnchantmentProvider::new(
    &vanilla_enchantments::SILK_TOUCH,
    ENDERMAN_LOOT_SILK_TOUCH_LEVEL,
);
