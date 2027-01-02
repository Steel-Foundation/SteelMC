//! Decoders for tagged loot objects whose payloads can contain exact JSON literals.

use std::{fmt, vec};

use serde::{
    Deserializer,
    de::{Error as _, MapAccess, Visitor, value::MapDeserializer},
};
use serde_json::value::RawValue;

type Fields<'de> = MapDeserializer<'de, vec::IntoIter<(String, &'de RawValue)>, serde_json::Error>;

/// Reads the discriminator before decoding a payload. Serde's internally tagged
/// enums buffer fields as primitive values, which would round exact NBT numbers.
pub(super) fn deserialize_tagged<'de, D, T>(
    deserializer: D,
    decode: impl FnOnce(&str, Fields<'de>) -> serde_json::Result<T>,
) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
{
    struct TaggedVisitor<F>(F);

    impl<'de, T, F> Visitor<'de> for TaggedVisitor<F>
    where
        F: FnOnce(&str, Fields<'de>) -> serde_json::Result<T>,
    {
        type Value = T;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a loot object with a type field")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<T, M::Error> {
            let mut kind = None;
            let mut fields = Vec::new();
            while let Some(key) = map.next_key::<String>()? {
                if key == "type" {
                    if kind.is_some() {
                        return Err(M::Error::duplicate_field("type"));
                    }
                    kind = Some(map.next_value::<String>()?);
                } else {
                    fields.push((key, map.next_value::<&RawValue>()?));
                }
            }

            let kind = kind.ok_or_else(|| M::Error::missing_field("type"))?;
            (self.0)(&kind, MapDeserializer::new(fields.into_iter())).map_err(M::Error::custom)
        }
    }

    deserializer.deserialize_map(TaggedVisitor(decode))
}

/// Decodes each payload using its own schema after reading the discriminator.
macro_rules! deserialize_tagged_enum {
    ($name:ident { $($key:literal => $payload:ty),+ $(,)? }) => {
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                $crate::loot_tables::tagged::deserialize_tagged(deserializer, |kind, fields| {
                    match kind {
                        $(
                            $key => <$payload as serde::Deserialize>::deserialize(fields)
                                .map(Self::from),
                        )+
                        _ => Err(serde::de::Error::unknown_variant(kind, &[$($key),+])),
                    }
                })
            }
        }
    };
}

pub(super) use deserialize_tagged_enum;
