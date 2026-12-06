use super::{PermissionKey, PermissionKeyError};

/// One permission declared by code before startup.
///
/// A declaration makes the key discoverable by `/perms`. Collection membership is
/// declared separately through the manager's mutable collection API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionDeclaration {
    key: PermissionKey,
}

impl PermissionDeclaration {
    /// Validates and creates a declaration for one permission key.
    ///
    /// # Errors
    ///
    /// Returns an error when the key is not a valid permission key.
    pub fn new(key: impl Into<String>) -> Result<Self, PermissionDeclarationError> {
        let value = key.into();
        let key = PermissionKey::parse(value.clone())
            .map_err(|source| PermissionDeclarationError::InvalidKey { value, source })?;
        Ok(Self { key })
    }

    /// Returns the declared permission key.
    #[must_use]
    pub const fn key(&self) -> &PermissionKey {
        &self.key
    }
}

/// A permission declaration failed validation.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PermissionDeclarationError {
    /// The declared permission key is invalid.
    #[error("invalid declared permission '{value}': {source}")]
    InvalidKey {
        /// Original key text.
        value: String,
        /// Validation failure.
        source: PermissionKeyError,
    },
}
