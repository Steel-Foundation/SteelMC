//! Acceleration shared by hurting projectiles.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_utils::locks::SyncMutex;
use steel_utils::nbt::NbtValueInput as _;
use steel_utils::{DowncastType, DowncastTypeKey};

use crate::entity::Entity;
use crate::entity::component::Component;

/// Acceleration restored when an attack deflects the projectile.
pub const INITIAL_ACCELERATION_POWER: f64 = 0.1;

const ACCELERATION_POWER_TAG: &str = "acceleration_power";
const DEFLECTION_SCALE: f64 = 0.5;

/// Runtime state of an accelerating projectile.
pub struct HurtingProjectileBase {
    acceleration_power: SyncMutex<f64>,
}

impl HurtingProjectileBase {
    /// Creates hurting-projectile state with the given acceleration power.
    #[must_use]
    pub const fn new(acceleration_power: f64) -> Self {
        Self {
            acceleration_power: SyncMutex::new(acceleration_power),
        }
    }

    /// Changes the stored acceleration after a deflection.
    pub(in crate::entity) fn on_deflection(&self, by_attack: bool) {
        let mut power = self.acceleration_power.lock();
        if by_attack {
            *power = INITIAL_ACCELERATION_POWER;
        } else {
            *power *= DEFLECTION_SCALE;
        }
    }

    /// Returns acceleration along the heading per tick.
    #[must_use]
    pub fn acceleration_power(&self) -> f64 {
        *self.acceleration_power.lock()
    }
}

impl Default for HurtingProjectileBase {
    fn default() -> Self {
        Self::new(INITIAL_ACCELERATION_POWER)
    }
}

// SAFETY: This key identifies Steel's hurting-projectile component.
unsafe impl DowncastType for HurtingProjectileBase {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel:entity_component/hurting_projectile");
}

impl Component for HurtingProjectileBase {
    fn save(&self, _: &dyn Entity, nbt: &mut NbtCompound) {
        nbt.insert(ACCELERATION_POWER_TAG, self.acceleration_power());
    }

    fn load(&self, _: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>) {
        *self.acceleration_power.lock() = nbt
            .double_value(ACCELERATION_POWER_TAG)
            .unwrap_or(INITIAL_ACCELERATION_POWER);
    }
}
