mod block;
mod bubble_column_up;
mod color;
mod dust;
mod dust_color_transition;
mod geyser;
mod geyser_base;
mod item;
mod power;
mod sculk_charge;
mod shriek;
mod simple;
mod spell;
mod trail;
mod vibration;
mod water_current_down;

use glam::DVec3;
use simdnbt::owned::{NbtCompound, NbtTag};
use text_components::nbt::ToSNBT;

use steel_utils::Identifier;
use steel_utils::java::float_to_string;
use steel_utils::nbt::{
    NbtNumeric, nbt_collection_values, to_canonical_snbt, to_canonical_snbt_compound,
};

pub use block::BlockParticleOption;
pub use bubble_column_up::BubbleColumnUpParticleOptions;
pub use color::ColorParticleOption;
pub use dust::DustParticleOptions;
pub use dust_color_transition::DustColorTransitionOptions;
pub use geyser::GeyserParticleOptions;
pub use geyser_base::GeyserBaseParticleOptions;
pub use item::ItemParticleOption;
pub use power::PowerParticleOption;
pub use sculk_charge::SculkChargeParticleOptions;
pub use shriek::ShriekParticleOption;
pub use simple::SimpleParticleOptions;
pub use spell::SpellParticleOption;
pub use trail::TrailParticleOption;
pub use vibration::VibrationParticleOption;
pub use water_current_down::WaterCurrentDownParticleOptions;

const MIN_SCALE: f32 = 0.01;
const MAX_SCALE: f32 = 4.0;
const COLOR_CHANNEL_SCALE: f32 = 255.0;
const COLOR_CHANNEL_MASK: i32 = 0xff;
const NOT_A_NUMBER: &str = "Not a number";

/// Record codecs report errors from later fields before those from earlier fields.
fn combine_fields<A, B>(
    first: Result<A, String>,
    second: Result<B, String>,
) -> Result<(A, B), String> {
    match (first, second) {
        (Ok(first), Ok(second)) => Ok((first, second)),
        (Err(first), Err(second)) => Err(format!("{second}; {first}")),
        (Err(error), _) | (_, Err(error)) => Err(error),
    }
}

fn get_tag<'a>(nbt: &'a NbtCompound, key: &str) -> Result<&'a NbtTag, String> {
    let Some(tag) = nbt.get(key) else {
        let snbt = to_canonical_snbt_compound(nbt).unwrap_or_else(|| nbt.to_snbt());
        return Err(format!("No key {key} in MapLike[{snbt}]"));
    };
    Ok(tag)
}

fn tag_snbt(tag: &NbtTag) -> String {
    to_canonical_snbt(tag).unwrap_or_else(|| tag.to_snbt())
}

fn parse_float(tag: &NbtTag) -> Result<f32, String> {
    tag.codec_f32().ok_or_else(|| NOT_A_NUMBER.to_owned())
}

fn parse_int(tag: &NbtTag) -> Result<i32, String> {
    tag.codec_i32().ok_or_else(|| NOT_A_NUMBER.to_owned())
}

fn parse_positive_int(tag: &NbtTag) -> Result<i32, String> {
    let value = parse_int(tag)?;
    if value <= 0 {
        return Err(format!("Value must be positive: {value}"));
    }
    Ok(value)
}

fn parse_scale(nbt: &NbtCompound) -> Result<f32, String> {
    let scale = parse_float(get_tag(nbt, "scale")?)?;

    if !(MIN_SCALE..=MAX_SCALE).contains(&scale) {
        let min = float_to_string(MIN_SCALE);
        let max = float_to_string(MAX_SCALE);

        return Err(format!(
            "Value must be within range [{min};{max}]: {}",
            float_to_string(scale)
        ));
    }

    Ok(scale)
}

fn parse_packed_color(tag: &NbtTag, has_alpha: bool) -> Result<i32, String> {
    if let Some(packed) = tag.codec_i32() {
        return Ok(packed);
    }

    let [r, g, b, a] = if has_alpha {
        parse_color_channels(tag)?
    } else {
        let [r, g, b] = parse_color_channels(tag)?;
        [r, g, b, COLOR_CHANNEL_MASK]
    };

    Ok((a << 24) | (r << 16) | (g << 8) | b)
}

fn parse_color_channels<const N: usize>(tag: &NbtTag) -> Result<[i32; N], String> {
    parse_vector(tag, |tag| {
        let value = tag.codec_f32()?;
        Some((value * COLOR_CHANNEL_SCALE).floor() as i32 & COLOR_CHANNEL_MASK)
    })
    .map_err(|error| {
        if error.has_partial {
            error.message
        } else {
            format!(
                "Failed to parse either. First: {NOT_A_NUMBER}; Second: {}",
                error.message
            )
        }
    })
}

fn parse_rgb_color(tag: &NbtTag) -> Result<i32, String> {
    parse_packed_color(tag, false)
}

fn parse_argb_color(tag: &NbtTag) -> Result<i32, String> {
    parse_packed_color(tag, true)
}

pub(super) fn parse_dvec3(tag: &NbtTag) -> Result<DVec3, String> {
    parse_vector(tag, NbtNumeric::codec_f64)
        .map(DVec3::from_array)
        .map_err(|error| error.message)
}

struct ListError {
    message: String,
    has_partial: bool,
}

fn parse_vector<T: Copy + Default, const N: usize>(
    tag: &NbtTag,
    decode: impl FnMut(&NbtTag) -> Option<T>,
) -> Result<[T; N], ListError> {
    let values = nbt_collection_values(tag).ok_or_else(|| ListError {
        message: format!("Not a list: {}", tag_snbt(tag)),
        has_partial: false,
    })?;
    let mut vector = [T::default(); N];
    let mut valid = 0;
    for value in values.iter().filter_map(decode) {
        if let Some(component) = vector.get_mut(valid) {
            *component = value;
        }
        valid += 1;
    }

    let invalid = values.len() - valid;
    if invalid == 0 && valid == N {
        return Ok(vector);
    }

    let wrong_size = format!("Input is not a list of {N} elements");
    let mut errors = vec![NOT_A_NUMBER; invalid];
    if valid != N {
        errors.push(&wrong_size);
    }
    Err(ListError {
        message: errors.join("; "),
        has_partial: valid >= N,
    })
}

fn parse_identifier(raw: &str) -> Result<Identifier, String> {
    raw.parse::<Identifier>().map_err(|_| {
        let (namespace, path) = match raw.split_once(':') {
            Some((namespace, path)) if !namespace.is_empty() => (namespace, path),
            Some((_, path)) => (Identifier::VANILLA_NAMESPACE, path),
            None => (Identifier::VANILLA_NAMESPACE, raw),
        };
        let reason = if Identifier::validate_namespace(namespace) {
            format!("Non [a-z0-9/._-] character in path of location: {namespace}:{path}")
        } else {
            format!("Non [a-z0-9_.-] character in namespace of identifier: {namespace}:{path}")
        };
        format!("Not a valid resource location: {raw} {reason}")
    })
}
