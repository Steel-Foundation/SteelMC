use text_components::TextComponent;

use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::blocks::properties::{BlockStateProperties, Direction, Pose};
use steel_registry::data_components::ItemContainerContents;
use steel_registry::data_components::components::{BannerPatternLayer, BannerPatternLayers};
use steel_registry::data_components::vanilla_components::{
    BANNER_PATTERNS, BEES, BLOCK_STATE, CONTAINER, CUSTOM_NAME, NOTE_BLOCK_SOUND, PROFILE, RARITY,
    Rarity,
};
use steel_registry::item_stack::ItemStack;
use steel_registry::resolvable_profile::{PlayerSkinPatch, ResolvableProfile};
use steel_registry::{
    DyeColor, ItemStackTemplate, RegistryHolder, init_vanilla_registry, sound_events,
    vanilla_banner_patterns, vanilla_blocks, vanilla_enchantments, vanilla_items,
};
use steel_utils::{
    BlockPos, ChunkPos, Downcast, random::legacy_random::LegacyRandom, types::UpdateFlags,
};

use super::{LootContext, copy_state};
use crate::{
    behavior::{BlockLootContext, init_behaviors},
    block_entity::{entities::BeehiveBlockEntity, init_block_entities},
    test_support::{fresh_test_world, insert_ready_full_chunk},
};

#[test]
fn silk_touch_keeps_occupants_from_removed_hive_and_honey_from_its_state() {
    init_vanilla_registry();
    init_behaviors();
    init_block_entities();
    let fixture = fresh_test_world("beehive_drop_data");
    let world = &fixture.world;
    let pos = BlockPos::new(4, 64, 4);
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(pos));
    let state = vanilla_blocks::BEEHIVE
        .default_state()
        .set_value(&BlockStateProperties::LEVEL_HONEY, 4);
    assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));
    let owner = world.get_block_entity(pos).expect("placed beehive");
    let hive = owner
        .downcast_ref::<BeehiveBlockEntity>()
        .expect("beehive block entity");
    hive.store_worldgen_bee(17);
    assert!(world.set_block(
        pos,
        vanilla_blocks::AIR.default_state(),
        UpdateFlags::UPDATE_NONE
    ));

    let mut tool = ItemStack::new(&vanilla_items::DIAMOND_AXE);
    tool.upgrade_enchantment(vanilla_enchantments::SILK_TOUCH.key.clone(), 1);
    let items = BlockLootContext::new(world, pos)
        .with_tool(&tool)
        .with_block_entity(Some(owner.as_ref()))
        .get_drops(state);
    let [item] = items.as_slice() else {
        panic!("expected one hive");
    };
    assert_eq!(
        item.get(BLOCK_STATE)
            .and_then(|state| state.get("honey_level")),
        Some("4")
    );
    let bees = item.get(BEES).expect("stored bees");
    let [bee] = bees.bees() else {
        panic!("expected one bee");
    };
    assert_eq!(bee.ticks_in_hive(), 17);

    assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));
    let placed = world.get_block_entity(pos).expect("second beehive");
    placed.apply_components_from_item_stack(item);
    assert_eq!(placed.collect_components().get_ref(BEES), Some(bees));
}

#[test]
fn shulker_drop_copies_the_name_and_sparse_inventory_through_its_loot_table() {
    init_vanilla_registry();
    init_behaviors();
    init_block_entities();
    let fixture = fresh_test_world("shulker_drop_data");
    let world = &fixture.world;
    let pos = BlockPos::new(4, 64, 4);
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(pos));
    let state = vanilla_blocks::SHULKER_BOX.default_state();
    assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));
    let owner = world.get_block_entity(pos).expect("placed shulker");
    let mut item = ItemStack::new(&vanilla_items::SHULKER_BOX);
    let name = TextComponent::plain("Supplies");
    let diamond = ItemStackTemplate::from_stack(&ItemStack::new(&vanilla_items::DIAMOND))
        .expect("diamond template");
    let contents =
        ItemContainerContents::new(vec![None, Some(diamond), None]).expect("three inventory slots");
    item.set(CUSTOM_NAME, name.clone());
    item.set(CONTAINER, contents);
    item.set(RARITY, Rarity::Epic);
    owner.apply_components_from_item_stack(&item);

    let items = BlockLootContext::new(world, pos).get_drops(state);
    let [dropped] = items.as_slice() else {
        panic!("expected one shulker");
    };
    assert_eq!(dropped.get(CUSTOM_NAME), Some(&name));
    assert_ne!(dropped.get(RARITY), Some(&Rarity::Epic));
    let slots = dropped.get(CONTAINER).expect("shulker contents").items();
    let [None, Some(diamond)] = slots else {
        panic!("expected a diamond in the second slot");
    };
    assert!(diamond.create().is(&vanilla_items::DIAMOND));
}

#[test]
fn brewing_stand_drop_copies_custom_name_through_its_loot_table() {
    init_vanilla_registry();
    init_behaviors();
    init_block_entities();
    let fixture = fresh_test_world("brewing_stand_drop_data");
    let world = &fixture.world;
    let pos = BlockPos::new(4, 64, 4);
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(pos));
    let state = vanilla_blocks::BREWING_STAND.default_state();
    assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));
    let stand = world.get_block_entity(pos).expect("placed brewing stand");
    let name = TextComponent::plain("Brewery");
    let mut item = ItemStack::new(&vanilla_items::BREWING_STAND);
    item.set(CUSTOM_NAME, name.clone());
    stand.apply_components_from_item_stack(&item);

    let items = BlockLootContext::new(world, pos).get_drops(state);
    let [dropped] = items.as_slice() else {
        panic!("expected one brewing stand");
    };
    assert_eq!(dropped.get(CUSTOM_NAME), Some(&name));
}

#[test]
fn wall_banner_and_player_head_drops_use_the_standing_blocks_loot_tables() {
    init_vanilla_registry();
    init_behaviors();
    init_block_entities();
    let fixture = fresh_test_world("wall_block_drop_data");
    let world = &fixture.world;
    let pos = BlockPos::new(4, 64, 4);
    insert_ready_full_chunk(world, ChunkPos::from_block_pos(pos));
    let name = TextComponent::plain("Keepsake");
    let mut banner = ItemStack::new(&vanilla_items::RED_BANNER);
    banner.set(CUSTOM_NAME, name.clone());
    banner.set(
        BANNER_PATTERNS,
        BannerPatternLayers::new(vec![BannerPatternLayer::new(
            RegistryHolder::reference(&vanilla_banner_patterns::CREEPER),
            DyeColor::Lime,
        )]),
    );
    let mut head = ItemStack::new(&vanilla_items::PLAYER_HEAD);
    head.set(CUSTOM_NAME, name);
    head.set(
        PROFILE,
        ResolvableProfile::dynamic_name("Alex".to_owned(), PlayerSkinPatch::default())
            .expect("valid profile name"),
    );
    head.set(
        NOTE_BLOCK_SOUND,
        sound_events::ENTITY_CREEPER_HURT.key.clone(),
    );

    for (state, item) in [
        (vanilla_blocks::RED_WALL_BANNER.default_state(), banner),
        (vanilla_blocks::PLAYER_WALL_HEAD.default_state(), head),
    ] {
        assert!(world.set_block(pos, state, UpdateFlags::UPDATE_NONE));
        let owner = world.get_block_entity(pos).expect("wall block entity");
        owner.apply_components_from_item_stack(&item);
        let drops = BlockLootContext::new(world, pos).get_drops(state);
        let [dropped] = drops.as_slice() else {
            panic!("expected one wall block drop");
        };
        assert!(ItemStack::matches(&item, dropped));
    }
}

#[test]
fn copy_state_matches_shared_property_definitions_and_keeps_other_item_properties() {
    init_vanilla_registry();
    let mut random = LegacyRandom::from_seed(0);
    let state = vanilla_blocks::COPPER_GOLEM_STATUE
        .default_state()
        .set_value(&BlockStateProperties::COPPER_GOLEM_POSE, Pose::Running)
        .set_value(&BlockStateProperties::HORIZONTAL_FACING, Direction::East);
    let mut item = ItemStack::new(&vanilla_items::WAXED_COPPER_GOLEM_STATUE);
    let context = LootContext::new(&mut random).with_block_state(state);
    copy_state(
        &context,
        &mut item,
        &vanilla_blocks::WAXED_COPPER_GOLEM_STATUE,
        &["copper_golem_pose"],
    );
    copy_state(&context, &mut item, &vanilla_blocks::DISPENSER, &["facing"]);
    let properties = item.get(BLOCK_STATE).expect("copied statue pose");
    assert_eq!(properties.get("copper_golem_pose"), Some("running"));
    assert_eq!(properties.get("facing"), None);
}
