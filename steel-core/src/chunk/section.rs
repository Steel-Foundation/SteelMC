//! This module contains the `Sections` and `ChunkSection` structs.
use std::{
    fmt::Debug,
    io::Cursor,
    ops::{Deref, DerefMut},
    sync::{
        Arc,
        atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering},
    },
};

use parking_lot::{RwLockReadGuard, RwLockWriteGuard};
use smallvec::SmallVec;

use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::{REGISTRY, RegistryEntry};
use steel_registry::{vanilla_biomes, vanilla_blocks};
use steel_utils::{BlockPos, BlockStateId, ChunkPos, locks::SyncRwLock, serial::WriteTo};

use crate::chunk::paletted_container::{BiomePalette, BlockPalette, BuildingCube};
use crate::physics::{
    block_state_has_extensible_collision_behavior, block_state_may_expand_collision_cursor,
};

/// Lock-free index of sections containing randomly-ticking blocks or fluids.
///
/// Section writers update their bit while still holding the section lock. Readers
/// use relaxed loads because this metadata only decides whether to attempt work;
/// section contents remain protected by the section lock and brief staleness is
/// acceptable in the same way as Vanilla's unsynchronized derived counters.
#[derive(Debug)]
pub(crate) struct RandomTickSectionBits {
    words: Box<[AtomicU64]>,
    section_count: usize,
}

impl RandomTickSectionBits {
    fn new(section_count: usize) -> Self {
        let word_count = section_count.div_ceil(u64::BITS as usize);
        let words = (0..word_count)
            .map(|_| AtomicU64::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            words,
            section_count,
        }
    }

    fn set(&self, section_index: usize, randomly_ticking: bool) {
        debug_assert!(section_index < self.section_count);
        let word_index = section_index / u64::BITS as usize;
        let mask = 1_u64 << (section_index % u64::BITS as usize);
        if randomly_ticking {
            self.words[word_index].fetch_or(mask, Ordering::Relaxed);
        } else {
            self.words[word_index].fetch_and(!mask, Ordering::Relaxed);
        }
    }

    fn contains(&self, section_index: usize) -> bool {
        debug_assert!(section_index < self.section_count);
        let word_index = section_index / u64::BITS as usize;
        let mask = 1_u64 << (section_index % u64::BITS as usize);
        self.words[word_index].load(Ordering::Relaxed) & mask != 0
    }

    /// Returns the next eligible section at or above `start`.
    ///
    /// Each call reloads the current word, so a random-tick callback changing a
    /// later section can affect that later section in the same chunk pass.
    #[must_use]
    pub(crate) fn next(&self, start: usize) -> Option<usize> {
        if start >= self.section_count {
            return None;
        }

        let mut word_index = start / u64::BITS as usize;
        let bit_index = start % u64::BITS as usize;
        let mut bits = self.words[word_index].load(Ordering::Relaxed) & (u64::MAX << bit_index);
        loop {
            if bits != 0 {
                let section_index =
                    word_index * u64::BITS as usize + bits.trailing_zeros() as usize;
                return (section_index < self.section_count).then_some(section_index);
            }
            word_index += 1;
            let word = self.words.get(word_index)?;
            bits = word.load(Ordering::Relaxed);
        }
    }

    #[inline]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.next(0).is_none()
    }
}

/// Bitmask extracting the homogeneous block-state ID (`0..=65535`) or
/// [`TAG_HETEROGENEOUS`] from [`SectionHolder::section_meta`].
const META_STATE_MASK: u32 = 0x1_FFFF;
/// Tag stored in the low bits of [`SectionHolder::section_meta`] when a section
/// is heterogeneous, in building mode, or currently being mutated by a writer.
const TAG_HETEROGENEOUS: u32 = 1 << 16;
/// Bit set in [`SectionHolder::section_meta`] when [`META_COUNTS_VALID`] is set
/// and the section has zero non-air blocks.
const META_IS_EMPTY: u32 = 1 << 30;
/// Bit set in [`SectionHolder::section_meta`] when section counters are finalized
/// and not currently under mutation.
const META_COUNTS_VALID: u32 = 1 << 31;
/// Conservative metadata word published while a section write guard is mutating.
const META_MUTATING: u32 = TAG_HETEROGENEOUS;

/// A wrapper around a chunk section.
#[derive(Debug)]
pub struct SectionHolder {
    /// The chunk section data (requires lock to access).
    section: SyncRwLock<ChunkSection>,
    /// Lock-free mirror of homogeneous block state, finalized-count validity,
    /// and section emptiness (`META_COUNTS_VALID | META_IS_EMPTY | state_or_tag`).
    section_meta: AtomicU32,
    /// Shared lock-free random-tick section index.
    randomly_ticking_sections: Arc<RandomTickSectionBits>,
    section_index: usize,
}

impl SectionHolder {
    /// Creates a new section holder.
    #[must_use]
    pub fn new(section: ChunkSection) -> Self {
        let randomly_ticking_sections = Arc::new(RandomTickSectionBits::new(1));
        Self::with_random_tick_index(section, randomly_ticking_sections, 0)
    }

    fn with_random_tick_index(
        section: ChunkSection,
        randomly_ticking_sections: Arc<RandomTickSectionBits>,
        section_index: usize,
    ) -> Self {
        let randomly_ticking = section.is_randomly_ticking();
        let section_meta = Self::section_meta_tag(&section);
        let result = Self {
            section: SyncRwLock::new(section),
            section_meta: AtomicU32::new(section_meta),
            randomly_ticking_sections,
            section_index,
        };
        if randomly_ticking {
            result.randomly_ticking_sections.set(section_index, true);
        }
        result
    }

    #[inline]
    const fn section_meta_tag(section: &ChunkSection) -> u32 {
        let state_tag = match &section.states {
            BlockPalette::Homogeneous(state) => state.0 as u32,
            BlockPalette::Heterogeneous(_) | BlockPalette::Building(_) => TAG_HETEROGENEOUS,
        };
        if section.counts_valid && !matches!(&section.states, BlockPalette::Building(_)) {
            let empty_bit = if section.is_empty() { META_IS_EMPTY } else { 0 };
            state_tag | empty_bit | META_COUNTS_VALID
        } else {
            state_tag
        }
    }

    /// Returns the section's uniform block state lock-free when homogeneous.
    #[inline]
    #[must_use]
    pub fn try_get_homogeneous(&self) -> Option<BlockStateId> {
        let state = self.section_meta.load(Ordering::Relaxed) & META_STATE_MASK;
        u16::try_from(state).ok().map(BlockStateId)
    }

    /// Returns true if this section contains no non-air blocks, using the lock-free
    /// metadata mirror whenever counts are finalized and no writer is mutating.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        let meta = self.section_meta.load(Ordering::Relaxed);
        if meta & META_COUNTS_VALID != 0 {
            return meta & META_IS_EMPTY != 0;
        }
        self.section.read().is_empty()
    }

    /// Returns true if `recalculate_counts` may be needed before relying on cached counters.
    #[inline]
    #[must_use]
    pub fn needs_recalculate_counts(&self) -> bool {
        self.section_meta.load(Ordering::Acquire) & META_COUNTS_VALID == 0
    }

    /// Reads one block state, taking a lock-free fast path when the section is homogeneous.
    #[inline]
    #[must_use]
    pub fn get_block_state(&self, x: usize, y: usize, z: usize) -> BlockStateId {
        if let Some(state) = self.try_get_homogeneous() {
            return state;
        }
        self.section.read().states().get(x, y, z)
    }

    /// Reads one block state and, when the section is in worldgen `Building` mode,
    /// returns its shared lock-free [`BuildingCube`] so callers can bypass the section
    /// lock on subsequent reads.
    #[inline]
    #[must_use]
    pub fn get_block_state_or_building(
        &self,
        x: usize,
        y: usize,
        z: usize,
    ) -> (BlockStateId, Option<Arc<BuildingCube>>) {
        let state = self.section_meta.load(Ordering::Relaxed) & META_STATE_MASK;
        if let Ok(state) = u16::try_from(state) {
            return (BlockStateId(state), None);
        }
        let guard = self.section.read();
        let states = guard.states();
        if let Some(cube) = states.building_cube() {
            let linear = (y << 8) | (z << 4) | x;
            let raw = cube.as_atomics()[linear].load(Ordering::Relaxed);
            return (BlockStateId(raw), Some(Arc::clone(cube)));
        }
        (states.get(x, y, z), None)
    }

    /// Returns true if this section contains any randomly-ticking blocks or fluids.
    ///
    /// The mirror may briefly be stale relative to a concurrent section writer.
    /// Section contents and the authoritative counter remain protected by the
    /// section lock.
    #[inline]
    #[must_use]
    pub fn is_randomly_ticking(&self) -> bool {
        self.randomly_ticking_sections.contains(self.section_index)
    }

    /// Acquires a read lock on the section.
    #[inline]
    pub fn read(&self) -> RwLockReadGuard<'_, ChunkSection> {
        self.section.read()
    }

    /// Attempts to acquire a read lock on the section.
    #[inline]
    pub fn try_read(&self) -> Option<RwLockReadGuard<'_, ChunkSection>> {
        self.section.try_read()
    }

    /// Acquires a write lock on the section.
    #[inline]
    pub fn write(&self) -> SectionWriteGuard<'_> {
        SectionWriteGuard::new(
            self.section.write(),
            &self.section_meta,
            &self.randomly_ticking_sections,
            self.section_index,
        )
    }

    /// Attempts to acquire a write lock on the section.
    #[inline]
    pub fn try_write(&self) -> Option<SectionWriteGuard<'_>> {
        self.section.try_write().map(|guard| {
            SectionWriteGuard::new(
                guard,
                &self.section_meta,
                &self.randomly_ticking_sections,
                self.section_index,
            )
        })
    }
}

/// A chunk-section write guard that republishes derived lock-free metadata.
pub struct SectionWriteGuard<'a> {
    guard: RwLockWriteGuard<'a, ChunkSection>,
    section_meta: &'a AtomicU32,
    randomly_ticking_sections: &'a RandomTickSectionBits,
    section_index: usize,
    was_randomly_ticking: bool,
}

impl<'a> SectionWriteGuard<'a> {
    fn new(
        guard: RwLockWriteGuard<'a, ChunkSection>,
        section_meta: &'a AtomicU32,
        randomly_ticking_sections: &'a RandomTickSectionBits,
        section_index: usize,
    ) -> Self {
        let was_randomly_ticking = guard.is_randomly_ticking();
        Self {
            guard,
            section_meta,
            randomly_ticking_sections,
            section_index,
            was_randomly_ticking,
        }
    }

    #[inline]
    fn invalidate_meta(&self) {
        if self.section_meta.load(Ordering::Relaxed) != META_MUTATING {
            self.section_meta.store(META_MUTATING, Ordering::Release);
        }
    }

    /// Sets one block through the tracked mutation path.
    ///
    /// This updates section counters and stable-air occupancy without triggering the conservative
    /// invalidation used for arbitrary mutable access.
    pub fn set_block_state(
        &mut self,
        x: usize,
        y: usize,
        z: usize,
        new_state: BlockStateId,
    ) -> BlockStateId {
        self.invalidate_meta();
        self.guard.set_block_state(x, y, z, new_state)
    }

    /// Sets one world-generation block while retaining a conservative exposure certificate.
    pub(crate) fn set_block_state_for_generation(
        &mut self,
        x: usize,
        y: usize,
        z: usize,
        new_state: BlockStateId,
    ) -> BlockStateId {
        self.invalidate_meta();
        self.guard
            .set_block_state_for_generation(x, y, z, new_state)
    }

    /// Finalizes deferred world-generation state while keeping derived metadata synchronized.
    pub(crate) fn finalize_generation_counts_if_needed(&mut self) {
        self.guard.finalize_generation_counts_if_needed();
    }

    /// Rebuilds all section-derived metadata from the current block palette.
    pub fn recalculate_counts(&mut self) {
        self.guard.recalculate_counts();
    }
}

impl Deref for SectionWriteGuard<'_> {
    type Target = ChunkSection;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl DerefMut for SectionWriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // Arbitrary mutable access can reach the block palette without going through a
        // tracked setter. Keep the exposure certificate conservative until a recount rebuilds it.
        self.invalidate_meta();
        self.guard.invalidate_stable_air_occupancy();
        &mut self.guard
    }
}

impl Drop for SectionWriteGuard<'_> {
    fn drop(&mut self) {
        let new_meta = SectionHolder::section_meta_tag(&self.guard);
        if self.section_meta.load(Ordering::Relaxed) != new_meta {
            self.section_meta.store(new_meta, Ordering::Release);
        }
        let is_randomly_ticking = self.guard.is_randomly_ticking();
        if is_randomly_ticking != self.was_randomly_ticking {
            self.randomly_ticking_sections
                .set(self.section_index, is_randomly_ticking);
        }
    }
}

/// A collection of chunk sections.
#[derive(Debug)]
pub struct Sections {
    /// The sections in the collection.
    pub sections: Box<[SectionHolder]>,
    randomly_ticking_sections: Arc<RandomTickSectionBits>,
}

/// Cached section counter traits for one block state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlockStateSectionCounts {
    is_air: bool,
    has_fluid: bool,
    randomly_ticking_block: bool,
    randomly_ticking_fluid: bool,
}

const BLOCKS_PER_SECTION: u16 = BlockPalette::VOLUME as u16;
const STABLE_AIR_OCCUPANCY_ROW_COUNT: usize = BlockPalette::SIZE * BlockPalette::SIZE;

/// Section-local occupancy of every state except Vanilla's three immutable air blocks.
///
/// `Unknown` is deliberately treated as occupied. It is used after arbitrary mutable palette
/// access so an optimization can never hide plugin or future mutation paths that bypass the
/// tracked setters.
#[derive(Debug)]
enum StableAirOccupancy {
    Unknown,
    Empty,
    Full,
    Mixed {
        rows: Box<[u16; STABLE_AIR_OCCUPANCY_ROW_COUNT]>,
        occupied_count: u16,
    },
}

impl StableAirOccupancy {
    fn from_palette(states: &BlockPalette) -> Self {
        let data = match states {
            BlockPalette::Homogeneous(state) if is_stable_vanilla_air(*state) => {
                return Self::Empty;
            }
            BlockPalette::Homogeneous(_) => return Self::Full,
            BlockPalette::Heterogeneous(data) => data,
            BlockPalette::Building(_) => return Self::Unknown,
        };
        // Classify each palette entry once by palette index so row building never touches
        // the palette array again.
        let mut air_indices = SmallVec::<[u16; 3]>::new();
        let mut occupied_count = 0_u16;
        for (idx, &(state, count)) in data.palette().iter().enumerate() {
            if is_stable_vanilla_air(state) {
                air_indices.push(idx as u16);
            } else {
                occupied_count += count;
            }
        }
        if air_indices.is_empty() {
            return Self::Full;
        }
        if occupied_count == 0 {
            return Self::Empty;
        }

        let mut rows = Box::new([0_u16; STABLE_AIR_OCCUPANCY_ROW_COUNT]);
        let words = data.packed_indices();
        let air_slice = air_indices.as_slice();
        match data.bits() {
            1 => {
                // Only one of the 2 palette entries can be air when occupied_count > 0.
                let invert = air_slice[0] == 1;
                for (word_idx, &word) in words.iter().enumerate() {
                    let occupied = if invert { !word } else { word };
                    let base_row = word_idx * 4;
                    rows[base_row] = occupied as u16;
                    rows[base_row + 1] = (occupied >> 16) as u16;
                    rows[base_row + 2] = (occupied >> 32) as u16;
                    rows[base_row + 3] = (occupied >> 48) as u16;
                }
            }
            2 => {
                Self::fill_rows_from_packed_words::<2>(words, air_slice, &mut rows);
            }
            4 => {
                Self::fill_rows_from_packed_words::<4>(words, air_slice, &mut rows);
            }
            8 => {
                Self::fill_rows_from_packed_words::<8>(words, air_slice, &mut rows);
            }
            16 => {
                Self::fill_rows_from_packed_words::<16>(words, air_slice, &mut rows);
            }
            _ => {
                for (index, palette_idx) in data.indices_iter().enumerate() {
                    if !air_slice.contains(&(palette_idx as u16)) {
                        rows[index / BlockPalette::SIZE] |= 1_u16 << (index % BlockPalette::SIZE);
                    }
                }
            }
        }
        debug_assert!(occupied_count < BLOCKS_PER_SECTION);
        Self::Mixed {
            rows,
            occupied_count,
        }
    }

    fn fill_rows_from_packed_words<const BITS: usize>(
        words: &[u64],
        air_indices: &[u16],
        rows: &mut [u16; STABLE_AIR_OCCUPANCY_ROW_COUNT],
    ) {
        match *air_indices {
            [a] => Self::fill_rows_with_predicate::<BITS>(words, rows, |idx| idx != a),
            [a, b] => {
                Self::fill_rows_with_predicate::<BITS>(words, rows, |idx| idx != a && idx != b);
            }
            _ => Self::fill_rows_with_predicate::<BITS>(words, rows, |idx| {
                !air_indices.contains(&idx)
            }),
        }
    }

    #[inline]
    fn fill_rows_with_predicate<const BITS: usize>(
        words: &[u64],
        rows: &mut [u16; STABLE_AIR_OCCUPANCY_ROW_COUNT],
        mut is_occupied: impl FnMut(u16) -> bool,
    ) {
        let mask = (1_u64 << BITS) - 1;
        let per_word = (u64::BITS as usize) / BITS;

        if per_word >= BlockPalette::SIZE {
            let rows_per_word = per_word / BlockPalette::SIZE;
            for (word_idx, &word) in words.iter().enumerate() {
                let mut shifted = word;
                let base_row = word_idx * rows_per_word;
                for row_offset in 0..rows_per_word {
                    let mut row = 0_u16;
                    for x in 0..BlockPalette::SIZE {
                        let idx = (shifted & mask) as u16;
                        shifted >>= BITS;
                        row |= u16::from(is_occupied(idx)) << x;
                    }
                    rows[base_row + row_offset] = row;
                }
            }
        } else {
            let words_per_row = BlockPalette::SIZE / per_word;
            for (row_idx, row_slot) in rows.iter_mut().enumerate() {
                let mut row = 0_u16;
                let base_word = row_idx * words_per_row;
                for word_offset in 0..words_per_row {
                    let mut shifted = words[base_word + word_offset];
                    let base_x = word_offset * per_word;
                    for lane in 0..per_word {
                        let idx = (shifted & mask) as u16;
                        shifted >>= BITS;
                        row |= u16::from(is_occupied(idx)) << (base_x + lane);
                    }
                }
                *row_slot = row;
            }
        }
    }

    fn record_change(
        &mut self,
        x: usize,
        y: usize,
        z: usize,
        old_state: BlockStateId,
        new_state: BlockStateId,
    ) {
        let old_occupied = !is_stable_vanilla_air(old_state);
        let new_occupied = !is_stable_vanilla_air(new_state);
        if old_occupied == new_occupied {
            return;
        }

        let row_index = y * BlockPalette::SIZE + z;
        let bit = 1_u16 << x;
        match self {
            Self::Unknown => {}
            Self::Empty => {
                debug_assert!(new_occupied);
                let mut rows = Box::new([0; STABLE_AIR_OCCUPANCY_ROW_COUNT]);
                rows[row_index] = bit;
                *self = Self::Mixed {
                    rows,
                    occupied_count: 1,
                };
            }
            Self::Full => {
                debug_assert!(old_occupied);
                let mut rows = Box::new([u16::MAX; STABLE_AIR_OCCUPANCY_ROW_COUNT]);
                rows[row_index] &= !bit;
                *self = Self::Mixed {
                    rows,
                    occupied_count: BLOCKS_PER_SECTION - 1,
                };
            }
            Self::Mixed {
                rows,
                occupied_count,
            } => {
                if new_occupied {
                    rows[row_index] |= bit;
                    *occupied_count += 1;
                    if *occupied_count == BLOCKS_PER_SECTION {
                        *self = Self::Full;
                    }
                } else {
                    rows[row_index] &= !bit;
                    *occupied_count -= 1;
                    if *occupied_count == 0 {
                        *self = Self::Empty;
                    }
                }
            }
        }
    }

    fn contains(&self, x: usize, y: usize, z: usize) -> bool {
        debug_assert!(x < BlockPalette::SIZE);
        debug_assert!(y < BlockPalette::SIZE);
        debug_assert!(z < BlockPalette::SIZE);

        match self {
            Self::Unknown | Self::Full => true,
            Self::Empty => false,
            Self::Mixed { rows, .. } => rows[y * BlockPalette::SIZE + z] & (1_u16 << x) != 0,
        }
    }

    fn box_is_clear(
        &self,
        min_x: usize,
        max_x: usize,
        min_y: usize,
        max_y: usize,
        min_z: usize,
        max_z: usize,
    ) -> bool {
        debug_assert!(min_x <= max_x && max_x < BlockPalette::SIZE);
        debug_assert!(min_y <= max_y && max_y < BlockPalette::SIZE);
        debug_assert!(min_z <= max_z && max_z < BlockPalette::SIZE);

        let Self::Mixed { rows, .. } = self else {
            return matches!(self, Self::Empty);
        };
        let below_max = if max_x == u16::BITS as usize - 1 {
            u16::MAX
        } else {
            (1_u16 << (max_x + 1)) - 1
        };
        let x_mask = below_max & (u16::MAX << min_x);
        for y in min_y..=max_y {
            for z in min_z..=max_z {
                if rows[y * BlockPalette::SIZE + z] & x_mask != 0 {
                    return false;
                }
            }
        }
        true
    }
}

fn is_stable_vanilla_air(state: BlockStateId) -> bool {
    // The cached air flag avoids three registry lookups for the common non-air state.
    state.is_air()
        && (state == vanilla_blocks::AIR.default_state()
            || state == vanilla_blocks::CAVE_AIR.default_state()
            || state == vanilla_blocks::VOID_AIR.default_state())
}

impl Sections {
    /// Creates a new `Sections` from a box of owned `ChunkSection`s.
    #[must_use]
    pub fn from_owned(sections: Box<[ChunkSection]>) -> Self {
        let randomly_ticking_sections = Arc::new(RandomTickSectionBits::new(sections.len()));
        let holders: Box<[SectionHolder]> = sections
            .into_vec()
            .into_iter()
            .enumerate()
            .map(|(section_index, section)| {
                SectionHolder::with_random_tick_index(
                    section,
                    Arc::clone(&randomly_ticking_sections),
                    section_index,
                )
            })
            .collect();
        Self {
            sections: holders,
            randomly_ticking_sections,
        }
    }

    /// Returns the shared lock-free random-tick section index.
    #[must_use]
    pub(crate) const fn random_tick_sections(&self) -> &Arc<RandomTickSectionBits> {
        &self.randomly_ticking_sections
    }

    /// Gets a block at a relative position in the chunk.
    #[must_use]
    pub fn get_relative_block(
        &self,
        relative_x: usize,
        relative_y: usize,
        relative_z: usize,
    ) -> Option<BlockStateId> {
        debug_assert!(relative_x < BlockPalette::SIZE);
        debug_assert!(relative_z < BlockPalette::SIZE);

        let section_index = relative_y / BlockPalette::SIZE;
        let relative_y = relative_y % BlockPalette::SIZE;
        self.sections.get(section_index).map(|section| {
            section
                .read()
                .states
                .get(relative_x, relative_y, relative_z)
        })
    }

    /// Reads an entire column at `(x, z)` across all sections into a caller-owned buffer.
    ///
    /// Holds each section's read lock once for 16 Y reads instead of acquiring
    /// a lock per block. Indexed by `relative_y` (0 = chunk min-y).
    /// The buffer is resized if needed and reused across calls to avoid allocation.
    pub fn read_column_into(&self, x: usize, z: usize, buf: &mut Vec<BlockStateId>) {
        debug_assert!(x < BlockPalette::SIZE);
        debug_assert!(z < BlockPalette::SIZE);

        let total = self.sections.len() * 16;
        if buf.len() != total {
            buf.resize(total, BlockStateId::default());
        }
        self.read_column_prefix_into(x, z, self.sections.len(), buf);
    }

    /// Copies the first `section_count` sections of the column into reusable scratch
    pub(crate) fn read_column_prefix_into<'a>(
        &self,
        x: usize,
        z: usize,
        section_count: usize,
        scratch: &'a mut [BlockStateId],
    ) -> &'a mut [BlockStateId] {
        const DIM: usize = BlockPalette::SIZE;
        let sections = &self.sections[..section_count];
        let output = &mut scratch[..section_count * DIM];

        let (columns, _) = output.as_chunks_mut::<DIM>();
        for (holder, column) in sections.iter().zip(columns) {
            holder.read().states.copy_column_into(x, z, column);
        }

        output
    }

    /// Reads all biome palette values into a flat array.
    ///
    /// Indexed as `[section_idx * 64 + qy * 16 + qz * 4 + qx]`.
    /// Holds each section's read lock once for all 64 biome reads.
    #[must_use]
    pub fn read_all_biomes(&self) -> Box<[u16]> {
        let total = self.sections.len() * 64;
        let mut biomes = vec![0u16; total];
        for (i, holder) in self.sections.iter().enumerate() {
            let guard = holder.read();
            let base = i * 64;
            for qy in 0..4 {
                for qz in 0..4 {
                    for qx in 0..4 {
                        biomes[base + qy * 16 + qz * 4 + qx] = guard.biomes.get(qx, qy, qz);
                    }
                }
            }
        }
        biomes.into_boxed_slice()
    }

    /// Visits every biome palette value in section order while holding each
    /// section's read lock once.
    /// Visits every distinct biome ID stored in this chunk's sections.
    pub fn for_each_unique_biome_id(&self, mut visitor: impl FnMut(u16)) {
        for holder in &self.sections {
            holder.read().biomes.for_each_unique_value(&mut visitor);
        }
    }

    /// Returns whether each real chunk section contains no non-air blocks.
    #[must_use]
    pub fn section_emptiness_map(&self) -> Box<[bool]> {
        self.sections.iter().map(SectionHolder::is_empty).collect()
    }

    /// Returns block-light source positions in `ScalableLux` section/local-index order.
    #[must_use]
    pub fn block_light_sources(&self, chunk_pos: ChunkPos, min_y: i32) -> Vec<BlockPos> {
        let mut sources = Vec::new();
        let chunk_min_x = chunk_pos.0.x * BlockPalette::SIZE as i32;
        let chunk_min_z = chunk_pos.0.y * BlockPalette::SIZE as i32;

        for (section_index, section) in self.sections.iter().enumerate() {
            let section_min_y = min_y + (section_index * BlockPalette::SIZE) as i32;
            section.read().append_block_light_sources(
                chunk_min_x,
                section_min_y,
                chunk_min_z,
                &mut sources,
            );
        }

        sources
    }

    /// Writes a full chunk's column-major block buffer (`[local_x * 16 + local_z][relative_y]`)
    /// into sections, locking each non-air section once and keeping homogeneous sections compact.
    pub(crate) fn write_column_major_blocks(&self, columns: &[BlockStateId], height: usize) {
        const DIM: usize = BlockPalette::SIZE;
        let air = BlockStateId::default();

        for (section_idx, holder) in self.sections.iter().enumerate() {
            let y_base = section_idx * DIM;
            let first = columns[y_base];
            let mut homogeneous = true;
            'check: for col in 0..(DIM * DIM) {
                let slice = &columns[col * height + y_base..col * height + y_base + DIM];
                for &state in slice {
                    if state != first {
                        homogeneous = false;
                        break 'check;
                    }
                }
            }

            if homogeneous {
                if first != air {
                    let mut guard = holder.write();
                    guard.states = BlockPalette::Homogeneous(first);
                    guard.recalculate_counts();
                }
                continue;
            }

            let mut blocks = Vec::with_capacity(BlockPalette::VOLUME);
            blocks.resize_with(BlockPalette::VOLUME, || AtomicU16::new(0));
            for local_x in 0..DIM {
                for local_z in 0..DIM {
                    let col_slice = &columns[(local_x * DIM + local_z) * height + y_base..];
                    let xz_base = local_z * DIM + local_x;
                    for local_y in 0..DIM {
                        *blocks[local_y * DIM * DIM + xz_base].get_mut() = col_slice[local_y].0;
                    }
                }
            }
            let mut guard = holder.write();
            guard.counts_valid = false;
            guard.states = BlockPalette::Building(BuildingCube::from_atomics(blocks));
        }
    }

    /// Writes multiple blocks in one column, holding each section's write guard
    /// across all writes to that section. Most efficient when blocks are grouped
    /// by section (e.g. descending `relative_y` from a top-to-bottom scan).
    pub fn write_column_blocks(&self, x: usize, z: usize, blocks: &[(usize, BlockStateId)]) {
        const DIM: usize = BlockPalette::SIZE;
        debug_assert!(x < DIM);
        debug_assert!(z < DIM);

        let mut i = 0;
        while i < blocks.len() {
            let section_idx = blocks[i].0 / DIM;
            let mut guard = self.sections[section_idx].write();
            guard.counts_valid = false;
            guard.states.enter_building_mode();
            let Some(cube) = guard.states.as_building_atomics() else {
                unreachable!("just entered building mode")
            };
            let xz_base = z * DIM + x;
            while i < blocks.len() && blocks[i].0 / DIM == section_idx {
                let (rel_y, value) = blocks[i];
                let local_y = rel_y % DIM;
                cube[local_y * DIM * DIM + xz_base].store(value.0, Ordering::Relaxed);
                i += 1;
            }
        }
    }

    /// Writes a batch of blocks at arbitrary positions, holding each section's
    /// write guard across consecutive entries in the same section. Blocks should
    /// be roughly grouped by section index for best performance.
    ///
    /// Each touched section enters worldgen Building mode (raw cube, no palette
    /// tracking) so writes are O(1) stores. `recalculate_counts` finalizes.
    pub fn write_block_batch(&self, blocks: &[(usize, usize, usize, BlockStateId)]) {
        const DIM: usize = BlockPalette::SIZE;
        let mut i = 0;
        while i < blocks.len() {
            let section_idx = blocks[i].1 / DIM;
            let mut guard = self.sections[section_idx].write();
            guard.counts_valid = false;
            guard.states.enter_building_mode();
            let Some(cube) = guard.states.as_building_atomics() else {
                // enter_building_mode just transitioned to Building.
                unreachable!("just entered building mode")
            };
            while i < blocks.len() && blocks[i].1 / DIM == section_idx {
                let (x, rel_y, z, value) = blocks[i];
                let local_y = rel_y % DIM;
                cube[local_y * DIM * DIM + z * DIM + x].store(value.0, Ordering::Relaxed);
                i += 1;
            }
        }
    }

    /// Writes a batch of blocks while maintaining section counters and palette state.
    ///
    /// Blocks should be grouped by section index so each touched section only needs
    /// one write guard.
    pub(crate) fn write_tracked_block_batch(&self, blocks: &[(usize, usize, usize, BlockStateId)]) {
        const DIM: usize = BlockPalette::SIZE;
        let mut i = 0;
        while i < blocks.len() {
            let section_idx = blocks[i].1 / DIM;
            let mut guard = self.sections[section_idx].write();
            while i < blocks.len() && blocks[i].1 / DIM == section_idx {
                let (x, relative_y, z, value) = blocks[i];
                guard.set_block_state(x, relative_y % DIM, z, value);
                i += 1;
            }
        }
    }

    /// Sets a block at a relative position in the chunk and keeps section
    /// counters/palette serialization ready.
    pub fn set_relative_block(
        &self,
        relative_x: usize,
        relative_y: usize,
        relative_z: usize,
        value: BlockStateId,
    ) {
        debug_assert!(relative_x < BlockPalette::SIZE);
        debug_assert!(relative_z < BlockPalette::SIZE);

        let idx = relative_y / BlockPalette::SIZE;
        let relative_y = relative_y % BlockPalette::SIZE;
        let mut guard = self.sections[idx].write();
        guard.set_block_state(relative_x, relative_y, relative_z, value);
    }

    /// Sets a block during worldgen using the raw building palette path.
    ///
    /// Callers must finalize by recounting touched sections before save,
    /// promotion, or packet serialization.
    pub(crate) fn set_relative_block_for_generation(
        &self,
        relative_x: usize,
        relative_y: usize,
        relative_z: usize,
        value: BlockStateId,
    ) {
        debug_assert!(relative_x < BlockPalette::SIZE);
        debug_assert!(relative_z < BlockPalette::SIZE);

        let idx = relative_y / BlockPalette::SIZE;
        let relative_y = relative_y % BlockPalette::SIZE;
        let mut guard = self.sections[idx].write();
        guard.set_block_state_for_generation(relative_x, relative_y, relative_z, value);
    }
}

/// A chunk section.
///
/// Contains a 16x16x16 cube of block states and biomes, along with cached
/// counts for optimization (similar to vanilla's `LevelChunkSection`).
#[derive(Debug)]
pub struct ChunkSection {
    /// The block states in the section.
    states: BlockPalette,
    /// The biomes in the section.
    pub biomes: BiomePalette,
    /// Number of non-air blocks in this section (0-4096).
    /// Used to quickly check if a section is empty.
    non_empty_block_count: u16,
    /// Number of fluid-containing blocks in this section (0-4096).
    /// Includes water, lava, and waterlogged blocks.
    fluid_count: u16,
    /// Number of randomly-ticking blocks in this section (0-4096).
    pub ticking_block_count: u16,
    /// Number of randomly-ticking fluids in this section (0-4096).
    ticking_fluid_count: u16,
    /// Conservative spatial certificate for immutable Vanilla air.
    stable_air_occupancy: StableAirOccupancy,
    /// True once cached counters and palette finalization are up to date.
    counts_valid: bool,
}

impl ChunkSection {
    /// Creates a new chunk section with the given block states and biomes.
    ///
    /// Note: You must call `recalculate_counts()` after creation to initialize
    /// the cached counters if the states palette contains non-air blocks.
    #[must_use]
    pub const fn new_with_biomes(states: BlockPalette, biomes: BiomePalette) -> Self {
        Self {
            states,
            biomes,
            non_empty_block_count: 0,
            fluid_count: 0,
            ticking_block_count: 0,
            ticking_fluid_count: 0,
            stable_air_occupancy: StableAirOccupancy::Unknown,
            counts_valid: false,
        }
    }

    /// Creates a new empty chunk section.
    #[must_use]
    pub fn new_empty() -> Self {
        let plains_id = vanilla_biomes::PLAINS.id() as u16;
        Self {
            states: BlockPalette::Homogeneous(BlockStateId(0)),
            biomes: BiomePalette::Homogeneous(plains_id),
            non_empty_block_count: 0,
            fluid_count: 0,
            ticking_block_count: 0,
            ticking_fluid_count: 0,
            stable_air_occupancy: StableAirOccupancy::Empty,
            counts_valid: true,
        }
    }

    /// Returns the section's read-only block palette.
    #[must_use]
    pub(crate) const fn states(&self) -> &BlockPalette {
        &self.states
    }

    pub(crate) const fn counts_valid(&self) -> bool {
        self.counts_valid
    }

    pub(crate) const fn states_mut(&mut self) -> &mut BlockPalette {
        self.counts_valid = false;
        &mut self.states
    }

    /// Reads a random-tick sample, skipping certified immutable Vanilla air.
    ///
    /// The occupancy rows avoid touching the much larger block cube for air
    /// samples. Unknown occupancy still reads the live palette.
    #[must_use]
    pub(crate) fn random_tick_sample(&self, x: usize, y: usize, z: usize) -> Option<BlockStateId> {
        if !self.stable_air_occupancy.contains(x, y, z) {
            return None;
        }
        Some(self.states.get(x, y, z))
    }

    /// Returns true if this section contains no non-air blocks.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.non_empty_block_count == 0
    }

    /// Returns true if this section contains any randomly-ticking blocks or fluids.
    #[must_use]
    pub const fn is_randomly_ticking(&self) -> bool {
        self.is_randomly_ticking_blocks() || self.is_randomly_ticking_fluids()
    }

    /// Returns true if this section contains any randomly-ticking blocks.
    #[must_use]
    pub const fn is_randomly_ticking_blocks(&self) -> bool {
        self.ticking_block_count > 0
    }

    /// Returns true if this section contains any randomly-ticking fluids.
    #[must_use]
    pub const fn is_randomly_ticking_fluids(&self) -> bool {
        self.ticking_fluid_count > 0
    }

    /// Returns true if this section's palette may contain block-light sources.
    #[must_use]
    pub fn maybe_has_block_light_sources(&self) -> bool {
        !self.is_empty()
            && self
                .states
                .maybe_has(|state| state.get_light_emission() > 0)
    }

    /// Returns whether this section may need Vanilla's expanded collision cursor boundary.
    ///
    /// Dynamic Vanilla states have no cached collision shape, so Vanilla treats all of them as
    /// potentially large. Plugin-owned states receive the same conservative treatment because
    /// their behavior may supply a collision shape that is not represented by extracted data.
    #[must_use]
    pub(crate) fn maybe_has_special_colliding_blocks(&self) -> bool {
        self.states
            .maybe_has(block_state_may_expand_collision_cursor)
    }

    /// Returns whether collision behavior calls for this section must observe live block states.
    ///
    /// Steel owns and audits the frozen `minecraft` behavior table. Plugin-owned block behavior
    /// may mutate other positions while resolving a shape, so those sections cannot use a block
    /// state snapshot across callbacks.
    #[must_use]
    pub(crate) fn maybe_has_extensible_collision_behavior(&self) -> bool {
        self.states
            .maybe_has(block_state_has_extensible_collision_behavior)
    }

    /// Returns whether every block in one inclusive local box is immutable Vanilla air.
    #[must_use]
    pub(crate) fn stable_air_box_is_clear(
        &self,
        min_x: usize,
        max_x: usize,
        min_y: usize,
        max_y: usize,
        min_z: usize,
        max_z: usize,
    ) -> bool {
        self.stable_air_occupancy
            .box_is_clear(min_x, max_x, min_y, max_y, min_z, max_z)
    }

    fn invalidate_stable_air_occupancy(&mut self) {
        self.stable_air_occupancy = StableAirOccupancy::Unknown;
    }

    /// Appends block-light source positions in `ScalableLux` local-index order.
    pub fn append_block_light_sources(
        &self,
        chunk_min_x: i32,
        section_min_y: i32,
        chunk_min_z: i32,
        sources: &mut Vec<BlockPos>,
    ) {
        if !self.maybe_has_block_light_sources() {
            return;
        }

        for local_index in 0..BlockPalette::VOLUME {
            let state = self.states.get_at_index(local_index);
            if state.get_light_emission() == 0 {
                continue;
            }

            sources.push(BlockPos::new(
                chunk_min_x + (local_index & 15) as i32,
                section_min_y + (local_index >> 8) as i32,
                chunk_min_z + ((local_index >> 4) & 15) as i32,
            ));
        }
    }

    /// Returns the number of non-air blocks in this section.
    #[must_use]
    pub const fn non_empty_block_count(&self) -> u16 {
        self.non_empty_block_count
    }

    /// Returns the number of fluid-containing blocks in this section.
    #[must_use]
    pub const fn fluid_count(&self) -> u16 {
        self.fluid_count
    }

    /// Returns if the chunk has fluid.
    #[must_use]
    pub const fn has_fluid(&self) -> bool {
        self.fluid_count > 0
    }

    /// Returns the number of randomly-ticking blocks in this section.
    #[must_use]
    pub const fn ticking_block_count(&self) -> u16 {
        self.ticking_block_count
    }

    /// Returns the number of randomly-ticking fluids in this section.
    #[must_use]
    pub const fn ticking_fluid_count(&self) -> u16 {
        self.ticking_fluid_count
    }

    /// Recalculates cached counters from extracted per-state metadata.
    ///
    /// Iterates the palette (`O(palette_size)`) rather than every cube cell
    /// (`O(4096)`): each block-state appears at most once in the palette and
    /// carries its own occurrence count, so we just classify each unique state
    /// and multiply by its count. Mirrors Moonrise's `BlockCountingBitStorage`.
    /// For a `Homogeneous` section that's a single classify; for typical
    /// `Heterogeneous` sections palette is well under 16 entries.
    pub fn recalculate_counts(&mut self) {
        self.recalculate_counts_from_palette(Self::block_state_section_counts);
    }

    fn recalculate_counts_from_palette(
        &mut self,
        mut counts_for_state: impl FnMut(BlockStateId) -> BlockStateSectionCounts,
    ) {
        self.states.finalize_building();
        let stable_air_occupancy = StableAirOccupancy::from_palette(&self.states);

        let mut non_empty: u16 = 0;
        let mut fluid: u16 = 0;
        let mut ticking_blocks: u16 = 0;
        let mut ticking_fluids: u16 = 0;

        match &self.states {
            BlockPalette::Homogeneous(state) => {
                let counts = counts_for_state(*state);
                Self::accumulate_counter_traits(
                    &mut non_empty,
                    &mut fluid,
                    &mut ticking_blocks,
                    &mut ticking_fluids,
                    counts,
                    BLOCKS_PER_SECTION,
                );
            }
            BlockPalette::Heterogeneous(data) => {
                for &(state, count) in data.palette() {
                    let counts = counts_for_state(state);
                    Self::accumulate_counter_traits(
                        &mut non_empty,
                        &mut fluid,
                        &mut ticking_blocks,
                        &mut ticking_fluids,
                        counts,
                        count,
                    );
                }
            }
            BlockPalette::Building(_) => unreachable!("finalize_building was just called"),
        }

        self.non_empty_block_count = non_empty;
        self.fluid_count = fluid;
        self.ticking_block_count = ticking_blocks;
        self.ticking_fluid_count = ticking_fluids;
        self.stable_air_occupancy = stable_air_occupancy;
        self.counts_valid = true;
    }

    const fn accumulate_counter_traits(
        non_empty: &mut u16,
        fluid: &mut u16,
        ticking_blocks: &mut u16,
        ticking_fluids: &mut u16,
        counts: BlockStateSectionCounts,
        block_count: u16,
    ) {
        if !counts.is_air {
            *non_empty += block_count;
        }
        if counts.has_fluid {
            *fluid += block_count;
        }
        if counts.randomly_ticking_block {
            *ticking_blocks += block_count;
        }
        if counts.randomly_ticking_fluid {
            *ticking_fluids += block_count;
        }
    }

    /// Whether this section's palette contains any POI-type block state.
    ///
    /// Lets the Full-stage POI populate skip the full 4096-block
    /// `scan_and_populate` for the overwhelming majority of sections
    /// (stone/dirt/air) that hold no POI blocks — a palette scan of `O(≤16)`
    /// instead of `O(4096)`. Mirrors vanilla's `LevelChunkSection.maybeHas`.
    #[must_use]
    pub fn contains_poi(&self) -> bool {
        let poi = &REGISTRY.poi_types;
        match &self.states {
            BlockPalette::Homogeneous(state) => poi.is_poi_state(*state),
            BlockPalette::Heterogeneous(data) => data
                .palette()
                .iter()
                .any(|(state, _)| poi.is_poi_state(*state)),
            // Not yet finalized (only happens mid-worldgen, not at promotion);
            // fall back to scanning rather than risk missing a POI.
            BlockPalette::Building(_) => true,
        }
    }

    /// Sets a block state and updates the cached counters.
    ///
    /// Returns the old block state.
    ///
    pub fn set_block_state(
        &mut self,
        x: usize,
        y: usize,
        z: usize,
        new_state: BlockStateId,
    ) -> BlockStateId {
        self.ensure_counter_ready_for_delta();
        let old_state = self.states.set(x, y, z, new_state);

        if old_state != new_state {
            let old_counts = Self::block_state_section_counts(old_state);
            let new_counts = Self::block_state_section_counts(new_state);
            self.apply_count_change(old_counts, new_counts);
            self.stable_air_occupancy
                .record_change(x, y, z, old_state, new_state);
        }

        old_state
    }

    /// Sets a block state through the raw worldgen building path.
    ///
    /// Returns the old block state. Cached counters are intentionally not
    /// updated; callers must recount before light, promotion, save, or packet
    /// serialization.
    pub(crate) fn set_block_state_for_generation(
        &mut self,
        x: usize,
        y: usize,
        z: usize,
        new_state: BlockStateId,
    ) -> BlockStateId {
        self.counts_valid = false;
        self.invalidate_stable_air_occupancy();
        self.states.enter_building_mode();
        self.states.set(x, y, z, new_state)
    }

    /// Returns the cached-counter traits for a block state.
    pub(crate) fn block_state_section_counts(state: BlockStateId) -> BlockStateSectionCounts {
        let metadata = state.get_ticking_metadata();
        BlockStateSectionCounts {
            is_air: metadata.is_air(),
            has_fluid: metadata.has_fluid(),
            randomly_ticking_block: metadata.randomly_ticking_block(),
            randomly_ticking_fluid: metadata.randomly_ticking_fluid(),
        }
    }

    pub(crate) fn finalize_generation_counts_if_needed(&mut self) {
        if !self.counts_valid || matches!(&self.states, BlockPalette::Building(_)) {
            self.recalculate_counts();
        }
    }

    fn ensure_counter_ready_for_delta(&mut self) {
        if !self.counts_valid || matches!(&self.states, BlockPalette::Building(_)) {
            log::debug!(
                "finalizing worldgen Building palette before applying a counter-aware \
                 block-state delta"
            );
            self.recalculate_counts();
        }
    }

    const fn apply_count_change(
        &mut self,
        old_counts: BlockStateSectionCounts,
        new_counts: BlockStateSectionCounts,
    ) {
        if !old_counts.is_air && new_counts.is_air {
            self.non_empty_block_count -= 1;
        } else if old_counts.is_air && !new_counts.is_air {
            self.non_empty_block_count += 1;
        }

        if old_counts.has_fluid && !new_counts.has_fluid {
            self.fluid_count -= 1;
        } else if !old_counts.has_fluid && new_counts.has_fluid {
            self.fluid_count += 1;
        }

        if old_counts.randomly_ticking_block && !new_counts.randomly_ticking_block {
            self.ticking_block_count -= 1;
        } else if !old_counts.randomly_ticking_block && new_counts.randomly_ticking_block {
            self.ticking_block_count += 1;
        }

        if old_counts.randomly_ticking_fluid && !new_counts.randomly_ticking_fluid {
            self.ticking_fluid_count -= 1;
        } else if !old_counts.randomly_ticking_fluid && new_counts.randomly_ticking_fluid {
            self.ticking_fluid_count += 1;
        }
    }

    /// Writes the chunk section to a writer.
    ///
    /// # Panics
    /// - If the writer fails to write.
    pub fn write(&self, writer: &mut Cursor<Vec<u8>>) {
        self.non_empty_block_count
            .write(writer)
            .expect("Failed to write block count");
        self.fluid_count
            .write(writer)
            .expect("Failed to write fluid count");

        self.states
            .write(writer)
            .expect("Failed to write block states");
        self.biomes.write(writer).expect("Failed to write biomes");
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;
    use steel_registry::vanilla_blocks;

    use super::*;
    use crate::behavior::init_behaviors;

    const SECTION_MAX_LOCAL_COORDINATE: usize = BlockPalette::SIZE - 1;

    fn plains_biomes() -> BiomePalette {
        BiomePalette::Homogeneous(vanilla_biomes::PLAINS.id() as u16)
    }

    fn init_test_behaviors() {
        init_vanilla_registry();
        init_behaviors();
    }

    fn entire_section_is_stable_air(section: &ChunkSection) -> bool {
        section.stable_air_box_is_clear(
            0,
            SECTION_MAX_LOCAL_COORDINATE,
            0,
            SECTION_MAX_LOCAL_COORDINATE,
            0,
            SECTION_MAX_LOCAL_COORDINATE,
        )
    }

    #[test]
    fn stable_air_occupancy_tracks_canonical_air_and_non_air_transitions() {
        init_test_behaviors();
        let mut section = ChunkSection::new_empty();

        assert!(entire_section_is_stable_air(&section));
        section.set_block_state(2, 3, 4, vanilla_blocks::CAVE_AIR.default_state());
        section.set_block_state(5, 6, 7, vanilla_blocks::VOID_AIR.default_state());
        assert!(entire_section_is_stable_air(&section));

        section.set_block_state(2, 3, 4, vanilla_blocks::STONE.default_state());
        assert!(!section.stable_air_box_is_clear(2, 2, 3, 3, 4, 4));
        assert!(section.stable_air_box_is_clear(3, 3, 3, 3, 4, 4));
        section.set_block_state(2, 3, 4, vanilla_blocks::AIR.default_state());
        assert!(entire_section_is_stable_air(&section));

        let mut full = ChunkSection::new_with_biomes(
            BlockPalette::Homogeneous(vanilla_blocks::STONE.default_state()),
            plains_biomes(),
        );
        full.recalculate_counts();
        assert!(!full.stable_air_box_is_clear(0, 0, 0, 0, 0, 0));
        full.set_block_state(0, 0, 0, vanilla_blocks::AIR.default_state());
        assert!(full.stable_air_box_is_clear(0, 0, 0, 0, 0, 0));
        assert!(!full.stable_air_box_is_clear(1, 1, 0, 0, 0, 0));
        full.set_block_state(0, 0, 0, vanilla_blocks::STONE.default_state());
        assert!(!full.stable_air_box_is_clear(0, 0, 0, 0, 0, 0));
    }

    #[test]
    fn arbitrary_palette_mutation_invalidates_stable_air_certificate_until_recount() {
        init_test_behaviors();
        let holder = SectionHolder::new(ChunkSection::new_empty());
        {
            let mut guard = holder.write();
            guard.states.enter_building_mode();
        }
        assert!(!entire_section_is_stable_air(&holder.read()));

        holder.write().recalculate_counts();
        assert!(entire_section_is_stable_air(&holder.read()));
    }

    #[test]
    fn write_guard_setter_keeps_stable_air_occupancy_tracked() {
        const LOCAL_X: usize = 2;
        const LOCAL_Y: usize = 3;
        const LOCAL_Z: usize = 4;

        init_test_behaviors();
        let holder = SectionHolder::new(ChunkSection::new_empty());

        holder.write().set_block_state(
            LOCAL_X,
            LOCAL_Y,
            LOCAL_Z,
            vanilla_blocks::STONE.default_state(),
        );
        assert!(
            !holder
                .read()
                .stable_air_box_is_clear(LOCAL_X, LOCAL_X, LOCAL_Y, LOCAL_Y, LOCAL_Z, LOCAL_Z,)
        );

        holder.write().set_block_state(
            LOCAL_X,
            LOCAL_Y,
            LOCAL_Z,
            vanilla_blocks::AIR.default_state(),
        );
        assert!(entire_section_is_stable_air(&holder.read()));
    }

    #[test]
    fn raw_bulk_writes_invalidate_stable_air_certificate_until_recount() {
        init_test_behaviors();
        let sections = Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice());
        let holder = &sections.sections[0];

        sections.write_block_batch(&[(1, 2, 3, vanilla_blocks::STONE.default_state())]);
        assert!(!entire_section_is_stable_air(&holder.read()));
        holder.write().recalculate_counts();
        assert!(!holder.read().stable_air_box_is_clear(1, 1, 2, 2, 3, 3));

        sections.write_column_blocks(1, 3, &[(2, vanilla_blocks::AIR.default_state())]);
        assert!(!entire_section_is_stable_air(&holder.read()));
        holder.write().recalculate_counts();
        assert!(entire_section_is_stable_air(&holder.read()));
    }

    #[test]
    fn recount_uses_homogeneous_palette_frequency() {
        init_test_behaviors();

        let mut section = ChunkSection::new_with_biomes(
            BlockPalette::Homogeneous(vanilla_blocks::LAVA.default_state()),
            plains_biomes(),
        );

        section.recalculate_counts();

        assert_eq!(section.non_empty_block_count(), BLOCKS_PER_SECTION);
        assert_eq!(section.fluid_count(), BLOCKS_PER_SECTION);
        assert_eq!(section.ticking_block_count(), BLOCKS_PER_SECTION);
        assert_eq!(section.ticking_fluid_count(), BLOCKS_PER_SECTION);
    }

    #[test]
    fn recount_uses_heterogeneous_palette_frequencies() {
        init_test_behaviors();

        let air = vanilla_blocks::AIR.default_state();
        let stone = vanilla_blocks::STONE.default_state();
        let water = vanilla_blocks::WATER.default_state();
        let lava = vanilla_blocks::LAVA.default_state();
        let mut cube = Box::new([[[air; 16]; 16]; 16]);

        cube[0][0][0] = stone;
        cube[1][0][0] = stone;
        cube[2][0][0] = water;
        cube[3][0][0] = water;
        cube[4][0][0] = water;
        cube[5][0][0] = lava;

        let mut section =
            ChunkSection::new_with_biomes(BlockPalette::from_cube(cube), plains_biomes());

        section.recalculate_counts();

        assert_eq!(section.non_empty_block_count(), 6);
        assert_eq!(section.fluid_count(), 4);
        assert_eq!(section.ticking_block_count(), 1);
        assert_eq!(section.ticking_fluid_count(), 1);
    }

    #[test]
    fn holder_keeps_random_tick_eligibility_in_sync() {
        init_test_behaviors();

        let mut loaded_section = ChunkSection::new_with_biomes(
            BlockPalette::Homogeneous(vanilla_blocks::LAVA.default_state()),
            plains_biomes(),
        );
        loaded_section.recalculate_counts();
        let loaded_holder = SectionHolder::new(loaded_section);
        assert!(loaded_holder.is_randomly_ticking());

        let holder = SectionHolder::new(ChunkSection::new_empty());
        {
            let mut section = holder.write();
            section.set_block_state(0, 0, 0, vanilla_blocks::LAVA.default_state());
            assert_eq!(section.ticking_block_count(), 1);
            assert_eq!(section.ticking_fluid_count(), 1);
        }
        assert!(holder.is_randomly_ticking());

        {
            let Some(mut section) = holder.try_write() else {
                panic!("uncontended section write lock was unavailable");
            };
            section.set_block_state(0, 0, 0, vanilla_blocks::AIR.default_state());
            assert_eq!(section.ticking_block_count(), 0);
            assert_eq!(section.ticking_fluid_count(), 0);
        }
        assert!(!holder.is_randomly_ticking());
    }

    #[test]
    fn shared_random_tick_section_bits_follow_cross_word_updates() {
        init_test_behaviors();
        let sections = Sections::from_owned(
            (0..65)
                .map(|_| ChunkSection::new_empty())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        );
        let bits = Arc::clone(sections.random_tick_sections());
        assert!(bits.is_empty());

        {
            let mut section = sections.sections[64].write();
            section.set_block_state(0, 0, 0, vanilla_blocks::LAVA.default_state());
        }
        assert_eq!(bits.next(0), Some(64));

        {
            let mut section = sections.sections[1].write();
            section.set_block_state(0, 0, 0, vanilla_blocks::LAVA.default_state());
        }
        assert_eq!(bits.next(0), Some(1));
        assert_eq!(bits.next(2), Some(64));

        {
            let mut section = sections.sections[1].write();
            section.set_block_state(0, 0, 0, vanilla_blocks::AIR.default_state());
        }
        assert_eq!(bits.next(0), Some(64));

        {
            let mut section = sections.sections[64].write();
            section.set_block_state(0, 0, 0, vanilla_blocks::AIR.default_state());
        }
        assert!(bits.is_empty());
    }

    #[test]
    fn generation_recount_publishes_random_tick_section_bit() {
        init_test_behaviors();
        let sections = Sections::from_owned(vec![ChunkSection::new_empty()].into_boxed_slice());
        let bits = Arc::clone(sections.random_tick_sections());

        {
            let mut section = sections.sections[0].write();
            section.set_block_state_for_generation(0, 0, 0, vanilla_blocks::LAVA.default_state());
        }
        assert!(bits.is_empty());

        {
            let mut section = sections.sections[0].write();
            section.finalize_generation_counts_if_needed();
        }
        assert_eq!(bits.next(0), Some(0));
    }

    #[test]
    fn counter_aware_write_recounts_building_palette_before_delta() {
        init_test_behaviors();

        let air = vanilla_blocks::AIR.default_state();
        let stone = vanilla_blocks::STONE.default_state();
        let mut section = ChunkSection::new_empty();

        section.set_block_state_for_generation(0, 0, 0, stone);
        assert_eq!(section.non_empty_block_count(), 0);

        let old_state = section.set_block_state(0, 0, 0, air);

        assert_eq!(old_state, stone);
        assert_eq!(section.non_empty_block_count(), 0);

        let old_state = section.set_block_state(0, 0, 0, stone);

        assert_eq!(old_state, air);
        assert_eq!(section.non_empty_block_count(), 1);
    }

    #[test]
    fn stable_air_occupancy_from_palette_matches_across_bit_widths() {
        init_test_behaviors();

        let air = vanilla_blocks::AIR.default_state();
        let cave_air = vanilla_blocks::CAVE_AIR.default_state();
        let void_air = vanilla_blocks::VOID_AIR.default_state();
        let solids = [
            vanilla_blocks::STONE.default_state(),
            vanilla_blocks::GRANITE.default_state(),
            vanilla_blocks::DIORITE.default_state(),
            vanilla_blocks::ANDESITE.default_state(),
            vanilla_blocks::DIRT.default_state(),
            vanilla_blocks::COBBLESTONE.default_state(),
            vanilla_blocks::OAK_PLANKS.default_state(),
            vanilla_blocks::SPRUCE_PLANKS.default_state(),
            vanilla_blocks::BIRCH_PLANKS.default_state(),
            vanilla_blocks::JUNGLE_PLANKS.default_state(),
            vanilla_blocks::ACACIA_PLANKS.default_state(),
            vanilla_blocks::DARK_OAK_PLANKS.default_state(),
            vanilla_blocks::SAND.default_state(),
            vanilla_blocks::GRAVEL.default_state(),
            vanilla_blocks::GOLD_ORE.default_state(),
            vanilla_blocks::IRON_ORE.default_state(),
            vanilla_blocks::COAL_ORE.default_state(),
            vanilla_blocks::OAK_LOG.default_state(),
        ];

        // Cover bits = 1 (2 states, both air-first and solid-first), 2 (4 states), 4 (8 states),
        // 8 (20 states, multiple air variants), and 16 (>256 states).
        let many_solids: Vec<BlockStateId> = (1_u16..=260)
            .map(BlockStateId)
            .filter(|&state| !is_stable_vanilla_air(state))
            .collect();
        let cases: &[(&[BlockStateId], &[BlockStateId])] = &[
            (&[air], &solids[..1]),
            (&[solids[0]], &[air]),
            (&[air, cave_air], &solids[..2]),
            (&[air, cave_air, void_air], &solids[..5]),
            (&[air, cave_air, void_air], &solids[..17]),
            (&[air, cave_air, void_air], &many_solids),
        ];

        for &(first_group, second_group) in cases {
            let mut cube = Box::new([[[first_group[0]; 16]; 16]; 16]);
            let all: Vec<BlockStateId> = first_group
                .iter()
                .chain(second_group.iter())
                .copied()
                .collect();
            for (y, plane) in cube.iter_mut().enumerate() {
                for (z, row) in plane.iter_mut().enumerate() {
                    for (x, cell) in row.iter_mut().enumerate() {
                        *cell = all[(y * 257 + z * 17 + x * 3) % all.len()];
                    }
                }
            }

            let palette = BlockPalette::from_cube(cube);
            let mut section = ChunkSection::new_with_biomes(palette, plains_biomes());
            section.recalculate_counts();

            for y in 0..16 {
                for z in 0..16 {
                    for x in 0..16 {
                        let expected_state = all[(y * 257 + z * 17 + x * 3) % all.len()];
                        let expected_air = is_stable_vanilla_air(expected_state);
                        assert_eq!(section.states().get(x, y, z), expected_state);
                        assert_eq!(section.random_tick_sample(x, y, z).is_none(), expected_air);
                    }
                }
            }
        }
    }
}
