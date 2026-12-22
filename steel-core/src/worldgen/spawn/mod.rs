//! original mob spawning during the chunk Spawn stage.

mod creature;
pub(crate) mod finalize;
#[cfg(feature = "benchmark-support")]
pub mod fixture;
mod placement;
pub(crate) mod rules;
#[cfg(test)]
mod tests;

use glam::DVec3;

use steel_math::DEGREE_360;
use steel_registry::biome::BiomeRef;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::environment_attribute::BiomeSource;
use steel_registry::{REGISTRY, RegistryExt, vanilla_environment_attributes};
use steel_utils::random::{Random, legacy_random::LegacyRandom};
use steel_utils::{BlockPos, SectionPos};

pub(crate) use self::creature::{SpawnCount, WorldgenCreature, WorldgenCreatureSpawn};
use self::finalize::{SpawnContext, SpawnData, SpawnState};
use self::placement::Attempt;
pub(crate) use self::placement::Placement;
use crate::entity::prelude::*;
use crate::entity::{ENTITIES, Entity, EntityBase, SharedEntity};
use crate::world::World;
use crate::worldgen::generator::vanilla::fuzzed_biome_at_block;
use crate::worldgen::region::WorldGenRegion;

const ATTEMPTS_PER_MOB: usize = 4;
const RANDOM_WALK_BOUND: i32 = 5;

#[derive(Clone, Copy)]
pub(crate) struct SpawnSite {
    pub entity_type: EntityTypeRef,
    pub pos: BlockPos,
}

pub(super) fn spawn_original_mobs(
    region: &mut WorldGenRegion<'_>,
    world: &World,
    world_seed: i64,
    biome_zoom_seed: i64,
) {
    let center = region.center();
    let size = SectionPos::section_to_block_coord(1, 0);
    let origin_x = center.0.x * size;
    let origin_z = center.0.y * size;
    let mut random = LegacyRandom::for_chunk_generation(world_seed, origin_x, origin_z);

    let source = BlockPos::new(origin_x, region.max_y_exclusive() - 1, origin_z);
    let biome = biome_at(region, biome_zoom_seed, source);
    let list = ENTITIES.worldgen_creature_spawns(biome);
    if list.last().is_none_or(|entry| entry.cumulative_weight == 0) {
        return;
    }

    let probability = creature_spawn_probability(world, region, biome_zoom_seed, source);
    while random.next_f32() < probability {
        let Some(entry) = WorldgenCreatureSpawn::select(list, &mut random) else {
            continue;
        };

        generate_group(region, world, biome_zoom_seed, entry, &mut random);
    }
}

// Keep group setup off chunks that never select one.
#[inline(never)]
fn generate_group(
    region: &mut WorldGenRegion<'_>,
    world: &World,
    biome_zoom_seed: i64,
    entry: &WorldgenCreatureSpawn,
    random: &mut LegacyRandom,
) {
    let placement = &entry.creature.placement;
    let entity_type = placement.entity_type;
    let center = region.center();
    let chunk_width = SectionPos::section_to_block_coord(1, 0);
    let origin_x = center.0.x * chunk_width;
    let origin_z = center.0.y * chunk_width;
    let count = entry.count.sample(random);
    let mut x = origin_x + random.next_i32_bounded(chunk_width);
    let mut z = origin_z + random.next_i32_bounded(chunk_width);
    let (start_x, start_z) = (x, z);
    let factory = entry.creature.factory;
    (entry.creature.spawn_group)(&mut |group| {
        for _ in 0..count {
            for _ in 0..ATTEMPTS_PER_MOB {
                let success = match placement.try_position(region, world, x, z) {
                    Attempt::WalkWithoutCandidate => false,
                    Attempt::RetryAtSamePosition => continue,
                    Attempt::Candidate {
                        position,
                        can_finalize,
                    } => {
                        let yaw = spawn_yaw(random);
                        if can_finalize {
                            let site = SpawnSite {
                                entity_type,
                                pos: BlockPos::from(position),
                            };

                            let state = group.finalize(SpawnContext {
                                site,
                                biome: biome_at(region, biome_zoom_seed, site.pos),
                                random: region.random_mut(),
                            });

                            let id = ENTITIES.reserve_id(entity_type).first();
                            let entity = factory(entity_type, id, position, region.weak_world());
                            add_spawn(region, &state, entity, position, yaw);
                        }

                        can_finalize
                    }
                };

                x += random_walk(random);
                z += random_walk(random);

                while x - origin_x < 0
                    || x - origin_x >= chunk_width
                    || z - origin_z < 0
                    || z - origin_z >= chunk_width
                {
                    x = start_x + random_walk(random);
                    z = start_z + random_walk(random);
                }

                if success {
                    break;
                }
            }
        }
    });
}

fn add_spawn(
    region: &WorldGenRegion<'_>,
    state: &SpawnState<'_>,
    entity: SharedEntity,
    position: DVec3,
    yaw: f32,
) {
    if !initialize_spawn(entity.as_ref(), &state.data, position, yaw) {
        return;
    }

    let passenger = state.passenger.as_ref().and_then(|data| {
        let rider = ENTITIES.create(data.entity_type, position, region.weak_world())?;
        if !initialize_spawn(rider.as_ref(), data, position, yaw) {
            return None;
        }

        EntityBase::restore_passenger_relationship(&entity, &rider);

        Some(rider)
    });

    let _ = region.add_fresh_entity(entity);
    if let Some(passenger) = passenger {
        let _ = region.add_fresh_entity(passenger);
    }
}

fn initialize_spawn(entity: &dyn Entity, data: &SpawnData<'_>, position: DVec3, yaw: f32) -> bool {
    entity.snap_to(position, yaw, 0.0);
    entity.base().set_old_rotation_to_current();
    if let Err(error) = data.apply(entity) {
        log::warn!(
            "Skipping worldgen spawn of {} at {position:?}: {error}",
            data.entity_type.key
        );
        return false;
    }

    true
}

fn random_walk(random: &mut LegacyRandom) -> i32 {
    random.next_i32_bounded(RANDOM_WALK_BOUND) - random.next_i32_bounded(RANDOM_WALK_BOUND)
}

fn spawn_yaw(random: &mut LegacyRandom) -> f32 {
    random.next_f32() * DEGREE_360
}

fn creature_spawn_probability(
    world: &World,
    region: &WorldGenRegion<'_>,
    biome_zoom_seed: i64,
    pos: BlockPos,
) -> f32 {
    world.environment_value_with_biomes(
        &vanilla_environment_attributes::CREATURE_WORLD_GEN_SPAWN_PROBABILITY,
        pos.get_center(),
        &RegionBiomes {
            region,
            biome_zoom_seed,
        },
    )
}

fn biome_at(region: &WorldGenRegion<'_>, biome_zoom_seed: i64, pos: BlockPos) -> BiomeRef {
    let id = fuzzed_biome_at_block(biome_zoom_seed, pos, |quart| {
        region.noise_biome_id(quart.x, quart.y, quart.z)
    });

    registered_biome(id)
}

/// Biome lookup for environment sampling during generation.
///
/// Reads the region instead of the world chunk map, which must not be touched
/// while the chunk is being generated.
struct RegionBiomes<'a, 'b> {
    region: &'a WorldGenRegion<'b>,
    biome_zoom_seed: i64,
}

impl BiomeSource for RegionBiomes<'_, '_> {
    fn noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> Option<BiomeRef> {
        let id = self.region.noise_biome_id(quart_x, quart_y, quart_z);
        REGISTRY.biomes.by_id(usize::from(id))
    }

    fn biome(&self, pos: BlockPos) -> Option<BiomeRef> {
        let id = fuzzed_biome_at_block(self.biome_zoom_seed, pos, |quart| {
            self.region.noise_biome_id(quart.x, quart.y, quart.z)
        });
        REGISTRY.biomes.by_id(usize::from(id))
    }
}

fn registered_biome(id: u16) -> BiomeRef {
    let Some(biome) = REGISTRY.biomes.by_id(usize::from(id)) else {
        panic!("Biome {id} missing from the registry during chunk generation");
    };

    biome
}
