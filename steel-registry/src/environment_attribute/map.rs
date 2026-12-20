use simdnbt::owned::{NbtCompound, NbtTag};

use super::{
    AttributeModifier, AttributeModifierEntry, AttributeValue, EnvironmentAttribute,
    ErasedAttributeModifierEntry, ErasedEnvironmentAttribute, ErasedEnvironmentAttributeRef,
    OperationId, TypedAttributeModifierEntry,
};

/// An attribute paired with the modifier entry a map applies to it.
#[derive(Debug, Clone, Copy)]
pub struct EnvironmentAttributeMapEntry {
    attribute: ErasedEnvironmentAttributeRef,
    modifier: &'static dyn ErasedAttributeModifierEntry,
}

impl EnvironmentAttributeMapEntry {
    /// Pairs an attribute with a modifier entry of the same value type.
    #[must_use]
    pub const fn new<V: AttributeValue, M: AttributeModifier<V>>(
        attribute: &'static EnvironmentAttribute<V>,
        modifier: &'static AttributeModifierEntry<V, M>,
    ) -> Self {
        Self {
            attribute,
            modifier,
        }
    }

    #[must_use]
    pub const fn attribute(&self) -> ErasedEnvironmentAttributeRef {
        self.attribute
    }

    #[must_use]
    pub const fn modifier(&self) -> &'static dyn ErasedAttributeModifierEntry {
        self.modifier
    }
}

/// Attribute modifiers attached to a dimension type, biome, or weather state,
/// as vanilla's `EnvironmentAttributeMap`.
///
/// Holds at most one entry per attribute.
#[derive(Debug, Clone, Copy)]
pub struct EnvironmentAttributeMap {
    entries: &'static [EnvironmentAttributeMapEntry],
}

impl EnvironmentAttributeMap {
    pub const EMPTY: Self = Self { entries: &[] };

    #[must_use]
    pub const fn new(entries: &'static [EnvironmentAttributeMapEntry]) -> Self {
        Self { entries }
    }

    #[must_use]
    pub const fn entries(&self) -> &'static [EnvironmentAttributeMapEntry] {
        self.entries
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the modifier entry for `attribute`, if this map has one.
    #[must_use]
    pub fn get(
        &self,
        attribute: &(impl ErasedEnvironmentAttribute + ?Sized),
    ) -> Option<&'static dyn ErasedAttributeModifierEntry> {
        self.entries
            .iter()
            .find(|entry| entry.attribute.key() == attribute.key())
            .map(|entry| entry.modifier)
    }

    /// Returns the typed modifier entry for `attribute`, if this map has one.
    ///
    /// Entries are paired with their attribute by
    /// [`EnvironmentAttributeMapEntry::new`], so the entry always has the
    /// attribute's value type.
    #[must_use]
    pub fn get_typed<V: AttributeValue>(
        &self,
        attribute: &EnvironmentAttribute<V>,
    ) -> Option<&'static dyn TypedAttributeModifierEntry<V>> {
        self.get(attribute)?.downcast::<V>()
    }

    #[must_use]
    pub fn contains(&self, attribute: &(impl ErasedEnvironmentAttribute + ?Sized)) -> bool {
        self.get(attribute).is_some()
    }

    /// Applies this map's modifier for `attribute` to `base`, or returns `base`
    /// unchanged when the map has no entry for it.
    #[must_use]
    pub fn apply_modifier<V: AttributeValue>(
        &self,
        attribute: &EnvironmentAttribute<V>,
        base: V,
    ) -> V {
        match self.get_typed(attribute) {
            Some(modifier) => modifier.apply(base),
            None => base,
        }
    }

    /// Iterates over the attributes this map modifies.
    pub fn attributes(&self) -> impl Iterator<Item = ErasedEnvironmentAttributeRef> {
        self.entries.iter().map(|entry| entry.attribute)
    }

    /// NBT form of the entries vanilla syncs to clients, or `None` when no
    /// entry is syncable.
    ///
    /// Matches vanilla's `EnvironmentAttributeMap.NETWORK_CODEC`: an override
    /// entry is the value itself, any other modifier is a compound with the
    /// modifier id and its argument.
    #[must_use]
    pub fn to_sync_nbt(self) -> Option<NbtTag> {
        let mut compound = NbtCompound::new();
        for entry in self.entries {
            let attribute = entry.attribute();
            if !attribute.flags().syncable {
                continue;
            }
            let modifier = entry.modifier();
            let value = if modifier.operation_id() == OperationId::Override {
                modifier.argument_to_nbt()
            } else {
                let mut full = NbtCompound::new();
                full.insert("modifier", modifier.operation_id().as_str());
                full.insert("argument", modifier.argument_to_nbt());
                NbtTag::Compound(full)
            };
            compound.insert(attribute.key().to_string().as_str(), value);
        }
        (!compound.is_empty()).then_some(NbtTag::Compound(compound))
    }
}

#[cfg(test)]
mod tests {
    use simdnbt::owned::NbtTag;

    use crate::{vanilla_biomes, vanilla_environment_attributes};

    #[test]
    fn sync_nbt_matches_vanilla_network_codec_shape() {
        let Some(NbtTag::Compound(plains)) = vanilla_biomes::PLAINS.attributes.to_sync_nbt() else {
            panic!("plains must have syncable attributes");
        };
        let sky_color = vanilla_environment_attributes::SKY_COLOR.key().to_string();
        assert_eq!(
            plains.get(&sky_color),
            Some(&NbtTag::String("#78A7FF".into())),
            "override entries encode as the bare value"
        );
        assert!(
            plains
                .get("minecraft:gameplay/natural_mob_spawns")
                .is_none(),
            "non-syncable attributes stay out of registry data"
        );

        let Some(NbtTag::Compound(basalt_deltas)) =
            vanilla_biomes::BASALT_DELTAS.attributes.to_sync_nbt()
        else {
            panic!("basalt deltas must have syncable attributes");
        };
        let ambient_particles = vanilla_environment_attributes::AMBIENT_PARTICLES
            .key()
            .to_string();
        let Some(NbtTag::Compound(entry)) = basalt_deltas.get(&ambient_particles) else {
            panic!("ambient particles must be a full modifier entry");
        };
        assert_eq!(
            entry.get("modifier"),
            Some(&NbtTag::String("append".into()))
        );
        assert!(matches!(entry.get("argument"), Some(NbtTag::List(_))));
    }
}
