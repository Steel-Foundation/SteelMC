use rustc_hash::FxHashMap;
use simdnbt::ToNbtTag;
use simdnbt::owned::{NbtCompound, NbtTag};

use steel_utils::Identifier;

use crate::RegistryTags;
use crate::sound_event::SoundEventHolder;

const DEFAULT_MULTIPLIER: f32 = 1.0;

/// The sounds a block makes when interacted with. An absent sound stays silent.
#[derive(Debug)]
pub struct BlockSoundSet {
    pub key: Identifier,
    pub volume: f32,
    pub pitch: f32,
    pub break_sound: Option<SoundEventHolder>,
    pub step_sound: Option<SoundEventHolder>,
    pub place_sound: Option<SoundEventHolder>,
    pub hit_sound: Option<SoundEventHolder>,
    pub fall_sound: Option<SoundEventHolder>,
}

/// The silent set used by blocks without a sound set. Not a registry entry.
pub static EMPTY: BlockSoundSet = BlockSoundSet {
    key: Identifier::vanilla_static("empty"),
    volume: DEFAULT_MULTIPLIER,
    pitch: DEFAULT_MULTIPLIER,
    break_sound: None,
    step_sound: None,
    place_sound: None,
    hit_sound: None,
    fall_sound: None,
};

impl ToNbtTag for &BlockSoundSet {
    fn to_nbt_tag(self) -> NbtTag {
        let multiplier_tag = |value: f32| {
            (value.to_bits() != DEFAULT_MULTIPLIER.to_bits()).then_some(NbtTag::Float(value))
        };

        let sound_tag = |sound: &Option<SoundEventHolder>| {
            sound.as_ref().map(|sound| sound.clone().to_nbt_tag())
        };

        let mut compound = NbtCompound::new();
        for (field, tag) in [
            ("volume", multiplier_tag(self.volume)),
            ("place_sound", sound_tag(&self.place_sound)),
            ("hit_sound", sound_tag(&self.hit_sound)),
            ("step_sound", sound_tag(&self.step_sound)),
            ("pitch", multiplier_tag(self.pitch)),
            ("break_sound", sound_tag(&self.break_sound)),
            ("fall_sound", sound_tag(&self.fall_sound)),
        ] {
            if let Some(tag) = tag {
                compound.insert(field, tag);
            }
        }

        NbtTag::Compound(compound)
    }
}

pub type BlockSoundSetRef = &'static BlockSoundSet;

pub struct BlockSoundSetRegistry {
    block_sound_sets_by_id: Vec<BlockSoundSetRef>,
    block_sound_sets_by_key: FxHashMap<Identifier, usize>,
    tags: RegistryTags,
    allows_registering: bool,
}

impl BlockSoundSetRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            block_sound_sets_by_id: Vec::new(),
            block_sound_sets_by_key: FxHashMap::default(),
            tags: RegistryTags::default(),
            allows_registering: true,
        }
    }
}

crate::impl_standard_methods!(
    BlockSoundSetRegistry,
    BlockSoundSetRef,
    block_sound_sets_by_id,
    block_sound_sets_by_key,
    allows_registering
);

crate::impl_registry!(
    BlockSoundSetRegistry,
    BlockSoundSet,
    block_sound_sets_by_id,
    block_sound_sets_by_key,
    block_sound_sets
);

crate::impl_tagged_registry!(BlockSoundSetRegistry, "block sound set");
