use std::collections::BTreeMap;

use super::*;
use crate::{chunk::Chunk, maps::structures::MapStructureSearch};

struct SearchResult {
    target: BlockPos,
    claims: BTreeMap<(i32, i32, String), i32>,
    elapsed: Duration,
}

/// Referenced structure starts of a chunk, in memory or saved.
fn claims_at(world: &Arc<World>, pos: ChunkPos) -> Vec<((i32, i32, String), i32)> {
    let read = |chunk: &Chunk| {
        chunk
            .structure_starts()
            .iter()
            .filter(|(_, start)| start.references != 0)
            .map(|(key, start)| ((pos.0.x, pos.0.y, key.to_string()), start.references))
            .collect::<Vec<_>>()
    };
    let map = &world.chunk_map;
    for chunks in [&map.chunks, &map.unloading_chunks] {
        let holder = chunks.read_sync(&pos, |_, holder| Arc::clone(holder));
        if let Some(chunk) = holder
            .as_ref()
            .and_then(|holder| holder.try_chunk(ChunkStatus::StructureStarts))
        {
            return read(chunk);
        }
    }
    let saved = map.storage.acquire_chunk_sync(pos).expect("open region");
    let claims = saved.then(|| {
        let loaded = map
            .storage
            .load_chunk_sync(
                pos,
                world.get_min_y(),
                world.get_height(),
                Arc::downgrade(world),
            )
            .expect("load saved chunk")
            .expect("saved chunk");
        read(&loaded.chunk)
    });
    map.storage.release_chunk_sync(pos).expect("release region");
    claims.unwrap_or_default()
}

fn run_search(fixture: &VanillaFixture, ahead: bool) -> SearchResult {
    let test = MapWorld::new(fixture.seed, 2);
    let empty = fixture
        .overworld
        .chunks
        .iter()
        .find(|chunk| chunk.starts.is_empty())
        .expect("extracted empty candidate forces a search beyond radius zero");
    let origin = BlockPos::new(empty.x * 16 + 8, test.world.sea_level, empty.z * 16 + 8);
    let runtime = Arc::clone(&test.runtime);
    let result = runtime.block_on(async {
        let plan = test
            .world
            .plan_map_structure_search(&[&vanilla_structures::STRUCTURE_BURIED_TREASURE])
            .expect("treasure placement");

        let search = MapStructureSearch::new(&test.world, plan, origin, true, None);

        let limit = if ahead {
            test.world.chunk_map.max_running_generation_tasks()
        } else {
            1
        };
        let start = Instant::now();
        let target = test
            .drive(search.find(50, limit))
            .await
            .expect("structure search")
            .expect("nearby treasure");
        let elapsed = start.elapsed();
        assert_ne!(
            ChunkPos::from_block_pos(target),
            ChunkPos::new(empty.x, empty.z)
        );
        test.stop_generation().await;
        // Candidates are searched ring by ring, so none lies farther out than the target.
        let target_chunk = ChunkPos::from_block_pos(target);
        let radius = (target_chunk.0.x - empty.x)
            .abs()
            .max((target_chunk.0.y - empty.z).abs());
        let mut claims = BTreeMap::new();
        for x in empty.x - radius..=empty.x + radius {
            for z in empty.z - radius..=empty.z + radius {
                claims.extend(claims_at(&test.world, ChunkPos::new(x, z)));
            }
        }
        SearchResult {
            target,
            claims,
            elapsed,
        }
    });
    let root = test.root.clone();
    drop(test);
    fs::remove_dir_all(root).expect("remove search world");
    result
}

#[test]
#[expect(
    clippy::print_stdout,
    reason = "reports real-generation comparison timings under --nocapture"
)]
fn lookahead_preserves_sequential_target_and_reference_claims() {
    thread::Builder::new()
        .stack_size(DEBUG_STACK_SIZE)
        .spawn(|| {
            let fixture: VanillaFixture =
                serde_json::from_str(include_str!("../../../test_assets/structure_starts.json"))
                    .expect("extracted vanilla structures");
            let sequential = run_search(&fixture, false);
            let ahead = run_search(&fixture, true);
            assert_eq!(ahead.target, sequential.target);
            assert_eq!(ahead.claims, sequential.claims);
            assert_eq!(
                ahead.claims.len(),
                1,
                "speculation must not claim unused starts"
            );
            assert_eq!(ahead.claims.values().next(), Some(&1));
            println!(
                "[map-lookahead] sequential: {:?}; lookahead: {:?}; target: {:?}",
                sequential.elapsed, ahead.elapsed, ahead.target
            );
        })
        .expect("search comparison thread")
        .join()
        .expect("search comparison");
}
