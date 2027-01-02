//! A paletted container is a container that can be either homogeneous or heterogeneous.
use std::{
    fmt::Debug,
    hash::Hash,
    io::{Result, Write},
    marker::PhantomData,
    mem,
    simd::{cmp::SimdPartialEq, u16x16},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU16, Ordering},
    },
};

use rustc_hash::{FxBuildHasher, FxHashMap};

use steel_registry::blocks::block_state_ext::BlockStateExt;
use steel_registry::{REGISTRY, RegistryExt as _};
use steel_utils::{BlockStateId, codec::VarInt, mth::ceil_log2, serial::WriteTo};

use crate::chunk_saver::bit_pack::indices_below;

mod encode;

/// A value whose section palettes can be sent to clients.
pub trait ToGlobalId {
    /// Smallest index width a client reads for a palette with several values.
    const MIN_PALETTE_BITS: u8;

    /// Converts the value to a global ID.
    fn to_global_id(&self) -> u32;

    /// Bits per entry of the global palette.
    fn global_bits() -> u8;
}

impl ToGlobalId for BlockStateId {
    const MIN_PALETTE_BITS: u8 = 4;

    fn to_global_id(&self) -> u32 {
        u32::from(self.0)
    }

    fn global_bits() -> u8 {
        block_state_global_bits()
    }
}

/// Biome registry IDs.
impl ToGlobalId for u16 {
    const MIN_PALETTE_BITS: u8 = 1;

    fn to_global_id(&self) -> u32 {
        u32::from(*self)
    }

    fn global_bits() -> u8 {
        biome_global_bits()
    }
}

/// Raw `u16` cell representation used by [`BuildingCube`] for lock-free reads during worldgen.
pub trait PaletteCellValue: Hash + Eq + Copy + Default + Debug {
    /// Converts this cell value to its raw `u16` representation.
    fn to_raw_u16(self) -> u16;
    /// Reconstructs a cell value from its raw `u16` representation.
    fn from_raw_u16(raw: u16) -> Self;
}

impl PaletteCellValue for BlockStateId {
    #[inline]
    fn to_raw_u16(self) -> u16 {
        self.0
    }

    #[inline]
    fn from_raw_u16(raw: u16) -> Self {
        Self(raw)
    }
}

impl PaletteCellValue for u16 {
    #[inline]
    fn to_raw_u16(self) -> u16 {
        self
    }

    #[inline]
    fn from_raw_u16(raw: u16) -> Self {
        raw
    }
}

/// Shared lock-free readable backing cube for a container in [`PalettedContainer::Building`] mode.
///
/// Writers hold the parent section write lock and update standalone `u16` cells with `Relaxed`
/// ordering (avoiding per-cell ARM64 release barriers). Initial cube publication synchronizes via
/// the section lock; when [`PalettedContainer::finalize_building`] transitions out of `Building`
/// mode, it sets `detached` to `true` with `Release` ordering before releasing the write lock so
/// cached readers fall back to the lock.
#[derive(Debug)]
pub struct BuildingCube {
    blocks: Box<[AtomicU16]>,
    detached: AtomicBool,
}

impl BuildingCube {
    /// Creates a new building cube initialized to `raw` across `volume` entries.
    #[must_use]
    pub fn new_filled(raw: u16, volume: usize) -> Arc<Self> {
        let mut blocks = Vec::with_capacity(volume);
        blocks.resize_with(volume, || AtomicU16::new(raw));
        Arc::new(Self {
            blocks: blocks.into_boxed_slice(),
            detached: AtomicBool::new(false),
        })
    }

    /// Creates a new building cube directly from a pre-populated `Vec<AtomicU16>`.
    #[must_use]
    pub fn from_atomics(blocks: Vec<AtomicU16>) -> Arc<Self> {
        Arc::new(Self {
            blocks: blocks.into_boxed_slice(),
            detached: AtomicBool::new(false),
        })
    }

    /// Reads one raw cell value lock-free if this cube is still attached to its section.
    #[inline]
    #[must_use]
    pub fn get_if_attached(&self, linear: usize) -> Option<u16> {
        if self.detached.load(Ordering::Acquire) {
            return None;
        }
        Some(self.blocks[linear].load(Ordering::Relaxed))
    }

    /// Returns the flat atomic slice backing this cube (`[y * DIM * DIM + z * DIM + x]`).
    #[inline]
    #[must_use]
    pub fn as_atomics(&self) -> &[AtomicU16] {
        &self.blocks
    }

    #[inline]
    fn get_relaxed(&self, linear: usize) -> u16 {
        self.blocks[linear].load(Ordering::Relaxed)
    }

    #[inline]
    fn set_relaxed(&self, linear: usize, raw: u16) {
        self.blocks[linear].store(raw, Ordering::Relaxed);
    }

    #[inline]
    fn detach(&self) {
        self.detached.store(true, Ordering::Release);
    }

    fn clone_fresh(&self) -> Arc<Self> {
        let blocks = self
            .blocks
            .iter()
            .map(|cell| AtomicU16::new(cell.load(Ordering::Relaxed)))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Arc::new(Self {
            blocks,
            detached: AtomicBool::new(false),
        })
    }
}

/// Widest index a client reads through a section palette instead of the global one.
const MAX_PALETTE_BITS: u8 = 8;

/// 3d array indexed by y,z,x
type Cube<T, const DIM: usize> = [[[T; DIM]; DIM]; DIM];

const BITS_PER_WORD: usize = u64::BITS as usize;
/// Palette sizes at or below this threshold are scanned linearly in `from_cube`
/// instead of hashing every run into `FxHashMap`.
const FROM_CUBE_LINEAR_PALETTE_LIMIT: usize = 16;

/// initial index width using the same widths as the chunk save format
const fn storage_bits(palette_len: usize) -> u8 {
    match palette_len {
        0..=2 => 1,
        3..=4 => 2,
        5..=16 => 4,
        17..=256 => 8,
        _ => 16,
    }
}

/// A heterogeneous palette container backed by bit-packed indices.
///
/// packed indices refer to positions in the sectionlocal palette
#[derive(Debug, Clone)]
pub struct HeterogeneousPalette<V: Hash + Eq + Copy + Default, const DIM: usize> {
    palette: Vec<(V, u16)>,
    /// Lazily populated reverse lookup; stays empty while `palette.len() <= FROM_CUBE_LINEAR_PALETTE_LIMIT`
    /// or until a larger palette is mutated via `set`, avoiding `FxHashMap` allocations on read-only sections.
    index_by_value: FxHashMap<V, usize>,
    indices: Box<[u64]>,
    bits: u8,
    min_packet_bits: u8,
    _dim: PhantomData<[(); DIM]>,
}

impl<V: Hash + Eq + Copy + Default, const DIM: usize> HeterogeneousPalette<V, DIM> {
    const VOLUME: usize = DIM * DIM * DIM;

    /// The distinct values, each with the number of cells holding it.
    pub(crate) fn palette(&self) -> &[(V, u16)] {
        &self.palette
    }

    /// Packed index words in y, z, x order.
    #[inline]
    pub(crate) const fn packed_indices(&self) -> &[u64] {
        &self.indices
    }

    /// Bit width of each packed index (`1`, `2`, `4`, `8`, or `16`).
    #[inline]
    pub(crate) const fn bits(&self) -> u8 {
        self.bits
    }

    /// All values in y, z, x order.
    pub(crate) fn values(&self) -> impl ExactSizeIterator<Item = V> + '_ {
        (0..Self::VOLUME).map(move |linear| self.value_at_index(linear))
    }

    /// Visits all values in y, z, x order, unpacking whole index words.
    fn for_each_value(&self, mut visitor: impl FnMut(V)) {
        let bits = usize::from(self.bits);
        let mask = (1u64 << bits) - 1;
        let per_word = BITS_PER_WORD / bits;
        let mut remaining = Self::VOLUME;

        for &word in &self.indices {
            let count = per_word.min(remaining);
            remaining -= count;
            for slot in 0..count {
                let index = ((word >> (slot * bits)) & mask) as usize;
                visitor(
                    self.palette
                        .get(index)
                        .map_or_else(V::default, |(value, _)| *value),
                );
            }
        }
    }

    /// Values in y, z, x order.
    pub fn iter_values(&self) -> impl ExactSizeIterator<Item = V> + '_ {
        self.values()
    }

    pub(crate) fn indices_iter(&self) -> impl ExactSizeIterator<Item = usize> + '_ {
        (0..Self::VOLUME).map(|linear| self.index_at(linear))
    }

    /// Copies the packed palette indices at the narrowest width that fits the palette.
    ///
    /// # Panics
    /// If a cell holds an index past the end of the palette.
    pub(crate) fn to_packed_indices(&self) -> Box<[u64]> {
        assert!(
            indices_below(&self.indices, self.bits, self.palette.len()),
            "section value is missing from its palette"
        );
        let bits = storage_bits(self.palette.len());
        if bits == self.bits {
            self.indices.clone()
        } else {
            self.repacked(bits)
        }
    }

    #[inline]
    const fn linear(x: usize, y: usize, z: usize) -> usize {
        x + z * DIM + y * DIM * DIM
    }

    #[inline]
    fn index_at(&self, linear: usize) -> usize {
        let bits = usize::from(self.bits);
        let offset = linear * bits;
        let word = self.indices[offset / BITS_PER_WORD];
        let shift = offset % BITS_PER_WORD;

        ((word >> shift) & ((1u64 << bits) - 1)) as usize
    }

    #[inline]
    fn value_at_index(&self, linear: usize) -> V {
        // Only the test helper makes a bad index, encoders check the raw indices.
        self.palette
            .get(self.index_at(linear))
            .map_or_else(V::default, |(value, _)| *value)
    }

    #[inline]
    fn set_index_at(&mut self, linear: usize, index: usize) {
        let bits = usize::from(self.bits);
        let offset = linear * bits;
        let shift = offset % BITS_PER_WORD;
        let mask = ((1u64 << bits) - 1) << shift;
        let word = &mut self.indices[offset / BITS_PER_WORD];

        *word = (*word & !mask) | ((index as u64) << shift);
    }

    /// Repacks indices at a new width.
    fn repack(&mut self, new_bits: u8) {
        self.indices = self.repacked(new_bits);
        self.bits = new_bits;
    }

    fn repacked(&self, new_bits: u8) -> Box<[u64]> {
        let new_bits_usize = usize::from(new_bits);
        let per_word = BITS_PER_WORD / new_bits_usize;
        let mut packed = vec![0u64; Self::VOLUME.div_ceil(per_word)];

        for (word, start) in packed.iter_mut().zip((0..Self::VOLUME).step_by(per_word)) {
            let end = (start + per_word).min(Self::VOLUME);
            let mut accumulator = 0;

            for (slot, linear) in (start..end).enumerate() {
                accumulator |= (self.index_at(linear) as u64) << (slot * new_bits_usize);
            }

            *word = accumulator;
        }

        packed.into_boxed_slice()
    }

    #[inline]
    fn find_palette_index(&self, value: V) -> Option<usize> {
        if self.index_by_value.is_empty() {
            self.palette
                .iter()
                .position(|(existing, _)| *existing == value)
        } else {
            self.index_by_value.get(&value).copied()
        }
    }

    fn ensure_index_map_if_large(&mut self) {
        if self.index_by_value.is_empty() && self.palette.len() > FROM_CUBE_LINEAR_PALETTE_LIMIT {
            self.index_by_value =
                FxHashMap::with_capacity_and_hasher(self.palette.len() * 2, FxBuildHasher);
            for (idx, &(entry, _)) in self.palette.iter().enumerate() {
                self.index_by_value.insert(entry, idx);
            }
        }
    }

    /// Removes an entry and remaps cells that used the last slot.
    fn remove_palette_entry(&mut self, index: usize) {
        let last = self.palette.len() - 1;
        let removed = self.palette[index].0;
        let has_index_map = !self.index_by_value.is_empty();
        if has_index_map {
            self.index_by_value.remove(&removed);
        }
        if index == last {
            self.palette.pop();
            return;
        }
        let swapped = self.palette[last].0;
        self.palette.swap_remove(index);
        if has_index_map {
            self.index_by_value.insert(swapped, index);
        }
        Self::remap_indices(&mut self.indices, self.bits, last, index);
    }

    fn remap_indices(words: &mut [u64], bits: u8, from: usize, to: usize) {
        let mask = (1u64 << bits) - 1;
        let repeated_one = u64::MAX / mask;
        let high_bits = repeated_one << (bits - 1);
        let low_bits = !high_bits;
        let from_pattern = from as u64 * repeated_one;
        let change = (from ^ to) as u64 * repeated_one;

        for word in words {
            let different_bits = *word ^ from_pattern;
            let nonzero = ((different_bits & low_bits) + low_bits) | different_bits;
            let matches = (!nonzero & high_bits) >> (bits - 1);

            *word ^= (matches * mask) & change;
        }
    }

    fn get(&self, x: usize, y: usize, z: usize) -> V {
        self.value_at_index(Self::linear(x, y, z))
    }

    fn get_at_index(&self, linear: usize) -> V {
        self.value_at_index(linear)
    }

    fn set(&mut self, x: usize, y: usize, z: usize, value: V) -> V {
        let linear = Self::linear(x, y, z);
        let old_index = self.index_at(linear);
        let old_value = self.palette[old_index].0;
        if value == old_value {
            return old_value;
        }

        let existing_index = self.find_palette_index(value);
        if self.palette[old_index].1 == 1 && existing_index.is_none() {
            self.palette[old_index].0 = value;
            if !self.index_by_value.is_empty() {
                self.index_by_value.remove(&old_value);
                self.index_by_value.insert(value, old_index);
            }

            return old_value;
        }

        self.palette[old_index].1 -= 1;

        let mut new_index = existing_index.unwrap_or(self.palette.len());
        if self.palette[old_index].1 == 0 {
            if new_index == self.palette.len() - 1 {
                new_index = old_index;
            }

            self.remove_palette_entry(old_index);
        }

        if existing_index.is_none() {
            self.palette.push((value, 0));
            if self.index_by_value.is_empty() {
                self.ensure_index_map_if_large();
            } else {
                self.index_by_value.insert(value, new_index);
            }
        }

        let new_bits = storage_bits(self.palette.len());
        if new_bits > self.bits {
            self.repack(new_bits);
        }

        self.palette[new_index].1 += 1;
        self.set_index_at(linear, new_index);

        if existing_index.is_none() && new_bits < self.bits {
            self.repack(new_bits);
        }

        old_value
    }
}

/// A paletted container.
///
/// `Building` is a transient mode used during worldgen: it's a raw cube without
/// palette tracking, so writes are O(1) stores. Must be finalized via
/// [`Self::finalize_building`] (or implicitly when the parent section recalculates
/// its counters) before any serialization or paletted access. Mirrors
/// `FastNoise`'s `FastChunkSection` write-only fill mode.
#[derive(Debug)]
pub enum PalettedContainer<V: Hash + Eq + Copy + Default, const DIM: usize> {
    /// A homogeneous container, where all values are the same.
    Homogeneous(V),
    /// A heterogeneous container, where values can be different.
    Heterogeneous(HeterogeneousPalette<V, DIM>),
    /// Write-only build mode: lock-free readable atomic cube without palette tracking.
    /// `set` is an O(1) store; `get` is a direct read.
    /// Convert back via [`Self::finalize_building`].
    Building(Arc<BuildingCube>),
}

impl<V: Hash + Eq + Copy + Default, const DIM: usize> Clone for PalettedContainer<V, DIM> {
    fn clone(&self) -> Self {
        match self {
            Self::Homogeneous(v) => Self::Homogeneous(*v),
            Self::Heterogeneous(data) => Self::Heterogeneous(data.clone()),
            Self::Building(cube) => Self::Building(cube.clone_fresh()),
        }
    }
}

enum PaletteMode {
    Section,
    Global,
}

impl<V: PaletteCellValue, const DIM: usize> PalettedContainer<V, DIM> {
    /// The size of the container in one dimension.
    pub const SIZE: usize = DIM;
    /// The volume of the container.
    pub const VOLUME: usize = DIM * DIM * DIM;

    /// Creates a `PalettedContainer` from a pre-built cube.
    ///
    /// Will automatically determine if the result should be homogeneous or heterogeneous.
    #[must_use]
    #[expect(clippy::boxed_local, reason = "callers pass boxed cubes from worldgen")]
    pub fn from_cube(cube: Box<Cube<V, DIM>>) -> Self {
        Self::from_flat_slice(cube.as_flattened().as_flattened())
    }

    fn from_building_cube(cube: &BuildingCube) -> Self {
        let total = Self::VOLUME;
        let atomics = cube.as_atomics();
        let mut flat_buf = [V::default(); 4096];
        let mut flat_vec;
        let flat: &mut [V] = if total <= flat_buf.len() {
            &mut flat_buf[..total]
        } else {
            flat_vec = vec![V::default(); total];
            &mut flat_vec
        };
        for (dst, src) in flat.iter_mut().zip(atomics) {
            *dst = V::from_raw_u16(src.load(Ordering::Relaxed));
        }
        Self::from_flat_slice(flat)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "keeps L1 palette lookup cache and unrolled 4/8-bit word packing in one hot path"
    )]
    fn from_flat_slice(flat: &[V]) -> Self {
        const CACHE_SIZE: usize = 64;
        const CACHE_HASH_MUL: u16 = 0x9E37;
        const CACHE_HASH_SHIFT: u32 = 10;
        const EMPTY_SLOT: u32 = u32::MAX;
        /// Cells compared at once to skip the palette lookup inside runs of one value.
        const RUN_LENGTH: usize = 16;

        let total = Self::VOLUME;
        debug_assert_eq!(flat.len(), total);
        debug_assert!(u16::try_from(total).is_ok());

        // Fast path for homogeneous sections: zero heap allocations.
        let first = flat[0];
        let mut first_end = 1;
        while first_end < total && flat[first_end] == first {
            first_end += 1;
        }
        if first_end == total {
            return Self::Homogeneous(first);
        }

        let start = first_end - first_end % RUN_LENGTH;
        let mut palette: Vec<(V, u16)> = Vec::with_capacity(8);
        let mut index_by_value: FxHashMap<V, usize> = FxHashMap::default();
        palette.push((first, start as u16));

        // Direct L1-resident index buffer + 64-entry direct-mapped lookup cache (256 B)
        // resolves 99.7%+ of blocks with one predicted branch and no linear/hash probes.
        let mut mapped_buf = [0u16; 4096];
        let mut mapped_vec;
        let mapped: &mut [u16] = if total <= mapped_buf.len() {
            &mut mapped_buf[..total]
        } else {
            mapped_vec = vec![0u16; total];
            &mut mapped_vec
        };

        let mut cache_val = [EMPTY_SLOT; CACHE_SIZE];
        let mut cache_idx = [0u16; CACHE_SIZE];
        let first_raw = first.to_raw_u16();
        let first_slot = (first_raw.wrapping_mul(CACHE_HASH_MUL) >> CACHE_HASH_SHIFT) as usize;
        cache_val[first_slot] = u32::from(first_raw);
        cache_idx[first_slot] = 0;

        let mut previous = first;
        let mut previous_index = 0;
        for (dst_run, run) in mapped[start..]
            .chunks_mut(RUN_LENGTH)
            .zip(flat[start..].chunks(RUN_LENGTH))
        {
            #[expect(
                clippy::needless_bitwise_bool,
                reason = "stopping early would keep the comparison from vectorizing"
            )]
            let continues_run = run
                .iter()
                .fold(true, |same, &value| same & (value == previous));
            if continues_run {
                palette[usize::from(previous_index)].1 += run.len() as u16;
                dst_run.fill(previous_index);
                continue;
            }
            for (dst, &value) in dst_run.iter_mut().zip(run) {
                let raw = value.to_raw_u16();
                let raw_u32 = u32::from(raw);
                let slot = (raw.wrapping_mul(CACHE_HASH_MUL) >> CACHE_HASH_SHIFT) as usize;
                let palette_idx = if cache_val[slot] == raw_u32 {
                    let idx = usize::from(cache_idx[slot]);
                    palette[idx].1 += 1;
                    idx
                } else {
                    let idx = if index_by_value.is_empty() {
                        if let Some(pos) =
                            palette.iter().position(|(existing, _)| *existing == value)
                        {
                            palette[pos].1 += 1;
                            pos
                        } else {
                            let pos = palette.len();
                            palette.push((value, 1));
                            if palette.len() > FROM_CUBE_LINEAR_PALETTE_LIMIT {
                                index_by_value = FxHashMap::with_capacity_and_hasher(
                                    palette.len() * 2,
                                    FxBuildHasher,
                                );
                                for (i, &(entry, _)) in palette.iter().enumerate() {
                                    index_by_value.insert(entry, i);
                                }
                            }
                            pos
                        }
                    } else if let Some(&pos) = index_by_value.get(&value) {
                        palette[pos].1 += 1;
                        pos
                    } else {
                        let pos = palette.len();
                        index_by_value.insert(value, pos);
                        palette.push((value, 1));
                        pos
                    };
                    cache_val[slot] = raw_u32;
                    cache_idx[slot] = idx as u16;
                    idx
                };
                previous = value;
                previous_index = palette_idx as u16;
                *dst = previous_index;
            }
        }

        let bits = storage_bits(palette.len());
        let bits_per_index = usize::from(bits);
        let per_word = BITS_PER_WORD / bits_per_index;
        let mut indices = vec![0u64; total.div_ceil(per_word)];

        match bits {
            4 if total.is_multiple_of(16) => {
                for (word, chunk) in indices.iter_mut().zip(mapped.as_chunks::<16>().0) {
                    *word = u64::from(chunk[0])
                        | (u64::from(chunk[1]) << 4)
                        | (u64::from(chunk[2]) << 8)
                        | (u64::from(chunk[3]) << 12)
                        | (u64::from(chunk[4]) << 16)
                        | (u64::from(chunk[5]) << 20)
                        | (u64::from(chunk[6]) << 24)
                        | (u64::from(chunk[7]) << 28)
                        | (u64::from(chunk[8]) << 32)
                        | (u64::from(chunk[9]) << 36)
                        | (u64::from(chunk[10]) << 40)
                        | (u64::from(chunk[11]) << 44)
                        | (u64::from(chunk[12]) << 48)
                        | (u64::from(chunk[13]) << 52)
                        | (u64::from(chunk[14]) << 56)
                        | (u64::from(chunk[15]) << 60);
                }
            }
            8 if total.is_multiple_of(8) => {
                for (word, chunk) in indices.iter_mut().zip(mapped.as_chunks::<8>().0) {
                    *word = u64::from(chunk[0])
                        | (u64::from(chunk[1]) << 8)
                        | (u64::from(chunk[2]) << 16)
                        | (u64::from(chunk[3]) << 24)
                        | (u64::from(chunk[4]) << 32)
                        | (u64::from(chunk[5]) << 40)
                        | (u64::from(chunk[6]) << 48)
                        | (u64::from(chunk[7]) << 56);
                }
            }
            _ => {
                for (word, chunk) in indices.iter_mut().zip(mapped.chunks(per_word)) {
                    let mut w = 0u64;
                    for (slot, &idx) in chunk.iter().enumerate() {
                        w |= u64::from(idx) << (slot * bits_per_index);
                    }
                    *word = w;
                }
            }
        }

        Self::Heterogeneous(HeterogeneousPalette {
            palette,
            index_by_value,
            indices: indices.into_boxed_slice(),
            bits,
            min_packet_bits: 0,
            _dim: PhantomData,
        })
    }

    /// Creates a container from indices into `values`, packed at the narrowest width that fits.
    ///
    /// # Panics
    /// If `values` is empty, an index is past the end of `values`, or `indices` does not hold
    /// exactly [`Self::VOLUME`] cells.
    #[must_use]
    pub(crate) fn from_packed(values: &[V], indices: &[u64]) -> Self {
        assert!(!values.is_empty(), "packed palette must not be empty");
        let bits = storage_bits(values.len());
        let bits_per_index = u32::from(bits);
        let per_word = BITS_PER_WORD / usize::from(bits);
        assert_eq!(
            indices.len() * per_word,
            Self::VOLUME,
            "packed indices length must match container volume"
        );
        let mask = (1u64 << bits) - 1;

        if values.len() == 1 {
            return Self::Homogeneous(values[0]);
        }

        let mut palette: Vec<(V, u16)> = values.iter().map(|&value| (value, 0)).collect();
        for &word in indices {
            if word.rotate_left(bits_per_index) == word {
                palette[(word & mask) as usize].1 += per_word as u16;
                continue;
            }
            for slot in 0..per_word {
                let index = (word >> (slot * usize::from(bits))) & mask;
                palette[index as usize].1 += 1;
            }
        }
        let index_by_value: FxHashMap<V, usize> = values
            .iter()
            .enumerate()
            .map(|(index, &value)| (value, index))
            .collect();

        let has_unused_values = palette.iter().any(|&(_, count)| count == 0);
        if has_unused_values || index_by_value.len() != values.len() {
            let mut cube = Box::new([[[V::default(); DIM]; DIM]; DIM]);
            for (linear, cell) in cube
                .as_flattened_mut()
                .as_flattened_mut()
                .iter_mut()
                .enumerate()
            {
                let word = indices[linear / per_word];
                let index = (word >> (linear % per_word * usize::from(bits))) & mask;
                *cell = values[index as usize];
            }
            return Self::from_cube(cube);
        }

        Self::Heterogeneous(HeterogeneousPalette {
            palette,
            index_by_value,
            indices: indices.into(),
            bits,
            min_packet_bits: 0,
            _dim: PhantomData,
        })
    }

    fn pack_u16_indices(flat: &[u16], bits: u8) -> Box<[u64]> {
        let bits_per_index = usize::from(bits);
        let per_word = BITS_PER_WORD / bits_per_index;
        let mut indices = vec![0_u64; flat.len().div_ceil(per_word)];

        match bits {
            1 => {
                let zero = u16x16::splat(0);
                let (chunks, _) = flat.as_chunks::<64>();
                for (word, chunk) in indices.iter_mut().zip(chunks) {
                    let b0 = u16x16::from_slice(&chunk[0..16]).simd_ne(zero).to_bitmask();
                    let b1 = u16x16::from_slice(&chunk[16..32])
                        .simd_ne(zero)
                        .to_bitmask();
                    let b2 = u16x16::from_slice(&chunk[32..48])
                        .simd_ne(zero)
                        .to_bitmask();
                    let b3 = u16x16::from_slice(&chunk[48..64])
                        .simd_ne(zero)
                        .to_bitmask();
                    *word = b0 | (b1 << 16) | (b2 << 32) | (b3 << 48);
                }
            }
            2 => {
                let (chunks, _) = flat.as_chunks::<32>();
                for (word, chunk) in indices.iter_mut().zip(chunks) {
                    let mut packed = 0_u64;
                    for (i, &value) in chunk.iter().enumerate() {
                        packed |= u64::from(value) << (i * 2);
                    }
                    *word = packed;
                }
            }
            4 => {
                let (chunks, _) = flat.as_chunks::<16>();
                for (word, chunk) in indices.iter_mut().zip(chunks) {
                    let mut packed = 0_u64;
                    for (i, &value) in chunk.iter().enumerate() {
                        packed |= u64::from(value) << (i * 4);
                    }
                    *word = packed;
                }
            }
            8 => {
                let (chunks, _) = flat.as_chunks::<8>();
                for (word, chunk) in indices.iter_mut().zip(chunks) {
                    let mut packed = 0_u64;
                    for (i, &value) in chunk.iter().enumerate() {
                        packed |= u64::from(value) << (i * 8);
                    }
                    *word = packed;
                }
            }
            16 => {
                let (chunks, _) = flat.as_chunks::<4>();
                for (word, chunk) in indices.iter_mut().zip(chunks) {
                    *word = u64::from(chunk[0])
                        | (u64::from(chunk[1]) << 16)
                        | (u64::from(chunk[2]) << 32)
                        | (u64::from(chunk[3]) << 48);
                }
            }
            other => unreachable!("storage_bits only produces power-of-two widths, got {other}"),
        }

        indices.into_boxed_slice()
    }

    /// Gets the value at the given coordinates.
    #[inline]
    pub fn get(&self, x: usize, y: usize, z: usize) -> V {
        match self {
            Self::Homogeneous(value) => *value,
            Self::Heterogeneous(data) => data.get(x, y, z),
            Self::Building(cube) => {
                debug_assert!(x < DIM);
                debug_assert!(y < DIM);
                debug_assert!(z < DIM);
                let linear = (y * DIM + z) * DIM + x;
                V::from_raw_u16(cube.get_relaxed(linear))
            }
        }
    }

    /// Gets the value at a y,z,x linear index.
    ///
    /// The index layout is `x + z * DIM + y * DIM * DIM`, matching the flat
    /// order used when serializing palette data and by `ScalableLux` light propagation.
    #[inline]
    pub fn get_at_index(&self, index: usize) -> V {
        debug_assert!(index < Self::VOLUME);

        match self {
            Self::Homogeneous(value) => *value,
            Self::Heterogeneous(data) => data.get_at_index(index),
            Self::Building(cube) => V::from_raw_u16(cube.get_relaxed(index)),
        }
    }

    /// Returns whether this container's palette may contain a matching value.
    ///
    /// This checks palette entries instead of every cell, matching vanilla and
    /// `ScalableLux`'s fast pre-scan before doing a full section pass.
    #[must_use]
    pub fn maybe_has(&self, mut predicate: impl FnMut(V) -> bool) -> bool {
        match self {
            Self::Homogeneous(value) => predicate(*value),
            Self::Heterogeneous(data) => data.palette.iter().any(|(value, _)| predicate(*value)),
            Self::Building(cube) => cube
                .as_atomics()
                .iter()
                .any(|cell| predicate(V::from_raw_u16(cell.load(Ordering::Relaxed)))),
        }
    }

    /// Visits every distinct value once. A [`Self::Building`] container may repeat values.
    pub fn for_each_in_palette(&self, mut visitor: impl FnMut(V)) {
        match self {
            Self::Homogeneous(value) => visitor(*value),
            Self::Heterogeneous(data) => data.palette.iter().for_each(|(value, _)| visitor(*value)),
            Self::Building(cube) => {
                for cell in cube.as_atomics() {
                    visitor(V::from_raw_u16(cell.load(Ordering::Relaxed)));
                }
            }
        }
    }

    /// Collects all values in the container in y, z, x order.
    #[must_use]
    pub fn collect_values(&self) -> Vec<V> {
        match self {
            Self::Homogeneous(value) => vec![*value; Self::VOLUME],
            Self::Heterogeneous(data) => {
                let mut values = Vec::with_capacity(Self::VOLUME);
                data.for_each_value(|value| values.push(value));
                values
            }
            Self::Building(cube) => cube
                .as_atomics()
                .iter()
                .map(|cell| V::from_raw_u16(cell.load(Ordering::Relaxed)))
                .collect(),
        }
    }

    /// Switches the container into write-only build mode for fast bulk writes.
    /// Idempotent: a no-op if already in [`Self::Building`].
    pub fn enter_building_mode(&mut self) {
        match self {
            Self::Building(_) => {}
            Self::Homogeneous(value) => {
                *self = Self::Building(BuildingCube::new_filled(value.to_raw_u16(), Self::VOLUME));
            }
            Self::Heterogeneous(data) => {
                let mut blocks = Vec::with_capacity(Self::VOLUME);
                data.for_each_value(|value| blocks.push(AtomicU16::new(value.to_raw_u16())));

                *self = Self::Building(BuildingCube::from_atomics(blocks));
            }
        }
    }

    /// Returns the shared lock-free building cube if this container is in [`Self::Building`] mode.
    #[inline]
    #[must_use]
    pub const fn building_cube(&self) -> Option<&Arc<BuildingCube>> {
        if let Self::Building(cube) = self {
            Some(cube)
        } else {
            None
        }
    }

    /// Returns the raw atomic slice backing this container if it is in [`Self::Building`] mode.
    /// Indexing is `[y * DIM * DIM + z * DIM + x]`.
    #[inline]
    #[must_use]
    pub fn as_building_atomics(&self) -> Option<&[AtomicU16]> {
        if let Self::Building(cube) = self {
            Some(cube.as_atomics())
        } else {
            None
        }
    }

    /// Finalizes a [`Self::Building`] container by detaching any cached readers,
    /// constructing its palette, and packing the indices for heterogeneous cubes.
    /// No-op if not in build mode.
    pub fn finalize_building(&mut self) {
        if !matches!(self, Self::Building(_)) {
            return;
        }
        let taken = mem::replace(self, Self::Homogeneous(V::default()));
        let Self::Building(cube) = taken else {
            unreachable!()
        };
        cube.detach();
        *self = Self::from_building_cube(&cube);
    }

    /// Writes a bad palette index for tests.
    #[cfg(test)]
    pub(crate) fn set_without_palette_for_test(&mut self, x: usize, y: usize, z: usize, _value: V) {
        if let Self::Heterogeneous(data) = self {
            // Widen so the bad index is visible to write().
            data.repack(16);
            let linear = HeterogeneousPalette::<V, DIM>::linear(x, y, z);
            data.set_index_at(linear, data.palette.len());
        }
    }

    /// Sets the value at the given coordinates.
    pub fn set(&mut self, x: usize, y: usize, z: usize, value: V) -> V {
        debug_assert!(x < Self::SIZE);
        debug_assert!(y < Self::SIZE);
        debug_assert!(z < Self::SIZE);

        match self {
            Self::Homogeneous(original) => {
                let original = *original;
                if value != original {
                    let mut cube = Box::new([[[original; DIM]; DIM]; DIM]);
                    cube[y][z][x] = value;
                    *self = Self::from_cube(cube);
                }
                original
            }
            Self::Heterogeneous(data) => {
                let original = data.set(x, y, z, value);

                if data.palette.len() == 1 && data.min_packet_bits == 0 {
                    *self = Self::Homogeneous(data.palette[0].0);
                }

                original
            }
            Self::Building(cube) => {
                let linear = (y * DIM + z) * DIM + x;
                let old = V::from_raw_u16(cube.get_relaxed(linear));
                cube.set_relaxed(linear, value.to_raw_u16());
                old
            }
        }
    }

    /// Writes the container to the given writer.
    ///
    /// # Errors
    /// - If the writer fails to write.
    /// - If the container holds a value its palette cannot encode: one missing from its
    ///   section palette, or a global id too wide for the global palette. Nothing is
    ///   written then.
    ///
    /// # Panics
    /// - If the container is in [`Self::Building`] mode.
    pub fn write(&self, writer: &mut impl Write) -> Result<()>
    where
        V: ToGlobalId,
    {
        match self {
            Self::Homogeneous(value) => {
                // bits per entry = 0 (ZeroBitStorage)
                0u8.write(writer)?;
                // Single-value palette
                VarInt(value.to_global_id() as i32).write(writer)?;
                // writeFixedSizeLongArray(new long[0]) writes nothing
            }
            Self::Heterogeneous(data) => {
                let entry_bits = ceil_log2(data.palette.len()).max(data.min_packet_bits);
                let (bits, mode) = Self::calculate_strategy(entry_bits);

                // Packed first, so a broken palette fails before anything is written.
                let mut buffer = [0; encode::MAX_PACKED_BYTES];
                let packed = match mode {
                    PaletteMode::Global => {
                        let to_id = |index: usize| {
                            data.palette
                                .get(index)
                                .map_or(u32::MAX, |(value, _)| value.to_global_id())
                        };

                        if data.bits == u16::BITS as u8 && bits == u16::BITS as u8 {
                            encode::translate_words(
                                &data.indices,
                                Self::VOLUME,
                                to_id,
                                &mut buffer,
                            )?
                        } else {
                            encode::pack_remapped(
                                &data.indices,
                                Self::VOLUME,
                                data.bits,
                                bits,
                                1u32 << bits,
                                to_id,
                                &mut buffer,
                            )?
                        }
                    }
                    PaletteMode::Section => encode::pack_local(
                        &data.indices,
                        Self::VOLUME,
                        data.bits,
                        bits,
                        data.palette.len() as u32,
                        &mut buffer,
                    )?,
                };

                // Write bits per entry
                bits.write(writer)?;

                // Write Palette
                match mode {
                    PaletteMode::Section => {
                        VarInt(data.palette.len() as i32).write(writer)?;
                        for (val, _) in &data.palette {
                            VarInt(val.to_global_id() as i32).write(writer)?;
                        }
                    }
                    PaletteMode::Global => {}
                }

                // writeFixedSizeLongArray: raw longs, no VarInt length prefix
                writer.write_all(packed)?;
            }
            Self::Building(_) => {
                panic!(
                    "PalettedContainer in Building mode cannot be serialized; \
                     call finalize_building() first"
                );
            }
        }
        Ok(())
    }

    /// Packet palette kind and width for a container with packed indices.
    fn calculate_strategy(entry_bits: u8) -> (u8, PaletteMode)
    where
        V: ToGlobalId,
    {
        let bits = entry_bits.max(V::MIN_PALETTE_BITS);

        if bits <= MAX_PALETTE_BITS {
            (bits, PaletteMode::Section)
        } else {
            (V::global_bits(), PaletteMode::Global)
        }
    }
}

/// Bits per entry for the block-state global palette.
///
/// Derived from the registered block-state count and cached on first use, so a
/// version bump that changes the state count doesn't need a matching hardcoded
/// constant here. Matches vanilla, which sizes the global palette from the
/// registry rather than a fixed width.
fn block_state_global_bits() -> u8 {
    ceil_log2(usize::from(REGISTRY.blocks.next_state_id))
}

/// Bits per entry for the biome global palette. See [`block_state_global_bits`].
fn biome_global_bits() -> u8 {
    static BITS: OnceLock<u8> = OnceLock::new();
    *BITS.get_or_init(|| ceil_log2(REGISTRY.biomes.len()))
}

/// A palette container for blocks.
pub type BlockPalette = PalettedContainer<BlockStateId, 16>;
/// A palette container for biomes, one per block.
pub type BiomePalette = PalettedContainer<u16, 16>;
/// A palette container for the biomes sampled during generation, one per quart.
pub type NoiseBiomePalette = PalettedContainer<u16, 4>;

/// Assigns local IDs in the order biomes are written during zoom.
pub(crate) struct BiomePaletteBuilder {
    palette: Vec<(u16, u16)>,
    last_biome: u16,
    last_index: u16,
}

impl BiomePaletteBuilder {
    pub(crate) fn new(initial_biome: u16) -> Self {
        Self {
            palette: vec![(initial_biome, 0)],
            last_biome: initial_biome,
            last_index: 0,
        }
    }

    #[inline]
    pub(crate) fn index_for_blocks(&mut self, biome: u16, count: u16) -> u16 {
        if biome == self.last_biome {
            self.palette[usize::from(self.last_index)].1 += count;
            return self.last_index;
        }
        let index = if let Some(pos) = self.palette.iter().position(|&(b, _)| b == biome) {
            pos
        } else {
            let pos = self.palette.len();
            self.palette.push((biome, 0));
            pos
        };

        self.palette[index].1 += count;
        self.last_biome = biome;
        self.last_index = index as u16;

        index as u16
    }

    #[inline]
    pub(crate) const fn len(&self) -> usize {
        self.palette.len()
    }

    /// Maps all eight corner biomes to existing palette indices when every corner is already
    /// registered in `self.palette`, so callers can write palette indices directly without
    /// changing vanilla's first-seen palette insertion order.
    #[inline]
    pub(crate) fn try_map_corners(&self, corners: [u16; 8]) -> Option<[u16; 8]> {
        let mut mapped = [0_u16; 8];
        for (dst, biome) in mapped.iter_mut().zip(corners) {
            let pos = self.palette.iter().position(|&(b, _)| b == biome)?;
            *dst = pos as u16;
        }
        Some(mapped)
    }

    #[inline]
    pub(crate) fn add_counts(&mut self, counts: &[u16]) {
        for (entry, &added) in self.palette.iter_mut().zip(counts) {
            entry.1 += added;
        }
    }

    pub(crate) fn finish(
        self,
        cells: &Cube<u16, { BiomePalette::SIZE }>,
        possible_biomes: usize,
    ) -> BiomePalette {
        let bits = storage_bits(self.palette.len());
        let index_by_value = if self.palette.len() > FROM_CUBE_LINEAR_PALETTE_LIMIT {
            self.palette
                .iter()
                .enumerate()
                .map(|(index, &(biome, _))| (biome, index))
                .collect()
        } else {
            FxHashMap::default()
        };

        BiomePalette::Heterogeneous(HeterogeneousPalette {
            palette: self.palette,
            index_by_value,
            indices: BiomePalette::pack_u16_indices(cells.as_flattened().as_flattened(), bits),
            bits,
            min_packet_bits: ceil_log2(possible_biomes),
            _dim: PhantomData,
        })
    }
}

impl BlockPalette {
    /// Gets the number of non-empty blocks in the container.
    #[must_use]
    pub fn non_empty_block_count(&self) -> u16 {
        match self {
            Self::Homogeneous(v) => {
                if v.0 == 0 {
                    0
                } else {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "VOLUME = 16^3 = 4096, fits in u16"
                    )]
                    {
                        Self::VOLUME as u16
                    }
                }
            }
            Self::Heterogeneous(data) => {
                let mut count = 0;
                for (v, c) in &data.palette {
                    if v.0 != 0 {
                        count += c;
                    }
                }
                count
            }
            Self::Building(cube) => {
                let mut count: u16 = 0;
                for cell in cube.as_atomics() {
                    if cell.load(Ordering::Relaxed) != 0 {
                        count += 1;
                    }
                }
                count
            }
        }
    }

    /// Returns `true` if this palette contains only air blocks.
    #[must_use]
    pub fn has_only_air(&self) -> bool {
        match self {
            Self::Homogeneous(v) => v.is_air(),
            //TODO: Use a nonEmpty counter?
            Self::Heterogeneous(_data) => false,
            Self::Building(cube) => cube
                .as_atomics()
                .iter()
                .all(|cell| BlockStateId(cell.load(Ordering::Relaxed)).is_air()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, ErrorKind};

    use steel_registry::init_vanilla_registry;
    use steel_utils::{BlockStateId, codec::VarInt, serial::ReadFrom as _};

    use super::{
        BiomePalette, BlockPalette, HeterogeneousPalette, PalettedContainer, ToGlobalId,
        biome_global_bits, block_state_global_bits,
    };

    #[test]
    fn get_at_index_reads_homogeneous_palette_values() {
        let container = BlockPalette::Homogeneous(BlockStateId(42));

        assert_eq!(container.get_at_index(0), BlockStateId(42));
        assert_eq!(
            container.get_at_index(BlockPalette::VOLUME - 1),
            BlockStateId(42)
        );
    }

    #[test]
    fn get_at_index_uses_y_z_x_linear_order_for_blocks() {
        let mut container = BlockPalette::Homogeneous(BlockStateId(0));

        container.set(3, 4, 5, BlockStateId(99));

        assert_eq!(
            container.get_at_index(3 + 5 * 16 + 4 * 16 * 16),
            BlockStateId(99)
        );
    }

    #[test]
    fn set_grows_and_collapses_the_palette_across_bit_widths() {
        init_vanilla_registry();
        let position = |index: usize| (index % 16, (index / 16) % 16, (index / 256) % 16);
        let mut container = BlockPalette::Homogeneous(BlockStateId(1));

        for index in 1..=300usize {
            let (x, y, z) = position(index);
            container.set(x, y, z, BlockStateId(index as u16));
        }
        for index in 1..=300usize {
            let (x, y, z) = position(index);
            assert_eq!(container.get(x, y, z), BlockStateId(index as u16));
        }
        for index in 1..=300usize {
            let (x, y, z) = position(index);
            container.set(x, y, z, BlockStateId(1));
        }
        for index in 1..=300usize {
            let (x, y, z) = position(index);
            assert_eq!(container.get(x, y, z), BlockStateId(1), "index {index}");
        }
        assert!(
            matches!(container, BlockPalette::Homogeneous(BlockStateId(1))),
            "final container: {container:?}"
        );
    }

    fn assert_mutation<const DIM: usize, V: super::PaletteCellValue>(
        container: &mut PalettedContainer<V, DIM>,
        expected: &mut [V],
        (x, y, z): (usize, usize, usize),
        value: V,
    ) {
        let linear = (y * DIM + z) * DIM + x;
        assert_eq!(container.set(x, y, z, value), expected[linear]);
        expected[linear] = value;
        assert_eq!(container.collect_values(), expected);
        if let PalettedContainer::Heterogeneous(data) = container {
            assert!(
                data.index_by_value.is_empty() || data.index_by_value.len() == data.palette.len()
            );
            for (slot, &(value, count)) in data.palette.iter().enumerate() {
                assert_ne!(count, 0);
                assert_eq!(data.find_palette_index(value), Some(slot));
                assert_eq!(
                    usize::from(count),
                    expected.iter().filter(|&&cell| cell == value).count()
                );
            }
        }
    }

    #[test]
    fn singleton_observers_reuse_slots_and_removal_remaps_every_last_slot_cell() {
        use steel_registry::blocks::block_state_ext::BlockStateExt as _;
        use steel_registry::blocks::properties::{BlockStateProperties, Direction};
        use steel_registry::vanilla_blocks;

        init_vanilla_registry();
        let observer = vanilla_blocks::OBSERVER.default_state();
        let north = observer.set_value(&BlockStateProperties::FACING, Direction::North);
        let east = observer.set_value(&BlockStateProperties::FACING, Direction::East);
        let air = vanilla_blocks::AIR.default_state();
        let mut container = BlockPalette::Homogeneous(air);
        let mut expected = vec![air; BlockPalette::VOLUME];
        let north_pos = (5, 3, 7);
        let east_pos = (1, 6, 9);
        for (pos, value) in [(north_pos, north), (east_pos, east)] {
            assert_mutation(&mut container, &mut expected, pos, value);
        }
        let PalettedContainer::Heterogeneous(data) = &container else {
            panic!("mixed section expected")
        };
        let words = data.indices.to_vec();
        let observers = [
            (
                north_pos,
                north,
                data.find_palette_index(north)
                    .expect("north observer should be in palette"),
            ),
            (
                east_pos,
                east,
                data.find_palette_index(east)
                    .expect("east observer should be in palette"),
            ),
        ];
        for powered in [true, false] {
            for (pos, state, slot) in observers {
                let value = state.set_value(&BlockStateProperties::POWERED, powered);
                assert_mutation(&mut container, &mut expected, pos, value);
                let PalettedContainer::Heterogeneous(data) = &container else {
                    panic!("observers should keep the section heterogeneous")
                };
                assert_eq!(&*data.indices, words);
                assert_eq!(data.find_palette_index(value), Some(slot));
            }
        }

        // Removing the north slot must remap both cells using the last slot.
        assert_mutation(&mut container, &mut expected, (2, 5, 13), east);
        assert_mutation(&mut container, &mut expected, north_pos, east);
        container.enter_building_mode();
        assert_eq!(container.collect_values(), expected);
        container.finalize_building();
        assert_eq!(container.collect_values(), expected);
    }

    #[test]
    fn biome_edits_preserve_all_cells_across_retention_and_narrowing() {
        let point = |i: usize| (i % 4, i / 16, i / 4 % 4);
        let mut container = BiomePalette::Homogeneous(0);
        let mut expected = vec![0; BiomePalette::VOLUME];
        for i in 1..=17 {
            assert_mutation(&mut container, &mut expected, point(i), i as u16);
        }
        for i in 1..=16 {
            assert_mutation(&mut container, &mut expected, point(i), 17);
        }
        let PalettedContainer::Heterogeneous(retained) = &container else {
            panic!("mixed section")
        };
        assert_eq!(retained.bits, 8);
        let mut written = Vec::new();
        container
            .write(&mut written)
            .expect("the retained width should encode");
        assert_eq!(
            decode_written(&written, BiomePalette::VOLUME, 8),
            expected.iter().copied().map(u32::from).collect::<Vec<_>>()
        );
        assert_mutation(&mut container, &mut expected, point(17), 18);
        let PalettedContainer::Heterogeneous(narrowed) = &container else {
            panic!("mixed section")
        };
        assert_eq!(narrowed.bits, 2);
        for i in 1..=17 {
            assert_mutation(&mut container, &mut expected, point(i), 0);
        }
        assert!(matches!(container, BiomePalette::Homogeneous(0)));
    }

    #[test]
    fn remaps_every_lane_width_without_touching_other_indices() {
        for bits in [1u8, 2, 4, 8, 16] {
            let width = usize::from(bits);
            let mask = (1u64 << bits) - 1;
            let from = mask as usize;
            let to = from / 3;
            let mut rng = 0x9e37_79b9_7f4a_7c15;
            let per_word = 64 / width;
            let words: Vec<_> = (0..64)
                .map(|i| xorshift(&mut rng) | (mask << (i % per_word * width)))
                .collect();
            let mut remapped = words.clone();

            HeterogeneousPalette::<BlockStateId, 16>::remap_indices(&mut remapped, bits, from, to);
            for (before, after) in words.into_iter().zip(remapped) {
                for lane in 0..per_word {
                    let shift = lane * width;
                    let index = ((before >> shift) & mask) as usize;
                    let expected = if index == from { to } else { index };
                    assert_eq!(((after >> shift) & mask) as usize, expected, "{bits} bits");
                }
            }
        }
    }

    #[test]
    fn maybe_has_checks_palette_values_without_scanning_cells() {
        let mut container = BlockPalette::Homogeneous(BlockStateId(0));
        assert!(!container.maybe_has(|state| state == BlockStateId(7)));

        container.set(1, 2, 3, BlockStateId(7));
        assert!(container.maybe_has(|state| state == BlockStateId(7)));
        assert!(!container.maybe_has(|state| state == BlockStateId(9)));
    }

    #[test]
    fn packed_indices_restore_the_same_container() {
        for distinct in [2, 3, 5, 17, 257] {
            let mut cube = Box::new([[[BlockStateId(0); 16]; 16]; 16]);
            for (i, value) in cube
                .as_flattened_mut()
                .as_flattened_mut()
                .iter_mut()
                .enumerate()
            {
                // The upper half is one value so both uniform and mixed words are counted.
                *value = BlockStateId(if i < 2048 { i % distinct } else { 0 } as u16);
            }
            let mut original = BlockPalette::from_cube(cube);
            let BlockPalette::Heterogeneous(data) = &mut original else {
                panic!("mixed section");
            };
            let values: Vec<_> = data.palette().iter().map(|&(value, _)| value).collect();
            let expected = data.to_packed_indices();
            data.repack(16);
            let packed = data.to_packed_indices();
            assert_eq!(packed, expected, "{distinct} states");

            let restored = BlockPalette::from_packed(&values, &packed);
            assert_eq!(restored.collect_values(), original.collect_values());
            let (BlockPalette::Heterogeneous(restored), BlockPalette::Heterogeneous(original)) =
                (&restored, &original)
            else {
                panic!("mixed section");
            };
            assert_eq!(restored.palette(), original.palette());
        }
    }

    #[test]
    fn packed_palettes_with_repeated_or_unused_values_are_rebuilt() {
        // Every cell uses index 0 or 1, which hold the same value; index 2 is unused.
        let values = [BlockStateId(7), BlockStateId(7), BlockStateId(9)];
        let alternating = 0x4444_4444_4444_4444;
        let container = BlockPalette::from_packed(&values, &[alternating; 128]);
        assert!(matches!(
            container,
            BlockPalette::Homogeneous(BlockStateId(7))
        ));
    }

    /// Reads `write` output the way the vanilla client does: a bits byte, the palette
    /// (absent for the global palette), then `64 / bits` entries per big-endian long.
    /// Returns each entry's global id.
    fn decode_written(bytes: &[u8], volume: usize, max_paletted_bits: u8) -> Vec<u32> {
        let bits = bytes[0];
        let mut cursor = Cursor::new(bytes);
        cursor.set_position(1);
        if bits == 0 {
            let value = VarInt::read(&mut cursor).expect("single value").0 as u32;
            assert_eq!(cursor.position() as usize, bytes.len());
            return vec![value; volume];
        }
        let palette = (bits <= max_paletted_bits).then(|| {
            let len = VarInt::read(&mut cursor).expect("palette length").0 as u32;
            (0..len)
                .map(|_| VarInt::read(&mut cursor).expect("palette entry").0 as u32)
                .collect::<Vec<_>>()
        });
        let bits = usize::from(bits);
        let values_per_long = 64 / bits;
        let (longs, remainder) = bytes[cursor.position() as usize..].as_chunks::<8>();
        assert!(remainder.is_empty());
        assert_eq!(longs.len(), volume.div_ceil(values_per_long));
        (0..volume)
            .map(|index| {
                let long = u64::from_be_bytes(longs[index / values_per_long]);
                let entry = (long >> ((index % values_per_long) * bits)) & ((1 << bits) - 1);
                match &palette {
                    Some(palette) => palette[entry as usize],
                    None => entry as u32,
                }
            })
            .collect()
    }

    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    /// Covers each block palette strategy, including the widths where a long holds a
    /// partial final group (5, 6 and 7 bits).
    #[test]
    fn written_block_sections_decode_to_their_values_for_every_strategy() {
        init_vanilla_registry();
        let mut rng = 0x9E37_79B9_7F4A_7C15_u64;
        for distinct in [1u16, 2, 3, 4, 5, 16, 17, 33, 65, 129, 256, 257, 4096] {
            let mut cube = Box::new([[[BlockStateId::default(); 16]; 16]; 16]);
            for (index, value) in cube.iter_mut().flatten().flatten().enumerate() {
                // Every state appears at least once, the rest are random.
                let state = if index < usize::from(distinct) {
                    index as u16
                } else {
                    (xorshift(&mut rng) % u64::from(distinct)) as u16
                };
                *value = BlockStateId(1 + state);
            }
            let container = BlockPalette::from_cube(cube);
            let mut written = Vec::new();
            container
                .write(&mut written)
                .expect("a valid container should encode");

            if distinct > 256 {
                assert_eq!(written[0], block_state_global_bits());
            }
            let expected: Vec<u32> = container
                .collect_values()
                .iter()
                .map(ToGlobalId::to_global_id)
                .collect();
            assert_eq!(
                decode_written(&written, BlockPalette::VOLUME, 8),
                expected,
                "{distinct} distinct states"
            );
        }
    }

    #[test]
    fn written_biome_sections_decode_to_their_values_for_every_strategy() {
        init_vanilla_registry();
        for distinct in [1u16, 2, 3, 4, 5, 16, 17, 33, 64] {
            let mut cube = Box::new([[[0u16; 16]; 16]; 16]);
            for (index, value) in cube.iter_mut().flatten().flatten().enumerate() {
                *value = index as u16 % distinct;
            }
            let container = BiomePalette::from_cube(cube);
            let mut written = Vec::new();
            container
                .write(&mut written)
                .expect("a valid container should encode");

            let expected: Vec<u32> = container
                .collect_values()
                .iter()
                .map(|v| u32::from(*v))
                .collect();
            assert_eq!(
                decode_written(&written, BiomePalette::VOLUME, 8),
                expected,
                "{distinct} distinct biomes"
            );
        }
    }

    /// Global-palette ids are written without a section palette, so an id wider than the
    /// global width would spill into the neighboring entry instead of being rejected.
    #[test]
    fn write_rejects_global_id_too_wide_for_the_global_palette() {
        init_vanilla_registry();
        let global_bits = biome_global_bits();
        let mut cube = Box::new([[[0u16; 16]; 16]; 16]);
        for (index, value) in cube.iter_mut().flatten().flatten().enumerate() {
            *value = index as u16;
        }
        cube[0][0][0] = 1 << global_bits;
        let container = BiomePalette::from_cube(cube);

        let mut written = Vec::new();
        let error = container
            .write(&mut written)
            .expect_err("an id too wide for the global palette must not encode");
        assert_eq!(error.kind(), ErrorKind::InvalidData);
        assert!(written.is_empty(), "nothing should be written on failure");
    }

    #[test]
    fn write_rejects_bad_local_and_global_indices_before_writing_any_bytes() {
        init_vanilla_registry();
        for distinct in [3, 5, 17, 257] {
            let mut cube = Box::new([[[BlockStateId(0); 16]; 16]; 16]);
            for (i, value) in cube
                .as_flattened_mut()
                .as_flattened_mut()
                .iter_mut()
                .enumerate()
            {
                *value = BlockStateId((i % distinct) as u16);
            }
            let mut container = BlockPalette::from_cube(cube);
            let BlockPalette::Heterogeneous(data) = &mut container else {
                panic!("mixed section");
            };
            data.set_index_at(BlockPalette::VOLUME - 1, distinct);

            let mut written = Vec::new();
            let error = container
                .write(&mut written)
                .expect_err("an out-of-range palette index must not encode");
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{distinct} states");
            assert!(written.is_empty(), "{distinct} states");
        }
    }
}
