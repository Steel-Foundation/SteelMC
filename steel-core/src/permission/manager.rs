use std::{collections::BTreeSet, fmt, sync::Arc};

use futures::future::BoxFuture;

use steel_utils::{
    Identifier,
    locks::{AsyncMutex, SyncRwLock},
};

use super::{
    PermissionCollection, PermissionCollectionError, PermissionCollections,
    PermissionCollectionsConfig, PermissionConfigError, PermissionDeclaration, PermissionGroups,
    PermissionGroupsConfig, PermissionKey, PermissionMetadataSet, PermissionSet,
};

/// Persists permission configuration owned outside `steel-core`.
pub trait PermissionGroupStore: Send + Sync {
    /// Saves the complete permission group configuration.
    fn save_groups(
        &self,
        config: PermissionGroupsConfig,
    ) -> BoxFuture<'static, Result<(), PermissionGroupStoreError>>;

    /// Saves the complete permission collection configuration.
    fn save_collections(
        &self,
        config: PermissionCollectionsConfig,
    ) -> BoxFuture<'static, Result<(), PermissionGroupStoreError>>;

    /// Reads the current permission group configuration from storage.
    fn load_groups(
        &self,
    ) -> BoxFuture<'static, Result<PermissionGroupsConfig, PermissionGroupStoreError>>;

    /// Reads the current permission collection configuration from storage.
    fn load_collections(
        &self,
    ) -> BoxFuture<'static, Result<PermissionCollectionsConfig, PermissionGroupStoreError>>;
}

/// Permission persistence failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct PermissionGroupStoreError {
    message: String,
}

impl PermissionGroupStoreError {
    /// Creates a persistence error from a displayable message.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Declarations collected before the config is applied for the first time.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DeclaringState {
    base: PermissionCollections,
    declared_permissions: BTreeSet<PermissionKey>,
    group_config: PermissionGroupsConfig,
    collections_config: PermissionCollectionsConfig,
}

impl DeclaringState {
    fn resolve(self) -> Result<ReadyState, PermissionConfigError> {
        let (collections, groups) =
            resolve(&self.base, &self.group_config, &self.collections_config)?;
        Ok(ReadyState {
            base: self.base,
            declared_permissions: self.declared_permissions,
            group_config: self.group_config,
            collections_config: self.collections_config,
            collections,
            groups,
        })
    }
}

/// Resolved state used for permission checks and runtime updates.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReadyState {
    base: PermissionCollections,
    declared_permissions: BTreeSet<PermissionKey>,
    group_config: PermissionGroupsConfig,
    collections_config: PermissionCollectionsConfig,
    collections: PermissionCollections,
    groups: PermissionGroups,
}

impl ReadyState {
    fn rebuild(
        &self,
        group_config: PermissionGroupsConfig,
        collections_config: PermissionCollectionsConfig,
    ) -> Result<Self, PermissionConfigError> {
        let (collections, groups) = resolve(&self.base, &group_config, &collections_config)?;
        Ok(Self {
            base: self.base.clone(),
            declared_permissions: self.declared_permissions.clone(),
            group_config,
            collections_config,
            collections,
            groups,
        })
    }
}

#[derive(Debug)]
enum ManagerState {
    Declaring(DeclaringState),
    Ready(SyncRwLock<ReadyState>),
}

/// Runtime permission groups and collections with serialized, persistence-first updates.
pub struct PermissionManager {
    updates: AsyncMutex<()>,
    state: ManagerState,
    store: Option<Arc<dyn PermissionGroupStore>>,
}

impl fmt::Debug for PermissionManager {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PermissionManager")
            .field("updates", &self.updates)
            .field("state", &self.state)
            .field("store", &self.store.as_ref().map(|_| "<group store>"))
            .finish()
    }
}

impl PermissionManager {
    /// Builds a manager that accepts code declarations and defers config application.
    ///
    /// The generated vanilla collections are loaded immediately as the declaration
    /// base. Call [`Self::load_config`] after code and commands declared their
    /// contributions to apply `collections.toml` and parse the groups.
    #[must_use]
    pub fn new(
        group_config: PermissionGroupsConfig,
        collections_config: PermissionCollectionsConfig,
        store: Option<Arc<dyn PermissionGroupStore>>,
    ) -> Self {
        Self {
            updates: AsyncMutex::new(()),
            state: ManagerState::Declaring(DeclaringState {
                base: PermissionCollections::vanilla(),
                declared_permissions: BTreeSet::new(),
                group_config,
                collections_config,
            }),
            store,
        }
    }

    /// Builds a manager without persistence.
    #[must_use]
    pub fn transient(
        group_config: PermissionGroupsConfig,
        collections_config: PermissionCollectionsConfig,
    ) -> Self {
        Self::new(group_config, collections_config, None)
    }

    /// Applies the stored configs to the declaration base.
    ///
    /// Code and command declarations must be complete before this call. A successful
    /// call makes the manager immutable with respect to code declarations and allows
    /// runtime config updates.
    ///
    /// # Errors
    ///
    /// Returns an error when the manager is already configured or the config is invalid.
    pub fn load_config(self) -> Result<Self, PermissionManagerError> {
        let Self {
            updates,
            state,
            store,
        } = self;
        let ManagerState::Declaring(declaring) = state else {
            return Err(PermissionManagerError::AlreadyConfigured);
        };
        let ready = declaring.resolve()?;
        Ok(Self {
            updates,
            state: ManagerState::Ready(SyncRwLock::new(ready)),
            store,
        })
    }

    /// Declares one permission for `/perms` discovery.
    ///
    /// # Errors
    ///
    /// Returns an error when the manager is already configured.
    pub fn declare_permission(
        &mut self,
        declaration: PermissionDeclaration,
    ) -> Result<(), PermissionManagerError> {
        self.declare_key(declaration.key().clone())
    }

    /// Declares one permission key for `/perms` discovery.
    ///
    /// # Errors
    ///
    /// Returns an error when the manager is already configured.
    pub(crate) fn declare_key(&mut self, key: PermissionKey) -> Result<(), PermissionManagerError> {
        let declaring = self.declaring_mut()?;
        declaring.declared_permissions.insert(key);
        Ok(())
    }

    /// Returns the declaration base of a manager that still accepts code contributions.
    #[must_use]
    pub(crate) const fn declaring_collections(&self) -> Option<&PermissionCollections> {
        match &self.state {
            ManagerState::Declaring(declaring) => Some(&declaring.base),
            ManagerState::Ready(_) => None,
        }
    }

    /// Returns a mutable collection, creating it when it does not exist yet.
    ///
    /// # Errors
    ///
    /// Returns an error when the manager is already configured.
    pub fn create_collection(
        &mut self,
        collection: Identifier,
    ) -> Result<&mut PermissionCollection, PermissionManagerError> {
        let declaring = self.declaring_mut()?;
        Ok(declaring.base.create_or_get_mut(collection))
    }

    /// Returns a mutable collection that code or vanilla data already declared.
    ///
    /// # Errors
    ///
    /// Returns an error when the manager is already configured.
    pub fn collection_mut(
        &mut self,
        collection: &Identifier,
    ) -> Result<Option<&mut PermissionCollection>, PermissionManagerError> {
        let declaring = self.declaring_mut()?;
        Ok(declaring.base.get_mut(collection))
    }

    const fn declaring_mut(&mut self) -> Result<&mut DeclaringState, PermissionManagerError> {
        match &mut self.state {
            ManagerState::Declaring(declaring) => Ok(declaring),
            ManagerState::Ready(_) => Err(PermissionManagerError::NotDeclaring),
        }
    }

    /// Applies command-derived permissions and collection members to the base.
    ///
    /// # Errors
    ///
    /// Returns an error when the manager is already configured or a contribution
    /// targets a collection that code did not declare.
    pub(crate) fn apply_command_declarations(
        &mut self,
        permissions: impl IntoIterator<Item = PermissionKey>,
        collections: &PermissionCollections,
    ) -> Result<(), PermissionManagerError> {
        let declaring = self.declaring_mut()?;
        declaring.declared_permissions.extend(permissions);
        for (id, source) in collections.iter() {
            let Some(target) = declaring.base.get_mut(id) else {
                return Err(PermissionCollectionError::UnknownCollection(id.clone()).into());
            };
            for member in source.members() {
                target.push(member.clone());
            }
        }
        Ok(())
    }

    const fn ready(&self) -> Option<&SyncRwLock<ReadyState>> {
        match &self.state {
            ManagerState::Ready(ready) => Some(ready),
            ManagerState::Declaring(_) => None,
        }
    }

    /// Returns a typed snapshot of the current groups config.
    #[must_use]
    pub fn group_config_snapshot(&self) -> PermissionGroupsConfig {
        self.ready()
            .map_or_else(PermissionGroupsConfig::default, |state| {
                state.read().group_config.clone()
            })
    }

    /// Returns a typed snapshot of the current collections config.
    #[must_use]
    pub fn collections_config_snapshot(&self) -> PermissionCollectionsConfig {
        self.ready()
            .map_or_else(PermissionCollectionsConfig::default, |state| {
                state.read().collections_config.clone()
            })
    }

    /// Returns the effective permission collections.
    #[must_use]
    pub fn collections_snapshot(&self) -> PermissionCollections {
        self.ready()
            .map_or_else(PermissionCollections::new, |state| {
                state.read().collections.clone()
            })
    }

    /// Returns the declared permission keys.
    #[must_use]
    pub fn declared_permission_keys(&self) -> Vec<PermissionKey> {
        match &self.state {
            ManagerState::Declaring(declaring) => {
                declaring.declared_permissions.iter().cloned().collect()
            }
            ManagerState::Ready(state) => {
                state.read().declared_permissions.iter().cloned().collect()
            }
        }
    }

    /// Returns whether a configured group exists.
    #[must_use]
    pub fn contains_group(&self, group: &str) -> bool {
        self.ready()
            .is_some_and(|state| state.read().groups.contains_group(group))
    }

    /// Returns whether code or vanilla data declared a collection.
    ///
    /// Config-only collections are not declared and cannot be targeted by code.
    #[must_use]
    pub fn contains_collection(&self, collection: &Identifier) -> bool {
        match &self.state {
            ManagerState::Declaring(declaring) => declaring.base.contains(collection),
            ManagerState::Ready(state) => state.read().base.contains(collection),
        }
    }

    /// Returns the group assigned by `/op`.
    #[must_use]
    pub fn op_group(&self) -> String {
        self.ready().map_or_else(String::new, |state| {
            state.read().group_config.op_group.clone()
        })
    }

    /// Returns configured group names sorted by name.
    #[must_use]
    pub fn group_names(&self) -> Vec<String> {
        self.ready().map_or_else(Vec::new, |state| {
            state.read().groups.groups().keys().cloned().collect()
        })
    }

    /// Returns effective collection ids sorted by name.
    #[must_use]
    pub fn collection_names(&self) -> Vec<Identifier> {
        match &self.state {
            ManagerState::Declaring(declaring) => declaring.base.ids().cloned().collect(),
            ManagerState::Ready(state) => state.read().collections.ids().cloned().collect(),
        }
    }

    /// Builds an effective permission set from the current group snapshot.
    #[must_use]
    pub fn effective_permissions(
        &self,
        assigned_groups: &[String],
        subject_permissions: &PermissionSet,
    ) -> PermissionSet {
        self.ready().map_or_else(PermissionSet::new, |state| {
            state
                .read()
                .groups
                .effective_permissions(assigned_groups, subject_permissions)
        })
    }

    /// Builds effective metadata from the current group snapshot.
    #[must_use]
    pub fn effective_metadata(
        &self,
        assigned_groups: &[String],
        subject_metadata: &PermissionMetadataSet,
    ) -> PermissionMetadataSet {
        self.ready()
            .map_or_else(PermissionMetadataSet::new, |state| {
                state
                    .read()
                    .groups
                    .effective_metadata(assigned_groups, subject_metadata)
            })
    }

    /// Replaces the complete groups config after validation and optional persistence.
    ///
    /// # Errors
    ///
    /// Returns an error when the manager is not configured yet, or validation or
    /// persistence fails.
    pub async fn replace_config(
        &self,
        config: PermissionGroupsConfig,
    ) -> Result<(), PermissionGroupManagerError> {
        let _guard = self.updates.lock().await;
        self.replace_config_locked(config).await
    }

    /// Reloads both configs from storage without writing them back.
    ///
    /// Code-declared collections are preserved and re-resolved with the loaded overrides.
    ///
    /// # Errors
    ///
    /// Returns an error when the manager is not configured yet, no store is configured,
    /// a read fails, or either config is invalid.
    pub async fn reload_from_store(&self) -> Result<(), PermissionGroupManagerError> {
        let Some(store) = &self.store else {
            return Err(
                PermissionGroupStoreError::new("permission group store is not configured").into(),
            );
        };
        let _guard = self.updates.lock().await;
        let group_config = store.load_groups().await?;
        let collections_config = store.load_collections().await?;
        let ready = self
            .ready()
            .ok_or(PermissionGroupManagerError::NotConfigured)?;
        let candidate = { ready.read().rebuild(group_config, collections_config)? };
        *ready.write() = candidate;
        Ok(())
    }

    /// Updates the latest groups config under the manager update lock.
    ///
    /// # Errors
    ///
    /// Returns an error when the manager is not configured yet, or the updated config
    /// is invalid or cannot be persisted.
    pub async fn update_config(
        &self,
        update: impl FnOnce(&mut PermissionGroupsConfig) + Send,
    ) -> Result<(), PermissionGroupManagerError> {
        let _guard = self.updates.lock().await;
        let mut config = self.group_config_snapshot();
        update(&mut config);
        self.replace_config_locked(config).await
    }

    /// Updates the latest groups config with a fallible caller-owned edit.
    ///
    /// # Errors
    ///
    /// Returns the edit error, or a validation or persistence error.
    pub async fn try_update_config<T, E>(
        &self,
        update: impl FnOnce(&mut PermissionGroupsConfig) -> Result<T, E> + Send,
    ) -> Result<T, PermissionGroupUpdateError<E>>
    where
        T: Send,
        E: Send,
    {
        let _guard = self.updates.lock().await;
        let current = self.group_config_snapshot();
        let mut config = current.clone();
        let result = update(&mut config).map_err(PermissionGroupUpdateError::Edit)?;
        if config == current {
            return Ok(result);
        }

        self.replace_config_locked(config)
            .await
            .map_err(PermissionGroupUpdateError::Manager)?;
        Ok(result)
    }

    /// Updates the latest collections config under the manager update lock.
    ///
    /// # Errors
    ///
    /// Returns an error when the manager is not configured yet, or the updated config
    /// is invalid or cannot be persisted.
    pub async fn update_collections(
        &self,
        update: impl FnOnce(&mut PermissionCollectionsConfig) + Send,
    ) -> Result<(), PermissionGroupManagerError> {
        let _guard = self.updates.lock().await;
        let mut collections_config = self.collections_config_snapshot();
        update(&mut collections_config);
        self.replace_collections_locked(collections_config).await
    }

    async fn replace_config_locked(
        &self,
        config: PermissionGroupsConfig,
    ) -> Result<(), PermissionGroupManagerError> {
        let ready = self
            .ready()
            .ok_or(PermissionGroupManagerError::NotConfigured)?;
        let candidate = {
            let state = ready.read();
            state.rebuild(config.clone(), state.collections_config.clone())?
        };
        if let Some(store) = &self.store {
            store.save_groups(config).await?;
        }
        *ready.write() = candidate;
        Ok(())
    }

    async fn replace_collections_locked(
        &self,
        collections_config: PermissionCollectionsConfig,
    ) -> Result<(), PermissionGroupManagerError> {
        let ready = self
            .ready()
            .ok_or(PermissionGroupManagerError::NotConfigured)?;
        let candidate = {
            let state = ready.read();
            state.rebuild(state.group_config.clone(), collections_config.clone())?
        };
        if let Some(store) = &self.store {
            store.save_collections(collections_config).await?;
        }
        *ready.write() = candidate;
        Ok(())
    }
}

fn resolve(
    base: &PermissionCollections,
    group_config: &PermissionGroupsConfig,
    collections_config: &PermissionCollectionsConfig,
) -> Result<(PermissionCollections, PermissionGroups), PermissionConfigError> {
    let overrides = PermissionCollections::from_config(collections_config)?;
    let collections = PermissionCollections::effective(base, &overrides);
    let groups = PermissionGroups::from_config(group_config.clone(), &collections)?;
    Ok((collections, groups))
}

/// Permission manager configuration or declaration failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PermissionManagerError {
    /// The candidate config is invalid.
    #[error(transparent)]
    Config(#[from] PermissionConfigError),
    /// A collection contribution targets an undeclared collection.
    #[error(transparent)]
    Collection(#[from] PermissionCollectionError),
    /// The manager already applied its initial config.
    #[error("permission manager is already configured")]
    AlreadyConfigured,
    /// Code tried to declare something after the initial config was applied.
    #[error("permission manager no longer accepts code declarations after configuration")]
    NotDeclaring,
}

/// Permission group manager update failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PermissionGroupManagerError {
    /// The candidate config is invalid.
    #[error("invalid permission groups config: {0}")]
    Config(#[from] PermissionConfigError),
    /// The candidate config could not be persisted.
    #[error("failed to store permission groups: {0}")]
    Store(#[from] PermissionGroupStoreError),
    /// Runtime updates require the manager to have applied its initial config.
    #[error("permission manager is still accepting code declarations")]
    NotConfigured,
}

/// Fallible edit failure from `PermissionGroupManager::try_update_config`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PermissionGroupUpdateError<E> {
    /// The caller rejected its edit before persistence.
    #[error("{0}")]
    Edit(E),
    /// The edited config failed validation or persistence.
    #[error(transparent)]
    Manager(#[from] PermissionGroupManagerError),
}
