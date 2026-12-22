//! Vanilla item-steered vehicle helpers.

use std::f32::consts::PI;

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_math::trig;
use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;

use crate::entity::Entity;

const MIN_BOOST_TIME: i32 = 140;
const MAX_BOOST_TIME: i32 = 700;
const BOOST_FACTOR_SCALE: f32 = 1.15;
const STEERING_TAG: &str = "item_based_steering";

/// Runtime state for vanilla `ItemBasedSteering`.
#[derive(Debug, Default)]
pub struct ItemBasedSteering {
    boosting: bool,
    boost_time: i32,
}

impl ItemBasedSteering {
    /// Creates default item-based steering state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            boosting: false,
            boost_time: 0,
        }
    }

    /// Starts a boost if one isn't already active, returning a random total
    /// duration in ticks.
    pub fn boost(&mut self) -> Option<i32> {
        if self.boosting {
            return None;
        }

        self.boosting = true;
        self.boost_time = 0;
        Some(rand::random_range(MIN_BOOST_TIME..=MAX_BOOST_TIME))
    }

    /// Advances the active boost by one tick, ending it once past `boost_time_total`.
    /// Returns whether this tick ended it.
    pub const fn tick_boost(&mut self, boost_time_total: i32) -> bool {
        if !self.boosting {
            return false;
        }

        let previous_boost_time = self.boost_time;
        self.boost_time += 1;
        if previous_boost_time > boost_time_total {
            self.boosting = false;
        }
        !self.boosting
    }

    /// Returns the current speed multiplier while boosting, ramping via a
    /// sine curve over the boost duration; 1.0 when not boosting.
    #[must_use]
    pub fn boost_factor(&self, boost_time_total: i32) -> f32 {
        if !self.boosting || boost_time_total <= 0 {
            return 1.0;
        }

        let angle = (self.boost_time as f32 / boost_time_total as f32) * PI;
        1.0 + BOOST_FACTOR_SCALE * trig::sin(angle)
    }

    /// Returns whether a boost is currently active.
    #[must_use]
    pub const fn is_boosting(&self) -> bool {
        self.boosting
    }

    /// Returns ticks elapsed since the current boost started.
    #[must_use]
    pub const fn boost_time(&self) -> i32 {
        self.boost_time
    }
}

/// Entity behavior for vehicles that gain a temporary speed boost from an
/// item, such as a saddled pig steered with a carrot on a stick.
pub trait ItemSteerable: Entity {
    /// Returns the shared runtime steering state.
    fn item_based_steering(&self) -> &SyncMutex<ItemBasedSteering>;

    /// Returns the synced total boost duration in ticks for the currently active boost.
    fn boost_time_total(&self) -> i32;

    /// Sets the synced total boost duration in ticks for the currently active boost.
    fn set_boost_time_total(&self, boost_time_total: i32);

    /// Attempts to start an item-steering boost.
    fn boost(&self) -> bool {
        let boost_time_total = {
            let mut steering = self.item_based_steering().lock();
            steering.boost()
        };
        let Some(boost_time_total) = boost_time_total else {
            return false;
        };

        self.set_boost_time_total(boost_time_total);
        true
    }

    /// Advances the active item-steering boost.
    fn tick_boost(&self) {
        let boost_time_total = self.boost_time_total();
        let ended = self
            .item_based_steering()
            .lock()
            .tick_boost(boost_time_total);
        if ended {
            self.set_boost_time_total(0);
        }
    }

    /// Saves the boost so it continues after a reload.
    fn save_steering(&self, nbt: &mut NbtCompound) {
        let steering = self.item_based_steering().lock();
        let mut data = NbtCompound::new();
        data.insert("boosting", i8::from(steering.boosting));
        data.insert("boost_time", steering.boost_time);
        data.insert("boost_time_total", self.boost_time_total());
        nbt.insert(STEERING_TAG, data);
    }

    /// Restores the boost written by [`Self::save_steering`].
    fn load_steering(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let data = nbt.compound(STEERING_TAG);
        let int_value = |name| data.and_then(|data| data.int_value(name)).unwrap_or(0);
        let steering = ItemBasedSteering {
            boosting: int_value("boosting") != 0,
            boost_time: int_value("boost_time"),
        };
        self.set_boost_time_total(if steering.boosting {
            int_value("boost_time_total")
        } else {
            0
        });
        *self.item_based_steering().lock() = steering;
    }

    /// Returns the current speed multiplier while boosting; 1.0 when not boosting.
    fn boost_factor(&self) -> f32 {
        let boost_time_total = self.boost_time_total();
        self.item_based_steering()
            .lock()
            .boost_factor(boost_time_total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boost_starts_once_and_returns_vanilla_total_range() {
        let mut steering = ItemBasedSteering::new();

        let Some(total) = steering.boost() else {
            panic!("first boost should start");
        };

        assert!((MIN_BOOST_TIME..=MAX_BOOST_TIME).contains(&total));
        assert!(steering.is_boosting());
        assert_eq!(steering.boost_time(), 0);
        assert!(steering.boost().is_none());
    }

    #[test]
    fn boost_ends_two_ticks_after_its_total() {
        let mut steering = ItemBasedSteering::new();
        let total = 2;
        assert!(steering.boost().is_some());

        for _ in 0..=total {
            assert!(!steering.tick_boost(total));
            assert!(steering.is_boosting());
        }
        assert!(steering.tick_boost(total));
        assert!(!steering.is_boosting());
        assert!(!steering.tick_boost(total));
    }
}
