//! Runtime entity attribute system.
//!
use core::iter;

use simdnbt::borrow::NbtCompound as BorrowedNbtCompoundView;
use simdnbt::owned::{NbtCompound, NbtList};

use steel_protocol::packets::game::{AttributeModifierData, AttributeSnapshot};
pub use steel_registry::attribute::AttributeModifierOperation;
use steel_registry::attribute::AttributeRef;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::{REGISTRY, RegistryEntry, RegistryExt};
use steel_utils::Identifier;
use steel_utils::nbt::NbtValueInput as _;

/// Growable bitmask for tracking dirty attribute IDs.
pub struct DirtySet {
    chunks: Vec<u64>,
}

impl Default for DirtySet {
    fn default() -> Self {
        Self::new()
    }
}

impl DirtySet {
    /// Creates an empty dirty set
    #[must_use]
    pub const fn new() -> Self {
        Self { chunks: Vec::new() }
    }

    /// Marks an attribute ID as dirty
    pub fn mark(&mut self, id: u16) {
        let chunk = id as usize / 64;
        let bit = id as usize % 64;
        if chunk >= self.chunks.len() {
            self.chunks.resize(chunk + 1, 0);
        }
        self.chunks[chunk] |= 1 << bit;
    }

    /// Returns `true` if no attributes are dirty
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chunks.iter().all(|&c| c == 0)
    }

    /// Drains all marked IDs, clearing the set
    pub fn drain(&mut self) -> impl Iterator<Item = u16> + '_ {
        self.chunks.iter_mut().enumerate().flat_map(|(i, chunk)| {
            let mut bits = *chunk;
            *chunk = 0;
            iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let bit = bits.trailing_zeros() as u16;
                bits &= bits - 1;
                Some(i as u16 * 64 + bit)
            })
        })
    }
}

/// A modifier applied to an attribute instance
#[derive(Clone, Debug)]
pub struct AttributeModifier {
    /// Unique identifier (e.g. `minecraft:sprinting`)
    pub id: Identifier,
    /// The modifier value
    pub amount: f64,
    /// How the modifier is applied during calculation
    pub operation: AttributeModifierOperation,
}

impl AttributeModifier {
    fn from_vanilla_nbt(nbt: BorrowedNbtCompoundView<'_, '_>) -> Option<Self> {
        Some(Self {
            id: nbt.string("id")?.to_str().parse().ok()?,
            amount: nbt.double_value("amount")?,
            operation: AttributeModifierOperation::by_name(&nbt.string("operation")?.to_str())?,
        })
    }
}

/// A modifier installed on an attribute instance
struct AppliedModifier {
    modifier: AttributeModifier,
    /// `true` means the modifier survives serialization
    persistent: bool,
}

/// Runtime state for a single attribute on an entity
pub struct AttributeInstance {
    attribute: AttributeRef,
    base_value: f64,
    materialized: bool,
    /// Kept in insertion order, which is visible in NBT and sync packets
    modifiers: Vec<AppliedModifier>,
    cached_value: f64,
}

impl AttributeInstance {
    const fn new(attribute: AttributeRef, base_value: f64) -> Self {
        let cached = attribute.sanitize_value(base_value);
        Self {
            attribute,
            base_value,
            materialized: false,
            modifiers: Vec::new(),
            cached_value: cached,
        }
    }

    /// Returns the attribute definition
    #[must_use]
    pub const fn attribute(&self) -> AttributeRef {
        self.attribute
    }

    /// Returns the base value before modifiers
    #[must_use]
    pub const fn base_value(&self) -> f64 {
        self.base_value
    }

    /// Returns an iterator over all applied modifiers (transient and permanent).
    pub fn modifiers(&self) -> impl Iterator<Item = &AttributeModifier> {
        self.modifiers.iter().map(|applied| &applied.modifier)
    }

    /// Sets the base value and recalculates. Returns `true` if changed
    #[expect(
        clippy::float_cmp,
        reason = "vanilla uses exact base value equality for dirty checks"
    )]
    pub fn set_base_value(&mut self, value: f64) -> bool {
        if self.base_value == value {
            return false;
        }
        self.base_value = value;
        self.recalculate();
        true
    }

    /// Returns the final calculated value (base + modifiers, clamped)
    #[must_use]
    pub const fn value(&self) -> f64 {
        self.cached_value
    }

    /// Returns a modifier by ID if present.
    #[must_use]
    pub fn get_modifier(&self, id: &Identifier) -> Option<&AttributeModifier> {
        self.modifiers().find(|modifier| modifier.id == *id)
    }

    /// Adds a modifier. Returns `false` if a modifier with this ID already exists
    pub fn add_modifier(&mut self, modifier: AttributeModifier, persistent: bool) -> bool {
        if self.has_modifier(&modifier.id) {
            return false;
        }
        self.modifiers.push(AppliedModifier {
            modifier,
            persistent,
        });
        self.recalculate();
        true
    }

    /// Returns whether a modifier with the given ID exists.
    #[must_use]
    pub fn has_modifier(&self, id: &Identifier) -> bool {
        self.modifiers().any(|modifier| modifier.id == *id)
    }

    /// Adds or replaces a modifier. Returns `true` if the value actually changed.
    #[expect(
        clippy::float_cmp,
        reason = "exact equality is intentional — we want to skip recalculation when the modifier is identical"
    )]
    pub fn set_modifier(&mut self, modifier: AttributeModifier, persistent: bool) -> bool {
        let applied = AppliedModifier {
            modifier,
            persistent,
        };
        if let Some(existing) = self
            .modifiers
            .iter_mut()
            .find(|existing| existing.modifier.id == applied.modifier.id)
        {
            if existing.modifier.amount == applied.modifier.amount
                && existing.modifier.operation == applied.modifier.operation
                && existing.persistent == applied.persistent
            {
                return false;
            }
            *existing = applied;
        } else {
            self.modifiers.push(applied);
        }
        self.recalculate();
        true
    }

    /// Removes a modifier by ID, Returns `true` if it existed
    pub fn remove_modifier(&mut self, id: &Identifier) -> bool {
        let Some(idx) = self.modifiers().position(|m| m.id == *id) else {
            return false;
        };
        self.modifiers.remove(idx);
        self.recalculate();
        true
    }

    /// Returns an iterator over permanent modifiers (for serialization)
    pub fn permanent_modifiers(&self) -> impl Iterator<Item = &AttributeModifier> {
        self.modifiers
            .iter()
            .filter(|applied| applied.persistent)
            .map(|applied| &applied.modifier)
    }

    /// Removes all transient (non-persistent) modifiers. Returns `true` if any were removed
    fn remove_transient_modifiers(&mut self) -> bool {
        let previous_len = self.modifiers.len();
        self.modifiers.retain(|applied| applied.persistent);
        if self.modifiers.len() == previous_len {
            return false;
        }
        self.recalculate();
        true
    }

    /// Removes every modifier while preserving the base value
    fn remove_modifiers(&mut self) -> bool {
        if self.modifiers.is_empty() {
            return false;
        }

        self.modifiers.clear();
        self.recalculate();
        true
    }

    /// Three-phase vanilla calculation:
    /// 1. `ADD_VALUE`
    /// 2. `ADD_MULTIPLIED_BASE`
    /// 3. `ADD_MULTIPLIED_TOTAL`
    fn recalculate(&mut self) {
        let mut base = self.base_value;
        for m in self.modifiers() {
            if m.operation == AttributeModifierOperation::AddValue {
                base += m.amount;
            }
        }

        let mut result = base;
        for m in self.modifiers() {
            if m.operation == AttributeModifierOperation::AddMultipliedBase {
                result += base * m.amount;
            }
        }
        for m in self.modifiers() {
            if m.operation == AttributeModifierOperation::AddMultipliedTotal {
                result *= 1.0 + m.amount;
            }
        }

        self.cached_value = self.attribute.sanitize_value(result);
    }

    /// Builds a network snapshot for `CUpdateAttributes`
    fn to_snapshot(&self, attribute_id: i32) -> AttributeSnapshot {
        AttributeSnapshot {
            attribute_id,
            base_value: self.base_value,
            modifiers: self
                .modifiers()
                .map(|m| AttributeModifierData {
                    id: m.id.clone(),
                    amount: m.amount,
                    operation: m.operation,
                })
                .collect(),
        }
    }
}

/// Per-entity container for attribute instances with dirty tracking
///
/// Indexed by attribute registry ID. Two dirty sets match vanilla's design:
/// - `to_update`: all dirty attributes, drained for server-side effects
/// - `to_sync`: syncable dirty attributes, drained for network packets
pub struct AttributeMap {
    instances: Vec<Option<AttributeInstance>>,
    to_update: DirtySet,
    to_sync: DirtySet,
}

impl AttributeMap {
    /// Creates an `AttributeMap` from an entity type's default attributes
    ///
    /// # Panics
    /// Panics if generated entity default attributes reference an attribute
    /// that is missing from the generated vanilla registry.
    // TODO: Add AttributeSupplier for lazy instantiation when mob entities are implemented
    #[must_use]
    pub fn new_for_entity(entity_type: EntityTypeRef) -> Self {
        let attr_count = REGISTRY.attributes.len();
        let mut instances = Vec::with_capacity(attr_count);
        instances.resize_with(attr_count, || None);

        for &(attr_name, base_value) in entity_type.default_attributes {
            let key = Identifier::vanilla_static(attr_name);
            let Some(id) = REGISTRY.attributes.id_from_key(&key) else {
                panic!(
                    "default attributes for entity type {} reference unregistered attribute {key}",
                    entity_type.key
                );
            };
            let Some(attr) = REGISTRY.attributes.by_id(id) else {
                panic!("attribute registry id {id} for default attribute {key} is not registered");
            };
            instances[id] = Some(AttributeInstance::new(attr, base_value));
        }

        Self {
            instances,
            to_update: DirtySet::new(),
            to_sync: DirtySet::new(),
        }
    }

    /// Returns `true` if the entity has this attribute registered
    #[must_use]
    pub fn has_attribute(&self, attribute: AttributeRef) -> bool {
        attribute
            .try_id()
            .and_then(|id| self.instances.get(id))
            .is_some_and(Option::is_some)
    }

    /// Gets the calculated value of an attribute
    #[must_use]
    pub fn get_value(&self, attribute: AttributeRef) -> Option<f64> {
        let id = attribute.try_id()?;
        self.instances
            .get(id)?
            .as_ref()
            .map(AttributeInstance::value)
    }

    /// Gets the calculated value of an attribute that must exist on this entity.
    ///
    /// # Panics
    ///
    /// Panics if the entity type was not constructed with the requested
    /// attribute. Vanilla's `AttributeSupplier.getValue` is a hard failure for
    /// missing attributes; using this keeps required living attributes from
    /// silently falling back to unrelated defaults.
    #[must_use]
    pub fn required_value(&self, attribute: AttributeRef) -> f64 {
        let Some(value) = self.get_value(attribute) else {
            panic!("required attribute {} is missing", attribute.key);
        };
        value
    }

    /// Gets the base value of an attribute that must exist on this entity.
    ///
    /// # Panics
    ///
    /// Panics if the entity type was not constructed with the requested
    /// attribute, matching [`Self::required_value`].
    #[must_use]
    pub fn required_base_value(&self, attribute: AttributeRef) -> f64 {
        let Some(value) = self.get_base_value(attribute) else {
            panic!("required attribute {} is missing", attribute.key);
        };
        value
    }

    /// Gets the base value of an attribute
    #[must_use]
    pub fn get_base_value(&self, attribute: AttributeRef) -> Option<f64> {
        let id = attribute.try_id()?;
        self.instances
            .get(id)?
            .as_ref()
            .map(AttributeInstance::base_value)
    }

    /// Returns all modifier IDs currently applied to an attribute on this entity.
    #[must_use]
    pub fn modifier_ids(&self, attribute: AttributeRef) -> Vec<Identifier> {
        self.get_instance(attribute)
            .map_or_default(|instance| instance.modifiers().map(|m| m.id.clone()).collect())
    }

    /// Gets a reference to an attribute instance
    #[must_use]
    pub fn get_instance(&self, attribute: AttributeRef) -> Option<&AttributeInstance> {
        let id = attribute.try_id()?;
        self.instances.get(id)?.as_ref()
    }

    /// serializes attributes for the command NBT view including runtime defaults
    #[must_use]
    pub(crate) fn to_vanilla_nbt(&self) -> NbtList {
        Self::pack_nbt(self.instances.iter().flatten())
    }

    /// packs the entity materialized attributes for persistence
    #[must_use]
    pub(crate) fn to_persistent_nbt(&self) -> NbtList {
        Self::pack_nbt(
            self.instances
                .iter()
                .flatten()
                .filter(|instance| instance.materialized),
        )
    }

    fn pack_nbt<'a>(instances: impl Iterator<Item = &'a AttributeInstance>) -> NbtList {
        let attributes = instances
            .map(|instance| {
                let mut attribute = NbtCompound::new();
                attribute.insert("id", instance.attribute().key.to_string());
                attribute.insert("base", instance.base_value());

                let modifiers = instance
                    .permanent_modifiers()
                    .map(|modifier| {
                        let mut packed = NbtCompound::new();
                        packed.insert("id", modifier.id.to_string());
                        packed.insert("amount", modifier.amount);
                        packed.insert("operation", modifier.operation.name());
                        packed
                    })
                    .collect::<Vec<_>>();
                if !modifiers.is_empty() {
                    attribute.insert("modifiers", NbtList::Compound(modifiers));
                }

                attribute
            })
            .collect();
        NbtList::Compound(attributes)
    }

    pub(crate) fn load_vanilla_nbt(&mut self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let Some(attributes) = nbt.list("attributes").and_then(|list| list.compounds()) else {
            return;
        };

        for packed in attributes {
            let Some(key) = packed.string("id").and_then(|id| id.to_str().parse().ok()) else {
                continue;
            };

            let Some(id) = REGISTRY.attributes.id_from_key(&key) else {
                continue;
            };

            let base = match packed.double_value("base") {
                Some(value) => value,
                None if packed.get("base").is_none() => 0.0,
                None => continue,
            };

            let Some(instance) = self.materialize(id) else {
                continue;
            };

            instance.set_base_value(base);

            if let Some(modifiers) = packed.list("modifiers").and_then(|list| list.compounds()) {
                for modifier in modifiers
                    .into_iter()
                    .filter_map(AttributeModifier::from_vanilla_nbt)
                {
                    instance.set_modifier(modifier, true);
                }
            }

            let attribute = instance.attribute();
            self.mark_dirty(id, attribute);
        }
    }

    /// Returns whether an attribute has a modifier with the given ID.
    #[must_use]
    pub fn has_modifier(&self, attribute: AttributeRef, modifier_id: &Identifier) -> bool {
        self.get_instance(attribute)
            .is_some_and(|instance| instance.has_modifier(modifier_id))
    }

    /// Sets the base value of an attribute
    pub fn set_base_value(&mut self, attribute: AttributeRef, value: f64) {
        let Some(id) = attribute.try_id() else { return };
        let Some(instance) = self.materialize(id) else {
            return;
        };

        if instance.set_base_value(value) {
            self.mark_dirty(id, attribute);
        }
    }

    /// Resets the base value of an attribute to the entity type's default value.
    /// Returns `false` if the entity does not have this attribute.
    pub fn reset_base_value(
        &mut self,
        entity_type: EntityTypeRef,
        attribute: AttributeRef,
    ) -> bool {
        let Some(id) = attribute.try_id() else {
            return false;
        };
        let Some(instance) = self.materialize(id) else {
            return false;
        };

        let default_base = entity_type
            .default_attributes
            .iter()
            .find(|&&(name, _)| Identifier::vanilla_static(name) == attribute.key)
            .map_or(attribute.default_value, |&(_, base)| base);

        if instance.set_base_value(default_base) {
            self.mark_dirty(id, attribute);
        }
        true
    }

    fn materialize(&mut self, id: usize) -> Option<&mut AttributeInstance> {
        let instance = self.instances.get_mut(id)?.as_mut()?;
        instance.materialized = true;

        Some(instance)
    }

    /// Assigns base values from attributes present in both maps.
    pub fn assign_base_values(&mut self, other: &Self) {
        let Self {
            instances,
            to_update,
            to_sync,
        } = self;

        for (id, other_instance) in other.instances.iter().enumerate() {
            let Some(other_instance) = other_instance else {
                continue;
            };
            let Some(Some(instance)) = instances.get_mut(id) else {
                continue;
            };

            let changed = instance.set_base_value(other_instance.base_value());
            instance.materialized |= other_instance.materialized || changed;

            if changed {
                to_update.mark(id as u16);
                if instance.attribute.syncable {
                    to_sync.mark(id as u16);
                }
            }
        }
    }

    /// Adds permanent modifiers from attributes present in both maps.
    ///
    /// # Panics
    ///
    /// Panics if the destination already has a modifier with the same ID,
    /// matching vanilla's `AttributeInstance.addPermanentModifier` contract.
    pub fn assign_permanent_modifiers(&mut self, other: &Self) {
        let Self {
            instances,
            to_update,
            to_sync,
        } = self;

        for (id, other_instance) in other.instances.iter().enumerate() {
            let Some(other_instance) = other_instance else {
                continue;
            };
            let Some(Some(instance)) = instances.get_mut(id) else {
                continue;
            };

            instance.materialized |= other_instance.materialized;

            for modifier in other_instance.permanent_modifiers() {
                assert!(
                    instance.add_modifier(modifier.clone(), true),
                    "modifier {} is already applied to attribute {}",
                    modifier.id,
                    instance.attribute.key
                );
                to_update.mark(id as u16);
                if instance.attribute.syncable {
                    to_sync.mark(id as u16);
                }
            }
        }
    }

    /// Returns a modifier on an attribute by ID if present.
    #[must_use]
    pub fn get_modifier(
        &self,
        attribute: AttributeRef,
        modifier_id: &Identifier,
    ) -> Option<&AttributeModifier> {
        self.get_instance(attribute)?.get_modifier(modifier_id)
    }

    /// Adds a modifier to an attribute. Returns `false` if the modifier ID already exists
    pub fn add_modifier(
        &mut self,
        attribute: AttributeRef,
        modifier: AttributeModifier,
        persistent: bool,
    ) -> bool {
        let Some(id) = attribute.try_id() else {
            return false;
        };
        let Some(instance) = self.materialize(id) else {
            return false;
        };

        if instance.add_modifier(modifier, persistent) {
            self.mark_dirty(id, attribute);
            true
        } else {
            false
        }
    }

    /// Adds or replaces a modifier on an attribute
    pub fn set_modifier(
        &mut self,
        attribute: AttributeRef,
        modifier: AttributeModifier,
        persistent: bool,
    ) {
        let Some(id) = attribute.try_id() else { return };
        let Some(instance) = self.materialize(id) else {
            return;
        };

        if instance.set_modifier(modifier, persistent) {
            self.mark_dirty(id, attribute);
        }
    }

    /// Removes a modifier from an attribute. Returns `true` if it existed
    pub fn remove_modifier(&mut self, attribute: AttributeRef, modifier_id: &Identifier) -> bool {
        let Some(id) = attribute.try_id() else {
            return false;
        };
        let Some(Some(instance)) = self.instances.get_mut(id) else {
            return false;
        };
        if instance.remove_modifier(modifier_id) {
            self.mark_dirty(id, attribute);
            true
        } else {
            false
        }
    }

    fn mark_dirty(&mut self, id: usize, attribute: AttributeRef) {
        let id = id as u16;
        self.to_update.mark(id);
        if attribute.syncable {
            self.to_sync.mark(id);
        }
    }

    /// Returns `true` if there are dirty attributes needing server-side effects
    #[must_use]
    pub fn has_dirty_updates(&self) -> bool {
        !self.to_update.is_empty()
    }

    /// Returns `true` if there are syncable dirty attributes needing network send
    #[must_use]
    pub fn has_dirty_sync(&self) -> bool {
        !self.to_sync.is_empty()
    }

    /// Drains `to_update` and returns the dirty attribute refs
    pub fn drain_dirty_updates(&mut self) -> Vec<AttributeRef> {
        self.to_update
            .drain()
            .filter_map(|id| {
                self.instances
                    .get(id as usize)?
                    .as_ref()
                    .map(|inst| inst.attribute)
            })
            .collect()
    }

    /// Drains `to_sync` and builds `AttributeSnapshot`s for `CUpdateAttributes`
    pub fn drain_dirty_sync(&mut self) -> Vec<AttributeSnapshot> {
        let ids: Vec<u16> = self.to_sync.drain().collect();
        let mut snapshots = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(Some(instance)) = self.instances.get(id as usize) {
                snapshots.push(instance.to_snapshot(i32::from(id)));
            }
        }
        snapshots
    }

    /// Returns snapshots for ALL syncable attributes (initial tracking sync)
    #[must_use]
    pub fn syncable_snapshots(&self) -> Vec<AttributeSnapshot> {
        let mut snapshots = Vec::new();
        for (id, slot) in self.instances.iter().enumerate() {
            if let Some(inst) = slot
                && inst.attribute.syncable
            {
                snapshots.push(inst.to_snapshot(id as i32));
            }
        }
        snapshots
    }

    /// Returns every attribute to the default base value of `entity_type` with
    /// no modifiers, as on a newly created entity.
    pub(crate) fn reset_to_defaults(&mut self, entity_type: EntityTypeRef) {
        let Self {
            instances,
            to_update,
            to_sync,
        } = self;
        let defaults = Self::new_for_entity(entity_type).instances;
        for (id, (slot, default)) in instances.iter_mut().zip(defaults).enumerate() {
            let (Some(instance), Some(default)) = (slot.as_mut(), default) else {
                continue;
            };
            let changed = instance.base_value.to_bits() != default.base_value.to_bits()
                || !instance.modifiers.is_empty();
            *instance = default;
            if changed {
                to_update.mark(id as u16);
                if instance.attribute.syncable {
                    to_sync.mark(id as u16);
                }
            }
        }
    }

    /// Removes all transient modifiers (e.g. on respawn)
    pub fn remove_all_transient(&mut self) {
        let Self {
            instances,
            to_update,
            to_sync,
        } = self;
        for (id, slot) in instances.iter_mut().enumerate() {
            if let Some(inst) = slot
                && inst.remove_transient_modifiers()
            {
                to_update.mark(id as u16);
                if inst.attribute.syncable {
                    to_sync.mark(id as u16);
                }
            }
        }
    }

    /// Removes all permanent and transient modifiers while preserving base values
    pub fn remove_all_modifiers(&mut self) {
        let Self {
            instances,
            to_update,
            to_sync,
        } = self;
        for (id, slot) in instances.iter_mut().enumerate() {
            if let Some(inst) = slot
                && inst.remove_modifiers()
            {
                to_update.mark(id as u16);
                if inst.attribute.syncable {
                    to_sync.mark(id as u16);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use simdnbt::owned::NbtTag;

    use steel_registry::{REGISTRY, init_vanilla_registry, vanilla_attributes, vanilla_entities};

    use super::*;

    #[test]
    fn all_generated_entity_default_attributes_resolve() {
        init_vanilla_registry();

        for (_, entity_type) in REGISTRY.entity_types.iter() {
            let _ = AttributeMap::new_for_entity(entity_type);
        }
    }

    #[test]
    fn player_gravity_is_initialized_from_default_attributes() {
        init_vanilla_registry();

        let attributes = AttributeMap::new_for_entity(&vanilla_entities::PLAYER);

        assert_eq!(
            attributes
                .required_value(vanilla_attributes::GRAVITY)
                .to_bits(),
            vanilla_attributes::GRAVITY.default_value.to_bits()
        );
    }

    #[test]
    fn vanilla_nbt_only_contains_permanent_modifiers() {
        init_vanilla_registry();
        let mut attributes = AttributeMap::new_for_entity(&vanilla_entities::PLAYER);
        attributes.add_modifier(
            vanilla_attributes::MAX_HEALTH,
            AttributeModifier {
                id: Identifier::vanilla_static("transient_test"),
                amount: 1.0,
                operation: AttributeModifierOperation::AddValue,
            },
            false,
        );
        attributes.add_modifier(
            vanilla_attributes::MAX_HEALTH,
            AttributeModifier {
                id: Identifier::vanilla_static("permanent_test"),
                amount: 2.0,
                operation: AttributeModifierOperation::AddMultipliedBase,
            },
            true,
        );

        let NbtList::Compound(packed_attributes) = attributes.to_vanilla_nbt() else {
            panic!("attributes should serialize as a compound list");
        };
        let max_health = packed_attributes
            .iter()
            .find(|attribute| {
                attribute.string("id").is_some_and(|id| {
                    id.to_str().as_ref() == vanilla_attributes::MAX_HEALTH.key.to_string()
                })
            })
            .unwrap_or_else(|| panic!("max health should be serialized"));
        let Some(NbtTag::List(NbtList::Compound(modifiers))) = max_health.get("modifiers") else {
            panic!("permanent modifier should be serialized");
        };

        assert_eq!(modifiers.len(), 1);
        assert_eq!(
            modifiers[0].string("id").map(ToString::to_string),
            Some("minecraft:permanent_test".to_owned())
        );
        assert_eq!(modifiers[0].double("amount"), Some(2.0));
        assert_eq!(
            modifiers[0].string("operation").map(ToString::to_string),
            Some("add_multiplied_base".to_owned())
        );
    }

    #[test]
    fn removing_all_modifiers_preserves_base_value() {
        init_vanilla_registry();
        let mut attributes = AttributeMap::new_for_entity(&vanilla_entities::PLAYER);
        attributes.set_base_value(vanilla_attributes::MAX_HEALTH, 30.0);

        let transient_id = Identifier::vanilla_static("transient_test");
        let permanent_id = Identifier::vanilla_static("permanent_test");
        assert!(attributes.add_modifier(
            vanilla_attributes::MAX_HEALTH,
            AttributeModifier {
                id: Identifier::vanilla_static("transient_test"),
                amount: 2.0,
                operation: AttributeModifierOperation::AddValue,
            },
            false,
        ));
        assert!(attributes.add_modifier(
            vanilla_attributes::MAX_HEALTH,
            AttributeModifier {
                id: Identifier::vanilla_static("permanent_test"),
                amount: 3.0,
                operation: AttributeModifierOperation::AddValue,
            },
            true,
        ));

        attributes.remove_all_modifiers();

        assert_eq!(
            attributes
                .get_base_value(vanilla_attributes::MAX_HEALTH)
                .map(f64::to_bits),
            Some(30.0_f64.to_bits())
        );
        assert_eq!(
            attributes
                .get_value(vanilla_attributes::MAX_HEALTH)
                .map(f64::to_bits),
            Some(30.0_f64.to_bits())
        );
        assert!(!attributes.has_modifier(vanilla_attributes::MAX_HEALTH, &transient_id));
        assert!(!attributes.has_modifier(vanilla_attributes::MAX_HEALTH, &permanent_id));
    }

    #[test]
    fn assigning_base_values_only_changes_attributes_present_in_both_maps() {
        init_vanilla_registry();
        let mut source = AttributeMap::new_for_entity(&vanilla_entities::ZOMBIE);
        let mut destination = AttributeMap::new_for_entity(&vanilla_entities::PLAYER);

        source.set_base_value(vanilla_attributes::MAX_HEALTH, 37.0);
        source.set_base_value(vanilla_attributes::ATTACK_DAMAGE, 8.0);
        destination.set_base_value(vanilla_attributes::LUCK, 9.0);
        destination.drain_dirty_updates();
        destination.drain_dirty_sync();

        destination.assign_base_values(&source);
        let Some(max_health_id) = vanilla_attributes::MAX_HEALTH.try_id() else {
            panic!("max health should be registered");
        };
        let Some(attack_damage_id) = vanilla_attributes::ATTACK_DAMAGE.try_id() else {
            panic!("attack damage should be registered");
        };

        assert_eq!(
            destination
                .get_base_value(vanilla_attributes::MAX_HEALTH)
                .map(f64::to_bits),
            Some(37.0_f64.to_bits())
        );
        assert_eq!(
            destination
                .get_base_value(vanilla_attributes::LUCK)
                .map(f64::to_bits),
            Some(9.0_f64.to_bits())
        );
        assert_eq!(
            destination
                .get_base_value(vanilla_attributes::ATTACK_DAMAGE)
                .map(f64::to_bits),
            Some(8.0_f64.to_bits())
        );
        let dirty_updates = destination.drain_dirty_updates();
        assert!(
            dirty_updates
                .iter()
                .any(|attribute| attribute.key == vanilla_attributes::MAX_HEALTH.key)
        );
        assert!(
            dirty_updates
                .iter()
                .any(|attribute| attribute.key == vanilla_attributes::ATTACK_DAMAGE.key)
        );
        let dirty_sync = destination.drain_dirty_sync();
        assert!(
            dirty_sync
                .iter()
                .any(|snapshot| snapshot.attribute_id == max_health_id as i32)
        );
        assert!(
            dirty_sync
                .iter()
                .all(|snapshot| snapshot.attribute_id != attack_damage_id as i32)
        );

        destination.assign_base_values(&source);

        assert!(!destination.has_dirty_updates());
        assert!(!destination.has_dirty_sync());
    }

    #[test]
    fn removing_modifiers_preserves_insertion_order() {
        init_vanilla_registry();
        let mut attributes = AttributeMap::new_for_entity(&vanilla_entities::PLAYER);
        let ids = ["a", "b", "c", "d", "e"].map(|name| Identifier::new_static("steel", name));
        for (index, id) in ids.iter().enumerate() {
            // `b` is the only transient modifier.
            assert!(attributes.add_modifier(
                vanilla_attributes::MAX_HEALTH,
                AttributeModifier {
                    id: id.clone(),
                    amount: 1.0,
                    operation: AttributeModifierOperation::AddValue,
                },
                index != 1,
            ));
        }
        let [a, _, c, d, e] = ids;

        attributes.remove_all_transient();
        assert_eq!(
            attributes.modifier_ids(vanilla_attributes::MAX_HEALTH),
            [a.clone(), c, d.clone(), e.clone()]
        );

        let removed = Identifier::new_static("steel", "c");
        assert!(attributes.remove_modifier(vanilla_attributes::MAX_HEALTH, &removed));
        assert_eq!(
            attributes.modifier_ids(vanilla_attributes::MAX_HEALTH),
            [a, d, e]
        );
    }

    #[test]
    fn assigning_permanent_modifiers_adds_only_permanent_source_modifiers() {
        init_vanilla_registry();
        let mut source = AttributeMap::new_for_entity(&vanilla_entities::PLAYER);
        let mut destination = AttributeMap::new_for_entity(&vanilla_entities::PLAYER);
        let source_transient_id = Identifier::vanilla_static("source_transient_test");
        let source_permanent_id = Identifier::vanilla_static("source_permanent_test");
        let destination_transient_id = Identifier::vanilla_static("destination_transient_test");
        let destination_permanent_id = Identifier::vanilla_static("destination_permanent_test");

        source.set_base_value(vanilla_attributes::MAX_HEALTH, 40.0);
        assert!(source.add_modifier(
            vanilla_attributes::MAX_HEALTH,
            AttributeModifier {
                id: source_transient_id.clone(),
                amount: 7.0,
                operation: AttributeModifierOperation::AddValue,
            },
            false,
        ));
        assert!(source.add_modifier(
            vanilla_attributes::MAX_HEALTH,
            AttributeModifier {
                id: source_permanent_id.clone(),
                amount: 5.0,
                operation: AttributeModifierOperation::AddValue,
            },
            true,
        ));
        destination.set_base_value(vanilla_attributes::MAX_HEALTH, 25.0);
        assert!(destination.add_modifier(
            vanilla_attributes::MAX_HEALTH,
            AttributeModifier {
                id: destination_transient_id.clone(),
                amount: 2.0,
                operation: AttributeModifierOperation::AddValue,
            },
            false,
        ));
        assert!(destination.add_modifier(
            vanilla_attributes::MAX_HEALTH,
            AttributeModifier {
                id: destination_permanent_id.clone(),
                amount: 3.0,
                operation: AttributeModifierOperation::AddValue,
            },
            true,
        ));
        destination.drain_dirty_updates();
        destination.drain_dirty_sync();

        destination.assign_permanent_modifiers(&source);

        assert_eq!(
            destination
                .get_base_value(vanilla_attributes::MAX_HEALTH)
                .map(f64::to_bits),
            Some(25.0_f64.to_bits())
        );
        assert_eq!(
            destination
                .get_value(vanilla_attributes::MAX_HEALTH)
                .map(f64::to_bits),
            Some(35.0_f64.to_bits())
        );
        assert!(!destination.has_modifier(vanilla_attributes::MAX_HEALTH, &source_transient_id));
        assert!(destination.has_modifier(vanilla_attributes::MAX_HEALTH, &source_permanent_id));
        assert!(
            destination.has_modifier(vanilla_attributes::MAX_HEALTH, &destination_transient_id)
        );
        assert!(
            destination.has_modifier(vanilla_attributes::MAX_HEALTH, &destination_permanent_id)
        );
        assert!(
            destination
                .get_instance(vanilla_attributes::MAX_HEALTH)
                .is_some_and(|instance| {
                    instance
                        .permanent_modifiers()
                        .any(|modifier| modifier.id == source_permanent_id)
                })
        );
        assert!(destination.has_dirty_updates());
        assert!(destination.has_dirty_sync());
    }

    #[test]
    #[should_panic(expected = "is already applied")]
    fn assigning_permanent_modifiers_rejects_duplicate_ids() {
        init_vanilla_registry();
        let mut source = AttributeMap::new_for_entity(&vanilla_entities::PLAYER);
        let mut destination = AttributeMap::new_for_entity(&vanilla_entities::PLAYER);
        let modifier_id = Identifier::vanilla_static("duplicate_test");

        for attributes in [&mut source, &mut destination] {
            assert!(attributes.add_modifier(
                vanilla_attributes::MAX_HEALTH,
                AttributeModifier {
                    id: modifier_id.clone(),
                    amount: 1.0,
                    operation: AttributeModifierOperation::AddValue,
                },
                true,
            ));
        }

        destination.assign_permanent_modifiers(&source);
    }
}
