//! Biome classes for surface rules

use rustc_hash::FxHashMap;

use steel_registry::REGISTRY;
use steel_worldgen::density::{DimensionNoises, NoiseSettings};
use steel_worldgen::surface_partial::PartialSurfaceOutcome;

/// partition of biome ids into classes
pub(super) struct SurfaceBiomeClasses {
    class_of: Box<[u16]>,
    /// Which of the rule's biome sets contain each biome, as one bit per set.
    set_masks: Box<[u64]>,
    below_preliminary: Box<[PartialSurfaceOutcome]>,
    min_y: i32,
    height: i32,
}

impl SurfaceBiomeClasses {
    /// Groups biomes by the rule's biome sets. `None` if unused or if there are too many sets.
    pub(super) fn new<N: DimensionNoises>() -> Option<Self> {
        let sets = N::surface_rule_biome_sets();
        if !N::surface_rule_uses_biome() || sets.len() > u64::BITS as usize {
            return None;
        }

        let set_masks: Box<[u64]> = REGISTRY
            .biomes
            .iter()
            .map(|(id, _)| {
                sets.iter()
                    .enumerate()
                    .filter(|(_, set)| set.contains(&(id as u16)))
                    .fold(0, |mask, (bit, _)| mask | 1 << bit)
            })
            .collect();

        let mut classes = FxHashMap::<u64, u16>::default();
        let mut class_masks = Vec::new();
        let class_of = set_masks
            .iter()
            .map(|&mask| {
                let next = classes.len() as u16;
                *classes.entry(mask).or_insert_with(|| {
                    class_masks.push(mask);
                    next
                })
            })
            .collect();

        let min_y = N::Settings::MIN_Y;
        let height = N::Settings::HEIGHT;
        let below_preliminary = if N::surface_rule_uses_preliminary_surface() {
            let rule = N::surface_rule_below_preliminary_surface();
            class_masks
                .iter()
                .flat_map(|&mask| (min_y..min_y + height).map(move |y| rule.resolve(y, mask)))
                .collect()
        } else {
            Box::default()
        };

        Some(Self {
            class_of,
            set_masks,
            below_preliminary,
            min_y,
            height,
        })
    }

    /// Which of the rule's biome sets contain the biome, as one bit per set.
    pub(super) fn set_mask(&self, biome_id: u16) -> Option<u64> {
        self.set_masks.get(usize::from(biome_id)).copied()
    }

    /// Resolves the surface rule below the preliminary surface from Y and biome alone.
    pub(super) fn below_preliminary_outcome(
        &self,
        biome_id: u16,
        block_y: i32,
    ) -> PartialSurfaceOutcome {
        let Some(&class) = self.class_of.get(usize::from(biome_id)) else {
            return PartialSurfaceOutcome::Evaluate;
        };
        let index = usize::from(class) * self.height as usize + (block_y - self.min_y) as usize;
        self.below_preliminary
            .get(index)
            .copied()
            .unwrap_or(PartialSurfaceOutcome::Evaluate)
    }
}
