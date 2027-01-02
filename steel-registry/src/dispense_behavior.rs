//! `minecraft:dispense_behavior` registry entries.
//!
//! Clients require this registry during configuration and every item references an entry through
//! its `minecraft:dispense_behavior` component. Entries only carry their sync data.
// TODO: Execute these entries once dispensers and droppers are implemented.

use std::io::{Cursor, Error, Result, Write};
use std::str::FromStr;

use rustc_hash::FxHashMap;
use simdnbt::borrow::NbtTag as BorrowedNbtTag;
use simdnbt::owned::{NbtTag, read_tag};
use simdnbt::{FromNbtTag, ToNbtTag};

use steel_utils::Identifier;
use steel_utils::hash::{ComponentHasher, HashComponent};
use steel_utils::serial::{ReadFrom, WriteTo};

use crate::{REGISTRY, RegistryExt};

/// `PartialEq`/`Eq` come from [`crate::impl_registry_entry!`] (identity by address).
#[derive(Debug)]
pub struct DispenseBehavior {
    pub key: Identifier,
    pub nbt: fn() -> NbtTag,
}

impl ToNbtTag for &DispenseBehavior {
    fn to_nbt_tag(self) -> NbtTag {
        (self.nbt)()
    }
}

pub type DispenseBehaviorRef = &'static DispenseBehavior;

/// Item component referencing a [`DispenseBehavior`] entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispenseBehaviorComponent {
    pub dispense_behavior: DispenseBehaviorRef,
}

// TODO: Decode inline lists in item NBT and packets through registered behavior type codecs.
impl DispenseBehaviorComponent {
    #[must_use]
    pub const fn new(dispense_behavior: DispenseBehaviorRef) -> Self {
        Self { dispense_behavior }
    }

    fn from_key(key: &str) -> Option<Self> {
        let key = Identifier::from_str(key).ok()?;
        REGISTRY.dispense_behaviors.by_key(&key).map(Self::new)
    }
}

/// Vanilla defines no stream codec for this component, so it is sent as its persistent NBT.
impl WriteTo for DispenseBehaviorComponent {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        let mut encoded = Vec::new();
        self.clone().to_nbt_tag().write(&mut encoded);
        writer.write_all(&encoded)
    }
}

impl ReadFrom for DispenseBehaviorComponent {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let tag =
            read_tag(data).map_err(|error| Error::other(format!("Invalid NBT: {error:?}")))?;
        tag.string()
            .and_then(|key| Self::from_key(&key.to_str()))
            .ok_or_else(|| Error::other("Unknown dispense behavior"))
    }
}

impl ToNbtTag for DispenseBehaviorComponent {
    fn to_nbt_tag(self) -> NbtTag {
        self.dispense_behavior.key.to_string().to_nbt_tag()
    }
}

impl FromNbtTag for DispenseBehaviorComponent {
    fn from_nbt_tag(tag: BorrowedNbtTag) -> Option<Self> {
        Self::from_key(&tag.string()?.to_str())
    }
}

impl HashComponent for DispenseBehaviorComponent {
    fn hash_component(&self, hasher: &mut ComponentHasher) {
        hasher.put_string(&self.dispense_behavior.key.to_string());
    }
}

pub struct DispenseBehaviorRegistry {
    dispense_behaviors_by_id: Vec<DispenseBehaviorRef>,
    dispense_behaviors_by_key: FxHashMap<Identifier, usize>,
    allows_registering: bool,
}

impl DispenseBehaviorRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            dispense_behaviors_by_id: Vec::new(),
            dispense_behaviors_by_key: FxHashMap::default(),
            allows_registering: true,
        }
    }
}

crate::impl_standard_methods!(
    DispenseBehaviorRegistry,
    DispenseBehaviorRef,
    dispense_behaviors_by_id,
    dispense_behaviors_by_key,
    allows_registering
);

crate::impl_registry!(
    DispenseBehaviorRegistry,
    DispenseBehavior,
    dispense_behaviors_by_id,
    dispense_behaviors_by_key,
    dispense_behaviors
);
