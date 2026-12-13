//! Domain-aware loaded world map.

use std::sync::Arc;

use rustc_hash::FxHashMap;
use small_map::FxSmallMap;

use steel_utils::Identifier;

use crate::config::{ResolvedDomainConfig, ResolvedWorldConfig};
use crate::world::{DomainEntityDirectory, World};

pub(crate) const OVERWORLD_WORLD_NAME: &str = "overworld";
pub(crate) const NETHER_WORLD_NAME: &str = "the_nether";
pub(crate) const END_WORLD_NAME: &str = "the_end";

/// Loaded worlds plus domain defaults.
pub struct WorldMap {
    worlds: FxSmallMap<8, Identifier, Arc<World>>,
    default_domain: String,
    default_worlds: FxHashMap<String, Identifier>,
    nether_portal_targets: FxHashMap<Identifier, Identifier>,
    end_portal_targets: FxHashMap<Identifier, Identifier>,
    entity_directories: FxHashMap<String, Arc<DomainEntityDirectory>>,
}

impl WorldMap {
    /// Creates a world map from resolved domain config.
    #[must_use]
    pub fn new(
        default_domain: String,
        domains: &[ResolvedDomainConfig],
        world_configs: &[ResolvedWorldConfig],
    ) -> Self {
        let mut default_worlds = FxHashMap::default();
        for domain in domains {
            default_worlds.insert(domain.name.clone(), domain.default_world.clone());
        }
        let mut nether_portal_targets = FxHashMap::default();
        let mut end_portal_targets = FxHashMap::default();
        for world in world_configs {
            if let Some(target) = &world.nether_portal_target {
                nether_portal_targets.insert(world.key.clone(), target.clone());
            }
            if let Some(target) = &world.end_portal_target {
                end_portal_targets.insert(world.key.clone(), target.clone());
            }
        }
        Self {
            worlds: FxSmallMap::default(),
            default_domain,
            default_worlds,
            nether_portal_targets,
            end_portal_targets,
            entity_directories: FxHashMap::default(),
        }
    }

    /// Verifies primary ownership and sharing before the server publishes its worlds.
    pub(crate) fn validate_game_times(&self) -> Result<(), String> {
        for domain in self.domain_names() {
            let primary = self
                .default_world(domain)
                .ok_or_else(|| format!("domain {domain} has no loaded primary"))?;
            if primary.domain() != domain || !primary.level_data.read().owns_game_time() {
                return Err(format!("domain {domain} has an invalid game-time primary"));
            }
            for world in self.values().filter(|world| world.domain() == domain) {
                if !Arc::ptr_eq(&primary.game_time, &world.game_time)
                    || (world.key != primary.key && world.level_data.read().owns_game_time())
                {
                    return Err(format!(
                        "world {} is not bound to domain {domain}'s primary clock",
                        world.key
                    ));
                }
            }
        }
        for world in self.values() {
            if !self.has_domain(world.domain()) {
                return Err(format!("world {} has no configured domain", world.key));
            }
        }
        Ok(())
    }

    /// Publishes one simulation increment for every domain before any worker dispatch.
    ///
    /// # Panics
    /// Panics if a validated domain primary world is missing from the map.
    pub fn advance_domain_game_times(&self) {
        for key in self.default_worlds.values() {
            let Some(primary) = self.worlds.get(key) else {
                panic!("validated domain primary is missing: {key}");
            };
            primary.level_data.write().advance_game_time();
        }
    }

    /// Inserts a loaded world.
    pub fn insert(&mut self, key: Identifier, world: Arc<World>) {
        if let Some(replaced) = self.worlds.insert(key, Arc::clone(&world))
            && let Some(directory) = self.entity_directories.get(replaced.domain())
        {
            directory.remove_world(&replaced);
        }
        let directory = self
            .entity_directories
            .entry(world.domain().to_owned())
            .or_insert_with(|| Arc::new(DomainEntityDirectory::new()));
        directory.add_world(&world);
        world.set_domain_entity_directory(Arc::clone(directory));
    }

    /// Returns a world by loaded world identifier.
    #[must_use]
    pub fn get(&self, key: &Identifier) -> Option<&Arc<World>> {
        self.worlds.get(key)
    }

    /// Iterates loaded world values.
    pub fn values(&self) -> impl Iterator<Item = &Arc<World>> {
        self.worlds.values()
    }

    /// Iterates loaded world keys.
    pub fn keys(&self) -> impl Iterator<Item = &Identifier> {
        self.worlds.keys()
    }

    /// Iterates loaded world key/value pairs.
    pub fn iter(&self) -> impl Iterator<Item = (&Identifier, &Arc<World>)> {
        self.worlds.iter()
    }

    /// Returns number of loaded worlds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.worlds.len()
    }

    /// Returns whether there are no loaded worlds.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.worlds.is_empty()
    }

    /// Returns the default domain name.
    #[must_use]
    pub fn default_domain(&self) -> &str {
        &self.default_domain
    }

    /// Returns whether a domain exists.
    #[must_use]
    pub fn has_domain(&self, domain: &str) -> bool {
        self.default_worlds.contains_key(domain)
    }

    /// Iterates domain names.
    pub fn domain_names(&self) -> impl Iterator<Item = &str> {
        self.default_worlds.keys().map(String::as_str)
    }

    /// Returns a domain's default world.
    #[must_use]
    pub fn default_world(&self, domain: &str) -> Option<&Arc<World>> {
        self.default_worlds
            .get(domain)
            .and_then(|key| self.worlds.get(key))
    }

    /// Returns the server default world.
    #[must_use]
    pub fn server_default_world(&self) -> Option<&Arc<World>> {
        self.default_world(self.default_domain())
    }

    /// Returns loaded worlds in the given domain.
    #[must_use]
    pub fn worlds_in_domain(&self, domain: &str) -> Vec<Arc<World>> {
        self.worlds
            .values()
            .filter(|world| world.domain() == domain)
            .cloned()
            .collect()
    }

    /// Resolves a conventional portal target name in the source world's domain.
    #[must_use]
    pub fn resolve_portal_target(
        &self,
        source_world: &World,
        target_world_name: &str,
    ) -> Option<Arc<World>> {
        let key = Identifier::new(
            source_world.domain().to_owned(),
            target_world_name.to_owned(),
        );
        self.worlds.get(&key).cloned()
    }

    /// Resolves the vanilla Nether portal target in the source world's domain.
    #[must_use]
    pub fn resolve_nether_portal_target(&self, source_world: &World) -> Option<Arc<World>> {
        if let Some(target) = self.nether_portal_targets.get(&source_world.key) {
            return self.worlds.get(target).cloned();
        }

        self.resolve_portal_target(
            source_world,
            nether_portal_target_world_name(source_world.key.path.as_ref()),
        )
    }

    /// Resolves the vanilla End portal target for non-End source worlds.
    ///
    /// End-to-respawn-world transitions depend on the source world's respawn data,
    /// so that branch is intentionally left to the destination calculator.
    #[must_use]
    pub fn resolve_end_entry_portal_target(&self, source_world: &World) -> Option<Arc<World>> {
        if let Some(target) = self.end_portal_targets.get(&source_world.key) {
            return self.worlds.get(target).cloned();
        }

        end_entry_portal_target_world_name(source_world.key.path.as_ref())
            .and_then(|target| self.resolve_portal_target(source_world, target))
    }
}

fn nether_portal_target_world_name(source_world_name: &str) -> &'static str {
    if source_world_name == NETHER_WORLD_NAME {
        OVERWORLD_WORLD_NAME
    } else {
        NETHER_WORLD_NAME
    }
}

fn end_entry_portal_target_world_name(source_world_name: &str) -> Option<&'static str> {
    if source_world_name == END_WORLD_NAME {
        None
    } else {
        Some(END_WORLD_NAME)
    }
}

#[cfg(test)]
mod tests {
    use super::{end_entry_portal_target_world_name, nether_portal_target_world_name};

    #[test]
    fn domain_uuid_lookup_excludes_replaced_worlds_without_retaining_worlds() {
        use std::sync::Arc;

        use glam::DVec3;

        use steel_registry::vanilla_entities;
        use steel_utils::ChunkPos;

        use crate::entity::{FromEntityBase as _, SharedEntity, entities::ChickenEntity};
        use crate::test_support::{
            fresh_test_derived_world, fresh_test_world_in_domain, insert_ready_full_chunk,
        };

        let primary_fixture = fresh_test_world_in_domain("directory", "overworld");
        let primary = &primary_fixture.world;
        let other_fixture = fresh_test_derived_world(primary, "other");
        let other = &other_fixture.world;
        insert_ready_full_chunk(other, ChunkPos::new(0, 0));
        let owner: SharedEntity = ChickenEntity::new(
            &vanilla_entities::CHICKEN,
            1,
            DVec3::ZERO,
            Arc::downgrade(other),
        );
        other
            .try_add_entity(Arc::clone(&owner))
            .expect("register owner");
        let mut worlds = super::WorldMap::new("directory".to_owned(), &[], &[]);
        worlds.insert(primary.key.clone(), Arc::clone(primary));
        worlds.insert(other.key.clone(), Arc::clone(other));
        assert!(Arc::ptr_eq(
            &primary
                .get_entity_in_domain_by_uuid(&owner.uuid())
                .expect("other world owner"),
            &owner
        ));

        let replacement_fixture = fresh_test_derived_world(primary, "other");
        let replacement = &replacement_fixture.world;
        worlds.insert(replacement.key.clone(), Arc::clone(replacement));
        assert!(
            primary
                .get_entity_in_domain_by_uuid(&owner.uuid())
                .is_none()
        );
        assert!(
            other.get_entity_by_uuid(&owner.uuid()).is_some(),
            "old world is still alive but no longer loaded in the map"
        );
        let weak = Arc::downgrade(replacement);
        drop(replacement_fixture);
        drop(worlds);
        assert!(
            weak.upgrade().is_none(),
            "domain directories must not keep worlds alive"
        );
    }

    #[test]
    fn nether_portal_target_names_follow_vanilla_level_keys() {
        assert_eq!(nether_portal_target_world_name("overworld"), "the_nether");
        assert_eq!(nether_portal_target_world_name("the_end"), "the_nether");
        assert_eq!(nether_portal_target_world_name("the_nether"), "overworld");
    }

    #[test]
    fn end_entry_portal_target_name_is_only_for_non_end_sources() {
        assert_eq!(
            end_entry_portal_target_world_name("overworld"),
            Some("the_end")
        );
        assert_eq!(
            end_entry_portal_target_world_name("the_nether"),
            Some("the_end")
        );
        assert_eq!(end_entry_portal_target_world_name("the_end"), None);
    }
}
