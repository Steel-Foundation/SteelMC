//! Compact material ore decisions indexed by column, rule, and Y cell.
//!
//! Each rule has four outcomes at a position: no match, ore, raw ore, or filler.
//! A fixed-width encoding that can independently represent all four outcomes needs
//! at least two bits per position. A `u16` uses that minimum for one eight-block
//! cell. Rules own separate words even when their Y ranges overlap.

use super::OreVeinMaterial;
use crate::material_ore_layout::{BITS_PER_DECISION, MATERIAL_ORE_CELL_HEIGHT};

const CHUNK_SIDE: usize = 16;
const CHUNK_COLUMNS: usize = CHUNK_SIDE * CHUNK_SIDE;
const DECISION_MASK: u16 = (1 << BITS_PER_DECISION) - 1;
const ORE_CODE: u16 = 0b01;
const RAW_ORE_CODE: u16 = 0b10;
const FILLER_CODE: u16 = 0b11;

/// A rule's contiguous span of active cells and its word offset within a column.
#[derive(Clone, Copy)]
pub struct MaterialOreRuleCells {
    first_cell: usize,
    cell_count: usize,
    word_offset: usize,
}

impl MaterialOreRuleCells {
    /// Defines a span in relative eight-block cells, counted from the dimension's minimum Y.
    #[must_use]
    pub const fn new(first_cell: usize, cell_count: usize, word_offset: usize) -> Self {
        Self {
            first_cell,
            cell_count,
            word_offset,
        }
    }

    fn word_index(self, relative_y: usize) -> Option<usize> {
        let cell = (relative_y / MATERIAL_ORE_CELL_HEIGHT).checked_sub(self.first_cell)?;
        (cell < self.cell_count).then(|| self.word_offset + cell)
    }
}

/// The retained decision words for one chunk.
///
/// A chunk with no matches holds only the layout. The first match allocates all
/// column words and initializes their unfilled decisions to zero.
#[derive(Default)]
pub struct MaterialOreWords {
    rules: &'static [MaterialOreRuleCells],
    column_words: usize,
    words: Option<Box<[u16]>>,
}

impl MaterialOreWords {
    /// Creates an empty chunk using precomputed rule spans in material-rule order.
    ///
    /// # Panics
    ///
    /// Panics if the spans do not partition the column's words contiguously in
    /// rule order, or if the total word count cannot fit in a chunk allocation.
    #[must_use]
    pub const fn new(rules: &'static [MaterialOreRuleCells], column_words: usize) -> Self {
        assert!(
            column_words <= isize::MAX as usize / size_of::<u16>() / CHUNK_COLUMNS,
            "material ore words must fit in one allocation"
        );
        let mut next_offset = 0;
        let mut rule = 0;
        while rule < rules.len() {
            let cells = rules[rule];
            assert!(
                cells.word_offset == next_offset && cells.cell_count <= column_words - next_offset,
                "material ore rule words must follow one another in rule order"
            );
            next_offset += cells.cell_count;
            rule += 1;
        }
        assert!(
            next_offset == column_words,
            "material ore layout must cover the column"
        );
        Self {
            rules,
            column_words,
            words: None,
        }
    }

    /// Returns whether the chunk has no selected material ore decisions.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.words.is_none()
    }

    /// Records a selected material at the rule's local block position.
    ///
    /// # Panics
    ///
    /// Panics when X or Z is outside the chunk, or when the rule's span does
    /// not contain this relative Y coordinate.
    pub fn insert(
        &mut self,
        local_x: usize,
        relative_y: usize,
        local_z: usize,
        rule: usize,
        material: OreVeinMaterial,
    ) {
        let column_offset = self.column_offset(local_x, local_z);
        let Some(word_index) = self
            .rules
            .get(rule)
            .and_then(|span| span.word_index(relative_y))
        else {
            panic!("material ore decision must belong to the rule's active Y cells");
        };
        let column_words = self.column_words;
        let words = self
            .words
            .get_or_insert_with(|| vec![0; CHUNK_COLUMNS * column_words].into_boxed_slice());
        let word = &mut words[column_offset + word_index];
        let shift = (relative_y % MATERIAL_ORE_CELL_HEIGHT) * BITS_PER_DECISION;
        let decision = match material {
            OreVeinMaterial::Ore => ORE_CODE,
            OreVeinMaterial::RawOre => RAW_ORE_CODE,
            OreVeinMaterial::Filler => FILLER_CODE,
        };
        *word = (*word & !(DECISION_MASK << shift)) | (decision << shift);
    }

    /// Returns a direct view into a column's words.
    ///
    /// # Panics
    ///
    /// Panics when X or Z is outside the chunk.
    #[must_use]
    pub fn column(&self, local_x: usize, local_z: usize) -> MaterialOreColumn<'_> {
        let offset = self.column_offset(local_x, local_z);
        let Some(words) = self.words.as_deref() else {
            return MaterialOreColumn::default();
        };
        MaterialOreColumn {
            rules: self.rules,
            words: &words[offset..offset + self.column_words],
        }
    }

    const fn column_offset(&self, local_x: usize, local_z: usize) -> usize {
        assert!(
            local_x < CHUNK_SIDE && local_z < CHUNK_SIDE,
            "material ore column must be in the chunk"
        );
        (local_x * CHUNK_SIDE + local_z) * self.column_words
    }
}

/// A borrowed view for looking up material ore decisions in one chunk column.
#[derive(Clone, Copy, Default)]
pub struct MaterialOreColumn<'a> {
    rules: &'static [MaterialOreRuleCells],
    words: &'a [u16],
}

impl MaterialOreColumn<'_> {
    /// Returns the selected material for the given rule and relative block Y.
    #[must_use]
    pub fn get(&self, relative_y: usize, rule: usize) -> Option<OreVeinMaterial> {
        let index = self.rules.get(rule)?.word_index(relative_y)?;
        let shift = (relative_y % MATERIAL_ORE_CELL_HEIGHT) * BITS_PER_DECISION;
        match (self.words[index] >> shift) & DECISION_MASK {
            ORE_CODE => Some(OreVeinMaterial::Ore),
            RAW_ORE_CODE => Some(OreVeinMaterial::RawOre),
            FILLER_CODE => Some(OreVeinMaterial::Filler),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MaterialOreRuleCells, MaterialOreWords, OreVeinMaterial};

    #[test]
    fn overlapping_rules_keep_separate_decisions_across_cells_and_columns() {
        const RULES: &[MaterialOreRuleCells] = &[
            MaterialOreRuleCells::new(1, 2, 0),
            MaterialOreRuleCells::new(2, 1, 2),
        ];
        let mut words = MaterialOreWords::new(RULES, 3);
        assert!(words.is_empty());
        assert_eq!(words.column(15, 0).get(16, 0), None);

        words.insert(15, 15, 0, 0, OreVeinMaterial::Ore);
        words.insert(15, 16, 0, 0, OreVeinMaterial::Ore);
        words.insert(15, 16, 0, 1, OreVeinMaterial::RawOre);
        words.insert(15, 23, 0, 1, OreVeinMaterial::Filler);
        words.insert(15, 16, 0, 0, OreVeinMaterial::Filler);
        words.insert(15, 16, 1, 1, OreVeinMaterial::Ore);

        let column = words.column(15, 0);
        assert_eq!(column.get(15, 0), Some(OreVeinMaterial::Ore));
        assert_eq!(column.get(16, 0), Some(OreVeinMaterial::Filler));
        assert_eq!(column.get(16, 1), Some(OreVeinMaterial::RawOre));
        assert_eq!(column.get(17, 1), None);
        assert_eq!(column.get(23, 1), Some(OreVeinMaterial::Filler));
        assert_eq!(column.get(24, 1), None);
        assert_eq!(words.column(15, 1).get(16, 1), Some(OreVeinMaterial::Ore));
        assert_eq!(words.column(15, 1).get(16, 0), None);
    }
}
