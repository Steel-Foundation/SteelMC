//! Required and allowed parameter sets, mirroring vanilla `ContextKeySet`.

use std::{
    borrow::Cow,
    fmt::{self, Display, Formatter},
};

use steel_utils::Identifier;

use super::{ContextKey, ContextParam, ErasedContextKey};

/// Set of required and allowed context keys for one context profile.
///
/// Static vanilla sets borrow fixed slices; dynamically built sets own their keys.
#[derive(Clone, Debug)]
pub struct ContextKeySet {
    name: Identifier,
    required: Cow<'static, [ErasedContextKey]>,
    allowed: Cow<'static, [ErasedContextKey]>,
}

impl ContextKeySet {
    /// Creates a parameter set from precomputed key slices.
    #[must_use]
    pub const fn new(
        name: Identifier,
        required: &'static [ErasedContextKey],
        allowed: &'static [ErasedContextKey],
    ) -> Self {
        Self {
            name,
            required: Cow::Borrowed(required),
            allowed: Cow::Borrowed(allowed),
        }
    }

    /// Creates a builder for a parameter set with the given identifier.
    #[must_use]
    pub fn builder(name: Identifier) -> ContextKeySetBuilder {
        ContextKeySetBuilder::new(name)
    }

    /// Returns the parameter set's registry identity.
    #[must_use]
    pub const fn name(&self) -> &Identifier {
        &self.name
    }

    /// Returns the keys that must be present in the context.
    #[must_use]
    pub fn required(&self) -> &[ErasedContextKey] {
        &self.required
    }

    /// Returns all keys allowed in the context (required and optional).
    #[must_use]
    pub fn allowed(&self) -> &[ErasedContextKey] {
        &self.allowed
    }

    /// Returns whether `key` is allowed in this parameter set.
    #[must_use]
    pub fn allows(&self, key: ErasedContextKey) -> bool {
        self.allowed.contains(&key)
    }

    /// Returns whether `key` is required by this parameter set.
    #[must_use]
    pub fn requires(&self, key: ErasedContextKey) -> bool {
        self.required.contains(&key)
    }
}

impl Display for ContextKeySet {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "[")?;
        for (index, key) in self.allowed.iter().enumerate() {
            if index > 0 {
                write!(formatter, ", ")?;
            }
            if self.requires(*key) {
                write!(formatter, "!")?;
            }
            Display::fmt(key, formatter)?;
        }
        write!(formatter, "]")
    }
}

/// Conflict when declaring a key both required and optional.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum ContextKeySetError {
    /// The key was already declared required.
    #[error("parameter {0} is already required")]
    AlreadyRequired(ErasedContextKey),
    /// The key was already declared optional.
    #[error("parameter {0} is already optional")]
    AlreadyOptional(ErasedContextKey),
}

/// Builder mirroring vanilla `ContextKeySet.Builder`.
#[derive(Debug)]
pub struct ContextKeySetBuilder {
    name: Identifier,
    required: Vec<ErasedContextKey>,
    optional: Vec<ErasedContextKey>,
}

impl ContextKeySetBuilder {
    /// Creates an empty builder for `name`.
    #[must_use]
    pub const fn new(name: Identifier) -> Self {
        Self {
            name,
            required: Vec::new(),
            optional: Vec::new(),
        }
    }

    /// Marks `key` as required.
    pub fn required<P: ContextParam>(
        mut self,
        key: ContextKey<P>,
    ) -> Result<Self, ContextKeySetError> {
        let key = key.erased();
        if self.optional.contains(&key) {
            return Err(ContextKeySetError::AlreadyOptional(key));
        }
        if !self.required.contains(&key) {
            self.required.push(key);
        }
        Ok(self)
    }

    /// Marks `key` as optional (allowed but not required).
    pub fn optional<P: ContextParam>(
        mut self,
        key: ContextKey<P>,
    ) -> Result<Self, ContextKeySetError> {
        let key = key.erased();
        if self.required.contains(&key) {
            return Err(ContextKeySetError::AlreadyRequired(key));
        }
        if !self.optional.contains(&key) {
            self.optional.push(key);
        }
        Ok(self)
    }

    /// Builds the parameter set.
    #[must_use]
    pub fn build(self) -> ContextKeySet {
        let mut allowed = self.required.clone();
        allowed.extend(self.optional);
        ContextKeySet {
            name: self.name,
            required: Cow::Owned(self.required),
            allowed: Cow::Owned(allowed),
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_utils::Identifier;

    use super::*;
    use crate::loot::context_params::loot_context_params;

    #[test]
    fn builder_rejects_keys_declared_both_required_and_optional() {
        let name = Identifier::vanilla_static("test_param_set");
        let base = ContextKeySet::builder(name.clone())
            .required(loot_context_params::ORIGIN)
            .unwrap();
        assert_eq!(
            base.optional(loot_context_params::ORIGIN).unwrap_err(),
            ContextKeySetError::AlreadyRequired(loot_context_params::ORIGIN.erased())
        );

        let base = ContextKeySet::builder(name)
            .optional(loot_context_params::TOOL)
            .unwrap();
        assert_eq!(
            base.required(loot_context_params::TOOL).unwrap_err(),
            ContextKeySetError::AlreadyOptional(loot_context_params::TOOL.erased())
        );
    }
}
