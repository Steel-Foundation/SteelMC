//! Recognizes the vanilla material ore density graph and folds its Y-only arithmetic.

use std::collections::BTreeMap;
use std::ops::Range;
use std::ptr;

use proc_macro2::{Literal, TokenStream};
use quote::quote;

use super::TranspilerInput;
use super::graph::same_corner_sampler;
use super::graph::unwrap_markers;
use crate::density::{DensityFunction, MappedType, MarkerType, RangeChoice, TwoArgType};
use crate::material_ore_layout::MATERIAL_ORE_CELL_HEIGHT;

pub(super) fn generate(
    density: &DensityFunction,
    input: &TranspilerInput,
    corners: &[&DensityFunction],
) -> Option<TokenStream> {
    let rule = extract(
        density,
        &input.registry,
        input.min_y..input.min_y.checked_add(input.height)?,
        input.cell_width,
        input.cell_height,
    )?;
    if input.cell_height != MATERIAL_ORE_CELL_HEIGHT as i32 {
        return None;
    }

    let channel = |value| {
        corners
            .iter()
            .position(|corner| same_corner_sampler(corner, unwrap_markers(value)))
    };
    let toggle = channel(rule.toggle)?;
    let a = channel(rule.ridges[0])?;
    let b = channel(rule.ridges[1])?;
    let negate = rule.negate_toggle;
    let cap = Literal::f32_unsuffixed(rule.ridge_limit);
    let density = Literal::f32_unsuffixed(rule.positive_density);
    let cell_height = MATERIAL_ORE_CELL_HEIGHT;
    let y_start =
        rule.y_range.start - (rule.y_range.start - input.min_y).rem_euclid(cell_height as i32);
    let segments = ((rule.y_range.end - y_start) as usize).div_ceil(cell_height);
    let table = (0..segments).map(|segment| {
        let limits = (0..cell_height).map(|lane| {
            let y = y_start + (segment * cell_height + lane) as i32;
            rule.toggle_ranges.get((y - rule.y_range.start) as usize)
        });
        let lower = limits.clone().map(|limit| {
            limit.map_or_else(
                || quote! { f32::INFINITY },
                |limit| {
                    let value = Literal::f32_unsuffixed(limit.start);
                    quote! { #value }
                },
            )
        });
        let upper = limits.clone().map(|limit| {
            limit.map_or_else(
                || quote! { f32::NEG_INFINITY },
                |limit| {
                    let value = Literal::f32_unsuffixed(limit.end);
                    quote! { #value }
                },
            )
        });
        let minimum = limits.flatten().map(|range| range.start).reduce(f32::min);
        let minimum = minimum.map_or_else(
            || quote! { f32::INFINITY },
            |value| {
                let value = Literal::f32_unsuffixed(value);
                quote! { #value }
            },
        );
        quote! { ([#(#lower),*], [#(#upper),*], #minimum) }
    });
    Some(quote! {
        const THRESHOLDS: [([f32; #cell_height], [f32; #cell_height], f32); #segments] = [#(#table),*];
        let offset = y - #y_start;
        if N == #cell_height
            && offset >= 0
            && offset % #cell_height as i32 == 0
            && let Some(&(lower, upper, minimum)) = THRESHOLDS.get(offset as usize / #cell_height)
            && let Some(samples) = interpolated.first_chunk::<#cell_height>()
        {
            let mask = steel_worldgen::noise::material_ore_mask::<CHANNELS, #toggle, #a, #b, #negate>(
                samples, lower, upper, minimum, #cap,
            );
            return (mask, Simd::splat(#density));
        }
    })
}

pub(super) struct MaterialOreThreshold<'a> {
    pub y_range: Range<i32>,
    /// One inclusive-lower, exclusive-upper range per Y after any toggle negation.
    pub toggle_ranges: Vec<Range<f32>>,
    pub negate_toggle: bool,
    pub ridge_limit: f32,
    pub positive_density: f32,
    pub toggle: &'a DensityFunction,
    pub ridges: [&'a DensityFunction; 2],
}

/// A successful match replaces the graph's positive density tests with three
/// channel comparisons. Unknown shapes continue through generic codegen.
pub(super) fn extract<'a>(
    density: &'a DensityFunction,
    registry: &'a BTreeMap<String, DensityFunction>,
    world_y: Range<i32>,
    cell_width: i32,
    cell_height: i32,
) -> Option<MaterialOreThreshold<'a>> {
    let graph = Graph {
        registry,
        cell_width,
        cell_height,
    };
    let y_gate = graph.choice(density)?;
    let mask_gate = graph.choice(&y_gate.when_in_range)?;
    let edge_gate = graph.choice(&mask_gate.when_in_range)?;
    for rejection in [y_gate, mask_gate, edge_gate] {
        if graph.constant(&rejection.when_out_of_range)? > 0.0 {
            return None;
        }
    }
    let positive_density = graph.constant(&edge_gate.when_in_range)?;
    let toggle_gate = graph.choice(&mask_gate.input)?;
    let excluded_toggle = choice_bounds(toggle_gate)?;
    let mask_bounds = choice_bounds(mask_gate)?;
    let (ridge_cap, strongest_ridge) =
        graph.binary(&toggle_gate.when_out_of_range, TwoArgType::Sub)?;
    let ridge_limit = graph.constant(ridge_cap)?;
    if positive_density <= 0.0
        || graph.constant(&toggle_gate.when_in_range)? >= 0.0
        || ridge_limit < 0.0
        || mask_bounds.start != 0.0
        || mask_bounds.end <= ridge_limit
    {
        return None;
    }

    // Both ridges are magnitudes, so ridge_limit - max can only pass the
    // zero cutoff when the selected magnitude is at most ridge_limit.
    let (ridge_a, ridge_b) = graph.binary(strongest_ridge, TwoArgType::Max)?;
    let ridges = [
        graph.absolute_channel(ridge_a)?,
        graph.absolute_channel(ridge_b)?,
    ];

    let (offset_toggle, edge) = graph.binary(&edge_gate.input, TwoArgType::Add)?;
    let (signed_toggle, toggle_offset) = graph.binary(offset_toggle, TwoArgType::Sub)?;
    let toggle_offset = graph.constant(toggle_offset)?;
    let signed_toggle = graph.resolve(signed_toggle)?;
    let (toggle, negate_toggle) = match signed_toggle {
        DensityFunction::Mapped(mapped) if mapped.op == MappedType::Negate => {
            (graph.resolve(&mapped.input)?, true)
        }
        toggle => (toggle, false),
    };
    if !ptr::eq(toggle, graph.resolve(&toggle_gate.input)?) {
        return None;
    }

    let edge_bounds = choice_bounds(edge_gate)?;
    let y_bounds = choice_bounds(y_gate)?;
    let mut toggle_ranges = Vec::new();
    let mut y_start = None;
    let mut y_end = None;
    for y in world_y {
        if !y_bounds.contains(&graph.value_at_y(&y_gate.input, y, registry.len())?) {
            continue;
        }
        if y_end.is_some_and(|next| y != next) {
            return None;
        }
        let edge = graph.value_at_y(edge, y, registry.len())?;
        let score = |toggle: f32| (toggle - toggle_offset) + edge;
        // A nonpositive signed toggle always fails once its maximum score at
        // zero is below the gate. The remaining floats are ordered by bits.
        if score(0.0) >= edge_bounds.start {
            return None;
        }
        let lower = first_at_least(&score, edge_bounds.start);
        let upper = first_at_least(&score, edge_bounds.end);
        let avoids_mask = if negate_toggle {
            lower > -excluded_toggle.start || upper <= -excluded_toggle.end
        } else {
            lower >= excluded_toggle.end || upper <= excluded_toggle.start
        };
        if lower >= upper || !avoids_mask {
            return None;
        }
        y_start.get_or_insert(y);
        y_end = y.checked_add(1);
        toggle_ranges.push(lower..upper);
    }

    Some(MaterialOreThreshold {
        y_range: y_start?..y_end?,
        toggle_ranges,
        negate_toggle,
        ridge_limit,
        positive_density,
        toggle: graph.interpolated(toggle)?,
        ridges,
    })
}

fn choice_bounds(choice: &RangeChoice) -> Option<Range<f32>> {
    let lower = choice.min_inclusive as f32;
    let upper = choice.max_exclusive as f32;
    (lower.is_finite() && upper.is_finite() && lower < upper).then_some(lower..upper)
}

fn first_at_least(score: &impl Fn(f32) -> f32, bound: f32) -> f32 {
    let mut low = 0.0_f32.to_bits();
    let mut high = f32::INFINITY.to_bits();
    while low < high {
        let mid = low + (high - low) / 2;
        if score(f32::from_bits(mid)) >= bound {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    f32::from_bits(low)
}

struct Graph<'a> {
    registry: &'a BTreeMap<String, DensityFunction>,
    cell_width: i32,
    cell_height: i32,
}

impl<'a> Graph<'a> {
    fn resolve(&self, mut node: &'a DensityFunction) -> Option<&'a DensityFunction> {
        let mut references = self.registry.len();
        loop {
            node = match node {
                DensityFunction::Reference(reference) => {
                    references = references.checked_sub(1)?;
                    self.registry.get(&reference.id)?
                }
                DensityFunction::Marker(marker)
                    if matches!(
                        marker.kind,
                        MarkerType::CacheOnce | MarkerType::CacheAllInCell
                    ) =>
                {
                    &marker.wrapped
                }
                _ => return Some(node),
            };
        }
    }

    fn choice(&self, node: &'a DensityFunction) -> Option<&'a RangeChoice> {
        match self.resolve(node)? {
            DensityFunction::RangeChoice(choice) => Some(choice),
            _ => None,
        }
    }

    fn constant(&self, node: &'a DensityFunction) -> Option<f32> {
        let DensityFunction::Constant(constant) = self.resolve(node)? else {
            return None;
        };
        let value = constant.value as f32;
        value.is_finite().then_some(value)
    }

    fn binary(
        &self,
        node: &'a DensityFunction,
        op: TwoArgType,
    ) -> Option<(&'a DensityFunction, &'a DensityFunction)> {
        let DensityFunction::TwoArgumentSimple(binary) = self.resolve(node)? else {
            return None;
        };
        (binary.op == op).then_some((binary.argument1.as_ref(), binary.argument2.as_ref()))
    }

    fn interpolated(&self, node: &'a DensityFunction) -> Option<&'a DensityFunction> {
        let DensityFunction::Marker(marker) = self.resolve(node)? else {
            return None;
        };
        (marker.kind == MarkerType::Interpolated
            && marker.cell_size_xz == self.cell_width
            && marker.cell_size_y == self.cell_height)
            .then_some(marker.wrapped.as_ref())
    }

    fn absolute_channel(&self, node: &'a DensityFunction) -> Option<&'a DensityFunction> {
        let DensityFunction::Mapped(mapped) = self.resolve(node)? else {
            return None;
        };
        if mapped.op != MappedType::Abs {
            return None;
        }
        self.interpolated(&mapped.input)
    }

    /// Only position-independent constants and operations on Y may be folded.
    fn value_at_y(&self, node: &'a DensityFunction, y: i32, references: usize) -> Option<f32> {
        let value = match node {
            DensityFunction::Reference(reference) => {
                return self.value_at_y(
                    self.registry.get(&reference.id)?,
                    y,
                    references.checked_sub(1)?,
                );
            }
            DensityFunction::Constant(constant) => constant.value as f32,
            DensityFunction::YClampedGradient(gradient) => {
                let span = gradient.to_y.checked_sub(gradient.from_y)?;
                if span <= 0 {
                    return None;
                }
                let coordinate = y.clamp(gradient.from_y, gradient.to_y) - gradient.from_y;
                let from = gradient.from_value as f32;
                from + coordinate as f32 * ((gradient.to_value as f32 - from) / span as f32)
            }
            DensityFunction::Clamp(clamp) => {
                let lower = clamp.min as f32;
                let upper = clamp.max as f32;
                if !(lower.is_finite() && upper.is_finite() && lower <= upper) {
                    return None;
                }
                self.value_at_y(&clamp.input, y, references)?
                    .clamp(lower, upper)
            }
            DensityFunction::TwoArgumentSimple(binary) => {
                let left = self.value_at_y(&binary.argument1, y, references)?;
                let right = self.value_at_y(&binary.argument2, y, references)?;
                match binary.op {
                    TwoArgType::Add => left + right,
                    TwoArgType::Sub => left - right,
                    TwoArgType::Mul => left * right,
                    TwoArgType::Min => left.min(right),
                    _ => return None,
                }
            }
            _ => return None,
        };
        value.is_finite().then_some(value)
    }
}
