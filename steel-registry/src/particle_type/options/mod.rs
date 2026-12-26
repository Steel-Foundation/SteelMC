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
use steel_utils::nbt::{NbtNumeric, nbt_collection_values};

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

fn get_tag<'a>(nbt: &'a NbtCompound, key: &str) -> Result<&'a NbtTag, String> {
    let Some(tag) = nbt.get(key) else {
        return Err(format!("No key {} in MapLike[{}]", key, nbt.to_snbt()));
    };
    Ok(tag)
}

fn parse_scale(nbt: &NbtCompound) -> Result<f32, String> {
    let scale = get_tag(nbt, "scale")?
        .codec_f32()
        .ok_or_else(|| "Not a number".to_owned())?;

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

    let expected_len = if has_alpha { 4 } else { 3 };
    let values = nbt_collection_values(tag).ok_or_else(|| {
        format!(
            "Failed to parse either. First: Not a number; Second: Input is not a list of {expected_len} elements"
        )
    })?;
    if values.len() != expected_len {
        return Err(format!(
            "List must have {expected_len} elements, got {}",
            values.len()
        ));
    }

    let read_channel = |index: usize| -> Result<i32, String> {
        let v = values[index]
            .codec_f32()
            .ok_or_else(|| format!("Index {index} is not a number"))?;
        Ok((v * COLOR_CHANNEL_SCALE).floor() as i32 & COLOR_CHANNEL_MASK)
    };

    let r = read_channel(0)?;
    let g = read_channel(1)?;
    let b = read_channel(2)?;
    let a = if has_alpha { read_channel(3)? } else { 0xFF };

    Ok((a << 24) | (r << 16) | (g << 8) | b)
}

fn parse_rgb_color(tag: &NbtTag) -> Result<i32, String> {
    parse_packed_color(tag, false)
}

fn parse_argb_color(tag: &NbtTag) -> Result<i32, String> {
    parse_packed_color(tag, true)
}

pub(super) fn parse_dvec3(tag: &NbtTag) -> Result<DVec3, String> {
    let values = nbt_collection_values(tag).ok_or_else(|| "Not a list".to_owned())?;
    if values.len() != 3 {
        return Err(format!("List must have 3 elements, got {}", values.len()));
    }

    let x = values[0]
        .codec_f64()
        .ok_or_else(|| "The first element of the list is not a number".to_owned())?;
    let y = values[1]
        .codec_f64()
        .ok_or_else(|| "The second element of the list is not a number".to_owned())?;
    let z = values[2]
        .codec_f64()
        .ok_or_else(|| "The third element of the list is not a number".to_owned())?;

    Ok(DVec3::new(x, y, z))
}

fn parse_identifier(raw: &str) -> Result<Identifier, String> {
    raw.parse::<Identifier>()
        .map_err(|_| format!("Not a valid resource location: {raw}"))
}
