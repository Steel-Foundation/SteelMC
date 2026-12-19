use std::io::Cursor;
use std::sync::{Arc, Weak};

use simdnbt::borrow::read_compound;

use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::BlockStateProperties;
use steel_registry::data_components::vanilla_components::{
    ItemStackTemplate, POT_DECORATIONS, PotDecorations,
};
use steel_registry::item_stack::ItemStack;
use steel_registry::{vanilla_blocks, vanilla_enchantments, vanilla_items};
use steel_utils::types::{InteractionHand, UpdateFlags};
use steel_utils::{BlockPos, ChunkPos, Direction, Downcast as _};

use super::DecoratedPotBlock;
use crate::behavior::{
    BlockBehavior as _, BlockHitResult, BlockLootContext, InteractionResult, InventoryAccess,
};
use crate::block_entity::entities::DecoratedPotBlockEntity;
use crate::block_entity::{BlockEntity as _, SharedBlockEntity};
use crate::bootstrap::init_globals;
use crate::entity::entities::ItemEntity;
use crate::entity::{Entity as _, next_entity_id};
use crate::inventory::lock::ContainerLockGuard;
use crate::player::game_mode::block_breaking::BlockBreakAction;
use crate::test_support::{
    TestPlayerBuilder, TestWorld, dropped_items, enchanted_item, fresh_test_world,
    insert_ready_full_chunk,
};

const POT_POS: BlockPos = BlockPos::new(8, 64, 8);

fn pot_world(key: &'static str) -> TestWorld {
    init_globals();
    let fixture = fresh_test_world(key);
    insert_ready_full_chunk(&fixture.world, ChunkPos::from_block_pos(POT_POS));
    assert!(fixture.world.set_block(
        POT_POS,
        vanilla_blocks::DECORATED_POT.default_state(),
        UpdateFlags::UPDATE_NONE,
    ));
    fixture
}

fn pot_entity(fixture: &TestWorld) -> SharedBlockEntity {
    fixture
        .world
        .get_block_entity(POT_POS)
        .expect("decorated pot should have a block entity")
}

fn pot_item(block_entity: &SharedBlockEntity) -> ItemStack {
    let container = block_entity.container_ref().expect("container");
    let guard = ContainerLockGuard::lock_all(&[&container]).expect("lock");
    guard
        .get(container.container_id())
        .expect("locked")
        .get_item(0)
        .clone()
}

/// Angler sherd on the back, brick on the front, nothing on the sides.
fn decorations() -> PotDecorations {
    PotDecorations::new(
        Some(ItemStackTemplate::new(&vanilla_items::ANGLER_POTTERY_SHERD)),
        None,
        None,
        Some(ItemStackTemplate::new(&vanilla_items::BRICK)),
    )
}

fn decorate(block_entity: &SharedBlockEntity) {
    let mut item = ItemStack::new(&vanilla_items::DECORATED_POT);
    item.set(POT_DECORATIONS, decorations());
    block_entity.apply_components_from_item_stack(&item);
}

fn hit_result() -> BlockHitResult {
    BlockHitResult {
        location: POT_POS.get_center(),
        direction: Direction::Up,
        block_pos: POT_POS,
        miss: false,
        inside: false,
        world_border_hit: false,
    }
}

#[test]
fn inserts_one_item_per_use_and_only_the_stored_item() {
    let fixture = pot_world("decorated_pot_insert");
    let world = &fixture.world;
    let behavior = DecoratedPotBlock::new(&vanilla_blocks::DECORATED_POT);
    let player = TestPlayerBuilder::new(Arc::clone(world), "PotTester", 1).build();
    let mut access = InventoryAccess::new(Arc::clone(&player.inventory), InteractionHand::MainHand);
    let state = world.get_block_state(POT_POS);
    let mut use_held = |held: ItemStack| {
        player
            .inventory
            .lock()
            .set_item_in_hand(InteractionHand::MainHand, held);
        behavior.use_item_on(
            state,
            world,
            POT_POS,
            &player,
            InteractionHand::MainHand,
            &hit_result(),
            &mut access,
        )
    };

    assert_eq!(
        use_held(ItemStack::with_count(&vanilla_items::STONE, 2)),
        InteractionResult::Success
    );
    assert_eq!(
        use_held(ItemStack::new(&vanilla_items::DIRT)),
        InteractionResult::TryEmptyHandInteraction
    );
    assert_eq!(
        use_held(ItemStack::new(&vanilla_items::STONE)),
        InteractionResult::Success
    );

    let held = player
        .inventory
        .lock()
        .get_item_in_hand(InteractionHand::MainHand)
        .clone();
    assert!(held.is_empty(), "the inserted item is consumed");
    let stored = pot_item(&pot_entity(&fixture));
    assert!(stored.is(&vanilla_items::STONE));
    assert_eq!(stored.count(), 2);
}

fn break_decorated_pot(key: &'static str, tool: ItemStack) -> Vec<ItemStack> {
    let fixture = pot_world(key);
    let world = &fixture.world;
    decorate(&pot_entity(&fixture));
    let player = TestPlayerBuilder::new(Arc::clone(world), "PotMiner", next_entity_id()).build();
    player
        .base()
        .set_position_local(POT_POS.west().get_bottom_center());
    player.inventory.lock().set_selected_item(tool);

    player.block_breaking.lock().handle_block_break_action(
        &player,
        world,
        POT_POS,
        BlockBreakAction::Start,
        Direction::Up,
    );

    assert!(world.get_block_entity(POT_POS).is_none());
    dropped_items(world, POT_POS.get_center())
        .iter()
        .map(|drop| {
            drop.downcast_ref::<ItemEntity>()
                .expect("dropped item")
                .item()
        })
        .collect()
}

#[test]
fn breaking_a_pot_by_hand_or_with_silk_touch_preserves_its_decorations() {
    init_globals();
    let silk_touch = enchanted_item(
        &vanilla_items::DIAMOND_PICKAXE,
        vanilla_enchantments::SILK_TOUCH.key.clone(),
        1,
    );
    for (key, tool) in [
        ("decorated_pot_player_break", ItemStack::empty()),
        ("decorated_pot_silk_touch", silk_touch),
    ] {
        let drops = break_decorated_pot(key, tool);
        assert_eq!(drops.len(), 1);
        assert!(drops[0].is(&vanilla_items::DECORATED_POT));
        assert_eq!(drops[0].get(POT_DECORATIONS), Some(&decorations()));
    }
}

#[test]
fn breaking_a_pot_with_a_plain_pickaxe_drops_the_sherds() {
    init_globals();
    let drops = break_decorated_pot(
        "decorated_pot_pickaxe",
        ItemStack::new(&vanilla_items::DIAMOND_PICKAXE),
    );
    assert_eq!(drops.len(), 2);
    assert!(drops.contains(&ItemStack::new(&vanilla_items::ANGLER_POTTERY_SHERD)));
    assert!(drops.contains(&ItemStack::new(&vanilla_items::BRICK)));
}

#[test]
fn intact_pot_drops_itself_and_cracked_pot_drops_its_sherds() {
    let fixture = pot_world("decorated_pot_drops");
    let world = &fixture.world;
    decorate(&pot_entity(&fixture));
    let intact = world.get_block_state(POT_POS);
    let context = BlockLootContext::new(world, POT_POS);

    let intact_drops = context.get_drops(intact);
    assert_eq!(intact_drops.len(), 1);
    assert!(intact_drops[0].is(&vanilla_items::DECORATED_POT));
    assert_eq!(intact_drops[0].get(POT_DECORATIONS), Some(&decorations()));

    let cracked = intact.set_value(&BlockStateProperties::CRACKED, true);
    let cracked_drops: Vec<_> = context
        .get_drops(cracked)
        .iter()
        .map(|item| (item.item.key.path.to_string(), item.count()))
        .collect();
    assert_eq!(
        cracked_drops,
        [
            ("angler_pottery_sherd".to_owned(), 1),
            ("brick".to_owned(), 1)
        ],
        "sherds drop in vanilla left, back, front, right order",
    );
}

#[test]
fn saves_sherds_and_item_under_vanilla_keys() {
    let fixture = pot_world("decorated_pot_nbt");
    let source = pot_entity(&fixture);
    decorate(&source);
    let item = ItemStack::with_count(&vanilla_items::STONE, 5);
    let container = source.container_ref().expect("container");
    ContainerLockGuard::lock_all(&[&container])
        .expect("lock")
        .get_mut(container.container_id())
        .expect("locked")
        .set_item(0, item);

    let saved = source.save_custom_only();
    assert!(saved.compound("sherds").is_some());
    assert!(saved.compound("item").is_some());
    assert!(saved.list("Items").is_none());

    let mut encoded = Vec::new();
    saved.write(&mut encoded);
    let borrowed = read_compound(&mut Cursor::new(encoded.as_slice())).expect("nbt");
    let loaded = DecoratedPotBlockEntity::new(
        Weak::new(),
        POT_POS,
        vanilla_blocks::DECORATED_POT.default_state(),
    );
    loaded.load_additional(&borrowed);
    assert_eq!(loaded.decorations(), decorations());
    let loaded: SharedBlockEntity = Arc::new(loaded);
    let stored = pot_item(&loaded);
    assert!(stored.is(&vanilla_items::STONE));
    assert_eq!(stored.count(), 5);
}

#[test]
fn clone_item_keeps_the_pot_decorations() {
    let fixture = pot_world("decorated_pot_clone");
    let block_entity = pot_entity(&fixture);
    decorate(&block_entity);
    let behavior = DecoratedPotBlock::new(&vanilla_blocks::DECORATED_POT);
    let clone = behavior
        .get_clone_item_stack(
            &vanilla_blocks::DECORATED_POT,
            fixture.world.get_block_state(POT_POS),
            Some(block_entity),
            false,
        )
        .expect("clone item");
    assert!(clone.is(&vanilla_items::DECORATED_POT));
    assert_eq!(clone.get(POT_DECORATIONS), Some(&decorations()));
}
