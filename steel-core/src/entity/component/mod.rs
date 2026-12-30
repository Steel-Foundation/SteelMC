//! Shared traits for entity state and re-exports of component types.
//!
//! Each component implementation lives with the layer that uses it.
//!
//! Vanilla models entities as a deep class hierarchy (`Entity` → `LivingEntity`
//! → `Mob` → `AgeableMob` → `Animal` → `Chicken`). Steel splits what those
//! classes do into two mechanisms instead of mirroring the hierarchy:
//!
//! - **Components** hold one concern's state (age, love, …) and save/load it
//!   themselves, so a layer's persistent data can never be forgotten:
//!   `#[derive(Entity)]` saves and loads every component of a type, and
//!   [`Component`] has no default for either.
//! - **Properties** are the methods vanilla subclasses override, one table of
//!   `fn` pointers per vanilla class that declares them (`EntityProps`,
//!   `LivingProps`, `MobProps`, …). A method goes in the table of the class
//!   that declares it. Each layer has a preset per table, built on its parent
//!   layer's, listing the layer's overrides: functions of the layer's module
//!   named after the method. A type names its [layer](crate::entity::layer) and
//!   builds each table on that layer's preset; the compiler rejects another
//!   layer's. One override that extends its parent the way vanilla calls
//!   `super` calls the parent layer's function:
//!
//!   ```ignore
//!   pub fn ai_step<E: Parts>(animal: &E) -> Option<MoveResult> {
//!       let movement = ageable::ai_step(animal);
//!       animal.animal().tick_love();
//!       movement
//!   }
//!   ```
//!
//! Layer modules expose borrowed views (for example `Ageable`) that pair an
//! entity with its components and carry the layer's behavior.

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::NbtCompound;

use steel_utils::{Downcast as _, DowncastType, ErasedType};

use crate::entity::Entity;
pub use crate::entity::conversion::ConversionTracker;
pub use crate::entity::layer::abstract_minecart::AbstractMinecartBase;
pub use crate::entity::layer::display::DisplayBase;
pub use crate::entity::layer::living_entity::component::LivingEntityBase;
pub use crate::entity::layer::projectile::ProjectileBase;
pub use crate::entity::layer::projectile::arrow::ArrowBase;
pub use crate::entity::layer::projectile::fireball::FireballItem;
pub use crate::entity::layer::projectile::hurting::{
    HurtingProjectileBase, INITIAL_ACCELERATION_POWER,
};
pub use crate::entity::layer::projectile::throwable_item::ThrownItem;
pub use crate::entity::neutral_mob::NeutralMobBase;

/// State for one concern of an entity, found by its downcast key.
///
/// Components lock their own state (typically through
/// [`steel_utils::locks::SyncMutex`]), so a component reference can be held
/// while calling other entities. Never hold a component's guard across such a
/// call: vanilla logic re-enters entities constantly, and a held guard turns
/// that into a deadlock.
///
/// Saving and loading have no default: a component with nothing to persist
/// says so with an empty body.
pub trait Component: ErasedType + Send + Sync {
    /// Writes this component's persistent fields.
    fn save(&self, owner: &dyn Entity, nbt: &mut NbtCompound);

    /// Reads this component's persistent fields, replacing what it holds: a
    /// field `nbt` lacks returns to its default. A live entity can be loaded
    /// more than once, as a player is when it enters another domain.
    fn load(&self, owner: &dyn Entity, nbt: BorrowedNbtCompoundView<'_, '_>);
}

/// Static access to a component the entity type always has.
pub trait Has<C: Component> {
    /// Returns the component.
    fn component(&self) -> &C;
}

/// Component access by type for entities with [`Has`] implementations.
pub trait Components {
    /// Returns component `C`, which this entity type always has.
    fn get<C: Component>(&self) -> &C
    where
        Self: Has<C>,
    {
        Has::<C>::component(self)
    }

    /// Returns component `C` when this entity has it: the component
    /// equivalent of vanilla's `instanceof` checks.
    fn query<C: Component + DowncastType>(&self) -> Option<&C>
    where
        Self: Entity,
    {
        self.erased_component(C::TYPE_KEY)?.downcast_ref::<C>()
    }
}

impl<T: Entity + ?Sized> Components for T {}
