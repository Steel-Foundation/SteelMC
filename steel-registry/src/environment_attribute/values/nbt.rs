//! NBT forms of attribute values, as the value codecs vanilla uses when it
//! syncs registry data to clients.

use std::fmt::Debug;

use glam::{Vec3, Vec4};
use simdnbt::owned::{NbtCompound, NbtList, NbtTag};

use steel_utils::value_providers::IntProvider;

use super::{
    AmbientAdditionsSettings, AmbientMoodSettings, AmbientParticle, AmbientSounds, AttributeList,
    BackgroundMusic, BedRule, BedRuleValue, MobSpawnCost, MobSpawnSettings, MoonPhase, Music,
    SpawnerData, TriState, argb,
};
use crate::environment_attribute::{BlendToGray, FloatWithAlpha};
use crate::particle_type::ParticleData;
use crate::sound_event::SoundEventRef;

/// NBT form of a value, as vanilla's attribute value codec.
///
/// Vanilla pairs every [`super::super::AttributeType`] with a value codec, and
/// registry sync needs the same encoding.
pub trait AttributeNbt: Debug {
    fn to_nbt(&self) -> NbtTag;
}

impl AttributeNbt for bool {
    fn to_nbt(&self) -> NbtTag {
        NbtTag::Byte(i8::from(*self))
    }
}

impl AttributeNbt for f32 {
    fn to_nbt(&self) -> NbtTag {
        NbtTag::Float(*self)
    }
}

impl AttributeNbt for i32 {
    fn to_nbt(&self) -> NbtTag {
        NbtTag::Int(*self)
    }
}

impl AttributeNbt for TriState {
    /// Vanilla's `TriState.CODEC` is `either(Codec.BOOL, enum names)`.
    fn to_nbt(&self) -> NbtTag {
        match self {
            Self::True => NbtTag::Byte(1),
            Self::False => NbtTag::Byte(0),
            Self::Default => NbtTag::String(self.as_str().into()),
        }
    }
}

impl AttributeNbt for MoonPhase {
    fn to_nbt(&self) -> NbtTag {
        NbtTag::String(self.as_str().into())
    }
}

/// Vanilla `ExtraCodecs.STRING_RGB_VEC3_COLOR` encodes `#RRGGBB`.
impl AttributeNbt for Vec3 {
    fn to_nbt(&self) -> NbtTag {
        let packed = argb::color_from_float(1.0, self.x, self.y, self.z) & 0x00FF_FFFF;
        NbtTag::String(format!("#{packed:06X}").into())
    }
}

/// Vanilla `ExtraCodecs.STRING_ARGB_VEC4_COLOR` encodes `#AARRGGBB`.
impl AttributeNbt for Vec4 {
    fn to_nbt(&self) -> NbtTag {
        let packed = argb::color_from_float(self.w, self.x, self.y, self.z);
        NbtTag::String(format!("#{packed:08X}").into())
    }
}

impl AttributeNbt for BedRuleValue {
    fn to_nbt(&self) -> NbtTag {
        NbtTag::String(self.as_str().into())
    }
}

impl AttributeNbt for BedRule {
    fn to_nbt(&self) -> NbtTag {
        let mut compound = NbtCompound::new();
        compound.insert("can_sleep", self.can_sleep.to_nbt());
        compound.insert("can_set_spawn", self.can_set_spawn.to_nbt());
        if self.destroy_on_use {
            compound.insert("destroy_on_use", true);
        }
        if self.destroy_on_leave {
            compound.insert("destroy_on_leave", true);
        }
        if let Some(key) = self.error_message_key {
            let mut message = NbtCompound::new();
            message.insert("translate", key);
            compound.insert("error_message", NbtTag::Compound(message));
        }
        NbtTag::Compound(compound)
    }
}

fn sound_event_nbt(sound: SoundEventRef) -> NbtTag {
    NbtTag::String(sound.key.to_string().into())
}

impl AttributeNbt for Music {
    fn to_nbt(&self) -> NbtTag {
        let mut compound = NbtCompound::new();
        compound.insert("sound", sound_event_nbt(self.sound));
        compound.insert("min_delay", self.min_delay);
        compound.insert("max_delay", self.max_delay);
        if self.replace_current_music {
            compound.insert("replace_current_music", true);
        }
        NbtTag::Compound(compound)
    }
}

impl AttributeNbt for BackgroundMusic {
    fn to_nbt(&self) -> NbtTag {
        let mut compound = NbtCompound::new();
        if let Some(music) = self.default_music {
            compound.insert("default", music.to_nbt());
        }
        if let Some(music) = self.creative_music {
            compound.insert("creative", music.to_nbt());
        }
        if let Some(music) = self.underwater_music {
            compound.insert("underwater", music.to_nbt());
        }
        NbtTag::Compound(compound)
    }
}

impl AttributeNbt for AmbientMoodSettings {
    fn to_nbt(&self) -> NbtTag {
        let mut compound = NbtCompound::new();
        compound.insert("sound", sound_event_nbt(self.sound));
        compound.insert("tick_delay", self.tick_delay);
        compound.insert("block_search_extent", self.block_search_extent);
        compound.insert("offset", self.sound_position_offset);
        NbtTag::Compound(compound)
    }
}

impl AttributeNbt for AmbientAdditionsSettings {
    fn to_nbt(&self) -> NbtTag {
        let mut compound = NbtCompound::new();
        compound.insert("sound", sound_event_nbt(self.sound));
        compound.insert("tick_chance", self.tick_chance);
        NbtTag::Compound(compound)
    }
}

impl AttributeNbt for AmbientSounds {
    fn to_nbt(&self) -> NbtTag {
        let mut compound = NbtCompound::new();
        if let Some(loop_sound) = self.loop_sound {
            compound.insert("loop", sound_event_nbt(loop_sound));
        }
        if let Some(mood) = &self.mood {
            compound.insert("mood", mood.to_nbt());
        }
        // Vanilla's `compactListCodec` writes a single addition inline.
        match self.additions.as_ref() {
            [] => {}
            [addition] => {
                compound.insert("additions", addition.to_nbt());
            }
            additions => {
                let list: Vec<NbtTag> = additions.iter().map(AttributeNbt::to_nbt).collect();
                compound.insert("additions", NbtTag::List(NbtList::from(list)));
            }
        }
        NbtTag::Compound(compound)
    }
}

impl AttributeNbt for FloatWithAlpha {
    /// Vanilla writes the plain float unless the alpha differs from 1.
    #[expect(
        clippy::float_cmp,
        reason = "vanilla writes the compact form only for an exact alpha of 1"
    )]
    fn to_nbt(&self) -> NbtTag {
        if self.alpha == 1.0 {
            return NbtTag::Float(self.value);
        }
        let mut compound = NbtCompound::new();
        compound.insert("value", self.value);
        compound.insert("alpha", self.alpha);
        NbtTag::Compound(compound)
    }
}

impl AttributeNbt for BlendToGray {
    fn to_nbt(&self) -> NbtTag {
        let mut compound = NbtCompound::new();
        compound.insert("brightness", self.brightness);
        compound.insert("factor", self.factor);
        NbtTag::Compound(compound)
    }
}

impl AttributeNbt for ParticleData {
    fn to_nbt(&self) -> NbtTag {
        NbtTag::Compound(self.write_nbt())
    }
}

impl AttributeNbt for AmbientParticle {
    fn to_nbt(&self) -> NbtTag {
        let mut compound = NbtCompound::new();
        compound.insert("particle", self.particle.to_nbt());
        compound.insert("probability", self.probability);
        NbtTag::Compound(compound)
    }
}

impl<T: AttributeNbt + Clone + 'static> AttributeNbt for AttributeList<T> {
    fn to_nbt(&self) -> NbtTag {
        let list: Vec<NbtTag> = self.iter().map(AttributeNbt::to_nbt).collect();
        NbtTag::List(NbtList::from(list))
    }
}

impl SpawnerData {
    fn nbt_compound(&self) -> NbtCompound {
        let mut compound = NbtCompound::new();
        compound.insert("type", self.entity_type().key.to_string().as_str());
        compound.insert("count", self.count().to_nbt());
        compound
    }
}

impl AttributeNbt for SpawnerData {
    fn to_nbt(&self) -> NbtTag {
        NbtTag::Compound(self.nbt_compound())
    }
}

impl AttributeNbt for MobSpawnCost {
    fn to_nbt(&self) -> NbtTag {
        let mut compound = NbtCompound::new();
        compound.insert("energy_budget", self.energy_budget);
        compound.insert("charge", self.charge);
        NbtTag::Compound(compound)
    }
}

impl AttributeNbt for MobSpawnSettings {
    fn to_nbt(&self) -> NbtTag {
        let mut spawns = NbtCompound::new();
        for category in self.defined_categories() {
            let entries: Vec<NbtTag> = self
                .get_mobs_to_spawn(category)
                .iter()
                .map(|weighted| {
                    let mut compound = weighted.value.nbt_compound();
                    compound.insert("weight", weighted.weight);
                    NbtTag::Compound(compound)
                })
                .collect();
            spawns.insert(category.as_str(), NbtTag::List(NbtList::from(entries)));
        }

        let mut costs = NbtCompound::new();
        for (entity_type, cost) in self.all_spawn_costs() {
            costs.insert(entity_type.key.to_string().as_str(), cost.to_nbt());
        }

        let mut compound = NbtCompound::new();
        compound.insert("spawns_by_category", NbtTag::Compound(spawns));
        compound.insert("spawn_costs", NbtTag::Compound(costs));
        NbtTag::Compound(compound)
    }
}

impl AttributeNbt for IntProvider {
    /// Vanilla's `IntProviders.CODEC` writes a constant as a bare int and
    /// every other provider as a typed compound.
    fn to_nbt(&self) -> NbtTag {
        let (kind, fields) = match self {
            Self::Constant(value) => return NbtTag::Int(*value),
            Self::Uniform {
                min_inclusive,
                max_inclusive,
            } => (
                "minecraft:uniform",
                vec![
                    ("min_inclusive", NbtTag::Int(*min_inclusive)),
                    ("max_inclusive", NbtTag::Int(*max_inclusive)),
                ],
            ),
            Self::BiasedToBottom {
                min_inclusive,
                max_inclusive,
            } => (
                "minecraft:biased_to_bottom",
                vec![
                    ("min_inclusive", NbtTag::Int(*min_inclusive)),
                    ("max_inclusive", NbtTag::Int(*max_inclusive)),
                ],
            ),
            Self::VeryBiasedToBottom {
                min_inclusive,
                max_inclusive,
            } => (
                "minecraft:very_biased_to_bottom",
                vec![
                    ("min_inclusive", NbtTag::Int(*min_inclusive)),
                    ("max_inclusive", NbtTag::Int(*max_inclusive)),
                ],
            ),
            Self::Trapezoid { min, max, plateau } => (
                "minecraft:trapezoid",
                vec![
                    ("min", NbtTag::Int(*min)),
                    ("max", NbtTag::Int(*max)),
                    ("plateau", NbtTag::Int(*plateau)),
                ],
            ),
            Self::ClampedNormal {
                mean,
                deviation,
                min_inclusive,
                max_inclusive,
            } => (
                "minecraft:clamped_normal",
                vec![
                    ("mean", NbtTag::Float(*mean)),
                    ("deviation", NbtTag::Float(*deviation)),
                    ("min_inclusive", NbtTag::Int(*min_inclusive)),
                    ("max_inclusive", NbtTag::Int(*max_inclusive)),
                ],
            ),
            Self::Clamped {
                source,
                min_inclusive,
                max_inclusive,
            } => (
                "minecraft:clamped",
                vec![
                    ("source", source.to_nbt()),
                    ("min_inclusive", NbtTag::Int(*min_inclusive)),
                    ("max_inclusive", NbtTag::Int(*max_inclusive)),
                ],
            ),
            Self::WeightedList { distribution } => (
                "minecraft:weighted_list",
                vec![(
                    "distribution",
                    NbtTag::List(NbtList::from(
                        distribution
                            .iter()
                            .map(|weighted| {
                                let mut compound = NbtCompound::new();
                                compound.insert("data", weighted.data.to_nbt());
                                compound.insert("weight", weighted.weight);
                                NbtTag::Compound(compound)
                            })
                            .collect::<Vec<_>>(),
                    )),
                )],
            ),
        };
        let mut compound = NbtCompound::new();
        compound.insert("type", kind);
        for (key, value) in fields {
            compound.insert(key, value);
        }
        NbtTag::Compound(compound)
    }
}

#[cfg(test)]
mod tests {
    use glam::{Vec3, Vec4};
    use simdnbt::owned::NbtTag;

    use super::AttributeNbt;

    #[test]
    fn colors_encode_as_vanilla_hex_strings() {
        assert_eq!(
            Vec3::new(1.0, 0.0, 0.0).to_nbt(),
            NbtTag::String("#FF0000".into())
        );
        assert_eq!(
            Vec4::new(0.0, 0.0, 1.0, 1.0).to_nbt(),
            NbtTag::String("#FF0000FF".into())
        );
    }

    #[test]
    fn tri_state_uses_bool_codec_until_default() {
        use crate::environment_attribute::TriState;
        assert_eq!(TriState::True.to_nbt(), NbtTag::Byte(1));
        assert_eq!(TriState::False.to_nbt(), NbtTag::Byte(0));
        assert_eq!(TriState::Default.to_nbt(), NbtTag::String("default".into()));
    }
}
