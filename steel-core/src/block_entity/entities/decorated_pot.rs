//! Decorated pot block entity (vanilla `DecoratedPotBlockEntity`).

use std::sync::Weak;

use simdnbt::borrow::{BaseNbtCompound, NbtCompound as NbtCompoundView};
use simdnbt::owned::NbtCompound;
use simdnbt::{FromNbtTag as _, ToNbtTag as _};

use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::data_components::DataComponentMap;
use steel_registry::data_components::vanilla_components::{
    CONTAINER, ItemContainerContents, ItemStackTemplate, POT_DECORATIONS, PotDecorations,
    SeededContainerLoot,
};
use steel_registry::item_stack::ItemStack;
use steel_registry::{vanilla_block_entity_types, vanilla_items};
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey, locks::SyncMutex};

use crate::block_entity::randomizable_container::RandomizableContainerStorage;
use crate::block_entity::{
    BlockEntity, BlockEntityBase, ImplicitComponentGetter, RandomizableContainer,
};
use crate::inventory::container::Container as _;
use crate::inventory::lock::ContainerRef;
use crate::loot::OperationResult;
use crate::player::Player;
use crate::world::World;

/// Block event that makes clients animate the pot wobbling.
pub const EVENT_POT_WOBBLES: i32 = 1;

const TAG_SHERDS: &str = "sherds";
const TAG_ITEM: &str = "item";

/// How a decorated pot wobbles; its discriminant is the block event data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum WobbleStyle {
    /// An item was inserted.
    Positive = 0,
    /// An insertion failed or the pot was used with an empty hand.
    Negative = 1,
}

/// A decorated pot's sherds and its single stored stack.
pub struct DecoratedPotBlockEntity {
    storage: RandomizableContainerStorage,
    decorations: SyncMutex<PotDecorations>,
}

// SAFETY: This Steel-owned key uniquely identifies `DecoratedPotBlockEntity`.
unsafe impl DowncastType for DecoratedPotBlockEntity {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:block_entity/decorated_pot");
}

impl DecoratedPotBlockEntity {
    /// Creates an undecorated, empty pot.
    #[must_use]
    pub fn new(level: Weak<World>, pos: BlockPos, state: BlockStateId) -> Self {
        Self {
            storage: RandomizableContainerStorage::new(
                &vanilla_block_entity_types::DECORATED_POT,
                1,
                level,
                pos,
                state,
            ),
            decorations: SyncMutex::new(PotDecorations::EMPTY),
        }
    }

    /// The pot's sherds.
    #[must_use]
    pub fn decorations(&self) -> PotDecorations {
        self.decorations.lock().clone()
    }

    /// Vanilla `DecoratedPotBlockEntity.createDecoratedPotInstance`.
    #[must_use]
    pub fn create_decorated_pot_instance(decorations: PotDecorations) -> ItemStack {
        let mut item = ItemStack::new(&vanilla_items::DECORATED_POT);
        item.set(POT_DECORATIONS, decorations);
        item
    }

    /// Queues the wobble block event for clients.
    pub fn wobble(&self, world: &World, style: WobbleStyle) {
        world.block_event(
            self.get_block_pos(),
            self.get_block_state().get_block(),
            EVENT_POT_WOBBLES,
            style as i32,
        );
    }

    /// The stored stack, without unpacking pending loot.
    fn raw_item(&self) -> ItemStack {
        self.storage.container.lock().items()[0].clone()
    }

    fn set_raw_item(&self, item: ItemStack) {
        self.storage.container.lock().items_mut()[0] = item;
    }
}

impl BlockEntity for DecoratedPotBlockEntity {
    fn base(&self) -> &BlockEntityBase {
        &self.storage.base
    }

    fn trigger_event(&self, event: i32, data: i32) -> bool {
        event == EVENT_POT_WOBBLES
            && (WobbleStyle::Positive as i32..=WobbleStyle::Negative as i32).contains(&data)
    }

    fn load_additional(&self, nbt: &BaseNbtCompound<'_>) {
        let view: NbtCompoundView<'_, '_> = nbt.into();
        *self.decorations.lock() = view
            .get(TAG_SHERDS)
            .and_then(PotDecorations::from_nbt_tag)
            .unwrap_or(PotDecorations::EMPTY);
        if !self.storage.load_loot_table(nbt) {
            let item = view
                .compound(TAG_ITEM)
                .and_then(|item| ItemStack::from_borrowed_compound(&item))
                .unwrap_or_else(ItemStack::empty);
            self.set_raw_item(item);
        }
    }

    fn save_additional(&self, nbt: &mut NbtCompound) {
        let decorations = self.decorations();
        if decorations != PotDecorations::EMPTY {
            nbt.insert(TAG_SHERDS, decorations.to_nbt_tag());
        }
        if !self.storage.save_loot_table(nbt) {
            let item = self.raw_item();
            if !item.is_empty() {
                nbt.insert(TAG_ITEM, item.to_nbt_tag_ref());
            }
        }
    }

    fn get_update_tag(&self) -> Option<NbtCompound> {
        Some(self.save_custom_only())
    }

    fn pre_remove_side_effects(&self, pos: BlockPos, _state: BlockStateId) {
        self.storage.pre_remove_side_effects(pos);
    }

    fn apply_implicit_components(&self, components: &mut ImplicitComponentGetter<'_>) {
        *self.decorations.lock() =
            components.get_or_default(POT_DECORATIONS, PotDecorations::EMPTY);
        let item = components
            .get_or_default(CONTAINER, ItemContainerContents::empty())
            .items()
            .first()
            .and_then(Option::as_ref)
            .map_or_else(ItemStack::empty, ItemStackTemplate::create);
        self.set_raw_item(item);
    }

    fn collect_implicit_components(&self, components: &mut DataComponentMap) {
        components.set(POT_DECORATIONS, Some(self.decorations()));
        let item = ItemStackTemplate::from_stack(&self.raw_item()).ok();
        let contents =
            ItemContainerContents::new(item.into_iter().map(Some).collect()).unwrap_or_default();
        components.set(CONTAINER, Some(contents));
    }

    fn container_ref(&self) -> Option<ContainerRef> {
        Some(self.storage.container_ref.clone())
    }

    fn as_randomizable_container(&self) -> Option<&dyn RandomizableContainer> {
        Some(self)
    }
}

impl RandomizableContainer for DecoratedPotBlockEntity {
    fn loot_table(&self) -> Option<SeededContainerLoot> {
        self.storage.loot_table()
    }

    fn set_loot_table(&self, loot: Option<SeededContainerLoot>) {
        self.storage.set_loot_table(loot);
    }

    fn unpack_loot_table(&self, player: Option<&Player>) -> OperationResult<()> {
        self.storage.unpack_loot_table(player)
    }
}
