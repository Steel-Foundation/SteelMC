use std::{
    mem,
    sync::{Arc, Weak},
};

use simdnbt::ToNbtTag;
use simdnbt::borrow::{BaseNbtCompound as BorrowedNbtCompound, NbtCompound as NbtCompoundView};
use simdnbt::owned::{NbtCompound, NbtList, NbtTag};

use steel_registry::data_components::{
    DataComponentMap, ItemContainerContents,
    vanilla_components::{CONTAINER, CONTAINER_LOOT, SeededContainerLoot},
};
use steel_registry::item_stack::ItemStack;
use steel_registry::{RegistryExt, block_entity_type::BlockEntityTypeRef};
use steel_utils::{BlockPos, BlockStateId, DowncastType, DowncastTypeKey, locks::SyncMutex};

use crate::block_entity::{BlockEntityBase, ImplicitComponentGetter, RandomizableContainer};
use crate::entity::{entity_loot_ref, living_entity::Parts as _, living_loot_equipment};
use crate::inventory::container::{Container, load_all_items};
use crate::inventory::lock::{ContainerRef, SharedContainer};
use crate::loot::{GeneratedLoot, LOOT_TABLES, LootContext, OperationResult};
use crate::player::Player;
use crate::world::World;

/// Shared inventory, pending loot, and persistence for randomizable block containers.
pub(crate) struct RandomizableContainerStorage {
    pub(crate) base: Arc<BlockEntityBase>,
    pub(crate) container: Arc<SyncMutex<RandomizableContainerInventory>>,
    pub(crate) container_ref: ContainerRef,
}

pub(crate) struct RandomizableContainerInventory {
    items: Vec<ItemStack>,
    loot_table: Option<SeededContainerLoot>,
}

// SAFETY: This key is owned by Steel and uniquely identifies the independently
// lockable inventory data used by randomizable block containers.
unsafe impl DowncastType for RandomizableContainerInventory {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:container/randomizable");
}

impl RandomizableContainerStorage {
    /// Creates independent inventory storage owned by one concrete block entity.
    #[must_use]
    pub(crate) fn new(
        entity_type: BlockEntityTypeRef,
        slots: usize,
        level: Weak<World>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> Self {
        let base = Arc::new(BlockEntityBase::new(entity_type, level, pos, state));
        let container = Arc::new(SyncMutex::new(RandomizableContainerInventory {
            items: vec![ItemStack::empty(); slots],
            loot_table: None,
        }));
        let shared_container: SharedContainer =
            Arc::<SyncMutex<RandomizableContainerInventory>>::clone(&container);
        let loot_base = Arc::clone(&base);
        let loot_container = Arc::clone(&container);
        Self {
            container_ref: ContainerRef::owned_by_block_entity(shared_container, Arc::clone(&base))
                .with_access_callback(Arc::new(move || {
                    Self::unpack(&loot_base, &loot_container, None)
                })),
            base,
            container,
        }
    }

    pub(crate) fn pre_remove_side_effects(&self, pos: BlockPos) {
        let Some(world) = self.base.level() else {
            Self::take_items(&self.container);
            return;
        };
        if let Err(error) = self.unpack_loot_table(None) {
            log::error!("Could not unpack container loot at {pos:?} before removal: {error}");
            return;
        }
        for item in Self::take_items(&self.container) {
            world.drop_item_stack(pos, item);
        }
    }

    fn take_items(storage: &SyncMutex<RandomizableContainerInventory>) -> Vec<ItemStack> {
        let mut container = storage.lock();
        let slots = container.items.len();
        mem::replace(&mut container.items, vec![ItemStack::empty(); slots])
    }

    pub(crate) fn load_additional(&self, nbt: &BorrowedNbtCompound<'_>) {
        // Convert to NbtCompound view for accessing methods
        let nbt_view: NbtCompoundView<'_, '_> = nbt.into();
        let mut container = self.container.lock();
        container.items.fill(ItemStack::empty());
        container.loot_table = read_loot_table(nbt_view);
        if container.loot_table.is_some() {
            return;
        }

        load_all_items(nbt_view, &mut container.items);
    }

    /// Clears the items and loads only pending loot, for containers that store
    /// their items in their own format. Returns whether loot was loaded.
    ///
    /// Vanilla parity: `RandomizableContainer.tryLoadLootTable`.
    pub(crate) fn load_loot_table(&self, nbt: &BorrowedNbtCompound<'_>) -> bool {
        let mut container = self.container.lock();
        container.items.fill(ItemStack::empty());
        container.loot_table = read_loot_table(nbt.into());
        container.loot_table.is_some()
    }

    /// Saves only pending loot. Returns whether there was loot to save.
    ///
    /// Vanilla parity: `RandomizableContainer.trySaveLootTable`.
    pub(crate) fn save_loot_table(&self, nbt: &mut NbtCompound) -> bool {
        let container = self.container.lock();
        let Some(loot) = &container.loot_table else {
            return false;
        };
        write_loot_table(nbt, loot);
        true
    }

    pub(crate) fn save_additional(&self, nbt: &mut NbtCompound) {
        // Save items to NBT (only non-empty slots)
        let container = self.container.lock();
        if let Some(loot) = &container.loot_table {
            write_loot_table(nbt, loot);
            return;
        }
        let mut items: Vec<NbtCompound> = Vec::new();
        for (slot, item) in container.items.iter().enumerate() {
            if !item.is_empty() {
                // Use ItemStack's ToNbtTag implementation for proper component serialization
                if let NbtTag::Compound(mut item_nbt) = item.clone().to_nbt_tag() {
                    item_nbt.insert("Slot", slot as i8);
                    items.push(item_nbt);
                }
            }
        }
        nbt.insert("Items", NbtList::Compound(items));
    }

    pub(crate) fn apply_implicit_components(&self, components: &mut ImplicitComponentGetter<'_>) {
        let mut container = self.container.lock();
        let contents = components.get_or_default(CONTAINER, ItemContainerContents::empty());
        container.items.fill(ItemStack::empty());
        for (slot, template) in contents
            .items()
            .iter()
            .take(container.items.len())
            .enumerate()
        {
            if let Some(template) = template {
                container.items[slot] = template.create();
            }
        }
        if let Some(loot) = components.get(CONTAINER_LOOT) {
            container.loot_table = Some(loot);
        }
    }

    pub(crate) fn collect_implicit_components(&self, components: &mut DataComponentMap) {
        let (contents, loot) = {
            let container = self.container.lock();
            (
                ItemContainerContents::from_items(&container.items),
                container.loot_table.clone(),
            )
        };
        match contents {
            Ok(contents) => components.set(CONTAINER, Some(contents)),
            Err(error) => log::error!("Invalid container contents at {:?}: {error}", self.base.pos),
        }
        if let Some(loot) = loot {
            components.set(CONTAINER_LOOT, Some(loot));
        }
    }
}

impl RandomizableContainer for RandomizableContainerStorage {
    fn loot_table(&self) -> Option<SeededContainerLoot> {
        self.container.lock().loot_table.clone()
    }

    fn set_loot_table(&self, loot: Option<SeededContainerLoot>) {
        self.container.lock().loot_table = loot;
    }

    fn unpack_loot_table(&self, player: Option<&Player>) -> OperationResult<()> {
        Self::unpack(&self.base, &self.container, player)
    }
}

impl RandomizableContainerStorage {
    fn unpack(
        base: &BlockEntityBase,
        storage: &SyncMutex<RandomizableContainerInventory>,
        player: Option<&Player>,
    ) -> OperationResult<()> {
        let Some(world) = base.level() else {
            return Ok(());
        };
        let Some(loot) = storage.lock().loot_table.clone() else {
            return Ok(());
        };
        // TODO: Trigger GENERATE_LOOT once advancement criteria exist.
        let table = LOOT_TABLES.by_key(loot.loot_table());
        let equipment = player.map(|player| living_loot_equipment(&player.living()));
        world.with_loot_random(table, loot.seed(), |random| {
            let mut context = LootContext::new(random)
                .with_world(&world)
                .with_origin(base.pos().get_center());
            if let Some(player) = player {
                context = context
                    .with_luck(player.living().luck())
                    .with_this_entity(entity_loot_ref(player, equipment.as_ref()));
            }
            let generated = match table {
                Some(table) => table.generate_for_container(&mut context)?,
                None => GeneratedLoot::new(Vec::new(), context.rng),
            };
            // Swapping the table for its items under one lock keeps a concurrent
            // save from writing neither of them.
            let mut container = storage.lock();
            if container.loot_table.as_ref() == Some(&loot) {
                container.loot_table = None;
                generated.fill(&mut *container);
            }
            Ok(())
        })?;
        base.set_changed();
        Ok(())
    }
}

fn read_loot_table(nbt: NbtCompoundView<'_, '_>) -> Option<SeededContainerLoot> {
    nbt.string("LootTable")
        .and_then(|key| match key.to_string().parse() {
            Ok(key) => Some(key),
            Err(error) => {
                log::warn!("Invalid container LootTable: {error}");
                None
            }
        })
        .map(|key| {
            let seed = nbt
                .get("LootTableSeed")
                .and_then(|tag| {
                    tag.long()
                        .or_else(|| tag.int().map(i64::from))
                        .or_else(|| tag.short().map(i64::from))
                        .or_else(|| tag.byte().map(i64::from))
                        .or_else(|| tag.float().map(|value| value as i64))
                        .or_else(|| tag.double().map(|value| value.floor() as i64))
                })
                .unwrap_or(0);
            SeededContainerLoot::new(key, seed)
        })
}

fn write_loot_table(nbt: &mut NbtCompound, loot: &SeededContainerLoot) {
    nbt.insert("LootTable", loot.loot_table().to_string());
    if loot.seed() != 0 {
        nbt.insert("LootTableSeed", loot.seed());
    }
}

impl Container for RandomizableContainerInventory {
    fn items(&self) -> &[ItemStack] {
        &self.items
    }

    fn items_mut(&mut self) -> &mut [ItemStack] {
        &mut self.items
    }

    fn set_item(&mut self, slot: usize, mut stack: ItemStack) {
        if slot < self.items.len() {
            let max_stack_size = self.get_max_stack_size_for_item(&stack);
            if !stack.is_empty() && stack.count() > max_stack_size {
                stack.set_count(max_stack_size);
            }
            self.items[slot] = stack;
        }
    }

    fn set_changed(&mut self) {}
}
