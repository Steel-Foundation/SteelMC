use glam::IVec3;

use steel_registry::RegistryEntry as _;
use steel_registry::vanilla_biomes;

use super::*;
use crate::chunk::paletted_container::BiomePaletteBuilder;

#[test]
#[should_panic(expected = "a chunk persisted as Full must have its Full runtime state initialized")]
fn chunk_save_rejects_full_status_for_proto_data() {
    init_vanilla_registry();

    let chunk = Chunk::new(
        single_empty_section(),
        ChunkPos::new(0, 0),
        0,
        16,
        Weak::new(),
    );
    let _ = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Full, &[], true);
}

#[test]
fn chunk_save_abandons_a_proto_status_snapshot_of_a_promoted_chunk() {
    init_vanilla_registry();

    let chunk = Chunk::new(
        single_empty_section(),
        ChunkPos::new(0, 0),
        0,
        16,
        Weak::new(),
    );
    let _ = chunk.promote_to_full();

    assert!(
        ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Biomes, &[], true).is_none(),
        "a proto-status snapshot of a promoted chunk must be abandoned"
    );
}

#[test]
fn unknown_referenced_block_state_is_corruption_instead_of_air_recovery() {
    init_vanilla_registry();

    let pos = ChunkPos::new(0, 0);
    let chunk = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let Some(mut prepared) =
        ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Empty, &[], true)
    else {
        panic!("forced chunk save should produce a payload");
    };
    let Some(block_state) = prepared.persistent.block_states.first_mut() else {
        panic!("an empty section should still persist its air state");
    };
    block_state.name = Identifier::new_static("steel_test", "missing_block");

    let Err(error) = ChunkStorage::try_persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Empty,
        0,
        16,
        Weak::new(),
    ) else {
        panic!("unknown referenced block state must reject the complete payload");
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn unknown_referenced_biome_is_corruption_instead_of_plains_recovery() {
    init_vanilla_registry();

    let pos = ChunkPos::new(0, 0);
    let chunk = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let Some(mut prepared) =
        ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Empty, &[], true)
    else {
        panic!("forced chunk save should produce a payload");
    };
    let Some(biome) = prepared.persistent.biomes.first_mut() else {
        panic!("an empty section should still persist its biome");
    };
    *biome = Identifier::new_static("steel_test", "missing_biome");

    let Err(error) = ChunkStorage::try_persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Empty,
        0,
        16,
        Weak::new(),
    ) else {
        panic!("unknown referenced biome must reject the complete payload");
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}

#[test]
fn proto_heightmap_save_preserves_existing_maps_and_load_primes_missing_maps() {
    init_vanilla_registry();

    let pos = ChunkPos::new(3, -4);
    let proto = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    proto.heightmaps.write().prime_from_sections(
        &[HeightmapType::WorldSurfaceWg],
        0,
        16,
        &proto.sections.sections,
    );
    let chunk = proto;

    let Some(prepared) = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Biomes, &[], false)
    else {
        panic!("dirty proto chunk should prepare for saving");
    };
    assert_eq!(prepared.persistent.heightmaps.len(), 1);
    assert_eq!(
        prepared.persistent.heightmaps[0].heightmap_type,
        HeightmapType::WorldSurfaceWg.persistence_id()
    );

    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Biomes,
        0,
        16,
        Weak::new(),
    );
    let loaded = loaded.chunk;
    let heightmaps = loaded.heightmaps.read();
    assert!(heightmaps.get(HeightmapType::WorldSurfaceWg).is_some());
    assert!(heightmaps.get(HeightmapType::OceanFloorWg).is_some());
}

#[test]
fn terrain_heightmap_save_excludes_stale_worldgen_maps() {
    init_vanilla_registry();

    let proto = Chunk::new(
        single_empty_section(),
        ChunkPos::new(3, -4),
        0,
        16,
        Weak::new(),
    );
    {
        let mut heightmaps = proto.heightmaps.write();
        heightmaps.replace(Heightmap::new(HeightmapType::WorldSurfaceWg, 0, 16));
        heightmaps.replace(Heightmap::new(HeightmapType::WorldSurface, 0, 16));
    }
    let chunk = proto;

    let Some(prepared) = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Terrain, &[], false)
    else {
        panic!("dirty proto chunk should prepare for saving");
    };
    assert_eq!(prepared.persistent.heightmaps.len(), 1);
    assert_eq!(
        prepared.persistent.heightmaps[0].heightmap_type,
        HeightmapType::WorldSurface.persistence_id()
    );
}

#[tokio::test]
async fn ram_only_storage_restores_the_status_bundled_with_the_prepared_save() {
    init_vanilla_registry();

    let pos = ChunkPos::new(3, -4);
    let proto = Chunk::new(single_empty_section(), pos, 0, 16, Weak::new());
    let chunk = proto;
    let Some(prepared) = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Terrain, &[], false)
    else {
        panic!("dirty proto chunk should prepare for saving");
    };

    let storage = RamOnlyStorage::empty_world();
    let Ok(true) = storage.save_chunk_data(prepared).await else {
        panic!("prepared chunk should save to RAM storage");
    };
    let Ok(Some(loaded)) = storage.load_chunk(pos, 0, 16, Weak::new()).await else {
        panic!("saved chunk should load from RAM storage");
    };

    assert_eq!(loaded.status, ChunkStatus::Terrain);
}

#[test]
fn proto_postprocessing_roundtrips_through_persistent_chunk() {
    init_vanilla_registry();

    let pos = ChunkPos::new(-2, 1);
    let marked = BlockPos::new(-17, -63, 31);
    let proto = Chunk::new(single_empty_section(), pos, -64, 16, Weak::new());
    proto.mark_pos_for_postprocessing(marked);
    let packed = Chunk::pack_postprocessing_offset(marked);
    let chunk = proto;

    let Some(prepared) = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Terrain, &[], false)
    else {
        panic!("dirty proto chunk should prepare for saving");
    };

    assert_eq!(prepared.persistent.postprocessing, vec![vec![packed]]);

    let loaded = ChunkStorage::persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Terrain,
        -64,
        16,
        Weak::new(),
    );
    let loaded_proto = loaded.chunk;

    assert_eq!(loaded_proto.postprocessing.lock()[0], vec![packed]);
}

#[test]
fn full_chunk_postprocessing_roundtrips_through_persistent_chunk() {
    init_globals();

    let pos = ChunkPos::new(-2, 1);
    let marked = BlockPos::new(-17, -63, 31);
    let packed = Chunk::pack_postprocessing_offset(marked);
    let persistent = ChunkStorage::to_persistent(
        &single_empty_section(),
        None,
        &[],
        &[],
        &[],
        0,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        PersistentLightData::default(),
        vec![vec![packed]],
        Vec::new(),
        Vec::new(),
        pos,
    );

    let loaded = ChunkStorage::persistent_to_chunk(
        &persistent,
        pos,
        ChunkStatus::Full,
        -64,
        16,
        Weak::new(),
    );
    let chunk = loaded.chunk;
    let loaded_full = FullChunkRef::from_full_context(&chunk);
    assert_eq!(
        loaded_full.postprocessing_for_serialization(),
        vec![vec![packed]]
    );

    chunk.mark_dirty();
    let Some(prepared) = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Full, &[], false)
    else {
        panic!("dirty full chunk should prepare for saving");
    };

    assert_eq!(prepared.persistent.postprocessing, vec![vec![packed]]);
}

#[test]
fn saves_one_biome_from_a_preallocated_palette() {
    init_vanilla_registry();
    let plains = vanilla_biomes::PLAINS.id() as u16;
    let mut palette = BiomePaletteBuilder::new(plains);
    let index = palette.index_for_blocks(plains, BiomePalette::VOLUME as u16);
    let biomes = palette.finish(
        &[[[index; BiomePalette::SIZE]; BiomePalette::SIZE]; BiomePalette::SIZE],
        2,
    );

    let mut builder = ChunkBuilder::new(&REGISTRY);
    let expected = builder.ensure_biome(plains);
    assert!(matches!(
        ChunkStorage::biomes_to_persistent(&biomes, &mut builder),
        PersistentBiomeData::Homogeneous { biome } if biome == expected,
    ));
}

#[test]
fn heterogeneous_biome_section_roundtrips_through_persistent_chunk() {
    init_vanilla_registry();

    let pos = ChunkPos::new(0, 0);
    let mut section = ChunkSection::new_empty();
    let desert = vanilla_biomes::DESERT.id() as u16;
    // Change both ends of the biome cube while leaving the other cells at
    // their default biome. Saving and loading this heterogeneous section checks
    // the packed length and preserves the biome values across the whole cube.
    section.biomes.set(0, 0, 0, desert);
    section.biomes.set(15, 15, 15, desert);
    let chunk = Chunk::new(
        Sections::from_owned(vec![section].into_boxed_slice()),
        pos,
        0,
        16,
        Weak::new(),
    );

    let biomes = |chunk: &Chunk| chunk.sections.sections[0].read().biomes.collect_values();
    let expected = biomes(&chunk);
    let plains = vanilla_biomes::PLAINS.id() as u16;
    let mut noise_biome_cube = Box::new([[[plains; 4]; 4]; 4]);

    noise_biome_cube[3][2][1] = desert;
    let noise_biome_section = NoiseBiomePalette::from_cube(noise_biome_cube);
    chunk.set_noise_biomes(Some(NoiseBiomeChunk::new(
        0,
        vec![noise_biome_section].into_boxed_slice(),
    )));

    let Some(prepared) = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Empty, &[], true)
    else {
        panic!("forced chunk save should produce a payload");
    };
    let Some(section) = prepared.persistent.sections.first() else {
        panic!("a saved chunk keeps every section");
    };
    let persistent_biomes = match section {
        PersistentSection::Homogeneous { biomes, .. }
        | PersistentSection::Heterogeneous { biomes, .. } => biomes,
    };
    assert!(matches!(
        persistent_biomes,
        PersistentBiomeData::Heterogeneous { .. }
    ));

    let loaded = ChunkStorage::try_persistent_to_chunk(
        &prepared.persistent,
        pos,
        ChunkStatus::Empty,
        0,
        16,
        Weak::new(),
    );
    let loaded = loaded.expect("heterogeneous biome data must keep its exact packed entry count");
    assert_eq!(biomes(&loaded.chunk), expected);
    let noise_biomes = loaded
        .chunk
        .noise_biomes()
        .expect("noise biomes are saved until features generate");
    assert_eq!(noise_biomes.get(IVec3::new(1, 3, 2)), desert);
    assert_eq!(noise_biomes.get(IVec3::new(1, 2, 2)), plains);
}

/// Saving a section whose palette lost a block panics instead of writing another block in its
/// place.
#[test]
#[should_panic(expected = "is missing from its palette")]
fn chunk_save_refuses_a_section_palette_that_lost_a_block() {
    init_vanilla_registry();

    let pos = ChunkPos::new(0, 0);
    let stone = vanilla_blocks::STONE.default_state();
    let sand = vanilla_blocks::SAND.default_state();
    let mut cube = Box::new([[[BlockStateId::default(); 16]; 16]; 16]);
    cube[0][0][1] = stone;
    let mut states = PalettedContainer::from_cube(cube);
    states.set_without_palette_for_test(0, 0, 0, sand);
    let mut section = ChunkSection::new_with_biomes(
        states,
        PalettedContainer::Homogeneous(vanilla_biomes::PLAINS.id() as u16),
    );
    section.recalculate_counts();
    let sections = Sections::from_owned(vec![section].into_boxed_slice());
    let chunk = Chunk::new(sections, pos, 0, 16, Weak::new());

    let _ = ChunkStorage::prepare_chunk_save(&chunk, ChunkStatus::Empty, &[], true);
}
