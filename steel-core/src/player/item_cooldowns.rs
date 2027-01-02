use rustc_hash::FxHashMap;

use steel_protocol::packets::game::CCooldown;
use steel_registry::data_components::vanilla_components::USE_COOLDOWN;
use steel_registry::item_stack::ItemStack;
use steel_utils::Identifier;

use super::Player;

#[derive(Clone, Copy)]
struct CooldownInstance {
    end_time: i32,
}

#[derive(Default)]
pub(super) struct ItemCooldowns {
    cooldowns: FxHashMap<Identifier, CooldownInstance>,
    tick_count: i32,
}

impl ItemCooldowns {
    #[must_use]
    pub(super) fn is_on_cooldown(&self, stack: &ItemStack) -> bool {
        let group = cooldown_group(stack);
        self.cooldowns
            .get(&group)
            .is_some_and(|cooldown| cooldown.end_time > self.tick_count)
    }

    pub(super) fn tick(&mut self) -> Vec<Identifier> {
        self.tick_count = self.tick_count.wrapping_add(1);
        let mut ended = Vec::new();
        self.cooldowns.retain(|group, cooldown| {
            if cooldown.end_time <= self.tick_count {
                ended.push(group.clone());
                false
            } else {
                true
            }
        });
        ended
    }

    pub(super) fn add_from_stack(&mut self, stack: &ItemStack) -> Option<(Identifier, i32)> {
        let cooldown = stack.get(USE_COOLDOWN)?;
        let duration = cooldown.ticks();
        if duration <= 0 {
            return None;
        }
        Some(self.add_cooldown(stack, duration))
    }

    pub(super) fn add_cooldown(&mut self, stack: &ItemStack, duration: i32) -> (Identifier, i32) {
        let group = cooldown_group(stack);
        self.cooldowns.insert(
            group.clone(),
            CooldownInstance {
                end_time: self.tick_count + duration,
            },
        );
        (group, duration)
    }
}

fn cooldown_group(stack: &ItemStack) -> Identifier {
    stack
        .get(USE_COOLDOWN)
        .and_then(|cooldown| cooldown.cooldown_group.clone())
        .unwrap_or_else(|| stack.item().key.clone())
}

impl Player {
    /// Returns whether the stack's vanilla cooldown group is currently active.
    pub fn is_item_on_cooldown(&self, stack: &ItemStack) -> bool {
        self.item_cooldowns.lock().is_on_cooldown(stack)
    }

    /// Starts the stack's vanilla `use_cooldown`, if it has one.
    pub fn apply_item_use_cooldown(&self, stack: &ItemStack) {
        let cooldown = self.item_cooldowns.lock().add_from_stack(stack);
        if let Some((cooldown_group, duration)) = cooldown {
            self.send_packet(CCooldown {
                cooldown_group,
                duration,
            });
        }
    }

    /// Puts the stack's cooldown group on cooldown for `duration` ticks.
    pub fn add_item_cooldown(&self, stack: &ItemStack, duration: i32) {
        let (cooldown_group, duration) = self.item_cooldowns.lock().add_cooldown(stack, duration);
        self.send_packet(CCooldown {
            cooldown_group,
            duration,
        });
    }

    pub(super) fn tick_item_cooldowns(&self) {
        let ended = self.item_cooldowns.lock().tick();
        for cooldown_group in ended {
            self.send_packet(CCooldown {
                cooldown_group,
                duration: 0,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::data_components::vanilla_components::{USE_COOLDOWN, UseCooldown};
    use steel_registry::item_stack::ItemStack;
    use steel_registry::{init_vanilla_registry, vanilla_items};

    use super::ItemCooldowns;

    #[test]
    fn cooldown_blocks_until_duration_ticks_pass() {
        init_vanilla_registry();

        let stack = ItemStack::with_count(&vanilla_items::ENDER_PEARL, 1);
        let mut cooldowns = ItemCooldowns::default();

        let Some((group, duration)) = cooldowns.add_from_stack(&stack) else {
            panic!("ender pearl should have a use cooldown");
        };

        assert_eq!(group, vanilla_items::ENDER_PEARL.key);
        assert_eq!(duration, 20);
        assert!(cooldowns.is_on_cooldown(&stack));

        for _ in 0..19 {
            assert_eq!(cooldowns.tick().len(), 0);
            assert!(cooldowns.is_on_cooldown(&stack));
        }

        assert_eq!(
            cooldowns.tick(),
            vec![vanilla_items::ENDER_PEARL.key.clone()]
        );
        assert!(!cooldowns.is_on_cooldown(&stack));
    }

    #[test]
    fn explicit_group_is_shared_between_items() {
        init_vanilla_registry();

        let group = steel_utils::Identifier::vanilla_static("test_group");
        let mut stack = ItemStack::with_count(&vanilla_items::ENDER_PEARL, 1);
        stack.set(USE_COOLDOWN, UseCooldown::new(0.5, Some(group.clone())));
        let mut other = ItemStack::with_count(&vanilla_items::CHORUS_FRUIT, 1);
        other.set(USE_COOLDOWN, UseCooldown::new(1.0, Some(group.clone())));
        let unrelated = ItemStack::with_count(&vanilla_items::WIND_CHARGE, 1);
        let mut cooldowns = ItemCooldowns::default();

        let Some((started_group, duration)) = cooldowns.add_from_stack(&stack) else {
            panic!("stack should have a use cooldown");
        };

        assert_eq!(started_group, group);
        assert_eq!(duration, 10);
        assert!(cooldowns.is_on_cooldown(&stack));
        assert!(cooldowns.is_on_cooldown(&other));
        assert!(!cooldowns.is_on_cooldown(&unrelated));
    }
}
