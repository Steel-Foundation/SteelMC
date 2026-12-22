//! Biomes at the resolution the biome source is sampled at.

use glam::IVec3;

use crate::chunk::paletted_container::NoiseBiomePalette;

const QUARTS_PER_SECTION: i32 = NoiseBiomePalette::SIZE as i32;

/// Quart biomes of one chunk, kept until every neighbor derived its block biomes from them.
#[derive(Debug)]
pub struct NoiseBiomeChunk {
    min_quart_y: i32,
    sections: Box<[NoiseBiomePalette]>,
}

impl NoiseBiomeChunk {
    /// Creates the quart biomes of a chunk starting at block `min_y`.
    ///
    /// # Panics
    ///
    /// Panics if `sections` is empty.
    #[must_use]
    pub fn new(min_y: i32, sections: Box<[NoiseBiomePalette]>) -> Self {
        assert!(!sections.is_empty(), "a chunk must have biome sections");
        Self {
            min_quart_y: min_y >> 2,
            sections,
        }
    }

    /// Creates a chunk holding a single biome.
    #[must_use]
    pub fn uniform(min_y: i32, section_count: usize, biome_id: u16) -> Self {
        let sections = (0..section_count)
            .map(|_| NoiseBiomePalette::Homogeneous(biome_id))
            .collect();
        Self::new(min_y, sections)
    }

    /// Returns the biome palettes from bottom to top.
    #[must_use]
    pub const fn sections(&self) -> &[NoiseBiomePalette] {
        &self.sections
    }

    /// Reads the biome at a world quart position, clamping Y to the chunk's height.
    #[must_use]
    pub fn get(&self, quart: IVec3) -> u16 {
        let height = self.sections.len() as i32 * QUARTS_PER_SECTION;
        let relative_y = (quart.y - self.min_quart_y).clamp(0, height - 1);
        let local = IVec3::new(quart.x, relative_y, quart.z) & (QUARTS_PER_SECTION - 1);
        self.sections[(relative_y / QUARTS_PER_SECTION) as usize].get(
            local.x as usize,
            local.y as usize,
            local.z as usize,
        )
    }
}
