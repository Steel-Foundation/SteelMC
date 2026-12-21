//! Feature-stage structure piece placement boundary.
//!
//! Structure starts are generated before noise, but vanilla emits the piece
//! blocks during biome decoration. This module is the single dispatch point for
//! that pass; individual family placers must fill in exact vanilla behavior
//! before any payload variant starts writing blocks.

mod buried_treasure;
mod desert_pyramid;
mod fortress;
mod jungle_temple;
mod mineshaft;
mod ocean_monument;
mod pool_element;
mod ruined_portal;
mod scattered_feature;
mod stronghold;
mod swamp_hut;
mod template_piece;
mod template_processors;
mod woodland_mansion;

use std::sync::Weak;

use glam::DVec3;
use simdnbt::owned::{NbtCompound, NbtList, NbtTag};

use steel_registry::block_entity_type::BlockEntityTypeRef;
use steel_registry::blocks::block_state_ext::BlockStateExt as _;
use steel_registry::blocks::properties::BlockStateProperties;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::structure::StructureRef;
use steel_registry::{Registry, vanilla_block_entity_types, vanilla_blocks};
use steel_utils::random::Random;
use steel_utils::random::worldgen_random::WorldgenRandom;
use steel_utils::{
    BlockPos, BlockStateId, BoundingBox, Direction, Identifier, PackedBlockPos, Rotation,
    types::UpdateFlags,
};
use steel_worldgen::structure::{
    ProceduralPieceData, StructureMirror, StructurePiece, StructurePiecePayload,
};

use crate::entity::Mob;
use crate::entity::prelude::*;
use crate::entity::{ENTITIES, SharedEntity};
use crate::world::World;
use crate::worldgen::region::WorldGenRegion;

pub(crate) struct StructurePiecePlacer;

impl StructurePiecePlacer {
    /// Vanilla jigsaw pool-element placement flags: `UPDATE_CLIENTS | UPDATE_KNOWN_SHAPE`.
    pub(crate) const JIGSAW_UPDATE_FLAGS: UpdateFlags =
        UpdateFlags::UPDATE_CLIENTS.union(UpdateFlags::UPDATE_KNOWN_SHAPE);
    /// Vanilla template-piece placement flags: `UPDATE_CLIENTS`.
    pub(crate) const TEMPLATE_UPDATE_FLAGS: UpdateFlags = UpdateFlags::UPDATE_CLIENTS;

    /// Creates a structure mob when Steel implements its concrete type.
    ///
    /// Unsupported types are skipped instead of leaving behaviorless entities in generated
    /// chunks. Completed structure placement does not retry these skipped spawns.
    /// Structure spawn finalization remains tracked in `SteelMC` issue #564.
    fn create_mob(
        entity_type: EntityTypeRef,
        position: DVec3,
        world: Weak<World>,
        persistence_required: bool,
    ) -> Option<SharedEntity> {
        let Some(entity) = ENTITIES.create(entity_type, position, world) else {
            log::warn!(
                "Skipping unsupported structure entity spawn for {} at {position:?}",
                entity_type.key
            );
            return None;
        };
        let Some(mob) = entity.cast::<Mob<'_>>() else {
            log::warn!(
                "Skipping structure mob spawn for {} at {position:?}: registered implementation is not a mob",
                entity_type.key
            );
            return None;
        };

        if persistence_required {
            mob.set_persistence_required();
        }
        entity.snap_to(position, 0.0, 0.0);
        Some(entity)
    }

    /// Returns whether placing `piece` never mutates its payload or bounding box.
    #[inline]
    pub(crate) const fn piece_is_read_only(piece: &StructurePiece) -> bool {
        matches!(
            piece.payload,
            StructurePiecePayload::Jigsaw(_)
                | StructurePiecePayload::Procedural(
                    ProceduralPieceData::OceanMonument(_) | ProceduralPieceData::Unimplemented
                )
        )
    }

    /// Returns whether `structure` runs a post-placement pass that may mutate pieces.
    #[inline]
    pub(crate) fn has_after_place_structure(structure: StructureRef) -> bool {
        structure.structure_type == Identifier::new_static("minecraft", "desert_pyramid")
            || structure.structure_type == Identifier::new_static("minecraft", "woodland_mansion")
    }

    /// Places a read-only structure piece without holding an exclusive write lock on the start.
    pub(crate) fn place_read_only_piece(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        piece: &StructurePiece,
        reference_pos: BlockPos,
        clip: BoundingBox,
        random: &mut WorldgenRandom,
        biome_zoom_seed: i64,
    ) -> bool {
        match &piece.payload {
            StructurePiecePayload::Jigsaw(data) => Self::place_pool_element(
                region,
                registry,
                &data.pool_element,
                BlockPos::new(data.position.x, data.position.y, data.position.z),
                reference_pos,
                data.rotation,
                clip,
                random,
                data.liquid_settings,
                biome_zoom_seed,
            ),
            StructurePiecePayload::Procedural(ProceduralPieceData::OceanMonument(data)) => {
                Self::place_ocean_monument_piece(
                    region,
                    registry,
                    piece.bounding_box,
                    piece.orientation,
                    data,
                    clip,
                    random,
                )
            }
            StructurePiecePayload::Procedural(ProceduralPieceData::Unimplemented) => false,
            _ => unreachable!("place_read_only_piece called for mutable piece payload"),
        }
    }

    /// Places one already-clipped structure piece.
    ///
    /// Returns whether the vanilla placement call succeeded. Later milestones
    /// must implement each remaining payload variant completely before it can
    /// return `true`.
    #[expect(
        clippy::too_many_lines,
        reason = "single dispatch boundary for all structure piece payload families"
    )]
    pub(crate) fn place_piece(
        region: &mut WorldGenRegion<'_>,
        registry: &Registry,
        piece: &mut StructurePiece,
        reference_pos: BlockPos,
        clip: BoundingBox,
        random: &mut WorldgenRandom,
        biome_zoom_seed: i64,
    ) -> bool {
        let mut piece_bounding_box = piece.bounding_box;
        let piece_orientation = piece.orientation;
        let placed = match &mut piece.payload {
            StructurePiecePayload::Jigsaw(data) => Self::place_pool_element(
                region,
                registry,
                &data.pool_element,
                BlockPos::new(data.position.x, data.position.y, data.position.z),
                reference_pos,
                data.rotation,
                clip,
                random,
                data.liquid_settings,
                biome_zoom_seed,
            ),
            StructurePiecePayload::Template(data) => Self::place_template_piece(
                region,
                registry,
                data,
                &mut piece_bounding_box,
                reference_pos,
                clip,
                random,
            ),
            StructurePiecePayload::Procedural(ProceduralPieceData::Mineshaft(data)) => {
                Self::place_mineshaft_piece(
                    region,
                    registry,
                    piece_bounding_box,
                    piece_orientation,
                    data,
                    clip,
                    random,
                    biome_zoom_seed,
                )
            }
            StructurePiecePayload::Procedural(ProceduralPieceData::NetherFortress(data)) => {
                Self::place_nether_fortress_piece(
                    region,
                    registry,
                    piece_bounding_box,
                    piece_orientation,
                    data,
                    clip,
                    random,
                )
            }
            StructurePiecePayload::Procedural(ProceduralPieceData::OceanMonument(data)) => {
                Self::place_ocean_monument_piece(
                    region,
                    registry,
                    piece_bounding_box,
                    piece_orientation,
                    data,
                    clip,
                    random,
                )
            }
            StructurePiecePayload::Procedural(ProceduralPieceData::Stronghold(data)) => {
                Self::place_stronghold_piece(
                    region,
                    registry,
                    piece_bounding_box,
                    piece_orientation,
                    data,
                    clip,
                    random,
                )
            }
            StructurePiecePayload::Procedural(ProceduralPieceData::BuriedTreasure) => {
                Self::place_buried_treasure_piece(region, &mut piece_bounding_box, clip, random)
            }
            StructurePiecePayload::Procedural(ProceduralPieceData::DesertPyramid(data)) => {
                Self::place_desert_pyramid_piece(
                    region,
                    registry,
                    &mut piece_bounding_box,
                    piece_orientation,
                    data,
                    clip,
                    random,
                )
            }
            StructurePiecePayload::Procedural(ProceduralPieceData::JungleTemple(data)) => {
                Self::place_jungle_temple_piece(
                    region,
                    registry,
                    &mut piece_bounding_box,
                    piece_orientation,
                    data,
                    clip,
                    random,
                )
            }
            StructurePiecePayload::Procedural(ProceduralPieceData::SwampHut(data)) => {
                Self::place_swamp_hut_piece(
                    region,
                    registry,
                    &mut piece_bounding_box,
                    piece_orientation,
                    data,
                    clip,
                    random,
                )
            }
            StructurePiecePayload::Procedural(ProceduralPieceData::Unimplemented) => false,
        };
        piece.bounding_box = piece_bounding_box;
        placed
    }

    pub(crate) fn after_place_structure(
        region: &mut WorldGenRegion<'_>,
        structure: StructureRef,
        pieces: &mut [StructurePiece],
        clip: BoundingBox,
    ) {
        if structure.structure_type == Identifier::new_static("minecraft", "desert_pyramid") {
            Self::after_place_desert_pyramid(region, pieces, clip);
        } else if structure.structure_type
            == Identifier::new_static("minecraft", "woodland_mansion")
        {
            Self::after_place_woodland_mansion(region, pieces, clip);
        }
    }

    const VANILLA_HORIZONTAL_DIRECTIONS: [Direction; 4] = [
        Direction::North,
        Direction::East,
        Direction::South,
        Direction::West,
    ];

    pub(super) fn reorient_chest(
        region: &WorldGenRegion<'_>,
        pos: BlockPos,
        state: BlockStateId,
    ) -> BlockStateId {
        let mut solid_neighbor = None;

        for direction in Self::VANILLA_HORIZONTAL_DIRECTIONS {
            let relative_pos = pos.relative(direction);
            let neighbor = region.block_state(relative_pos);
            if neighbor.get_block() == &vanilla_blocks::CHEST {
                return state;
            }

            if neighbor.is_solid_render() {
                if solid_neighbor.is_some() {
                    solid_neighbor = None;
                    break;
                }
                solid_neighbor = Some(direction);
            }
        }

        if let Some(direction) = solid_neighbor {
            return state.set_value(
                &BlockStateProperties::HORIZONTAL_FACING,
                direction.opposite(),
            );
        }

        let mut lock_dir = state.get_value(&BlockStateProperties::HORIZONTAL_FACING);
        let mut relative_pos = pos.relative(lock_dir);
        if region.block_state(relative_pos).is_solid_render() {
            lock_dir = lock_dir.opposite();
            relative_pos = pos.relative(lock_dir);
        }
        if region.block_state(relative_pos).is_solid_render() {
            lock_dir = lock_dir.rotate_y_clockwise();
            relative_pos = pos.relative(lock_dir);
        }
        if region.block_state(relative_pos).is_solid_render() {
            lock_dir = lock_dir.opposite();
        }
        state.set_value(&BlockStateProperties::HORIZONTAL_FACING, lock_dir)
    }

    pub(super) fn create_loot_chest(
        region: &mut WorldGenRegion<'_>,
        clip: BoundingBox,
        random: &mut WorldgenRandom,
        pos: BlockPos,
        loot_table: &'static str,
    ) -> bool {
        if !clip.contains_blockpos(pos)
            || region.block_state(pos).get_block() == &vanilla_blocks::CHEST
        {
            return false;
        }

        let state = Self::reorient_chest(region, pos, vanilla_blocks::CHEST.default_state());
        if !region.set_block_state(pos, state, UpdateFlags::UPDATE_CLIENTS) {
            return false;
        }

        Self::set_loot_table_block_entity(
            region,
            pos,
            &vanilla_block_entity_types::CHEST,
            state,
            loot_table,
            random.next_i64(),
        )
    }

    pub(super) fn set_loot_table_block_entity(
        region: &WorldGenRegion<'_>,
        pos: BlockPos,
        block_entity_type: BlockEntityTypeRef,
        state: BlockStateId,
        loot_table: &'static str,
        seed: i64,
    ) -> bool {
        let mut nbt = NbtCompound::new();
        nbt.insert("LootTable", loot_table);
        if seed != 0 {
            nbt.insert("LootTableSeed", seed);
        }
        region.set_block_entity_data(pos, block_entity_type, state, nbt)
    }

    pub(super) fn set_spawner_entity(
        region: &WorldGenRegion<'_>,
        pos: BlockPos,
        state: BlockStateId,
        entity_id: &'static str,
    ) -> bool {
        let mut entity = NbtCompound::new();
        entity.insert("id", entity_id);

        let mut spawn_data = NbtCompound::new();
        spawn_data.insert("entity", NbtTag::Compound(entity));

        let mut nbt = NbtCompound::new();
        nbt.insert("Delay", 20_i16);
        nbt.insert("MinSpawnDelay", 200_i16);
        nbt.insert("MaxSpawnDelay", 800_i16);
        nbt.insert("SpawnCount", 4_i16);
        nbt.insert("MaxNearbyEntities", 6_i16);
        nbt.insert("RequiredPlayerRange", 16_i16);
        nbt.insert("SpawnRange", 4_i16);
        nbt.insert("SpawnData", NbtTag::Compound(spawn_data));
        nbt.insert(
            "SpawnPotentials",
            NbtTag::List(NbtList::Compound(Vec::new())),
        );

        region.set_block_entity_data(pos, &vanilla_block_entity_types::MOB_SPAWNER, state, nbt)
    }

    pub(super) fn set_brushable_loot_table(
        region: &WorldGenRegion<'_>,
        pos: BlockPos,
        state: BlockStateId,
        loot_table: &'static str,
    ) -> bool {
        Self::set_loot_table_block_entity(
            region,
            pos,
            &vanilla_block_entity_types::BRUSHABLE_BLOCK,
            state,
            loot_table,
            PackedBlockPos::from(pos).as_raw(),
        )
    }

    pub(super) const fn orientation_transform(
        orientation: Option<Direction>,
    ) -> (StructureMirror, Rotation) {
        match orientation {
            None | Some(Direction::North | Direction::Up | Direction::Down) => {
                (StructureMirror::None, Rotation::None)
            }
            Some(Direction::South) => (StructureMirror::LeftRight, Rotation::None),
            Some(Direction::West) => (StructureMirror::LeftRight, Rotation::Clockwise90),
            Some(Direction::East) => (StructureMirror::None, Rotation::Clockwise90),
        }
    }

    pub(super) fn needs_structure_shape_postprocessing(state: BlockStateId) -> bool {
        let block = state.get_block();
        block == &vanilla_blocks::NETHER_BRICK_FENCE
            || block == &vanilla_blocks::TORCH
            || block == &vanilla_blocks::WALL_TORCH
            || block == &vanilla_blocks::OAK_FENCE
            || block == &vanilla_blocks::SPRUCE_FENCE
            || block == &vanilla_blocks::DARK_OAK_FENCE
            || block == &vanilla_blocks::PALE_OAK_FENCE
            || block == &vanilla_blocks::ACACIA_FENCE
            || block == &vanilla_blocks::BIRCH_FENCE
            || block == &vanilla_blocks::JUNGLE_FENCE
            || block == &vanilla_blocks::LADDER
            || block == &vanilla_blocks::IRON_BARS
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::vanilla_entities;

    use super::*;
    use crate::bootstrap::init_globals;

    #[test]
    fn registered_non_mob_is_skipped() {
        init_globals();

        assert!(
            StructurePiecePlacer::create_mob(
                &vanilla_entities::ITEM,
                DVec3::ZERO,
                Weak::new(),
                true,
            )
            .is_none()
        );
    }

    #[test]
    fn supported_structure_mob_preserves_placement_and_persistence() {
        init_globals();
        let position = DVec3::new(12.5, 64.0, -7.5);

        for persistence_required in [false, true] {
            let Some(entity) = StructurePiecePlacer::create_mob(
                &vanilla_entities::CHICKEN,
                position,
                Weak::new(),
                persistence_required,
            ) else {
                panic!("registered pig should spawn");
            };
            let Some(mob) = entity.cast::<Mob<'_>>() else {
                panic!("pig should be a mob");
            };

            assert_eq!(mob.is_persistence_required(), persistence_required);
            assert_eq!(entity.position(), position);
            assert_eq!(entity.base().old_position(), position);
            assert_eq!(entity.rotation(), (0.0, 0.0));
        }
    }

    #[test]
    fn unsupported_structure_mob_is_skipped() {
        init_globals();

        assert!(
            StructurePiecePlacer::create_mob(
                &vanilla_entities::WITCH,
                DVec3::ZERO,
                Weak::new(),
                true,
            )
            .is_none()
        );
    }
}
