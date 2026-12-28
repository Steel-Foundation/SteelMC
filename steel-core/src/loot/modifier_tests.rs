use steel_registry::vanilla_items;
use steel_utils::random::{Random, legacy_random::LegacyRandom};

use super::{vanilla::fixtures, *};

fn tables() -> LootTableBehaviorRegistry {
    crate::bootstrap::init_globals();
    let mut registry = LootTableBehaviorRegistry::new();
    fixtures::register(&mut registry);
    registry
}

#[test]
fn contents_modifiers_split_stacks_preserve_slots_and_apply_component_rules() {
    use futures::executor::block_on;

    use steel_registry::data_components::vanilla_components::{
        BUNDLE_CONTENTS, CHARGED_PROJECTILES, CONTAINER,
    };

    let tables = tables();
    for resumable in [false, true] {
        let mut rng = LegacyRandom::from_seed(42);
        let mut ctx = LootContext::new(&mut rng);
        ctx.tables = Some(&tables);
        let table = &fixtures::CONTAINER_CONTENT_MODIFIERS;
        let items = if resumable {
            block_on(table.get_random_items_async(&mut ctx))
        } else {
            table.get_random_items(&mut ctx)
        }
        .expect("container loot");
        let [chest, bundle, crossbow] = items.as_slice() else {
            panic!("expected chest, bundle and crossbow");
        };
        let slots = chest.get(CONTAINER).expect("chest contents").items();
        let [
            Some(diamond_full),
            Some(diamond_remainder),
            None,
            Some(copper),
        ] = slots
        else {
            panic!("expected two diamond stacks, a gap and a copper ingot");
        };
        assert_eq!(diamond_full.item(), &*vanilla_items::DIAMOND);
        assert_eq!((diamond_full.count(), diamond_remainder.count()), (64, 1));
        assert_eq!(copper.item(), &*vanilla_items::COPPER_INGOT);
        let items = bundle
            .get(BUNDLE_CONTENTS)
            .expect("bundle contents")
            .items();
        let [diamond, iron] = items else {
            panic!("expected two bundle stacks");
        };
        assert_eq!(
            (diamond.item(), diamond.count()),
            (&*vanilla_items::DIAMOND, 48)
        );
        assert_eq!(
            (iron.item(), iron.count()),
            (&*vanilla_items::IRON_INGOT, 16)
        );
        let items = crossbow
            .get(CHARGED_PROJECTILES)
            .expect("crossbow projectiles")
            .items();
        assert_eq!(
            items
                .iter()
                .map(|item| (item.item(), item.count()))
                .collect::<Vec<_>>(),
            [
                (&*vanilla_items::SPECTRAL_ARROW, 64),
                (&*vanilla_items::ARROW, 64)
            ]
        );
        assert_eq!(rng.next_i64(), LegacyRandom::from_seed(42).next_i64());
    }
}

#[test]
fn set_contents_creates_each_entry_before_expanding_the_next() {
    use futures::executor::block_on;

    use steel_registry::data_components::vanilla_components::CONTAINER;

    let tables = tables();
    for seed in 0..8 {
        let mut vanilla = LegacyRandom::from_seed(seed);
        let count = vanilla.next_i32_bounded(64) + 1;
        let has_iron = vanilla.next_f32() < 0.5;
        let next = vanilla.next_i64();
        for resumable in [false, true] {
            let mut rng = LegacyRandom::from_seed(seed);
            let mut ctx = LootContext::new(&mut rng);
            ctx.tables = Some(&tables);
            let table = &fixtures::SET_CONTENTS_ENTRY_ORDER;
            let items = if resumable {
                block_on(table.get_random_items_async(&mut ctx))
            } else {
                table.get_random_items(&mut ctx)
            }
            .expect("container contents");
            let slots = items[0].get(CONTAINER).expect("chest contents").items();
            assert_eq!(slots.len(), 1 + usize::from(has_iron));
            assert_eq!(slots[0].as_ref().expect("diamonds").count(), count);
            assert_eq!(rng.next_i64(), next);
        }
    }
}

#[test]
fn nested_container_modifiers_propagate_resumption_requirements() {
    use futures::executor::block_on;

    use steel_registry::data_components::vanilla_components::CONTAINER;

    let tables = tables();
    for table in [
        &fixtures::SET_CONTENTS_RESUMPTION,
        &fixtures::MODIFY_CONTENTS_RESUMPTION,
    ] {
        let mut rng = LegacyRandom::from_seed(42);
        let mut ctx = LootContext::new(&mut rng);
        ctx.tables = Some(&tables);
        assert!(matches!(
            table.get_random_items(&mut ctx),
            Err(OperationError::RequiresResumption(_))
        ));
        let items = block_on(table.get_random_items_async(&mut ctx)).expect("resumable contents");
        let [Some(map)] = items[0].get(CONTAINER).expect("chest contents").items() else {
            panic!("expected one map");
        };
        assert_eq!(map.item(), &*vanilla_items::MAP);
    }
}

#[test]
fn set_custom_data_merges_nested_compounds_and_preserves_exact_number_types() {
    use simdnbt::owned::{NbtList, NbtTag};

    use steel_registry::data_components::vanilla_components::CUSTOM_DATA;
    use steel_utils::nbt::nbt_list_values;

    let tables = tables();
    let mut rng = LegacyRandom::from_seed(42);
    let mut ctx = LootContext::new(&mut rng);
    ctx.tables = Some(&tables);
    let items = fixtures::SET_JSON_CUSTOM_DATA
        .get_random_items(&mut ctx)
        .expect("custom data loot");
    let tag = items[0]
        .get(CUSTOM_DATA)
        .expect("custom data")
        .as_compound();
    let nested = tag.compound("nested").expect("merged compound");
    assert_eq!(nested.byte("kept"), Some(1));
    assert_eq!(nested.short("replaced"), Some(300));
    assert_eq!(tag.long_array("array"), Some([1, 2].as_slice()));
    assert_eq!(tag.long("wide"), Some(9_007_199_254_740_993));
    assert_eq!(tag.float("fraction"), Some(1.0));
    assert_eq!(tag.byte("boolean"), Some(1));
    assert_eq!(tag.list("empty"), Some(&NbtList::Empty));
    assert_eq!(
        nbt_list_values(tag.list("integers").expect("heterogeneous list")),
        [NbtTag::Byte(1), NbtTag::Int(40_000)]
    );
}

#[test]
fn copy_custom_data_uses_captured_entity_nbt_and_all_path_strategies() {
    use std::sync::Arc;

    use simdnbt::owned::NbtTag;

    use steel_registry::data_components::vanilla_components::CUSTOM_DATA;
    use steel_utils::nbt::{nbt_list_values, parse_snbt_compound};

    use crate::{
        entity::Entity,
        test_support::{TestPlayerBuilder, fresh_test_world},
    };

    let tables = tables();
    let fixture = fresh_test_world("copy_loot_entity_data");
    let player = TestPlayerBuilder::new(Arc::clone(&fixture.world), "LootData", 1).build();
    player.set_custom_data(
        parse_snbt_compound("{values:[1,2],objects:[{a:1b},{a:2b,b:3b}]}").expect("source NBT"),
    );
    let snapshot = LootEntitySnapshot::capture(player.as_ref());
    player.set_custom_data(parse_snbt_compound("{values:[99]}").expect("new entity data"));

    let mut rng = LegacyRandom::from_seed(42);
    let mut ctx = LootContext::new(&mut rng).with_this_entity(snapshot.as_ref());
    ctx.tables = Some(&tables);
    let items = fixtures::COPY_ENTITY_CUSTOM_DATA
        .get_random_items(&mut ctx)
        .expect("copied data");
    let tag = items[0]
        .get(CUSTOM_DATA)
        .expect("custom data")
        .as_compound();
    assert_eq!(tag.int("replaced"), Some(2));
    assert_eq!(
        nbt_list_values(tag.list("appended").expect("appended list")),
        [NbtTag::Int(0), NbtTag::Int(1), NbtTag::Int(2)]
    );
    let merged = tag.compound("merged").expect("merged compound");
    assert_eq!(merged.byte("preserved"), Some(1));
    assert_eq!(merged.byte("a"), Some(2));
    assert_eq!(merged.byte("b"), Some(3));
    assert_eq!(tag.byte("wrong_type"), Some(1));
    assert!(!tag.contains("missing"));
}

#[test]
fn copy_custom_data_reads_block_metadata_and_domain_command_storage() {
    use simdnbt::owned::NbtCompound;
    use tokio::runtime::Builder;

    use steel_registry::{data_components::vanilla_components::CUSTOM_DATA, vanilla_blocks};
    use steel_utils::{BlockPos, ChunkPos, types::UpdateFlags};

    use crate::{
        command::storage::DomainCommandStorage,
        test_support::{insert_ready_full_chunk, test_domain},
    };

    let tables = tables();
    let domain = "loot_custom_data";
    let worlds = test_domain(domain, &["primary", "secondary"]);
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let storages = runtime
        .block_on(DomainCommandStorage::load(&worlds))
        .expect("command storage");
    let mut stored = NbtCompound::new();
    stored.insert("stored", 17_i32);
    storages
        .get(domain)
        .expect("domain storage")
        .set(Identifier::new_static("steel", "loot_fixture"), stored);
    let world = worlds
        .get(&Identifier::new_static(domain, "secondary"))
        .expect("secondary world");
    let _holder = insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let pos = BlockPos::new(8, 70, 8);
    assert!(world.set_block(
        pos,
        vanilla_blocks::BARREL.default_state(),
        UpdateFlags::UPDATE_NONE
    ));
    let block_entity = world.get_block_entity(pos).expect("barrel entity");
    let mut rng = LegacyRandom::from_seed(42);
    let mut ctx = LootContext::new(&mut rng)
        .with_world(world)
        .with_block_entity(block_entity.as_ref());
    ctx.tables = Some(&tables);
    let items = runtime
        .block_on(fixtures::COPY_EXTERNAL_CUSTOM_DATA.get_random_items_async(&mut ctx))
        .expect("copied data");
    let block = items[0].get(CUSTOM_DATA).expect("block data").as_compound();
    assert_eq!(
        block
            .string("block_entity")
            .map(|tag| tag.to_str())
            .as_deref(),
        Some("minecraft:barrel")
    );
    let stored = items[1]
        .get(CUSTOM_DATA)
        .expect("storage data")
        .as_compound();
    assert_eq!(stored.int("storage_value"), Some(17));
}

#[test]
fn set_components_decodes_registered_components_and_removals() {
    use steel_registry::data_components::vanilla_components::{
        CUSTOM_DATA, DAMAGE, REPAIR_COST, UNBREAKABLE,
    };

    let tables = tables();
    let mut rng = LegacyRandom::from_seed(42);
    let mut ctx = LootContext::new(&mut rng);
    ctx.tables = Some(&tables);
    let items = fixtures::GENERAL_COMPONENT_PATCH
        .get_random_items(&mut ctx)
        .expect("component patch");
    let sword = &items[0];
    assert!(sword.has(UNBREAKABLE));
    assert!(!sword.has(DAMAGE));
    assert_eq!(sword.get(REPAIR_COST), Some(&5));
    assert_eq!(
        sword
            .get(CUSTOM_DATA)
            .expect("custom component")
            .as_compound()
            .int("counter"),
        Some(70_000)
    );
}

#[test]
fn text_modifiers_compile_styles_interactions_and_filtered_pages() {
    use text_components::{content::Content, format::Color, interactivity::HoverEvent};

    use steel_registry::data_components::vanilla_components::{
        CUSTOM_NAME, LORE, WRITTEN_BOOK_CONTENT,
    };

    let tables = tables();
    let mut rng = LegacyRandom::from_seed(42);
    let mut ctx = LootContext::new(&mut rng);
    ctx.tables = Some(&tables);
    let items = fixtures::TEXT_COMPONENT_MODIFIERS
        .get_random_items(&mut ctx)
        .expect("text modifiers");
    let book = &items[0];
    let name = book.get(CUSTOM_NAME).expect("item name");
    assert_eq!(name.format.color, Some(Color::Gold));
    assert!(
        matches!(&name.children[0].content, Content::Keybind { keybind } if keybind == "key.jump")
    );
    let lore = &book.get(LORE).expect("lore").lines()[0];
    assert_eq!(lore.format.bold, Some(true));
    assert!(
        matches!(&lore.interactions.hover, Some(HoverEvent::ShowText { value }) if value.to_string() == "Details")
    );
    let contents = book.get(WRITTEN_BOOK_CONTENT).expect("book contents");
    let page = &contents.pages()[0];
    assert!(
        matches!(&page.raw().content, Content::Translate(message) if message.key == "filled_map.map")
    );
    assert_eq!(page.raw().format.italic, Some(true));
    assert!(
        matches!(&page.filtered().expect("filtered page").children[0].content, Content::Keybind { keybind } if keybind == "key.sneak")
    );
}

#[test]
fn copy_components_matches_live_and_captured_entity_sources() {
    use std::sync::Weak;

    use glam::DVec3;
    use text_components::TextComponent;

    use steel_registry::{
        DyeColor,
        data_components::vanilla_components::{CUSTOM_DATA, CUSTOM_NAME, SHEEP_COLOR},
        vanilla_entities,
    };

    use crate::entity::{Entity, entities::SheepEntity, entity_loot_ref, prelude::FromEntityBase};

    let tables = tables();
    let sheep = SheepEntity::new(&vanilla_entities::SHEEP, 1, DVec3::ZERO, Weak::new());
    let name = TextComponent::const_plain("Named sheep");
    sheep.set_custom_name(Some(name.clone()));
    sheep.set_color(DyeColor::Pink);
    let snapshot = LootEntitySnapshot::capture(sheep.as_ref());
    sheep.set_color(DyeColor::Brown);
    for (entity, color) in [
        (entity_loot_ref(sheep.as_ref(), None), DyeColor::Brown),
        (snapshot.as_ref(), DyeColor::Pink),
    ] {
        let mut rng = LegacyRandom::from_seed(42);
        let mut ctx = LootContext::new(&mut rng).with_this_entity(entity);
        ctx.tables = Some(&tables);
        let items = fixtures::COPY_ENTITY_COMPONENTS
            .get_random_items(&mut ctx)
            .expect("entity components");
        let egg = &items[0];
        assert_eq!(egg.get(SHEEP_COLOR), Some(&color));
        assert_eq!(egg.get(CUSTOM_NAME), Some(&name));
        assert!(!egg.has(CUSTOM_DATA));
    }
}

#[test]
fn loot_resolves_text_using_the_captured_actor_and_the_loot_domain() {
    use std::sync::Arc;

    use glam::DVec3;
    use simdnbt::owned::NbtCompound;
    use text_components::{TextComponent, content::Content};
    use tokio::runtime::Builder;

    use steel_registry::{
        data_components::vanilla_components::{CUSTOM_NAME, LORE},
        vanilla_blocks, vanilla_entities,
    };
    use steel_utils::{BlockPos, ChunkPos, types::UpdateFlags};

    use crate::{
        config::{ResolvedDomainConfig, RuntimeConfig},
        entity::{Entity, entities::ChickenEntity, entity_loot_ref, prelude::*},
        permission::PermissionSubjectIndex,
        scoreboard::ScoreHolder,
        server::test_server_with_worlds_and_config,
        test_support::{TestPlayerBuilder, fresh_test_world_in_domain, insert_ready_full_chunk},
    };

    let tables = tables();
    let fixture = fresh_test_world_in_domain("loot_text_local", "overworld");
    let other = fresh_test_world_in_domain("loot_text_remote", "overworld");
    let world = &fixture.world;
    let domain = |world: &Arc<crate::world::World>| ResolvedDomainConfig {
        name: world.domain().to_owned(),
        default_world: world.key.clone(),
        worlds: vec![world.key.clone()],
    };
    let domains = [domain(world), domain(&other.world)];
    let worlds = [Arc::clone(world), Arc::clone(&other.world)];
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let server = runtime
        .block_on(test_server_with_worlds_and_config(
            domains[0].name.clone(),
            &domains,
            &worlds,
            PermissionSubjectIndex::default(),
            Arc::new(RuntimeConfig {
                chunk_encoding_threads: Some(1),
                ..RuntimeConfig::default()
            }),
        ))
        .expect("server with command text services");

    let pos = BlockPos::new(8, 70, 8);
    let _holder = insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let _other_holder = insert_ready_full_chunk(&other.world, ChunkPos::new(0, 0));
    assert!(world.set_block(
        pos,
        vanilla_blocks::BARREL.default_state(),
        UpdateFlags::UPDATE_NONE
    ));

    let spawn_chicken = |world: &Arc<crate::world::World>, name| {
        let entity = ChickenEntity::new(
            &vanilla_entities::CHICKEN,
            crate::entity::next_entity_id(),
            pos.get_center(),
            Arc::downgrade(world),
        );
        entity.set_custom_name(Some(TextComponent::const_plain(name)));
        assert!(world.try_add_entity(entity).is_ok());
    };
    spawn_chicken(world, "Local bird");
    spawn_chicken(&other.world, "Foreign bird");

    let player = TestPlayerBuilder::new(Arc::clone(world), "LootReader", 17).build();
    player.base().set_position_local(pos.get_center());
    let custom_data = |label: &'static str| {
        let mut compound = NbtCompound::new();
        compound.insert("label", label);
        compound
    };
    player.set_custom_data(custom_data("captured"));
    for (world, score, token) in [(world, 23, "local"), (&other.world, 99, "foreign")] {
        let scoreboard = server.scoreboards.get(world.domain()).expect("scoreboard");
        let objective = scoreboard.add_objective("loot_points").expect("objective");
        scoreboard
            .set_score(
                &ScoreHolder::new(player.scoreboard_name()),
                &objective,
                score,
            )
            .expect("score");
        let mut storage = NbtCompound::new();
        storage.insert("token", token);
        server
            .command_storage
            .get(world.domain())
            .expect("command storage")
            .set(Identifier::from_steel("test_loot_text"), storage);
    }

    let read = |items: &[steel_registry::item_stack::ItemStack]| {
        let [item] = items else {
            panic!("expected one item");
        };
        let name = item.get(CUSTOM_NAME).expect("item name").to_string();
        let lore = item
            .get(LORE)
            .expect("item lore")
            .lines()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        (name, lore)
    };
    let table = &fixtures::ENTITY_RESOLVED_TEXT;
    let mut random = LegacyRandom::from_seed(47);
    let mut ctx = LootContext::new(&mut random)
        .with_world(world)
        .with_this_entity(entity_loot_ref(player.as_ref(), None));
    ctx.tables = Some(&tables);
    let live = read(
        &table
            .get_random_items(&mut ctx)
            .expect("direct text resolution"),
    );
    assert_eq!(live.0, "LootReader / 23");
    assert_eq!(
        live.1,
        [
            r#""captured""#,
            r#""local""#,
            r#""minecraft:barrel""#,
            "Local bird"
        ]
    );
    assert_eq!(random.next_i64(), LegacyRandom::from_seed(47).next_i64());

    let params = LootParams {
        world: Some(Arc::clone(world)),
        this_entity: Some(LootEntitySnapshot::capture(player.as_ref())),
        ..LootParams::default()
    };
    player
        .base()
        .set_position_local(DVec3::new(32.0, 80.0, 32.0));
    player.set_custom_data(custom_data("changed after capture"));
    let mut random = LegacyRandom::from_seed(47);
    let mut ctx = params.context(&mut random);
    ctx.tables = Some(&tables);
    let deferred = runtime
        .block_on(table.get_random_items_async(&mut ctx))
        .expect("deferred text resolution");
    assert_eq!(read(&deferred), live);
    assert_eq!(random.next_i64(), LegacyRandom::from_seed(47).next_i64());

    spawn_chicken(world, "Second local bird");
    let mut random = LegacyRandom::from_seed(47);
    let mut ctx = params.context(&mut random);
    ctx.tables = Some(&tables);
    let items = fixtures::LOOT_TEXT_RESOLUTION_ERROR
        .get_random_items(&mut ctx)
        .expect("resolution failure keeps the item");
    let [item] = items.as_slice() else {
        panic!("expected one item");
    };
    assert!(matches!(
        item.get(CUSTOM_NAME).map(|name| &name.content),
        Some(Content::Resolvable(_))
    ));
}
