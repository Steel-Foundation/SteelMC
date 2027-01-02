use super::*;

#[test]
fn initialized_chunk_restores_incoming_light_before_activating_sources() {
    init_globals();
    let mut incoming = ChunkLightData::for_valid_world_height(0, 16);
    let mut block = LightSectionData::homogeneous(0);
    block.set(4, 5, 0, 7);
    *incoming
        .block
        .section_mut(0)
        .expect("real section in range") = LightSection::visible(block);
    *incoming.sky.section_mut(1).expect("top section in range") =
        LightSection::visible(LightSectionData::homogeneous(14));

    let pos = ChunkPos::new(0, 0);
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
        ChunkStorage::light_to_persistent(&incoming),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        pos,
    );
    let loaded = ChunkStorage::persistent_to_chunk(
        &persistent,
        pos,
        ChunkStatus::InitializeLight,
        0,
        16,
        Weak::new(),
    );

    assert_eq!(loaded.status, ChunkStatus::InitializeLight);
    let light = loaded.chunk.light.read();
    assert_eq!(light.block.get_light_value(BlockPos::new(4, 5, 0)), 7);
    assert_eq!(visible_homogeneous_value(light.sky.section(1)), Some(14));
    assert!(matches!(light.sky.section(0), Some(LightSection::Missing)));
}

#[test]
fn loaded_sky_light_fills_missing_sections_below_loaded_data_with_zero() {
    let persistent = PersistentLightData {
        block: Vec::new(),
        sky: vec![PersistentLightSection::VisibleHomogeneous {
            section_index: 2,
            value: 15,
        }],
    };

    let light = ChunkStorage::persistent_to_light(&persistent, 0, 16, ChunkStatus::Light);

    assert_eq!(visible_homogeneous_value(light.sky.section(1)), Some(15));
    assert_eq!(visible_homogeneous_value(light.sky.section(0)), Some(0));
    assert_eq!(visible_homogeneous_value(light.sky.section(-1)), Some(0));
}

#[test]
fn chunk_light_persistence_canonicalizes_visible_and_internal_sections() {
    let mut light = ChunkLightData::for_valid_world_height(0, 16);
    let mut block_data = LightSectionData::homogeneous(0);
    block_data.set(1, 2, 3, 12);
    *light.block.section_mut(0).expect("real section in range") = LightSection::visible(block_data);
    *light.sky.section_mut(-1).expect("bottom section in range") =
        LightSection::internal(LightSectionData::homogeneous(7));
    *light.sky.section_mut(0).expect("real section in range") =
        LightSection::visible(LightSectionData::homogeneous(0));
    *light.sky.section_mut(1).expect("top section in range") =
        LightSection::internal(LightSectionData::homogeneous(0));

    let persistent = ChunkStorage::light_to_persistent(&light);

    assert_eq!(persistent.block.len(), 1);
    match &persistent.block[0] {
        PersistentLightSection::VisiblePacked {
            section_index,
            data,
        } => {
            assert_eq!(*section_index, 1);
            assert_eq!(data.len(), DATA_LAYER_SIZE);
            assert_eq!(data[280], 0xC0);
        }
        _ => panic!("block light should persist packed data"),
    }

    assert_eq!(persistent.sky.len(), 2);
    assert!(matches!(
        persistent.sky[0],
        PersistentLightSection::InternalHomogeneous {
            section_index: 0,
            value: 7,
        }
    ));
    assert!(matches!(
        persistent.sky[1],
        PersistentLightSection::VisibleHomogeneous {
            section_index: 1,
            value: 0,
        }
    ));
}

#[test]
fn persistent_chunk_loads_chunk_owned_light_into_full_chunk() {
    init_globals();
    let mut light = ChunkLightData::for_valid_world_height(0, 16);
    *light.block.section_mut(0).expect("real section in range") =
        LightSection::visible(LightSectionData::homogeneous(12));
    let persistent_light = ChunkStorage::light_to_persistent(&light);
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
        persistent_light,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        ChunkPos::new(0, 0),
    );

    let loaded = ChunkStorage::persistent_to_chunk(
        &persistent,
        ChunkPos::new(0, 0),
        ChunkStatus::Full,
        0,
        16,
        Weak::new(),
    );

    let chunk = loaded.chunk;
    let light = chunk.light.read();
    assert_eq!(visible_homogeneous_value(light.block.section(0)), Some(12));
    assert_eq!(light.block.section_empty(0), Some(true));
}
