//! Command arguments naming a registry entry or a tag of its registry.

use steel_registry::biome::Biome;
use steel_registry::mob_effect::MobEffect;
use steel_registry::poi::PointOfInterestType;
use steel_registry::structure::StructureData;
use steel_registry::{RegistryEntry, TaggedRegistryExt};
use steel_utils::{Identifier, translations};

use super::argument::{parse_identifier, unknown_resource};
use super::suggestions::{identifier_matches, suggest_resources};
use crate::command::brigadier::{
    CommandSyntaxError, CommandSyntaxErrorKind, StringReader, SuggestionsBuilder,
};

const TAG_PREFIX: char = '#';

pub(crate) type BiomeOrTag = ResourceOrTag<Biome>;
pub(crate) type MobEffectOrTag = ResourceOrTag<MobEffect>;
pub(crate) type PoiOrTag = ResourceOrTag<PointOfInterestType>;
pub(crate) type StructureOrTag = ResourceOrTag<StructureData>;

/// A registry entry or tag resolved from a command argument.
#[derive(Debug)]
pub(crate) enum ResourceOrTag<T: 'static> {
    Resource(&'static T),
    Tag(Identifier),
}

// A derive would needlessly require `T: Clone`.
impl<T> Clone for ResourceOrTag<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Resource(resource) => Self::Resource(resource),
            Self::Tag(tag) => Self::Tag(tag.clone()),
        }
    }
}

impl<T: RegistryEntry> ResourceOrTag<T> {
    pub(crate) fn matches<R>(&self, registry: &R, entry: &'static T) -> bool
    where
        R: TaggedRegistryExt<Entry = T>,
    {
        match self {
            Self::Resource(resource) => *resource == entry,
            Self::Tag(tag) => registry.is_in_tag(entry, tag),
        }
    }

    /// Returns the named entry, or every entry of the named tag.
    pub(crate) fn resolve<R>(&self, registry: &R) -> Vec<&'static T>
    where
        R: TaggedRegistryExt<Entry = T>,
    {
        match self {
            Self::Resource(resource) => vec![*resource],
            Self::Tag(tag) => registry.iter_tag(tag).collect(),
        }
    }

    pub(crate) fn as_printable(&self) -> String {
        match self {
            Self::Resource(resource) => resource.key().to_string(),
            Self::Tag(tag) => format!("{TAG_PREFIX}{tag}"),
        }
    }

    /// Returns the argument's name, followed by the entry found through a tag.
    pub(crate) fn found_name(&self, found: &Identifier) -> String {
        match self {
            Self::Resource(_) => self.as_printable(),
            Self::Tag(_) => format!("{} ({found})", self.as_printable()),
        }
    }
}

pub(super) fn parse_resource_or_tag<R: TaggedRegistryExt>(
    reader: &mut StringReader<'_>,
    registry: &R,
    registry_key: &Identifier,
) -> Result<ResourceOrTag<R::Entry>, CommandSyntaxError> {
    if reader.peek() != Some(TAG_PREFIX) {
        let key = parse_identifier(reader)?;
        return registry
            .by_key(&key)
            .map(ResourceOrTag::Resource)
            .ok_or_else(|| unknown_resource(reader, &key, registry_key));
    }

    let start = reader.checkpoint();
    reader.skip();
    let result = parse_tag(reader, registry, registry_key);
    if result.is_err() {
        reader.restore(start);
    }
    result.map(ResourceOrTag::Tag)
}

fn parse_tag<R: TaggedRegistryExt>(
    reader: &mut StringReader<'_>,
    registry: &R,
    registry_key: &Identifier,
) -> Result<Identifier, CommandSyntaxError> {
    let key = parse_identifier(reader)?;
    if registry.tag_keys().any(|tag| tag == &key) {
        return Ok(key);
    }

    let message = translations::ARGUMENT_RESOURCE_TAG_NOT_FOUND
        .message([key.to_string(), registry_key.to_string()])
        .component();
    Err(reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(message))))
}

pub(super) fn suggest_resource_or_tag<R: TaggedRegistryExt>(
    builder: &mut SuggestionsBuilder<'_>,
    registry: &R,
) {
    let remaining = builder.remaining_lowercase().to_owned();
    let tag_pattern = remaining.strip_prefix(TAG_PREFIX);

    if tag_pattern.is_none() {
        let resources = (0..registry.len()).filter_map(|id| registry.by_id(id));
        suggest_resources(resources.map(RegistryEntry::key), builder);
    }

    let Some(tag_pattern) = tag_pattern.or_else(|| remaining.is_empty().then_some("")) else {
        return;
    };

    for tag in registry
        .tag_keys()
        .filter(|tag| identifier_matches(tag_pattern, tag))
    {
        builder.suggest(format!("{TAG_PREFIX}{tag}"));
    }
}
