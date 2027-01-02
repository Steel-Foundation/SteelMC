use glam::DVec3;

use steel_registry::{
    REGISTRY, RegistryEntry, RegistryExt, biome::BiomeRef, item_stack::ItemStack, vanilla_biomes,
};
use steel_utils::{
    BlockPos, ChunkPos,
    random::{Random, legacy_random::LegacyRandom},
};

use super::{vanilla::fixtures, *};
use crate::{
    bootstrap::init_globals,
    chunk::{chunk_holder::ChunkHolder, paletted_container::BiomePalette, status::ChunkStatus},
    test_support::{fresh_test_world, insert_ready_full_chunk},
    world::World,
};

fn fill_biome(holder: &ChunkHolder, biome: BiomeRef) {
    let id = u16::try_from(biome.try_id().expect("registered biome")).expect("biome id");
    for section in &holder
        .try_chunk(ChunkStatus::Biomes)
        .expect("biomes")
        .sections()
        .sections
    {
        section.write().biomes = BiomePalette::Homogeneous(id);
    }
}

fn evaluate(
    table: &LootTable,
    world: Option<&World>,
    origin: Option<DVec3>,
) -> (OperationResult<Vec<ItemStack>>, i64) {
    let mut tables = LootTableBehaviorRegistry::new();
    fixtures::register(&mut tables);
    let mut random = LegacyRandom::from_seed(17);
    let mut context = LootContext::new(&mut random);
    context.tables = Some(&tables);
    context.world = world;
    context.origin = origin;
    let result = table.get_random_items(&mut context);
    (result, random.next_i64())
}

#[test]
fn camp_map_location_checks_exclude_only_the_current_biome() {
    init_globals();
    let fixture = fresh_test_world("camp_map_location");
    let world = &fixture.world;
    let holder = insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let source: serde_json::Value = serde_json::from_str(include_str!(
        "../../../steel-utils/build_assets/builtin_datapacks/minecraft/loot_table/chests/abandoned_camp_common_chest.json"
    )).expect("extracted camp table");
    let biomes = source["pools"]
        .as_array()
        .expect("pools")
        .iter()
        .flat_map(|pool| pool["entries"].as_array().expect("entries"))
        .filter(|entry| entry["name"] == "minecraft:abandoned_camp_map")
        .map(|entry| {
            let key = entry["condition"]["term"]["predicate"]["biomes"]
                .as_str()
                .expect("camp biome")
                .parse()
                .expect("biome key");
            REGISTRY.biomes.by_key(&key).expect("registered camp biome")
        })
        .collect::<Vec<_>>();
    assert_ne!(biomes, [] as [BiomeRef; 0]);
    for (index, biome) in biomes.iter().enumerate() {
        fill_biome(&holder, biome);
        let (items, _) = evaluate(
            &fixtures::LOCATION_CAMP_BIOMES,
            Some(world),
            Some(DVec3::new(8.5, 70.5, 8.5)),
        );
        let counts = items
            .expect("camp biome conditions")
            .iter()
            .map(ItemStack::count)
            .collect::<Vec<_>>();
        let expected = (1..=biomes.len())
            .filter(|count| *count != index + 1)
            .map(|count| count as i32)
            .collect::<Vec<_>>();
        assert_eq!(counts, expected, "biome={}", biome.key);
    }
}

#[test]
fn location_checks_require_origin_but_empty_predicates_do_not_require_loaded_chunks() {
    init_globals();
    let fixture = fresh_test_world("location_unloaded");
    let world = &fixture.world;
    let origin = Some(DVec3::new(8.5, 70.5, 8.5));
    for table in [
        &fixtures::LOCATION_BIOME,
        &fixtures::LOCATION_NO_PREDICATE,
        &fixtures::LOCATION_EMPTY_PREDICATE,
        &fixtures::LOCATION_UNSUPPORTED,
    ] {
        assert_eq!(evaluate(table, None, None).0.expect("absent origin"), []);
    }
    for table in [
        &fixtures::LOCATION_NO_PREDICATE,
        &fixtures::LOCATION_EMPTY_PREDICATE,
    ] {
        assert_eq!(
            evaluate(table, None, origin)
                .0
                .expect("empty predicate")
                .len(),
            1
        );
    }
    assert_eq!(
        evaluate(&fixtures::LOCATION_BIOME, Some(world), origin)
            .0
            .expect("unloaded biome"),
        []
    );
    assert!(matches!(
        evaluate(&fixtures::LOCATION_BIOME, None, origin).0,
        Err(OperationError::Unsupported { .. })
    ));
    assert!(matches!(
        evaluate(&fixtures::LOCATION_UNSUPPORTED, Some(world), origin).0,
        Err(OperationError::Unsupported { .. })
    ));
    assert!(!world.chunk_map.has_chunk(ChunkPos::new(0, 0)));
}

#[test]
fn location_biome_holders_match_direct_references_tags_and_lists() {
    init_globals();
    let fixture = fresh_test_world("location_holders");
    let world = &fixture.world;
    let holder = insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    for (biome, expected) in [
        (&*vanilla_biomes::BAMBOO_JUNGLE, [true, true, true, false]),
        (&*vanilla_biomes::CHERRY_GROVE, [false, false, true, false]),
        (&*vanilla_biomes::PLAINS, [false, false, false, false]),
    ] {
        fill_biome(&holder, biome);
        for (table, matches) in [
            &fixtures::LOCATION_BIOME,
            &fixtures::LOCATION_BIOME_TAG,
            &fixtures::LOCATION_BIOME_LIST,
            &fixtures::LOCATION_BIOME_EMPTY_LIST,
        ]
        .into_iter()
        .zip(expected)
        {
            let items = evaluate(table, Some(world), Some(DVec3::new(8.5, 70.5, 8.5)))
                .0
                .expect("biome holder match");
            assert_eq!(
                !items.is_empty(),
                matches,
                "table={}, biome={}",
                table.key,
                biome.key
            );
        }
    }
}

#[test]
fn location_offsets_floor_negative_coordinates_and_check_the_target_chunk_and_height() {
    init_globals();
    let fixture = fresh_test_world("location_offset");
    let world = &fixture.world;
    let origin = DVec3::new(-0.25, 69.5, -0.25);
    let holder = insert_ready_full_chunk(world, ChunkPos::new(-2, 0));
    fill_biome(&holder, &vanilla_biomes::BAMBOO_JUNGLE);
    let items = evaluate(&fixtures::LOCATION_OFFSET, Some(world), Some(origin))
        .0
        .expect("offset location");
    assert_eq!(items.len(), 1);
    assert_eq!(
        evaluate(&fixtures::LOCATION_BIOME, Some(world), Some(origin))
            .0
            .expect("unloaded unshifted origin"),
        []
    );
    let above = DVec3::new(origin.x, f64::from(world.get_max_y()), origin.z);
    assert_eq!(
        evaluate(&fixtures::LOCATION_OFFSET, Some(world), Some(above))
            .0
            .expect("outside build height"),
        []
    );
    assert!(
        !world
            .chunk_map
            .has_chunk(ChunkPos::from_block_pos(BlockPos::containing(
                origin.x, origin.y, origin.z
            )))
    );
}

#[test]
fn stored_biomes_are_read_at_biomes_status_without_loading_them_to_full() {
    use crate::chunk::chunk_ticket_manager::ticket_level_for_status;

    init_globals();
    let fixture = fresh_test_world("stored_biomes_status");
    let world = &fixture.world;
    let pos = BlockPos::new(0, 70, 0);
    let chunk_pos = ChunkPos::from_block_pos(pos);
    let holder = insert_ready_full_chunk(world, chunk_pos);
    fill_biome(&holder, &vanilla_biomes::BAMBOO_JUNGLE);
    let level = ticket_level_for_status(ChunkStatus::Biomes);
    holder.swap_load_level(level);
    holder.update_highest_allowed_status(Some(level));
    assert!(!world.chunk_map.has_chunk(chunk_pos));
    assert_eq!(world.biome_at(pos), Some(&*vanilla_biomes::BAMBOO_JUNGLE));
    assert!(!world.chunk_map.has_chunk(chunk_pos));
}

#[test]
fn location_block_predicates_check_loaded_blocks_tags_and_lists() {
    use steel_registry::vanilla_blocks;
    use steel_utils::types::UpdateFlags;

    init_globals();
    let fixture = fresh_test_world("location_block_predicate");
    let world = &fixture.world;
    let origin = Some(DVec3::new(8.5, 64.5, 8.5));

    // Unloaded chunks return false without loading the chunk.
    assert_eq!(
        evaluate(&fixtures::LOCATION_BLOCK_EMPTY, Some(world), origin)
            .0
            .expect("unloaded block"),
        []
    );
    assert!(matches!(
        evaluate(&fixtures::LOCATION_BLOCK_UNSUPPORTED, Some(world), origin).0,
        Err(OperationError::Unsupported { .. })
    ));
    assert!(!world.chunk_map.has_chunk(ChunkPos::new(0, 0)));

    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let pos = BlockPos::new(8, 64, 8);
    world.set_block(
        pos,
        vanilla_blocks::OAK_LOG.default_state(),
        UpdateFlags::UPDATE_NONE,
    );
    assert_eq!(
        evaluate(&fixtures::LOCATION_BLOCK_EMPTY, Some(world), origin)
            .0
            .expect("any loaded block")
            .len(),
        1
    );
    assert_eq!(
        evaluate(&fixtures::LOCATION_BLOCK_TAG, Some(world), origin)
            .0
            .expect("log tag match")
            .len(),
        1
    );
    assert_eq!(
        evaluate(&fixtures::LOCATION_BLOCK_LIST, Some(world), origin)
            .0
            .expect("list mismatch"),
        []
    );

    world.set_block(
        pos,
        vanilla_blocks::DIRT.default_state(),
        UpdateFlags::UPDATE_NONE,
    );
    assert_eq!(
        evaluate(&fixtures::LOCATION_BLOCK_TAG, Some(world), origin)
            .0
            .expect("tag mismatch"),
        []
    );
    assert_eq!(
        evaluate(&fixtures::LOCATION_BLOCK_LIST, Some(world), origin)
            .0
            .expect("list match")
            .len(),
        1
    );
}

#[test]
fn tall_grass_loot_checks_the_other_half_via_location_block_predicate() {
    use steel_registry::{
        blocks::{
            block_state_ext::BlockStateExt as _,
            properties::{BlockStateProperties, DoubleBlockHalf},
        },
        vanilla_blocks, vanilla_items,
    };
    use steel_utils::types::UpdateFlags;

    use crate::behavior::BlockLootContext;

    init_globals();
    let fixture = fresh_test_world("tall_grass_location_block");
    let world = &fixture.world;
    insert_ready_full_chunk(world, ChunkPos::new(0, 0));
    let pos = BlockPos::new(8, 64, 8);

    let lower = vanilla_blocks::TALL_GRASS.default_state().set_value(
        &BlockStateProperties::DOUBLE_BLOCK_HALF,
        DoubleBlockHalf::Lower,
    );
    let upper = vanilla_blocks::TALL_GRASS.default_state().set_value(
        &BlockStateProperties::DOUBLE_BLOCK_HALF,
        DoubleBlockHalf::Upper,
    );
    let shears = ItemStack::new(&vanilla_items::SHEARS);

    world.set_block(pos, lower, UpdateFlags::UPDATE_NONE);
    world.set_block(
        pos.above(),
        vanilla_blocks::AIR.default_state(),
        UpdateFlags::UPDATE_NONE,
    );
    assert_eq!(
        BlockLootContext::new(world, pos)
            .with_tool(&shears)
            .get_drops(lower),
        []
    );

    world.set_block(pos.above(), upper, UpdateFlags::UPDATE_NONE);
    assert_eq!(
        BlockLootContext::new(world, pos)
            .with_tool(&shears)
            .get_drops(lower),
        [ItemStack::with_count(&vanilla_items::SHORT_GRASS, 2)]
    );
    assert_eq!(
        BlockLootContext::new(world, pos.above())
            .with_tool(&shears)
            .get_drops(upper),
        [ItemStack::with_count(&vanilla_items::SHORT_GRASS, 2)]
    );
}
