//! Terrain of one chunk column before surface rules and carving.

use steel_utils::BlockStateId;
use steel_worldgen::noise::WAY_BELOW_MIN_Y;

/// What noise and aquifers place at one block.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoiseBlock {
    Air,
    /// Decided by the surface rule.
    Solid,
    Fluid {
        state: BlockStateId,
        schedule_update: bool,
    },
}

/// One vertical column of [`NoiseBlock`]s, indexed from the bottom of the dimension.
pub(crate) struct NoiseColumn<'a> {
    min_y: i32,
    blocks: &'a mut [NoiseBlock],
    /// Index of the highest block that is not air, or `-1`.
    top_index: i32,
}

impl<'a> NoiseColumn<'a> {
    pub(crate) const fn new(min_y: i32, blocks: &'a mut [NoiseBlock], top_index: i32) -> Self {
        Self {
            min_y,
            blocks,
            top_index,
        }
    }

    pub(crate) const fn min_y(&self) -> i32 {
        self.min_y
    }

    pub(crate) const fn max_y(&self) -> i32 {
        self.min_y + self.blocks.len() as i32 - 1
    }

    pub(crate) const fn top_index(&self) -> i32 {
        self.top_index
    }

    /// World Y of the highest block that is not air, or one below the column.
    pub(crate) const fn top_y(&self) -> i32 {
        self.min_y + self.top_index
    }

    pub(crate) const fn get_index(&self, index: i32) -> NoiseBlock {
        self.blocks[index as usize]
    }

    /// Reads the block at a world Y inside the column.
    pub(crate) const fn get(&self, y: i32) -> NoiseBlock {
        self.get_index(y - self.min_y)
    }

    pub(crate) fn set_solid(&mut self, y: i32) {
        let index = y - self.min_y;
        self.blocks[index as usize] = NoiseBlock::Solid;
        self.top_index = self.top_index.max(index);
    }

    /// Index of the lowest block solidly connected to `index` from below.
    pub(crate) fn ceiling_below_index(&self, index: i32) -> i32 {
        self.blocks[..index as usize]
            .iter()
            .rposition(|&block| block != NoiseBlock::Solid)
            .map_or(WAY_BELOW_MIN_Y, |opening| opening as i32 + 1)
    }

    #[inline]
    pub(crate) const fn blocks(&self) -> &[NoiseBlock] {
        self.blocks
    }
}
