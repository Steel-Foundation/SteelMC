//! R-Tree backed parameter list for climate-based biome lookup.
//!
//! Implements vanilla's `Climate.ParameterList` with a flattened R-Tree for
//! cache-efficient nearest-neighbor search. The tree is built once at startup
//! using vanilla's algorithm, then flattened into a BFS-ordered contiguous
//! array where children of the same parent occupy adjacent indices.

// Vanilla uses `(a + b) / 2` (integer division, truncates toward zero) for midpoints.
// `i64::midpoint` rounds differently for negative odd sums, so we can't use it.
#![expect(
    clippy::manual_midpoint,
    reason = "must match vanilla's truncate-toward-zero behavior"
)]

use std::cmp::Ordering;
use std::mem::size_of;

use rayon::iter::{IntoParallelIterator, ParallelIterator};

use super::PARAMETER_COUNT;
use super::types::{Parameter, ParameterPoint, TargetPoint};

mod depth_grid;

use depth_grid::DepthGrid;

/// Maximum children per tree node.
const CHILDREN_PER_NODE: usize = 19;

/// Coordinate bound within which `i32` differences and the sum of 7 `i64` squared
/// distances are guaranteed not to overflow. Vanilla climate coordinates lie in
/// roughly `[-20_000, 20_000]`.
const SAFE_COMPACT_COORD: i64 = 500_000_000;

#[inline]
const fn fits_compact_coord(value: i64) -> bool {
    value >= -SAFE_COMPACT_COORD && value <= SAFE_COMPACT_COORD
}

#[inline]
fn target_to_compact(target: &[i64; PARAMETER_COUNT]) -> Option<[i32; PARAMETER_COUNT]> {
    if target.iter().all(|&v| fits_compact_coord(v)) {
        Some(target.map(|v| v as i32))
    } else {
        None
    }
}

/// R-Tree node used during construction only. After building, the tree is
/// flattened into a `Vec<FlatNode>` for search.
enum RTreeNode {
    /// Leaf node containing a single biome entry.
    Leaf {
        parameter_space: [Parameter; PARAMETER_COUNT],
        value_index: usize,
    },
    /// Internal node with children and a bounding box.
    SubTree {
        parameter_space: [Parameter; PARAMETER_COUNT],
        children: Vec<RTreeNode>,
    },
}

impl RTreeNode {
    /// Get the parameter space (bounding box) of this node.
    const fn parameter_space(&self) -> &[Parameter; PARAMETER_COUNT] {
        match self {
            Self::Leaf {
                parameter_space, ..
            }
            | Self::SubTree {
                parameter_space, ..
            } => parameter_space,
        }
    }
}

/// Build data used during tree construction.
#[derive(Clone)]
struct BuildEntry {
    parameter_space: [Parameter; PARAMETER_COUNT],
    index: usize,
}

/// Build the bounding box for a set of child nodes.
fn build_parameter_space(children: &[RTreeNode]) -> [Parameter; PARAMETER_COUNT] {
    let mut bounds: [Option<Parameter>; PARAMETER_COUNT] = [None; PARAMETER_COUNT];
    for child in children {
        let ps = child.parameter_space();
        for d in 0..PARAMETER_COUNT {
            bounds[d] = Some(ps[d].span_with(bounds[d].as_ref()));
        }
    }
    bounds.map(|b| b.expect("bounds should be initialized"))
}

/// Calculate the cost of a bounding box (sum of range widths).
fn cost(parameter_space: &[Parameter; PARAMETER_COUNT]) -> i64 {
    let mut result = 0i64;
    for p in parameter_space {
        result += (p.max - p.min).abs();
    }
    result
}

/// Build an R-Tree from a list of entries, matching vanilla's algorithm.
fn build_tree(entries: &mut [BuildEntry]) -> RTreeNode {
    assert!(!entries.is_empty());

    if entries.len() == 1 {
        return RTreeNode::Leaf {
            parameter_space: entries[0].parameter_space,
            value_index: entries[0].index,
        };
    }

    if entries.len() <= CHILDREN_PER_NODE {
        // Sort by total magnitude of centers across all dimensions
        entries.sort_by_key(|e| {
            e.parameter_space
                .iter()
                .map(|p| ((p.min + p.max) / 2).abs())
                .sum::<i64>()
        });

        let children: Vec<RTreeNode> = entries
            .iter()
            .map(|e| RTreeNode::Leaf {
                parameter_space: e.parameter_space,
                value_index: e.index,
            })
            .collect();
        let ps = build_parameter_space(&children);
        return RTreeNode::SubTree {
            parameter_space: ps,
            children,
        };
    }

    // Try splitting along each dimension, choose minimum cost.
    // Like vanilla, save the bucketized entries when we find a better dimension.
    // This is critical because vanilla sorts `children` in-place for each dimension
    // and `bucketize()` captures a snapshot. Later sorts don't affect saved buckets.
    // Re-sorting after the loop would produce different stable-sort tie-breaking.
    let mut min_cost = i64::MAX;
    let mut best_dim = 0;
    let mut best_buckets: Option<Vec<Vec<BuildEntry>>> = None;

    for d in 0..PARAMETER_COUNT {
        sort_entries(entries, d);
        let (bucket_cost, buckets) = snapshot_buckets(entries);
        if min_cost > bucket_cost {
            min_cost = bucket_cost;
            best_dim = d;
            best_buckets = Some(buckets);
        }
    }

    // Build subtrees from the saved buckets (entries in the order sorted by best_dim)
    let buckets = best_buckets.expect("should have found at least one dimension");

    // Compute bounding box for each bucket, pair with entries for sorting
    let mut bucket_subtrees: Vec<([Parameter; PARAMETER_COUNT], Vec<BuildEntry>)> = buckets
        .into_iter()
        .map(|bucket_entries| {
            let mut bounds: [Option<Parameter>; PARAMETER_COUNT] = [None; PARAMETER_COUNT];
            for e in &bucket_entries {
                for dim in 0..PARAMETER_COUNT {
                    bounds[dim] = Some(e.parameter_space[dim].span_with(bounds[dim].as_ref()));
                }
            }
            let ps = bounds.map(|b| b.expect("bounds should be initialized"));
            (ps, bucket_entries)
        })
        .collect();

    // Sort the bucket subtrees by the best dimension (absolute=true)
    sort_bucket_subtrees(&mut bucket_subtrees, best_dim);
    // For each bucket, recursively build
    let final_children: Vec<RTreeNode> = bucket_subtrees
        .into_par_iter()
        .map(|(_, mut child_entries)| build_tree(&mut child_entries))
        .collect();

    let ps = build_parameter_space(&final_children);
    RTreeNode::SubTree {
        parameter_space: ps,
        children: final_children,
    }
}

/// Sort entries by a dimension, with tiebreaking by subsequent dimensions.
fn sort_entries(entries: &mut [BuildEntry], dimension: usize) {
    entries.sort_by(|a, b| {
        for offset in 0..PARAMETER_COUNT {
            let d = (dimension + offset) % PARAMETER_COUNT;
            let center_a = (a.parameter_space[d].min + a.parameter_space[d].max) / 2;
            let center_b = (b.parameter_space[d].min + b.parameter_space[d].max) / 2;
            let cmp = center_a.cmp(&center_b);
            if cmp != Ordering::Equal {
                return cmp;
            }
        }
        Ordering::Equal
    });
}

/// Sort bucket subtrees by a dimension (absolute=true), matching vanilla's
/// `sort(minBuckets, dimensions, minDimension, true)`.
fn sort_bucket_subtrees(
    subtrees: &mut [([Parameter; PARAMETER_COUNT], Vec<BuildEntry>)],
    dimension: usize,
) {
    subtrees.sort_by(|a, b| {
        for offset in 0..PARAMETER_COUNT {
            let d = (dimension + offset) % PARAMETER_COUNT;
            let center_a = (a.0[d].min + a.0[d].max) / 2;
            let center_b = (b.0[d].min + b.0[d].max) / 2;
            let cmp = center_a.abs().cmp(&center_b.abs());
            if cmp != Ordering::Equal {
                return cmp;
            }
        }
        Ordering::Equal
    });
}

/// Compute the expected bucket size from vanilla's formula.
fn expected_children_count(total: usize) -> usize {
    let log_base_children = ((total as f64) - 0.01).ln() / (CHILDREN_PER_NODE as f64).ln();
    (CHILDREN_PER_NODE as f64).powf(log_base_children.floor()) as usize
}

/// Snapshot the current entry order into buckets and compute total cost.
///
/// This matches vanilla's `bucketize()` which creates `SubTree` objects that
/// capture the children's current sorted order. We return cloned entries so
/// that later sorts of the original slice don't affect the saved buckets.
fn snapshot_buckets(entries: &[BuildEntry]) -> (i64, Vec<Vec<BuildEntry>>) {
    let expected = expected_children_count(entries.len());
    let mut buckets = Vec::new();
    let mut total_cost = 0i64;
    let mut start = 0;
    while start < entries.len() {
        let end = (start + expected).min(entries.len());
        let bucket = entries[start..end].to_vec();
        // Compute bounding box cost for this bucket
        let mut bounds: [Option<Parameter>; PARAMETER_COUNT] = [None; PARAMETER_COUNT];
        for e in &bucket {
            for d in 0..PARAMETER_COUNT {
                bounds[d] = Some(e.parameter_space[d].span_with(bounds[d].as_ref()));
            }
        }
        let ps = bounds.map(|b| b.expect("bounds should be initialized"));
        total_cost += cost(&ps);
        buckets.push(bucket);
        start = end;
    }
    (total_cost, buckets)
}

/// Compact node for the flattened R-Tree.
///
/// Children of the same parent are stored at contiguous indices in a single
/// `Vec<FlatNode>`, enabling cache-efficient iteration during search.
/// The BFS-order layout also means that nodes accessed together during a
/// search tend to be near each other in memory.
struct FlatNode {
    /// Bounding box minimum values for each parameter dimension.
    mins: [i64; PARAMETER_COUNT],
    /// Bounding box maximum values for each parameter dimension.
    maxs: [i64; PARAMETER_COUNT],
    /// For leaf nodes: index into the values array.
    /// For subtree nodes: `u32::MAX` (sentinel).
    value_index: u32,
    /// Start index of children in the nodes array (subtree only).
    children_start: u32,
    /// Number of children (0 = leaf, 1..=6 = subtree).
    children_count: u8,
}

impl FlatNode {
    /// Compute the squared distance from a target point to this node's bounding box.
    ///
    /// Uses branchless `max` operations (compiles to `cmov`) to avoid branch
    /// mispredictions in the hot inner loop.
    #[inline]
    fn distance(&self, target: &[i64; PARAMETER_COUNT]) -> i64 {
        let mut d = 0i64;
        for i in 0..PARAMETER_COUNT {
            let di = (target[i] - self.maxs[i] + 1)
                .max(self.mins[i] - target[i])
                .max(0);
            d += di * di;
        }
        d
    }

    #[inline]
    const fn is_leaf(&self) -> bool {
        self.children_count == 0
    }
}

/// Flatten an R-Tree into a contiguous `Vec` using BFS ordering.
///
/// BFS guarantees that all children of the same parent occupy contiguous
/// indices, which is the key property for cache-efficient search.
fn flatten_tree(root: RTreeNode) -> Vec<FlatNode> {
    use std::collections::VecDeque;

    let mut nodes: Vec<FlatNode> = Vec::new();
    // Queue of (children_batch, parent_flat_index).
    // Each batch is a Vec of siblings that will be laid out contiguously.
    let mut queue: VecDeque<(Vec<RTreeNode>, Option<u32>)> = VecDeque::new();
    queue.push_back((vec![root], None));

    while let Some((batch, parent_idx)) = queue.pop_front() {
        let batch_start = nodes.len() as u32;

        // Fix up parent's children_start to point to this batch
        if let Some(pidx) = parent_idx {
            nodes[pidx as usize].children_start = batch_start;
        }

        for node in batch {
            let flat_idx = nodes.len() as u32;
            match node {
                RTreeNode::Leaf {
                    parameter_space,
                    value_index,
                } => {
                    nodes.push(FlatNode {
                        mins: parameter_space.map(|p| p.min),
                        maxs: parameter_space.map(|p| p.max),
                        value_index: value_index as u32,
                        children_start: 0,
                        children_count: 0,
                    });
                }
                RTreeNode::SubTree {
                    parameter_space,
                    children,
                } => {
                    let children_count = children.len() as u8;
                    nodes.push(FlatNode {
                        mins: parameter_space.map(|p| p.min),
                        maxs: parameter_space.map(|p| p.max),
                        value_index: u32::MAX,
                        children_start: 0, // fixed up when children batch is processed
                        children_count,
                    });
                    queue.push_back((children, Some(flat_idx)));
                }
            }
        }
    }

    nodes
}

/// Cache-line-sized (64-byte) flattened R-Tree node for coordinates within
/// `±SAFE_COMPACT_COORD`.
#[repr(C, align(64))]
struct CompactFlatNode {
    mins: [i32; PARAMETER_COUNT],
    maxs: [i32; PARAMETER_COUNT],
    /// Leaf: index into `values`. Subtree: start index of children in `nodes`.
    payload: u32,
    /// Number of children (`0` = leaf, `1..=CHILDREN_PER_NODE` = subtree).
    children_count: u8,
}

const _: () = assert!(size_of::<CompactFlatNode>() == 64);

impl CompactFlatNode {
    #[inline]
    fn distance(&self, target: &[i32; PARAMETER_COUNT]) -> i64 {
        let mut d = 0i64;
        for i in 0..PARAMETER_COUNT {
            let di = (target[i] - self.maxs[i] + 1)
                .max(self.mins[i] - target[i])
                .max(0);
            let di = i64::from(di);
            d += di * di;
        }
        d
    }

    #[inline]
    fn distance_wide(&self, target: &[i64; PARAMETER_COUNT]) -> i64 {
        let mut d = 0i64;
        for i in 0..PARAMETER_COUNT {
            let di = (target[i] - i64::from(self.maxs[i]) + 1)
                .max(i64::from(self.mins[i]) - target[i])
                .max(0);
            d += di * di;
        }
        d
    }

    #[inline]
    const fn is_leaf(&self) -> bool {
        self.children_count == 0
    }
}

/// Flattened R-Tree node storage, using 64-byte compact nodes whenever all tree
/// bounds fit in `±SAFE_COMPACT_COORD`.
enum FlatNodes {
    Compact(Vec<CompactFlatNode>),
    Wide(Vec<FlatNode>),
}

impl FlatNodes {
    fn from_wide(wide: Vec<FlatNode>) -> Self {
        let fits_compact = wide.iter().all(|node| {
            node.mins.iter().all(|&v| fits_compact_coord(v))
                && node.maxs.iter().all(|&v| fits_compact_coord(v))
        });
        if !fits_compact {
            return Self::Wide(wide);
        }

        let compact = wide
            .into_iter()
            .map(|node| CompactFlatNode {
                mins: node.mins.map(|v| v as i32),
                maxs: node.maxs.map(|v| v as i32),
                payload: if node.is_leaf() {
                    node.value_index
                } else {
                    node.children_start
                },
                children_count: node.children_count,
            })
            .collect();
        Self::Compact(compact)
    }

    #[inline]
    fn root_leaf_value_index(&self) -> Option<usize> {
        match self {
            Self::Compact(nodes) => nodes[0].is_leaf().then_some(nodes[0].payload as usize),
            Self::Wide(nodes) => nodes[0].is_leaf().then_some(nodes[0].value_index as usize),
        }
    }

    #[inline]
    fn search_nearest(
        &self,
        target: &[i64; PARAMETER_COUNT],
        best_dist: &mut i64,
        best_idx: &mut Option<u32>,
    ) {
        match self {
            Self::Compact(nodes) => {
                if let Some(compact_target) = target_to_compact(target) {
                    let root_dist = nodes[0].distance(&compact_target);
                    if *best_dist <= root_dist {
                        return;
                    }
                    search_nearest_compact(
                        nodes,
                        &nodes[0],
                        &compact_target,
                        root_dist,
                        best_dist,
                        best_idx,
                    );
                } else {
                    search_nearest_compact_wide(nodes, &nodes[0], target, best_dist, best_idx);
                }
            }
            Self::Wide(nodes) => {
                search_nearest(nodes, &nodes[0], target, best_dist, best_idx);
            }
        }
    }
}

/// Search the compact flat R-Tree for the nearest leaf to the target.
fn search_nearest_compact(
    nodes: &[CompactFlatNode],
    node: &CompactFlatNode,
    target: &[i32; PARAMETER_COUNT],
    root_dist: i64,
    best_dist: &mut i64,
    best_idx: &mut Option<u32>,
) {
    let start = node.payload as usize;
    let end = start + usize::from(node.children_count);
    let children = &nodes[start..end];

    for child in children {
        let child_dist = child.distance(target);
        // Vanilla uses strict > for pruning (skips equal distance).
        if *best_dist > child_dist {
            if child.is_leaf() {
                *best_dist = child_dist;
                *best_idx = Some(child.payload);
            } else {
                search_nearest_compact(nodes, child, target, root_dist, best_dist, best_idx);
            }
            // No leaf in the tree can have distance strictly below the root bounding box.
            if *best_dist <= root_dist {
                return;
            }
        }
    }
}

/// Fallback search for compact trees queried with an out-of-range `i64` target.
fn search_nearest_compact_wide(
    nodes: &[CompactFlatNode],
    node: &CompactFlatNode,
    target: &[i64; PARAMETER_COUNT],
    best_dist: &mut i64,
    best_idx: &mut Option<u32>,
) {
    let start = node.payload as usize;
    let end = start + usize::from(node.children_count);
    let children = &nodes[start..end];

    for child in children {
        let child_dist = child.distance_wide(target);
        if *best_dist > child_dist {
            if child.is_leaf() {
                *best_dist = child_dist;
                *best_idx = Some(child.payload);
            } else {
                search_nearest_compact_wide(nodes, child, target, best_dist, best_idx);
            }
        }
    }
}

/// Search the flat R-Tree for the nearest leaf to the target.
///
/// Matches vanilla's `SubTree.search()` which passes the candidate through
/// recursion and checks the returned leaf distance against the local best.
fn search_nearest(
    nodes: &[FlatNode],
    node: &FlatNode,
    target: &[i64; PARAMETER_COUNT],
    best_dist: &mut i64,
    best_idx: &mut Option<u32>,
) {
    let start = node.children_start as usize;
    let end = start + node.children_count as usize;
    let children = &nodes[start..end];

    for child in children {
        let child_dist = child.distance(target);
        // Vanilla uses strict > for pruning (skips equal distance)
        if *best_dist > child_dist {
            if child.is_leaf() {
                // Leaf: child_dist IS the exact distance — no recursion needed
                *best_dist = child_dist;
                *best_idx = Some(child.value_index);
            } else {
                // Subtree: recurse into children
                search_nearest(nodes, child, target, best_dist, best_idx);
            }
        }
    }
}

/// A list of biome parameter points with their associated values.
///
/// Uses an R-Tree for lookup matching vanilla's `Climate.ParameterList`.
pub struct ParameterList<T> {
    /// The biome entries (parameter point, value pairs)
    values: Vec<(ParameterPoint, T)>,
    /// Cached parameter spaces for each value (for distance computation in lastResult)
    param_spaces: Vec<[Parameter; PARAMETER_COUNT]>,
    /// Flat R-Tree nodes in BFS order. Root is at index 0.
    nodes: FlatNodes,
    depth_grid: Option<DepthGrid>,
}

impl<T> ParameterList<T> {
    /// Create a new parameter list from values, building an R-Tree index.
    ///
    /// # Panics
    ///
    /// Panics if `values` is empty.
    #[must_use]
    pub fn new(values: Vec<(ParameterPoint, T)>) -> Self {
        Self::build(values, false)
    }

    /// Adds an exact depth-group lookup for a densely covered climate preset.
    ///
    /// The original tree handles queries outside the grid and unsupported presets.
    ///
    /// # Panics
    ///
    /// Panics if `values` is empty.
    #[must_use]
    pub fn with_depth_grid(values: Vec<(ParameterPoint, T)>) -> Self {
        Self::build(values, true)
    }

    fn build(values: Vec<(ParameterPoint, T)>, use_depth_grid: bool) -> Self {
        assert!(!values.is_empty(), "Need at least one value");

        let param_spaces: Vec<[Parameter; PARAMETER_COUNT]> =
            values.iter().map(|(pp, _)| pp.parameter_space()).collect();

        // Build R-Tree from the parameter points
        let mut entries: Vec<BuildEntry> = values
            .iter()
            .enumerate()
            .map(|(i, (pp, _))| BuildEntry {
                parameter_space: pp.parameter_space(),
                index: i,
            })
            .collect();

        let root = build_tree(&mut entries);
        let depth_grid = if use_depth_grid {
            DepthGrid::new(&values, &root)
        } else {
            None
        };
        let nodes = FlatNodes::from_wide(flatten_tree(root));

        Self {
            values,
            param_spaces,
            nodes,
            depth_grid,
        }
    }

    /// Get the underlying values.
    #[must_use]
    pub fn values(&self) -> &[(ParameterPoint, T)] {
        &self.values
    }

    /// Find the best matching value for a target point (no caching).
    ///
    /// Uses R-Tree search matching vanilla's `Climate.ParameterList.findValue()`.
    ///
    /// Note: Vanilla warm-starts with `lastResult` via `ThreadLocal`, which can
    /// affect tie-breaking on equal-distance candidates. This version starts
    /// from `i64::MAX` (no warm-start). Use `find_value_cached` for the hot
    /// path to match vanilla's tie-breaking behavior.
    ///
    /// # Panics
    ///
    /// Panics if the R-Tree search fails to find any matching value.
    #[must_use]
    pub fn find_value(&self, target: &TargetPoint) -> &T {
        if let Some(grid) = &self.depth_grid
            && let Some(index) = grid.find(&self.values, target, None)
        {
            return &self.values[index].1;
        }
        let target_array = target.to_parameter_array();
        if let Some(leaf_idx) = self.nodes.root_leaf_value_index() {
            return &self.values[leaf_idx].1;
        }
        let mut best_dist = i64::MAX;
        let mut best_idx = None;
        self.nodes
            .search_nearest(&target_array, &mut best_dist, &mut best_idx);
        &self.values[best_idx.expect("R-Tree search should always find a value") as usize].1
    }

    /// Find the best matching value with lastResult caching.
    ///
    /// Matches vanilla's `Climate.ParameterList.findValue()` with `ThreadLocal`
    /// `lastNode` warm-starting. The cache stores the index of the last result,
    /// which is used as the initial candidate for the next search, improving
    /// both performance and tie-breaking behavior.
    ///
    /// # Panics
    ///
    /// Panics if the R-Tree search fails to find any matching value.
    #[must_use]
    pub fn find_value_cached(&self, target: &TargetPoint, cache: &mut Option<usize>) -> &T {
        if let Some(grid) = &self.depth_grid
            && let Some(index) = grid.find(&self.values, target, *cache)
        {
            *cache = Some(index);
            return &self.values[index].1;
        }
        let target_array = target.to_parameter_array();

        if let Some(idx) = self.nodes.root_leaf_value_index() {
            *cache = Some(idx);
            return &self.values[idx].1;
        }

        // Compute initial distance from cached last result
        let (mut best_dist, init_idx) = match *cache {
            Some(idx) => {
                let ps = &self.param_spaces[idx];
                let mut d = 0i64;
                for i in 0..PARAMETER_COUNT {
                    let di = ps[i].distance(target_array[i]);
                    d += di * di;
                }
                if d == 0
                    && matches!(self.nodes, FlatNodes::Compact(_))
                    && target_to_compact(&target_array).is_some()
                {
                    return &self.values[idx].1;
                }
                (d, Some(idx as u32))
            }
            None => (i64::MAX, None),
        };

        let mut best_idx = init_idx;
        self.nodes
            .search_nearest(&target_array, &mut best_dist, &mut best_idx);
        let result_idx = best_idx.expect("R-Tree search should always find a value") as usize;

        *cache = Some(result_idx);
        &self.values[result_idx].1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_grid_keeps_the_same_leaf_across_warm_ties_and_fallbacks() {
        let values = [(-6, 2, 0), (0, 6, 0), (-6, 2, 10), (0, 6, 10), (0, 1, 5)]
            .into_iter()
            .enumerate()
            .map(|(index, (min, max, depth))| {
                let unit = Parameter::new(0, 1);
                let point = ParameterPoint::new(
                    Parameter::new(min, max),
                    unit,
                    unit,
                    unit,
                    Parameter::new(depth, depth),
                    unit,
                    0,
                );
                (point, index)
            })
            .collect::<Vec<_>>();
        let reference = ParameterList::new(values.clone());
        let grid = ParameterList::with_depth_grid(values);
        assert!(grid.depth_grid.is_some());
        for start in [None, Some(0), Some(1), Some(2), Some(3), Some(4)] {
            let (mut reference_cache, mut grid_cache) = (start, start);
            for (temperature, depth) in [(2, 5), (1, 5), (0, 0), (0, 10), (-7, 5), (7, 5), (1, 8)] {
                let target = TargetPoint::new(temperature, 0, 0, 0, depth, 0);
                assert_eq!(
                    grid.find_value_cached(&target, &mut grid_cache),
                    reference.find_value_cached(&target, &mut reference_cache),
                );
                assert_eq!(grid_cache, reference_cache);
                if start.is_none() {
                    assert_eq!(grid.find_value(&target), reference.find_value(&target));
                }
            }
        }
    }

    #[test]
    fn test_parameter_list_find_value() {
        let values = vec![
            (
                ParameterPoint::new(
                    Parameter::new(-10000, 0),
                    Parameter::new(0, 0),
                    Parameter::new(0, 0),
                    Parameter::new(0, 0),
                    Parameter::new(0, 0),
                    Parameter::new(0, 0),
                    0,
                ),
                "cold",
            ),
            (
                ParameterPoint::new(
                    Parameter::new(0, 10000),
                    Parameter::new(0, 0),
                    Parameter::new(0, 0),
                    Parameter::new(0, 0),
                    Parameter::new(0, 0),
                    Parameter::new(0, 0),
                    0,
                ),
                "hot",
            ),
        ];

        let list = ParameterList::new(values);

        // Cold biome should match negative temperature
        let cold_target = TargetPoint::new(-5000, 0, 0, 0, 0, 0);
        assert_eq!(*list.find_value(&cold_target), "cold");

        // Hot biome should match positive temperature
        let hot_target = TargetPoint::new(5000, 0, 0, 0, 0, 0);
        assert_eq!(*list.find_value(&hot_target), "hot");
    }

    #[test]
    fn compact_and_wide_rtree_match_including_zero_distance_cache_tiebreaking() {
        let mut values = Vec::new();
        for i in 0..30_i64 {
            let min = (i - 15) * 1000;
            let max = min + 1500; // overlapping ranges create exact zero-distance ties
            values.push((
                ParameterPoint::new(
                    Parameter::new(min, max),
                    Parameter::new(-5000, 5000),
                    Parameter::new(-5000, 5000),
                    Parameter::new(-5000, 5000),
                    Parameter::new(-5000, 5000),
                    Parameter::new(-5000, 5000),
                    0,
                ),
                i,
            ));
        }

        let compact_list = ParameterList::new(values.clone());
        assert!(matches!(compact_list.nodes, FlatNodes::Compact(_)));

        let mut wide_entries: Vec<BuildEntry> = values
            .iter()
            .enumerate()
            .map(|(i, (pp, _))| BuildEntry {
                parameter_space: pp.parameter_space(),
                index: i,
            })
            .collect();
        let wide_nodes = flatten_tree(build_tree(&mut wide_entries));
        let wide_list = ParameterList {
            param_spaces: values.iter().map(|(pp, _)| pp.parameter_space()).collect(),
            values,
            nodes: FlatNodes::Wide(wide_nodes),
            depth_grid: None,
        };

        let mut compact_cache = None;
        let mut wide_cache = None;
        for step in -20_000_i64..=20_000 {
            if step % 317 != 0 {
                continue;
            }
            let target = TargetPoint::new(step, step / 3, -step / 5, 0, 0, 0);
            assert_eq!(
                compact_list.find_value(&target),
                wide_list.find_value(&target)
            );
            assert_eq!(
                compact_list.find_value_cached(&target, &mut compact_cache),
                wide_list.find_value_cached(&target, &mut wide_cache)
            );
            assert_eq!(compact_cache, wide_cache);
        }

        // Out-of-compact-range target must fall back cleanly on a compact tree.
        let far_target = TargetPoint::new(SAFE_COMPACT_COORD + 1000, 0, 0, 0, 0, 0);
        assert_eq!(
            compact_list.find_value(&far_target),
            wide_list.find_value(&far_target)
        );
    }
}
