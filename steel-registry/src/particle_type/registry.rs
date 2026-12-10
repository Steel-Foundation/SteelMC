use rustc_hash::FxHashMap;

use steel_utils::Identifier;

use crate::particle_type::{ParticleType, ParticleTypeRef};

pub struct ParticleTypeRegistry {
    particle_types_by_id: Vec<ParticleTypeRef>,
    particle_types_by_key: FxHashMap<Identifier, usize>,
    allows_registering: bool,
}

impl ParticleTypeRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            particle_types_by_id: Vec::new(),
            particle_types_by_key: FxHashMap::default(),
            allows_registering: true,
        }
    }

    pub(super) fn registered_entry_with_id(
        &self,
        entry: ParticleTypeRef,
    ) -> Option<(usize, ParticleTypeRef)> {
        let id = self.particle_types_by_key.get(&entry.key).copied()?;
        let registered = self.particle_types_by_id.get(id).copied()?;
        std::ptr::eq(registered, entry).then_some((id, registered))
    }
}

crate::impl_standard_methods!(
    ParticleTypeRegistry,
    ParticleTypeRef,
    particle_types_by_id,
    particle_types_by_key,
    allows_registering,
    "Cannot register duplicate particle type key: {}"
);

crate::impl_registry!(
    ParticleTypeRegistry,
    ParticleType,
    particle_types_by_id,
    particle_types_by_key,
    particle_types
);
