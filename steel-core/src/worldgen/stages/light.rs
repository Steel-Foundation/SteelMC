use std::sync::Arc;

use steel_utils::SectionPos;

use super::leaf_distance::resolve_generated_leaf_distances;
use crate::chunk::{
    chunk_holder::ChunkHolder,
    chunk_holder_cache::ChunkHolderCache,
    chunk_pyramid::ChunkStep,
    light::{
        BlockLightChunkEdgeChecks, LightCacheLayout, LightCacheSetupRadius, LightChunkAccess,
        LightLayer, LightSectionRange, LightWorkset, NeighborLowestSkySources,
        SkyLightChunkEdgeChecks, propagate_block_light_chunk_with_caches,
        propagate_sky_light_chunk_with_caches,
    },
    status::ChunkStatus,
};
use crate::worldgen::generator::context::WorldGenContext;

pub(crate) fn initialize(
    _context: &WorldGenContext,
    _step: &ChunkStep,
    _cache: &Arc<ChunkHolderCache>,
    holder: &Arc<ChunkHolder>,
) {
    let Some(chunk) = holder.try_chunk(ChunkStatus::Features) else {
        panic!("Chunk not found at status Features");
    };

    chunk.initialize_light_sources();
}

pub(crate) fn generate(
    context: &WorldGenContext,
    _step: &ChunkStep,
    cache: &Arc<ChunkHolderCache>,
    holder: &Arc<ChunkHolder>,
) {
    let (sky_updates, block_updates) = run_light_stage(
        cache,
        holder.as_ref(),
        context.world().dimension_type.has_skylight,
    );
    publish_light_updates(context, LightLayer::Sky, sky_updates);
    publish_light_updates(context, LightLayer::Block, block_updates);
}

fn run_light_stage(
    cache: &ChunkHolderCache,
    holder: &ChunkHolder,
    has_skylight: bool,
) -> (Vec<SectionPos>, Vec<SectionPos>) {
    let center = holder.get_pos();
    assert!(
        holder.try_chunk(ChunkStatus::InitializeLight).is_some(),
        "Chunk not found at status InitializeLight"
    );

    let Ok(range) = LightSectionRange::from_world_height(holder.min_y(), holder.height()) else {
        panic!("invalid world height for light stage");
    };

    let layout = LightCacheLayout::new(center, range);
    let Ok(workset) = LightWorkset::setup_with_scopes(
        layout,
        LightCacheSetupRadius::Full,
        true,
        |pos| cache.try_get(pos.0.x, pos.0.y).cloned(),
        |cached_chunk, holder, _chunk| {
            if cached_chunk.chunk_pos == center {
                return LightChunkAccess::Sources;
            }

            match holder.published_status() {
                Some(status) if status >= ChunkStatus::Light => LightChunkAccess::Sources,
                Some(ChunkStatus::InitializeLight) => LightChunkAccess::Propagation,
                _ => LightChunkAccess::Unavailable,
            }
        },
    ) else {
        panic!("required light-stage chunk is missing");
    };

    resolve_generated_leaf_distances(&workset, holder);

    workset.with_chunk_read_cache(|chunk_cache| {
        let neighbor_sky_sources =
            has_skylight.then(|| NeighborLowestSkySources::capture(chunk_cache));
        chunk_cache.with_section_read_cache(|section_cache| {
            let sky_updates = if let Some(neighbor_sky_sources) = &neighbor_sky_sources {
                match propagate_sky_light_chunk_with_caches(
                    chunk_cache,
                    section_cache,
                    neighbor_sky_sources,
                    SkyLightChunkEdgeChecks::Skipped,
                ) {
                    Ok(result) => result.updated_sections,
                    Err(error) => panic!("sky light chunk propagation failed: {error:?}"),
                }
            } else {
                Vec::new()
            };
            let block_result = propagate_block_light_chunk_with_caches(
                chunk_cache,
                section_cache,
                BlockLightChunkEdgeChecks::Skipped,
            )
            .expect("block light chunk propagation failed");

            (sky_updates, block_result.updated_sections)
        })
    })
}

fn publish_light_updates(
    context: &WorldGenContext,
    layer: LightLayer,
    updated_sections: Vec<SectionPos>,
) {
    if updated_sections.is_empty() {
        return;
    }

    let world = context.world();
    for section_pos in updated_sections {
        world.chunk_map.light_changed(layer, section_pos);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Weak};

    use steel_registry::{
        blocks::{block_state_ext::BlockStateExt as _, properties::BlockStateProperties},
        init_vanilla_registry, vanilla_blocks, vanilla_fluids,
    };
    use steel_utils::{BlockPos, ChunkPos, types::UpdateFlags};

    use super::*;
    use crate::behavior::init_behaviors;
    use crate::chunk::{
        Chunk,
        chunk_ticket_manager::ChunkTicketLevel,
        section::{ChunkSection, Sections},
        status::ChunkStatus,
    };
    use crate::world::tick_scheduler::TickPriority;

    fn init_tests() {
        init_vanilla_registry();
        init_behaviors();
    }

    fn holder_with_section(
        pos: ChunkPos,
        status: ChunkStatus,
        section: ChunkSection,
    ) -> Arc<ChunkHolder> {
        let sections = Sections::from_owned(vec![section].into_boxed_slice());
        let proto = Chunk::new(sections, pos, 0, 16, Weak::new());
        proto.initialize_light_sources();
        let holder = Arc::new(ChunkHolder::new(
            pos,
            ChunkTicketLevel::FULL_CHUNK,
            Some(ChunkTicketLevel::FULL_CHUNK),
            0,
            16,
        ));
        holder.insert_chunk(proto, status);
        holder
    }

    fn empty_holder(pos: ChunkPos, status: ChunkStatus) -> Arc<ChunkHolder> {
        holder_with_section(pos, status, ChunkSection::new_empty())
    }

    fn cache_with_center(
        center_pos: ChunkPos,
        center_holder: &Arc<ChunkHolder>,
        neighbor_status: ChunkStatus,
    ) -> ChunkHolderCache {
        let center_holder = Arc::clone(center_holder);
        ChunkHolderCache::create(center_pos.0.x, center_pos.0.y, 2, move |x, z| {
            let pos = ChunkPos::new(x, z);
            if pos == center_pos {
                return Arc::clone(&center_holder);
            }

            empty_holder(pos, neighbor_status)
        })
    }

    fn light_value(holder: &ChunkHolder, layer: LightLayer, pos: BlockPos) -> u8 {
        let Some(chunk) = holder.try_chunk(ChunkStatus::Empty) else {
            panic!("test chunk should be available");
        };
        chunk.light().get_light_value(layer, pos)
    }

    fn schedule_proto_ticks(holder: &ChunkHolder, leaf_pos: BlockPos, other_pos: BlockPos) {
        let Some(chunk) = holder.try_chunk(ChunkStatus::Empty) else {
            panic!("test chunk should be available");
        };
        chunk.schedule_block_tick(leaf_pos, &vanilla_blocks::OAK_LEAVES, TickPriority::Normal);
        chunk.schedule_block_tick(other_pos, &vanilla_blocks::STONE, TickPriority::Low);
        chunk.schedule_fluid_tick(leaf_pos, &vanilla_fluids::WATER, TickPriority::Normal);
    }

    fn block_state(holder: &ChunkHolder, pos: BlockPos) -> steel_utils::BlockStateId {
        let Some(chunk) = holder.try_chunk(ChunkStatus::Empty) else {
            panic!("test chunk should be available");
        };
        chunk.get_block_state(pos)
    }

    #[test]
    fn light_stage_generates_center_sky_and_block_light() {
        init_tests();
        let center_pos = ChunkPos::new(0, 0);
        let source_pos = BlockPos::new(1, 1, 1);
        let mut section = ChunkSection::new_empty();
        section.set_block_state(1, 1, 1, vanilla_blocks::LIGHT.default_state());
        let center_holder = holder_with_section(center_pos, ChunkStatus::InitializeLight, section);
        let cache = cache_with_center(center_pos, &center_holder, ChunkStatus::Light);

        let (sky_updates, block_updates) = run_light_stage(&cache, &center_holder, true);

        assert!(sky_updates.contains(&SectionPos::new(0, 0, 0)));
        assert!(block_updates.contains(&SectionPos::new(0, 0, 0)));
        assert_eq!(light_value(&center_holder, LightLayer::Sky, source_pos), 15);
        assert_eq!(
            light_value(&center_holder, LightLayer::Block, source_pos),
            15
        );
        assert_eq!(
            light_value(&center_holder, LightLayer::Block, BlockPos::new(2, 1, 1)),
            14
        );
    }

    #[test]
    fn light_stage_skips_sky_when_dimension_has_no_skylight() {
        init_tests();
        let center_pos = ChunkPos::new(0, 0);
        let source_pos = BlockPos::new(1, 1, 1);
        let mut section = ChunkSection::new_empty();
        section.set_block_state(1, 1, 1, vanilla_blocks::LIGHT.default_state());
        let center_holder = holder_with_section(center_pos, ChunkStatus::InitializeLight, section);
        let cache = cache_with_center(center_pos, &center_holder, ChunkStatus::Light);

        let (sky_updates, block_updates) = run_light_stage(&cache, &center_holder, false);

        assert_eq!(sky_updates.len(), 0);
        assert!(block_updates.contains(&SectionPos::new(0, 0, 0)));
        assert_eq!(
            light_value(&center_holder, LightLayer::Block, source_pos),
            15
        );
    }

    #[test]
    fn generated_light_resolves_leaf_distances_and_preserves_other_ticks() {
        init_tests();
        let center_pos = ChunkPos::new(0, 0);
        let east_pos = ChunkPos::new(1, 0);
        let center_leaf_pos = BlockPos::new(15, 8, 8);
        let east_leaf_pos = BlockPos::new(16, 8, 8);
        let other_tick_pos = BlockPos::new(1, 1, 1);
        let distance_seven = vanilla_blocks::OAK_LEAVES
            .default_state()
            .set_value(&BlockStateProperties::DISTANCE, 7);

        let mut center_section = ChunkSection::new_empty();
        center_section.set_block_state(15, 8, 8, distance_seven);
        let center_holder =
            holder_with_section(center_pos, ChunkStatus::InitializeLight, center_section);
        schedule_proto_ticks(&center_holder, center_leaf_pos, other_tick_pos);

        let mut east_section = ChunkSection::new_empty();
        east_section.set_block_state(0, 8, 8, distance_seven);
        east_section.set_block_state(1, 8, 8, vanilla_blocks::OAK_LOG.default_state());
        let east_holder = holder_with_section(east_pos, ChunkStatus::Light, east_section);

        let cache_center = Arc::clone(&center_holder);
        let cache_east = Arc::clone(&east_holder);
        let cache = ChunkHolderCache::create(center_pos.0.x, center_pos.0.y, 2, move |x, z| {
            let pos = ChunkPos::new(x, z);
            if pos == center_pos {
                Arc::clone(&cache_center)
            } else if pos == east_pos {
                Arc::clone(&cache_east)
            } else {
                empty_holder(pos, ChunkStatus::Light)
            }
        });

        let _ = run_light_stage(&cache, &center_holder, false);

        assert_eq!(
            block_state(&center_holder, center_leaf_pos)
                .try_get_value(&BlockStateProperties::DISTANCE),
            Some(2)
        );
        assert_eq!(
            block_state(&east_holder, east_leaf_pos).try_get_value(&BlockStateProperties::DISTANCE),
            Some(7),
            "the center light task must not mutate a neighboring proto chunk"
        );

        let Some(chunk) = center_holder.try_chunk(ChunkStatus::Empty) else {
            panic!("test chunk should be available");
        };
        let Some(block_ticks) = chunk.scheduled_ticks.pending_block_snapshot() else {
            panic!("proto chunk scheduled ticks should remain pending");
        };
        assert_eq!(block_ticks.len(), 1);
        assert_eq!(block_ticks[0].pos, other_tick_pos);
        let Some(fluid_ticks) = chunk.scheduled_ticks.pending_fluid_snapshot() else {
            panic!("proto chunk scheduled ticks should remain pending");
        };
        assert_eq!(fluid_ticks.len(), 1);
        assert!(!chunk.sections.sections[0].read().is_randomly_ticking());
    }

    #[test]
    fn light_stage_does_not_deadlock_with_concurrent_neighbor_sky_source_and_section_writes() {
        use std::sync::{
            Barrier,
            atomic::{AtomicBool, Ordering},
        };
        use std::thread;

        init_tests();
        let center_pos = ChunkPos::new(0, 0);
        let east_pos = ChunkPos::new(1, 0);
        let stone = vanilla_blocks::STONE.default_state();
        let air = vanilla_blocks::AIR.default_state();

        let mut east_section = ChunkSection::new_empty();
        east_section.set_block_state(0, 8, 8, stone);
        east_section.set_block_state(1, 8, 8, vanilla_blocks::DIRT.default_state());
        let east_holder = holder_with_section(east_pos, ChunkStatus::InitializeLight, east_section);
        let center_holder = empty_holder(center_pos, ChunkStatus::InitializeLight);

        let cache = ChunkHolderCache::create(center_pos.0.x, center_pos.0.y, 2, |x, z| {
            let pos = ChunkPos::new(x, z);
            if pos == center_pos {
                Arc::clone(&center_holder)
            } else if pos == east_pos {
                Arc::clone(&east_holder)
            } else {
                empty_holder(pos, ChunkStatus::InitializeLight)
            }
        });

        let stop = Arc::new(AtomicBool::new(false));
        let start = Arc::new(Barrier::new(3));
        let east_for_sky = Arc::clone(&east_holder);
        let east_for_writer = Arc::clone(&east_holder);
        let stop_sky = Arc::clone(&stop);
        let stop_writer = Arc::clone(&stop);
        let start_sky = Arc::clone(&start);
        let start_writer = Arc::clone(&start);

        let sky_updater = thread::spawn(move || {
            let chunk = east_for_sky
                .try_chunk(ChunkStatus::InitializeLight)
                .expect("neighbor chunk should be present");
            let pos = BlockPos::new(16, 12, 8);
            start_sky.wait();
            let mut toggle = false;
            while !stop_sky.load(Ordering::Relaxed) {
                let state = if toggle { stone } else { air };
                let _ = chunk.set_block_state_for_generation(
                    ChunkStatus::Features,
                    pos,
                    state,
                    UpdateFlags::UPDATE_NONE,
                );
                toggle = !toggle;
            }
        });

        let section_writer = thread::spawn(move || {
            let chunk = east_for_writer
                .try_chunk(ChunkStatus::InitializeLight)
                .expect("neighbor chunk should be present");
            start_writer.wait();
            let mut toggle = false;
            while !stop_writer.load(Ordering::Relaxed) {
                let state = if toggle { stone } else { air };
                chunk.sections.sections[0]
                    .write()
                    .set_block_state(2, 8, 8, state);
                toggle = !toggle;
            }
        });

        start.wait();
        for _ in 0..256 {
            let _ = run_light_stage(&cache, &center_holder, true);
        }

        stop.store(true, Ordering::Relaxed);
        sky_updater.join().expect("sky updater thread should exit");
        section_writer
            .join()
            .expect("section writer thread should exit");
    }
}
