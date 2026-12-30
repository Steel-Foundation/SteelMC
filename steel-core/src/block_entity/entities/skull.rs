use std::sync::Weak;

use simdnbt::borrow::{BaseNbtCompound as BorrowedNbtCompound, NbtCompound as NbtCompoundView};
use simdnbt::owned::NbtCompound;
use simdnbt::{FromNbtTag, ToNbtTag};
use text_components::TextComponent;

use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::data_components::{
    DataComponentMap, DataComponentPatch,
    vanilla_components::{CUSTOM_NAME, NOTE_BLOCK_SOUND, PROFILE},
};
use steel_registry::item_stack::ItemStack;
use steel_registry::{REGISTRY, ResolvableProfile, vanilla_block_entity_types};
use steel_utils::locks::SyncMutex;
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey, Identifier};

use crate::behavior::blocks::SkullData;
use crate::block_entity::{BlockEntity, BlockEntityBase, ImplicitComponentGetter};
use crate::world::World;

const PROFILE_NBT_KEY: &str = "profile";
const NOTE_BLOCK_SOUND_NBT_KEY: &str = "note_block_sound";
const CUSTOM_NAME_NBT_KEY: &str = "custom_name";

/// Skull block entity.
///
/// Stores player profile, note block sound and custom name
pub struct SkullBlockEntity {
    base: BlockEntityBase,
    state: SyncMutex<SkullData>,
}

// SAFETY: This key is owned by Steel and uniquely identifies `SkullBlockEntity`.
unsafe impl DowncastType for SkullBlockEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:block_entity/skull");
}

impl SkullBlockEntity {
    /// Creates a Skull block entity.
    #[must_use]
    pub fn new(level: Weak<World>, pos: BlockPos, state: BlockStateId) -> Self {
        Self {
            base: BlockEntityBase::new(&vanilla_block_entity_types::SKULL, level, pos, state),
            state: SyncMutex::new(SkullData::default()),
        }
    }

    /// Used to get the sound identifier by noteblocks.
    pub fn get_note_block_sound(&self) -> Option<Identifier> {
        self.state.lock().note_block_sound.clone()
    }

    /// Returns a clone of the stored skull data
    #[must_use]
    pub fn data(&self) -> SkullData {
        self.state.lock().clone()
    }

    /// Replaces the stored skull data and sends it to clients
    pub fn set_data(&self, data: SkullData) {
        {
            let mut state = self.state.lock();
            if *state == data {
                return;
            }
            *state = data;
        }
        self.set_changed();
        if let Some(world) = self.get_level() {
            world.send_block_updated(self.base.pos);
        }
    }

    /// Builds the picked item form of a placed skull with all stored components.
    pub fn skull_as_picked_item(&self, state: BlockStateId) -> ItemStack {
        let patch = self.state.lock().component_patch();
        Self::skull_as_item(state, patch)
    }

    fn skull_as_item(state: BlockStateId, patch: DataComponentPatch) -> ItemStack {
        let block_item = REGISTRY.items.by_block(state.get_block());
        ItemStack::with_count_and_patch(block_item, 1, patch)
    }
}

impl BlockEntity for SkullBlockEntity {
    fn base(&self) -> &BlockEntityBase {
        &self.base
    }

    fn load_additional(&self, nbt: &BorrowedNbtCompound<'_>) {
        let nbt: NbtCompoundView<'_, '_> = nbt.into();
        let mut state = self.state.lock();

        state.owner =
            ResolvableProfile::from_optional_nbt_tag(nbt.get(PROFILE_NBT_KEY)).unwrap_or_default();
        state.note_block_sound =
            Identifier::from_optional_nbt_tag(nbt.get(NOTE_BLOCK_SOUND_NBT_KEY))
                .unwrap_or_default();
        state.custom_name =
            TextComponent::from_optional_nbt_tag(nbt.get(CUSTOM_NAME_NBT_KEY)).unwrap_or_default();
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        let state = self.state.lock();

        if let Some(profile) = state.owner.clone().to_optional_nbt_tag() {
            nbt.insert(PROFILE_NBT_KEY, profile);
        }

        if let Some(sound) = state.note_block_sound.clone().to_optional_nbt_tag() {
            nbt.insert(NOTE_BLOCK_SOUND_NBT_KEY, sound);
        }

        if let Some(name) = state.custom_name.clone().to_optional_nbt_tag() {
            nbt.insert(CUSTOM_NAME_NBT_KEY, name);
        }
    }

    fn get_update_tag(&self) -> Option<NbtCompound> {
        Some(self.save_custom_only())
    }

    fn apply_implicit_components(&self, components: &mut ImplicitComponentGetter<'_>) {
        *self.state.lock() = SkullData {
            owner: components.get(PROFILE),
            note_block_sound: components.get(NOTE_BLOCK_SOUND),
            custom_name: components.get(CUSTOM_NAME),
        };
    }

    fn collect_implicit_components(&self, components: &mut DataComponentMap) {
        let state = self.state.lock();
        components.set(PROFILE, state.owner.clone());
        components.set(NOTE_BLOCK_SOUND, state.note_block_sound.clone());
        components.set(CUSTOM_NAME, state.custom_name.clone());
    }
}
