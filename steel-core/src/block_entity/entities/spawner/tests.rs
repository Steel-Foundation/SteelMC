use std::{
    convert::Infallible,
    io::Cursor,
    sync::{Arc, Weak},
};

use rand::TryRng;
use simdnbt::{
    borrow::read_compound,
    owned::{NbtList, NbtTag},
};

use steel_registry::data_components::components::{CustomData, EntityData};
use steel_registry::{init_vanilla_registry, vanilla_blocks, vanilla_entities};
use steel_utils::WorldAabb;
use steel_utils::nbt::{compare_nbt_compounds, parse_snbt_compound};

use super::base_spawner::choose_weighted;
use super::*;
use crate::entity::EntityCast as _;
use crate::entity::init_entities;
use crate::player::Player;
use crate::player::ResetReason;
use crate::test_support::{TestPlayerBuilder, fresh_test_world};

#[derive(Debug)]
struct FixedRng(u64);

impl TryRng for FixedRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        Ok(self.0 as u32)
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        Ok(self.0)
    }

    fn try_fill_bytes(&mut self, bytes: &mut [u8]) -> Result<(), Self::Error> {
        bytes.fill(self.0 as u8);
        Ok(())
    }
}

fn entity(id: &str) -> NbtCompound {
    let mut entity = NbtCompound::new();
    entity.insert("id", id);
    entity
}

fn spawn_data(id: &str) -> SpawnData {
    SpawnData {
        entity_to_spawn: entity(id),
        custom_spawn_rules: None,
        equipment: None,
    }
}

fn load_into(spawner: &BaseSpawner, nbt: &NbtCompound) {
    let mut bytes = Vec::new();
    nbt.write(&mut bytes);
    let borrowed =
        read_compound(&mut Cursor::new(bytes.as_slice())).expect("spawner NBT should be readable");
    spawner.load(&(&borrowed).into());
}

fn load_spawner(nbt: &NbtCompound) -> BaseSpawner {
    let spawner = BaseSpawner::new();
    load_into(&spawner, nbt);
    spawner
}

#[test]
fn custom_spawner_light_ranges_decode_vanilla_interval_forms() {
    let mut compound = NbtCompound::new();
    compound.insert("min_inclusive", 2_i8);
    compound.insert("max_inclusive", 7_i16);
    for (tag, expected) in [
        (NbtTag::Int(0), LightRange { min: 0, max: 0 }),
        (NbtTag::Byte(5), LightRange { min: 5, max: 5 }),
        (
            NbtTag::List(NbtList::Int(vec![2, 7])),
            LightRange { min: 2, max: 7 },
        ),
        (NbtTag::IntArray(vec![2, 7]), LightRange { min: 2, max: 7 }),
        (NbtTag::Compound(compound), LightRange { min: 2, max: 7 }),
    ] {
        for key in ["block_light_limit", "sky_light_limit"] {
            let mut root = NbtCompound::new();
            root.insert(key, tag.clone());
            let mut bytes = Vec::new();
            root.write(&mut bytes);
            let borrowed = read_compound(&mut Cursor::new(bytes.as_slice()))
                .expect("light range NBT should be readable");
            let rules = CustomSpawnRules::from_nbt(&(&borrowed).into())
                .expect("vanilla interval form should decode");
            let range = if key == "block_light_limit" {
                rules.block_light_limit
            } else {
                rules.sky_light_limit
            };
            assert_eq!(range, expected);
        }
    }
}

#[test]
fn custom_spawner_light_ranges_default_malformed_but_reject_out_of_bounds() {
    for (tag, expected) in [
        (
            NbtTag::List(NbtList::Int(vec![7, 2])),
            Some(LightRange::DEFAULT),
        ),
        (
            NbtTag::List(NbtList::Int(vec![2])),
            Some(LightRange::DEFAULT),
        ),
        (
            NbtTag::Compound(NbtCompound::new()),
            Some(LightRange::DEFAULT),
        ),
        (NbtTag::Int(16), None),
        (NbtTag::List(NbtList::Int(vec![-1, 7])), None),
    ] {
        let mut root = NbtCompound::new();
        root.insert("block_light_limit", tag);
        let mut bytes = Vec::new();
        root.write(&mut bytes);
        let borrowed = read_compound(&mut Cursor::new(bytes.as_slice()))
            .expect("light range NBT should be readable");
        let rules = CustomSpawnRules::from_nbt(&(&borrowed).into());
        assert_eq!(rules.map(|rules| rules.block_light_limit), expected);
    }
}

#[test]
fn unsupported_spawn_data_delays_and_reselects_without_inserting() {
    init_vanilla_registry();
    init_entities();

    let mut root = NbtCompound::new();
    root.insert("Delay", 0_i16);
    root.insert("MinSpawnDelay", 10_i32);
    root.insert("MaxSpawnDelay", 10_i32);
    root.insert("SpawnCount", 1_i32);

    root.insert("SpawnData", spawn_data("minecraft:zombie").to_nbt());

    let mut potential = NbtCompound::new();
    potential.insert("data", spawn_data("minecraft:pig").to_nbt());
    potential.insert("weight", 1_i32);
    root.insert("SpawnPotentials", NbtList::Compound(vec![potential]));

    let spawner = load_spawner(&root);

    let world_fixture = fresh_test_world("spawner_skips_unsupported_entity");
    let world = &world_fixture.world;
    let player = TestPlayerBuilder::new(Arc::clone(world), "SpawnerPlayer", 1).build();
    assert!(world.add_player(player, ResetReason::InitialJoin));

    let mut reset_events = 0;
    let result = spawner.server_tick(world, BlockPos::ZERO, || {
        reset_events += 1;
    });
    assert_eq!(reset_events, 1);

    assert!(result.state_changed);
    assert!(result.next_spawn_data_changed);
    assert_eq!(spawner.spawn_delay(), 10);
    assert_eq!(
        spawner.get_or_create_next_spawn_data(),
        spawn_data("minecraft:pig")
    );
    assert!(
        !world.has_entity_in_aabb_matching(
            &WorldAabb::new(-4.0, -4.0, -4.0, 5.0, 5.0, 5.0),
            |entity| !entity.is_type::<Player>(),
        )
    );
}

#[test]
fn weighted_selection_skips_zero_weights_and_preserves_order() {
    let entries = [
        WeightedSpawnData {
            weight: 0,
            data: spawn_data("minecraft:pig"),
        },
        WeightedSpawnData {
            weight: 1,
            data: spawn_data("minecraft:zombie"),
        },
        WeightedSpawnData {
            weight: 3,
            data: spawn_data("minecraft:skeleton"),
        },
    ];

    for (random, expected) in [(0, "minecraft:zombie"), (1_u64 << 62, "minecraft:skeleton")] {
        assert_eq!(
            choose_weighted(&entries, &mut FixedRng(random)).map(|index| &entries[index].data),
            Some(&spawn_data(expected))
        );
    }
}

#[test]
fn nbt_round_trip_keeps_short_spawner_fields_and_spawn_data() {
    let root = parse_snbt_compound(
        r#"{
        Delay:37s, MinSpawnDelay:40, MaxSpawnDelay:120, SpawnCount:5s,
        MaxNearbyEntities:9, RequiredPlayerRange:20s, SpawnRange:6,
        SpawnData:{
            entity:{id:"minecraft:zombie"},
            custom_spawn_rules:{
                block_light_limit:{min_inclusive:2,max_inclusive:7},
                sky_light_limit:{min_inclusive:1,max_inclusive:5}
            },
            equipment:{loot_table:"minecraft:chests/simple_dungeon",slot_drop_chances:0.25f}
        },
        SpawnPotentials:[{data:{entity:{id:"minecraft:skeleton"}},weight:2}]
    }"#,
    )
    .expect("valid spawner fixture");
    let spawner = load_spawner(&root);
    let mut saved = NbtCompound::new();
    spawner.save(&mut saved);
    for (key, expected) in [
        ("Delay", 37),
        ("MinSpawnDelay", 40),
        ("MaxSpawnDelay", 120),
        ("SpawnCount", 5),
        ("MaxNearbyEntities", 9),
        ("RequiredPlayerRange", 20),
        ("SpawnRange", 6),
    ] {
        assert_eq!(saved.short(key), Some(expected), "{key}");
    }
    for key in ["SpawnData", "SpawnPotentials"] {
        assert_eq!(saved.get(key), root.get(key), "{key}");
    }
}

#[test]
fn update_tag_omits_spawn_potentials_for_client_sync() {
    init_vanilla_registry();
    let mut root = NbtCompound::new();
    root.insert("SpawnData", spawn_data("minecraft:zombie").to_nbt());
    root.insert(
        "SpawnPotentials",
        NbtList::Compound(vec![NbtCompound::new()]),
    );
    let mut bytes = Vec::new();
    root.write(&mut bytes);
    let borrowed =
        read_compound(&mut Cursor::new(bytes.as_slice())).expect("spawner NBT should be readable");

    let spawner = SpawnerBlockEntity::new(
        Weak::new(),
        BlockPos::ZERO,
        vanilla_blocks::SPAWNER.default_state(),
    );
    spawner.load_additional(&borrowed);
    let update_tag = spawner
        .get_update_tag()
        .expect("spawner should provide an update tag");

    assert!(update_tag.get("SpawnPotentials").is_none());
    assert!(update_tag.get("SpawnData").is_some());
}

#[test]
fn invalid_optional_spawn_data_fields_keep_the_entity() {
    let root = parse_snbt_compound(
        r#"{SpawnData:{
            entity:{id:"minecraft:zombie"},
            custom_spawn_rules:{block_light_limit:16},
            equipment:{loot_table:1}
        }}"#,
    )
    .expect("valid spawner fixture");
    let spawner = load_spawner(&root);

    assert_eq!(
        spawner.next_spawn_data(),
        Some(spawn_data("minecraft:zombie"))
    );
}

#[test]
fn load_keeps_active_spawn_data_when_new_data_does_not_decode() {
    let spawner = load_spawner(
        &parse_snbt_compound(r#"{SpawnData:{entity:{id:"minecraft:pig"}}}"#)
            .expect("valid spawner fixture"),
    );
    load_into(
        &spawner,
        &parse_snbt_compound("{SpawnData:{entity:1}}").expect("valid spawner fixture"),
    );

    assert_eq!(spawner.next_spawn_data(), Some(spawn_data("minecraft:pig")));
}

#[test]
fn set_entity_id_also_changes_the_shared_spawn_potential() {
    init_vanilla_registry();
    let spawner = load_spawner(
        &parse_snbt_compound(r#"{SpawnData:{entity:{id:"minecraft:pig"}}}"#)
            .expect("valid spawner fixture"),
    );
    spawner.set_entity_id(&vanilla_entities::ZOMBIE);

    assert_eq!(
        spawner.spawn_potentials()[0].data,
        spawn_data("minecraft:zombie")
    );
}

#[test]
fn set_entity_data_replaces_the_id_and_merges_the_rest() {
    init_vanilla_registry();
    let spawner = load_spawner(
        &parse_snbt_compound(
            r#"{SpawnData:{entity:{id:"minecraft:pig",CustomName:"Old",Health:5.0f,Tags:{a:1b}}}}"#,
        )
        .expect("valid spawner fixture"),
    );
    let entity_data = EntityData::new(
        &vanilla_entities::ZOMBIE,
        CustomData::try_from_compound(
            parse_snbt_compound(r#"{id:"minecraft:pig",CustomName:"Bob",NoAI:1b,Tags:{b:1b}}"#)
                .expect("valid entity data"),
        )
        .expect("valid custom data"),
    );
    spawner.set_entity_data(&entity_data);

    let entity = spawner
        .next_spawn_data()
        .expect("spawn data should be active")
        .entity_to_spawn;
    let expected = parse_snbt_compound(
        r#"{id:"minecraft:zombie",CustomName:"Bob",Health:5.0f,NoAI:1b,Tags:{a:1b,b:1b}}"#,
    )
    .expect("valid expected entity");
    // Merging reorders keys, so compare both ways instead of by insertion order.
    assert!(
        compare_nbt_compounds(&expected, &entity, false)
            && compare_nbt_compounds(&entity, &expected, false),
        "{entity:?}"
    );
}

#[test]
fn set_entity_id_normalizes_the_active_spawn_data() {
    init_vanilla_registry();
    let spawner = BaseSpawner::new();
    spawner.set_entity_id(&vanilla_entities::BLAZE);

    let mut saved = NbtCompound::new();
    spawner.save(&mut saved);
    assert_eq!(
        saved.compound("SpawnData"),
        Some(&spawn_data("minecraft:blaze").to_nbt())
    );
}

#[test]
fn delay_reset_events_preserve_repeated_resets_and_allow_state_reads() {
    init_vanilla_registry();
    init_entities();

    let spawner = BaseSpawner::new();
    spawner.set_config(BaseSpawnerConfig {
        min_spawn_delay: 0,
        max_spawn_delay: 0,
        spawn_count: 1,
        ..BaseSpawnerConfig::default()
    });
    spawner.set_spawn_delay(-1);

    let fixture = fresh_test_world("spawner_repeated_delay_reset_events");
    let world = &fixture.world;
    let player = TestPlayerBuilder::new(Arc::clone(world), "SpawnerPlayer", 1).build();
    assert!(world.add_player(player, ResetReason::InitialJoin));

    let mut observed_delays = Vec::new();
    spawner.server_tick(world, BlockPos::ZERO, || {
        observed_delays.push(spawner.spawn_delay());
    });

    assert_eq!(observed_delays, [0, 0]);
}
