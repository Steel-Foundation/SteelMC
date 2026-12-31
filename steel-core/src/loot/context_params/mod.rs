//! Typed loot context parameters, parameter sets, and validation.
//!
//! Vanilla separates "which parameters exist" from the `LootContext` type itself:
//! `ContextKey<T>` names one typed parameter, `ContextKeySet` declares the required
//! and allowed keys for a context profile, and `ContextMap` stores the values.
//! This module mirrors that structure so loot and advancement criteria can build
//! contexts with different parameter profiles.

use std::{
    fmt::{self, Debug, Display, Formatter},
    hash::{Hash, Hasher},
    marker::PhantomData,
};

use steel_utils::Identifier;

mod keys;
mod map;
pub mod param_sets;
mod sets;

pub use keys::loot_context_params;
pub use map::{ContextMap, ContextMapBuilder};
pub use param_sets as loot_context_param_sets;
pub use sets::{ContextKeySet, ContextKeySetBuilder, ContextKeySetError};

/// A typed loot context parameter.
///
/// Implementors are zero-sized marker types: [`ContextParam::Value`] describes
/// the value stored for a `ContextMap<'a>`, including any borrow from `'a`.
pub trait ContextParam: Sized {
    /// Value type read from or written to a context map.
    type Value<'a>;
    /// Vanilla parameter identifier (for example, `minecraft:this_entity`).
    const NAME: &'static str;
    /// Reads this parameter from `map`.
    fn get<'a>(map: &ContextMap<'a>) -> Option<Self::Value<'a>>;
    /// Writes this parameter into `map`.
    fn set<'a>(map: &mut ContextMap<'a>, value: Self::Value<'a>);
    /// Returns whether this parameter is present in `map`.
    #[must_use]
    fn is_present(map: &ContextMap<'_>) -> bool {
        Self::get(map).is_some()
    }
}

/// A name typed by the parameter it identifies, mirroring vanilla `ContextKey<T>`.
///
/// Equality and hashing depend only on the name, matching vanilla's singleton key
/// identity without requiring `Any` or pointer identity.
pub struct ContextKey<P: ContextParam> {
    name: &'static str,
    _param: PhantomData<fn() -> P>,
}

impl<P: ContextParam> ContextKey<P> {
    /// Creates a typed context key with a vanilla parameter name.
    #[must_use]
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            _param: PhantomData,
        }
    }

    /// Returns the parameter identifier as a string.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Erases the value type for use in [`ContextKeySet`] and validation errors.
    #[must_use]
    pub const fn erased(&self) -> ErasedContextKey {
        ErasedContextKey(self.name)
    }
}

impl<P: ContextParam> Copy for ContextKey<P> {}

impl<P: ContextParam> Clone for ContextKey<P> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<P: ContextParam> PartialEq for ContextKey<P> {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl<P: ContextParam> Eq for ContextKey<P> {}

impl<P: ContextParam> Hash for ContextKey<P> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl<P: ContextParam> Debug for ContextKey<P> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("ContextKey")
            .field(&self.name)
            .finish()
    }
}

impl<P: ContextParam> Display for ContextKey<P> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name)
    }
}

/// A context key without its value type, used by [`ContextKeySet`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ErasedContextKey(&'static str);

impl ErasedContextKey {
    /// Returns the parameter identifier as a string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

impl Display for ErasedContextKey {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl<P: ContextParam> From<ContextKey<P>> for ErasedContextKey {
    fn from(key: ContextKey<P>) -> Self {
        key.erased()
    }
}

/// A parameter referenced by an operation is not present in its map.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
#[error("missing loot context parameter: {0}")]
pub struct MissingParameter(pub ErasedContextKey);

/// Validation failure when building a [`ContextMap`] for a [`ContextKeySet`].
#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum ContextValidationError {
    /// Supplied keys are not allowed by the parameter set.
    #[error("parameters not allowed in {param_set}: {keys:?}")]
    DisallowedParameters {
        /// The parameter set name.
        param_set: Identifier,
        /// The unexpected keys.
        keys: Vec<ErasedContextKey>,
    },
    /// Required keys are missing from the supplied map.
    #[error("missing required parameters in {param_set}: {keys:?}")]
    MissingRequiredParameters {
        /// The parameter set name.
        param_set: Identifier,
        /// The missing keys.
        keys: Vec<ErasedContextKey>,
    },
}
