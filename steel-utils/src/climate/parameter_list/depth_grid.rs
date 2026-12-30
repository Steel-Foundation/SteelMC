//! Exact nearest-leaf lookup when the non-depth bounds contain the target.

use std::array;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::iter::repeat_n;
use std::ops::Range;

use super::RTreeNode;
use crate::climate::{Parameter, ParameterPoint, TargetPoint};

const PROJECTED_AXIS_COUNT: usize = 5;
const INDEXED_DEPTH_GROUP_COUNT: usize = 2;
const DIRECT_LEAF_LIMIT: usize = 8;
const GRID_CELL_LIMIT: usize = 1 << 20;
const MISSING_RANK: u16 = u16::MAX;

type Cell = [u16; INDEXED_DEPTH_GROUP_COUNT];

pub(super) struct DepthGrid {
    axes: [AxisLookup; PROJECTED_AXIS_COUNT],
    cells: Box<[Cell]>,
    depths: [Parameter; INDEXED_DEPTH_GROUP_COUNT],
    direct_depth_bounds: Option<Parameter>,
    direct_leaves: Box<[(u16, u16, Parameter)]>,
    leaf_indices: Box<[u16]>,
}

struct AxisLookup {
    min: i64,
    offsets: Box<[u32]>,
}

impl AxisLookup {
    fn new(boundaries: &[i64], stride: usize) -> Self {
        let offsets = boundaries
            .array_windows()
            .enumerate()
            .flat_map(|(index, &[start, end_exclusive])| {
                repeat_n((index * stride) as u32, (end_exclusive - start) as usize)
            })
            .collect();

        Self {
            min: boundaries[0],
            offsets,
        }
    }

    #[inline]
    fn offset(&self, coordinate: i64) -> Option<usize> {
        let local = usize::try_from(coordinate.checked_sub(self.min)?).ok()?;

        self.offsets.get(local).map(|&offset| offset as usize)
    }
}

impl DepthGrid {
    pub(super) fn new<T>(values: &[(ParameterPoint, T)], root: &RTreeNode) -> Option<Self> {
        if values.len() >= usize::from(MISSING_RANK)
            || values.iter().any(|(point, _)| {
                // The tree adds a constant to every distance only while all offsets are zero.
                point.offset != 0
                    || point.parameter_space().iter().any(|range| {
                        range.min > range.max
                            || i16::try_from(range.min).is_err()
                            || i16::try_from(range.max).is_err()
                    })
            })
        {
            return None;
        }

        let mut depth_counts = BTreeMap::new();
        for (point, _) in values {
            *depth_counts
                .entry((point.depth.min, point.depth.max))
                .or_insert(0) += 1;
        }

        let mut groups: Vec<_> = depth_counts.into_iter().collect();
        groups.sort_by_key(|&(_, count)| Reverse(count));

        let [(first_depth, first_count), (second_depth, second_count), ..] = groups.as_slice()
        else {
            return None;
        };

        if values.len() - first_count - second_count > DIRECT_LEAF_LIMIT {
            return None;
        }

        let depths = [first_depth, second_depth].map(|&(min, max)| Parameter::new(min, max));
        let mut leaf_indices = Vec::with_capacity(values.len());
        Self::collect_leaf_indices(root, &mut leaf_indices);

        let mut boundaries: [Vec<i64>; PROJECTED_AXIS_COUNT] = array::from_fn(|_| Vec::new());
        let mut direct_leaves = Vec::new();
        let mut direct_min_depth = i64::MAX;
        let mut direct_max_depth = i64::MIN;
        let mut covered_leaves = Vec::new();

        for (rank, &index) in leaf_indices.iter().enumerate() {
            let (point, _) = &values[usize::from(index)];

            let Some(group) = depths.iter().position(|&depth| point.depth == depth) else {
                direct_min_depth = direct_min_depth.min(point.depth.min);
                direct_max_depth = direct_max_depth.max(point.depth.max);
                direct_leaves.push((rank as u16, index, point.depth));
                continue;
            };

            covered_leaves.push((rank as u16, group));
            for (boundaries, range) in boundaries.iter_mut().zip(Self::projected_bounds(point)) {
                boundaries.extend([range.min, range.max]);
            }
        }
        let direct_depth_bounds = (!direct_leaves.is_empty())
            .then_some(Parameter::new(direct_min_depth, direct_max_depth));

        for points in &mut boundaries {
            points.sort_unstable();
            points.dedup();
            if points.len() < 2 {
                return None;
            }
        }

        let lengths: [usize; PROJECTED_AXIS_COUNT] =
            array::from_fn(|axis| boundaries[axis].len() - 1);
        let count = lengths.iter().try_fold(1_usize, |count, &len| {
            count
                .checked_mul(len)
                .filter(|&count| count <= GRID_CELL_LIMIT)
        })?;

        let mut cells = vec![[MISSING_RANK; INDEXED_DEPTH_GROUP_COUNT]; count].into_boxed_slice();
        for (rank, group) in covered_leaves {
            let (point, _) = &values[usize::from(leaf_indices[usize::from(rank)])];
            let bounds = Self::projected_bounds(point);

            let ranges: [Range<usize>; PROJECTED_AXIS_COUNT] = array::try_from_fn(|axis| {
                let points = &boundaries[axis];
                let lower = bounds[axis].min;
                let start = points.binary_search(&lower).ok()?;
                let end = points.binary_search(&bounds[axis].max).ok()?;

                Some(start..end)
            })?;

            Self::record(&mut cells, &lengths, &ranges, group, rank);
        }

        let axes = array::from_fn(|axis| {
            AxisLookup::new(&boundaries[axis], lengths[axis + 1..].iter().product())
        });

        Some(Self {
            axes,
            cells,
            depths,
            direct_depth_bounds,
            direct_leaves: direct_leaves.into_boxed_slice(),
            leaf_indices: leaf_indices.into_boxed_slice(),
        })
    }

    fn collect_leaf_indices(node: &RTreeNode, indices: &mut Vec<u16>) {
        match node {
            RTreeNode::Leaf { value_index, .. } => indices.push(*value_index as u16),
            RTreeNode::SubTree { children, .. } => {
                for child in children {
                    Self::collect_leaf_indices(child, indices);
                }
            }
        }
    }

    const fn projected_bounds(point: &ParameterPoint) -> [Parameter; PROJECTED_AXIS_COUNT] {
        [
            point.temperature,
            point.humidity,
            point.continentalness,
            point.erosion,
            point.weirdness,
        ]
    }

    fn record(
        cells: &mut [Cell],
        lengths: &[usize],
        ranges: &[Range<usize>],
        group: usize,
        rank: u16,
    ) {
        if let (Some((&len, remaining_lengths)), Some((range, remaining_ranges))) =
            (lengths.split_first(), ranges.split_first())
        {
            let stride = cells.len() / len;
            for cells in cells
                .chunks_exact_mut(stride)
                .skip(range.start)
                .take(range.len())
            {
                Self::record(cells, remaining_lengths, remaining_ranges, group, rank);
            }
        } else {
            cells[0][group] = cells[0][group].min(rank);
        }
    }

    pub(super) fn find<T>(
        &self,
        values: &[(ParameterPoint, T)],
        target: &TargetPoint,
        previous: Option<usize>,
    ) -> Option<usize> {
        i16::try_from(target.depth).ok()?;
        let coordinates = [
            target.temperature,
            target.humidity,
            target.continentalness,
            target.erosion,
            target.weirdness,
        ];

        let cell = self
            .axes
            .iter()
            .zip(coordinates)
            .try_fold(0, |index, (axis, coordinate)| {
                Some(index + axis.offset(coordinate)?)
            })?;

        let [first, second] = self.cells[cell];
        if first == MISSING_RANK || second == MISSING_RANK {
            return None;
        }

        let [first_dist, second_dist] = self.depths.map(|depth| {
            let distance = depth.distance(target.depth);
            distance * distance
        });

        let mut best = (first_dist, first).min((second_dist, second));
        if let Some(bounds) = self.direct_depth_bounds {
            let min_depth_dist = bounds.distance(target.depth);
            if min_depth_dist * min_depth_dist <= best.0 {
                for &(rank, leaf_index, depth) in &self.direct_leaves {
                    let d = depth.distance(target.depth);
                    let d2 = d * d;
                    if d2 > best.0 || (d2 == best.0 && rank >= best.1) {
                        continue;
                    }
                    let index = usize::from(leaf_index);
                    best = best.min((values[index].0.fitness(target), rank));
                }
            }
        }

        let best_index = usize::from(self.leaf_indices[usize::from(best.1)]);
        if let Some(index) = previous
            && (index == best_index || values[index].0.fitness(target) == best.0)
        {
            return Some(index);
        }

        Some(best_index)
    }
}
