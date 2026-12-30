use std::marker::PhantomData;

use steel_utils::{BlockPos, BlockStateId, ChunkPos};

use crate::chunk::Chunk;
use crate::chunk::chunk_holder::ChunkHolder;
use crate::chunk::section::UnpackedBiomes;
use crate::chunk::status::ChunkStatus;

/// Marker for vanilla's atomic Terrain generation operation.
pub enum TerrainPhase {}

/// Stage-scoped access to the center chunk being generated.
///
/// The scheduler constructs this capability only after the chunk's input status is
/// published. It deliberately does not expose the underlying [`Chunk`] or its raw
/// section storage, so status-sensitive writes stay tied to the operation that owns
/// them.
///
/// ```compile_fail
/// use steel_core::chunk::Chunk;
/// use steel_core::worldgen::generator::{GenerationChunk, TerrainPhase};
///
/// fn forge_generation_access(chunk: &Chunk) -> GenerationChunk<'_, TerrainPhase> {
///     GenerationChunk::from_chunk(chunk)
/// }
/// ```
#[repr(transparent)]
pub struct GenerationChunk<'a, Phase> {
    chunk: &'a Chunk,
    phase: PhantomData<fn() -> Phase>,
}

impl<Phase> Copy for GenerationChunk<'_, Phase> {}

impl<Phase> Clone for GenerationChunk<'_, Phase> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, Phase> GenerationChunk<'a, Phase> {
    const fn from_chunk(chunk: &'a Chunk) -> Self {
        Self {
            chunk,
            phase: PhantomData,
        }
    }

    #[cfg(test)]
    pub(crate) const fn for_test(chunk: &'a Chunk) -> Self {
        Self::from_chunk(chunk)
    }

    fn acquire_input(holder: &'a ChunkHolder, input_status: ChunkStatus) -> Self {
        assert_eq!(
            holder.published_status(),
            Some(input_status),
            "generation capability requires the exact published input status"
        );
        let Some(chunk) = holder.try_chunk(input_status) else {
            panic!("chunk data missing after {input_status:?} publication");
        };
        Self::from_chunk(chunk)
    }

    /// Returns the chunk position.
    #[must_use]
    pub const fn pos(self) -> ChunkPos {
        self.chunk.pos()
    }

    /// Returns the dimension's minimum block Y.
    #[must_use]
    pub const fn min_y(self) -> i32 {
        self.chunk.min_y()
    }

    /// Returns the dimension's build height.
    #[must_use]
    pub const fn height(self) -> i32 {
        self.chunk.height()
    }
}

impl GenerationChunk<'_, TerrainPhase> {
    pub(crate) fn acquire(holder: &ChunkHolder) -> GenerationChunk<'_, TerrainPhase> {
        GenerationChunk::acquire_input(holder, ChunkStatus::Biomes)
    }

    /// Unpacks the chunk's biomes for repeated column reads.
    pub(super) fn unpack_biomes(self) -> UnpackedBiomes {
        self.chunk.sections().unpack_biomes()
    }

    /// Writes one column of terrain, given as relative Y and state.
    ///
    /// Heightmaps stay unset until [`Self::prime_heightmaps`].
    #[inline]
    pub fn write_column(self, local_x: usize, local_z: usize, blocks: &[(usize, BlockStateId)]) {
        self.chunk.write_column_blocks_for_generation(
            ChunkStatus::Biomes,
            local_x,
            local_z,
            blocks,
        );
    }

    /// Writes the lowest `section_count` sections of the chunk, given by column
    /// (X, then Z), then relative Y. Sections at or above `section_count` must be all air.
    ///
    /// Heightmaps stay unset until [`Self::prime_heightmaps`].
    pub(super) fn write_blocks_up_to(self, columns: &[BlockStateId], section_count: usize) {
        self.chunk.sections().write_column_major_blocks(
            columns,
            self.height() as usize,
            section_count,
        );
        self.chunk.mark_dirty();
    }

    /// Marks a position for Vanilla generation postprocessing.
    #[inline]
    pub fn mark_pos_for_postprocessing(self, pos: BlockPos) {
        self.chunk.mark_pos_for_postprocessing(pos);
    }

    /// Computes every heightmap from the finished terrain.
    pub(crate) fn prime_heightmaps(self) {
        self.chunk.prime_terrain_heightmaps();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Weak};

    use steel_registry::init_vanilla_registry;
    use steel_utils::ChunkPos;

    use super::{GenerationChunk, TerrainPhase};
    use crate::chunk::Chunk;
    use crate::chunk::chunk_holder::ChunkHolder;
    use crate::chunk::chunk_ticket_manager::ChunkTicketLevel;
    use crate::chunk::section::{ChunkSection, Sections};
    use crate::chunk::status::ChunkStatus;

    fn holder_at(status: ChunkStatus) -> Arc<ChunkHolder> {
        init_vanilla_registry();
        let pos = ChunkPos::new(0, 0);
        let holder = Arc::new(ChunkHolder::new(
            pos,
            ChunkTicketLevel::STRONGEST,
            None,
            0,
            16,
        ));
        let chunk = Chunk::new(
            Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice()),
            pos,
            0,
            16,
            Weak::new(),
        );
        holder.insert_chunk(chunk, status);
        holder
    }

    #[test]
    #[should_panic(expected = "generation capability requires the exact published input status")]
    fn capability_rejects_the_wrong_published_input() {
        let holder = holder_at(ChunkStatus::StructureReferences);
        let _ = GenerationChunk::<TerrainPhase>::acquire(&holder);
    }

    #[test]
    #[should_panic(expected = "generation capability requires the exact published input status")]
    fn capability_rejects_an_advanced_published_input() {
        let holder = holder_at(ChunkStatus::Terrain);
        let _ = GenerationChunk::<TerrainPhase>::acquire(&holder);
    }
}

#[cfg(feature = "benchmark-support")]
/// Direct generator calls used by Criterion benchmarks.
pub mod benchmark_support {
    use std::array;
    use std::sync::Weak;

    use steel_utils::ChunkPos;
    use steel_worldgen::biomes::obfuscate_biome_seed;
    use steel_worldgen::noise::Beardifier;

    use super::{GenerationChunk, TerrainPhase};
    use crate::chunk::Chunk;
    use crate::chunk::noise_biomes::NoiseBiomeChunk;
    use crate::chunk::section::{ChunkSection, Sections};
    use crate::worldgen::biome_zoom::fill_block_biomes;
    use crate::worldgen::generator::ChunkGenerator;

    /// Chunks per axis whose quart biomes influence the center chunk's block biomes.
    const NEIGHBORHOOD_WIDTH: usize = 3;

    /// Quart biomes of the 3x3 chunks around a benchmarked chunk, indexed by X, then Z.
    pub struct NoiseBiomeNeighborhood([[NoiseBiomeChunk; NEIGHBORHOOD_WIDTH]; NEIGHBORHOOD_WIDTH]);

    impl NoiseBiomeNeighborhood {
        /// Samples the quart biomes around `chunk`, which generation finds already created.
        pub fn new<G>(generator: &G, chunk: &Chunk) -> Self
        where
            G: ChunkGenerator + ?Sized,
        {
            let center = chunk.pos();
            Self(array::from_fn(|x| {
                array::from_fn(|z| {
                    let sections = chunk.sections().sections.iter();
                    let neighbor = Chunk::new(
                        Sections::from_owned(sections.map(|_| ChunkSection::new_empty()).collect()),
                        ChunkPos::new(center.0.x - 1 + x as i32, center.0.y - 1 + z as i32),
                        chunk.min_y(),
                        chunk.height(),
                        Weak::new(),
                    );
                    generator.create_noise_biomes(&neighbor)
                })
            }))
        }
    }

    /// Creates the quart biomes of `chunk` and fills its block biomes from them and `neighborhood`.
    pub fn create_biomes<G>(
        generator: &G,
        chunk: &Chunk,
        neighborhood: &NoiseBiomeNeighborhood,
        seed: i64,
    ) where
        G: ChunkGenerator + ?Sized,
    {
        let noise_biomes = generator.create_noise_biomes(chunk);
        let center = chunk.pos();
        fill_block_biomes(chunk, obfuscate_biome_seed(seed), |quart| {
            let x = ((quart.x >> 2) - center.0.x + 1) as usize;
            let z = ((quart.z >> 2) - center.0.y + 1) as usize;
            let source = if (x, z) == (1, 1) {
                &noise_biomes
            } else {
                &neighborhood.0[x][z]
            };
            source.get(quart)
        });
    }

    /// Builds the terrain of a chunk that already has its biomes.
    pub fn build_terrain<G>(generator: &G, chunk: &Chunk, beardifier: Option<&Beardifier>)
    where
        G: ChunkGenerator + ?Sized,
    {
        generator.build_terrain(
            GenerationChunk::<TerrainPhase>::from_chunk(chunk),
            beardifier,
        );
    }
}
