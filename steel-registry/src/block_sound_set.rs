use rustc_hash::FxHashMap;
use simdnbt::ToNbtTag;
use simdnbt::owned::{NbtCompound, NbtTag};

use steel_utils::Identifier;

use crate::RegistryTags;
use crate::sound_event::SoundEventHolder;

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
    volume: 1.0,
    pitch: 1.0,
    break_sound: None,
    step_sound: None,
    place_sound: None,
    hit_sound: None,
    fall_sound: None,
};

impl ToNbtTag for &BlockSoundSet {
    fn to_nbt_tag(self) -> NbtTag {
        let mut compound = NbtCompound::new();
        compound.insert("volume", self.volume);
        compound.insert("pitch", self.pitch);
        for (field, sound) in [
            ("break_sound", &self.break_sound),
            ("step_sound", &self.step_sound),
            ("place_sound", &self.place_sound),
            ("hit_sound", &self.hit_sound),
            ("fall_sound", &self.fall_sound),
        ] {
            if let Some(sound) = sound {
                compound.insert(field, sound.clone().to_nbt_tag());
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
