use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::value::RawValue;
use simdnbt::owned::{NbtCompound, NbtList, NbtTag};

use super::{TokenStream, quote};

pub(super) fn read_literal<'de, D: Deserializer<'de>>(deserializer: D) -> Result<NbtTag, D::Error> {
    let value = <&RawValue>::deserialize(deserializer)?;
    json_to_nbt(value).map_err(D::Error::custom)
}

pub(super) fn read_list<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<NbtTag>, D::Error> {
    Vec::<&RawValue>::deserialize(deserializer)?
        .into_iter()
        .map(|value| json_to_nbt(value).map_err(D::Error::custom))
        .collect()
}

pub(super) fn json_to_nbt(value: &RawValue) -> serde_json::Result<NbtTag> {
    let json = value.get();
    match json.as_bytes().first() {
        Some(b'{') => {
            let fields: BTreeMap<String, &RawValue> = serde_json::from_str(json)?;
            let mut compound = NbtCompound::new();
            for (key, value) in fields {
                compound.insert(key, json_to_nbt(value)?);
            }
            Ok(NbtTag::Compound(compound))
        }
        Some(b'[') => {
            let elements: Vec<&RawValue> = serde_json::from_str(json)?;
            let tags = elements
                .into_iter()
                .map(json_to_nbt)
                .collect::<Result<Vec<_>, _>>()?;
            let list = if tags.is_empty() {
                NbtList::Empty
            } else if tags.iter().all(|tag| matches!(tag, NbtTag::Compound(_))) {
                // Vanilla also wraps singleton empty-key compounds in homogeneous lists.
                NbtList::Compound(tags.into_iter().map(NbtCompound::from).collect())
            } else {
                NbtList::from(tags)
            };
            Ok(NbtTag::List(list))
        }
        Some(b'"') => {
            serde_json::from_str::<String>(json).map(|value| NbtTag::String(value.into()))
        }
        Some(b't') => Ok(NbtTag::Byte(1)),
        Some(b'f') => Ok(NbtTag::Byte(0)),
        Some(b'n') => Err(serde_json::Error::custom(
            "JSON null cannot be represented as an NBT value",
        )),
        _ => json_number_to_nbt(json),
    }
}

#[expect(
    clippy::float_cmp,
    reason = "JsonOps uses a float only when it represents the double exactly"
)]
fn json_number_to_nbt(number: &str) -> serde_json::Result<NbtTag> {
    let (mantissa, exponent) = match number.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (
            mantissa,
            exponent.parse::<i32>().map_err(serde_json::Error::custom)?,
        ),
        None => (number, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let scale = i32::try_from(fraction.len())
        .ok()
        .and_then(|length| length.checked_sub(exponent))
        .ok_or_else(|| serde_json::Error::custom("JSON decimal scale is out of range"))?;

    // JsonOps tries BigDecimal.longValueExact() before rounding the value to a double.
    if let Some(integer) = exact_long(whole, fraction, scale) {
        return Ok(if let Ok(value) = i8::try_from(integer) {
            NbtTag::Byte(value)
        } else if let Ok(value) = i16::try_from(integer) {
            NbtTag::Short(value)
        } else if let Ok(value) = i32::try_from(integer) {
            NbtTag::Int(value)
        } else {
            NbtTag::Long(integer)
        });
    }

    let double = number.parse::<f64>().map_err(serde_json::Error::custom)?;
    let float = double as f32;
    Ok(if double == 0.0 {
        // FloatTag.valueOf canonicalizes either signed zero to the zero tag.
        NbtTag::Float(0.0)
    } else if f64::from(float) == double {
        NbtTag::Float(float)
    } else {
        NbtTag::Double(double)
    })
}

fn exact_long(whole: &str, fraction: &str, scale: i32) -> Option<i64> {
    const MAX_LONG_DIGITS: usize = 19;

    let (sign, whole) = whole
        .strip_prefix('-')
        .map_or(("", whole), |unsigned| ("-", unsigned));
    let digits = [whole, fraction].concat();
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some(0);
    }

    let width = usize::try_from(i64::try_from(digits.len()).ok()? - i64::from(scale)).ok()?;
    if !(1..=MAX_LONG_DIGITS).contains(&width) {
        return None;
    }
    let (integral, fractional) = digits.split_at(width.min(digits.len()));
    if fractional.bytes().any(|digit| digit != b'0') {
        return None;
    }
    format!("{sign}{integral:0<width$}").parse().ok()
}

pub(super) fn compile_compound(tag: &NbtCompound) -> TokenStream {
    if tag.is_empty() {
        return quote! { simdnbt::owned::NbtCompound::new() };
    }
    let entries = tag.iter().map(|(key, value)| {
        let key = key.to_str();
        let value = compile_tag(value);
        quote! { tag.insert(#key, #value); }
    });
    quote! {{
        let mut tag = simdnbt::owned::NbtCompound::new();
        #(#entries)*
        tag
    }}
}

pub(super) fn compile_tag(tag: &NbtTag) -> TokenStream {
    let value = match tag {
        NbtTag::Byte(value) => quote! { Byte(#value) },
        NbtTag::Short(value) => quote! { Short(#value) },
        NbtTag::Int(value) => quote! { Int(#value) },
        NbtTag::Long(value) => quote! { Long(#value) },
        NbtTag::Float(value) => {
            let bits = value.to_bits();
            quote! { Float(f32::from_bits(#bits)) }
        }
        NbtTag::Double(value) => {
            let bits = value.to_bits();
            quote! { Double(f64::from_bits(#bits)) }
        }
        NbtTag::ByteArray(values) => quote! { ByteArray(vec![#(#values),*]) },
        NbtTag::String(value) => {
            let value = value.to_str();
            quote! { String(#value.into()) }
        }
        NbtTag::List(list) => {
            let values = list.as_nbt_tags();
            if values.is_empty() {
                return quote! { simdnbt::owned::NbtTag::List(simdnbt::owned::NbtList::Empty) };
            }
            let values = values.iter().map(compile_tag);
            quote! { List(simdnbt::owned::NbtList::from(vec![#(#values),*])) }
        }
        NbtTag::Compound(value) => {
            let value = compile_compound(value);
            quote! { Compound(#value) }
        }
        NbtTag::IntArray(values) => quote! { IntArray(vec![#(#values),*]) },
        NbtTag::LongArray(values) => quote! { LongArray(vec![#(#values),*]) },
    };
    quote! { simdnbt::owned::NbtTag::#value }
}
