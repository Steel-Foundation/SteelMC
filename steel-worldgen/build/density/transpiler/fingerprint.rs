//! Structural hashing and common-subexpression collection.
//!
//! Fingerprints `DensityFunction` subtrees so identical nodes can share `let`
//! bindings during codegen. Also collects Y-independent inline `Noise` nodes
//! for column-cache hoisting.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::mem;

use rustc_hash::{FxHashMap, FxHasher};

use super::TranspilerInput;
use super::bounds::compute_bounds;
use crate::density::{DensityFunction, TwoArgType};

/// Recursively collect `Noise` nodes with `y_scale == 0.0` in a density
/// function tree. These are Y-independent computations that can be cached
/// per (x, z) column. Keyed by structural hash → `(noise_id, xz_scale)`.
pub(super) fn collect_inline_flat_noises(
    df: &DensityFunction,
    out: &mut BTreeMap<u64, (String, f64)>,
) {
    if let DensityFunction::Noise(n) = df
        && n.y_scale == 0.0
    {
        let fp = fingerprint(df);
        out.entry(fp)
            .or_insert_with(|| (n.noise_id.clone(), n.xz_scale));
    }
    // Recurse into children (but NOT into References — those are separate functions)
    match df {
        DensityFunction::TwoArgumentSimple(t) => {
            collect_inline_flat_noises(&t.argument1, out);
            collect_inline_flat_noises(&t.argument2, out);
        }
        DensityFunction::Mapped(m) => collect_inline_flat_noises(&m.input, out),
        DensityFunction::Clamp(c) => collect_inline_flat_noises(&c.input, out),
        DensityFunction::RangeChoice(rc) => {
            collect_inline_flat_noises(&rc.input, out);
            collect_inline_flat_noises(&rc.when_in_range, out);
            collect_inline_flat_noises(&rc.when_out_of_range, out);
        }
        DensityFunction::IntervalSelect(interval) => {
            collect_inline_flat_noises(&interval.input, out);
            for function in &interval.functions {
                collect_inline_flat_noises(function, out);
            }
        }
        DensityFunction::WeirdScaledSampler(ws) => collect_inline_flat_noises(&ws.input, out),
        DensityFunction::BlendDensity(bd) => collect_inline_flat_noises(&bd.input, out),
        DensityFunction::Marker(m) => collect_inline_flat_noises(&m.wrapped, out),
        DensityFunction::ShiftedNoise(sn) => {
            collect_inline_flat_noises(&sn.shift_x, out);
            collect_inline_flat_noises(&sn.shift_y, out);
            collect_inline_flat_noises(&sn.shift_z, out);
        }
        _ => {}
    }
}

/// Whether a node is a CSE candidate (worth deduplicating).
pub(super) const fn is_cse_candidate(df: &DensityFunction) -> bool {
    matches!(
        df,
        DensityFunction::Reference(_)
            | DensityFunction::Noise(_)
            | DensityFunction::ShiftedNoise(_)
    )
}

/// Collect CSE-candidate subexpressions with their structural hashes.
pub(super) fn collect_expensive_subexprs(df: &DensityFunction) -> FxHashMap<u64, DensityFunction> {
    let mut result = FxHashMap::default();
    collect_expensive_inner(df, &mut result);
    result
}

pub(super) fn collect_expensive_inner(
    df: &DensityFunction,
    out: &mut FxHashMap<u64, DensityFunction>,
) {
    if is_cse_candidate(df) {
        let fp = fingerprint(df);
        out.entry(fp).or_insert_with(|| df.clone());
    }
    // Recurse into children
    match df {
        DensityFunction::TwoArgumentSimple(t) => {
            collect_expensive_inner(&t.argument1, out);
            collect_expensive_inner(&t.argument2, out);
        }
        DensityFunction::Lerp(l) => {
            collect_expensive_inner(&l.alpha, out);
            collect_expensive_inner(&l.first, out);
            collect_expensive_inner(&l.second, out);
        }
        DensityFunction::Mapped(m) => collect_expensive_inner(&m.input, out),
        DensityFunction::Clamp(c) => collect_expensive_inner(&c.input, out),
        DensityFunction::RangeChoice(rc) => {
            collect_expensive_inner(&rc.input, out);
            collect_expensive_inner(&rc.when_in_range, out);
            collect_expensive_inner(&rc.when_out_of_range, out);
        }
        DensityFunction::IntervalSelect(interval) => {
            collect_expensive_inner(&interval.input, out);
            for function in &interval.functions {
                collect_expensive_inner(function, out);
            }
        }
        DensityFunction::WeirdScaledSampler(ws) => collect_expensive_inner(&ws.input, out),
        DensityFunction::BlendDensity(bd) => collect_expensive_inner(&bd.input, out),
        DensityFunction::Marker(m) => collect_expensive_inner(&m.wrapped, out),
        DensityFunction::Slice(s) => collect_expensive_inner(&s.input, out),
        _ => {}
    }
}

/// Collect `Reference` nodes that are unconditionally evaluated whenever `df`
/// is evaluated (including transitively through other non-flat `Reference`s).
pub(super) fn collect_unconditional_refs(
    df: &DensityFunction,
    input: &TranspilerInput,
    flat_cached: &BTreeSet<String>,
    out: &mut FxHashMap<u64, DensityFunction>,
    visiting: &mut Vec<String>,
) {
    match df {
        DensityFunction::Reference(r) => {
            if flat_cached.contains(&r.id) {
                return;
            }
            let fp = fingerprint(df);
            out.entry(fp).or_insert_with(|| df.clone());
            if visiting.iter().any(|name| name == &r.id) {
                return;
            }
            if let Some(target) = input.registry.get(&r.id) {
                visiting.push(r.id.clone());
                collect_unconditional_refs(target, input, flat_cached, out, visiting);
                visiting.pop();
            }
        }
        DensityFunction::TwoArgumentSimple(t) => {
            collect_unconditional_refs(&t.argument1, input, flat_cached, out, visiting);
            let eval_rhs = match t.op {
                TwoArgType::Add | TwoArgType::Sub | TwoArgType::Mul | TwoArgType::Div => true,
                TwoArgType::Min => compute_bounds(&t.argument2, input).0.is_infinite(),
                TwoArgType::Max => compute_bounds(&t.argument2, input).1.is_infinite(),
            };
            if eval_rhs {
                collect_unconditional_refs(&t.argument2, input, flat_cached, out, visiting);
            }
        }
        DensityFunction::Mapped(m) => {
            collect_unconditional_refs(&m.input, input, flat_cached, out, visiting);
        }
        DensityFunction::Clamp(c) => {
            collect_unconditional_refs(&c.input, input, flat_cached, out, visiting);
        }
        DensityFunction::BlendDensity(bd) => {
            collect_unconditional_refs(&bd.input, input, flat_cached, out, visiting);
        }
        DensityFunction::Marker(m) => {
            collect_unconditional_refs(&m.wrapped, input, flat_cached, out, visiting);
        }
        DensityFunction::Slice(s) => {
            collect_unconditional_refs(&s.input, input, flat_cached, out, visiting);
        }
        DensityFunction::RangeChoice(rc) => {
            collect_unconditional_refs(&rc.input, input, flat_cached, out, visiting);
        }
        DensityFunction::IntervalSelect(interval) => {
            collect_unconditional_refs(&interval.input, input, flat_cached, out, visiting);
        }
        DensityFunction::Lerp(l) => {
            collect_unconditional_refs(&l.alpha, input, flat_cached, out, visiting);
        }
        DensityFunction::WeirdScaledSampler(ws) => {
            collect_unconditional_refs(&ws.input, input, flat_cached, out, visiting);
        }
        _ => {}
    }
}

/// Rough evaluation-cost estimate used to order short-circuiting operands.
pub(super) fn expr_cost(
    df: &DensityFunction,
    input: &TranspilerInput,
    flat_cached: &BTreeSet<String>,
) -> u32 {
    expr_cost_inner(df, input, flat_cached, &mut Vec::new())
}

fn expr_cost_inner(
    df: &DensityFunction,
    input: &TranspilerInput,
    flat_cached: &BTreeSet<String>,
    visiting: &mut Vec<String>,
) -> u32 {
    match df {
        DensityFunction::Constant(_)
        | DensityFunction::YClampedGradient(_)
        | DensityFunction::BlendAlpha(_)
        | DensityFunction::BlendOffset(_)
        | DensityFunction::DistanceToPoint(_) => 1,
        DensityFunction::Noise(n) => {
            if n.y_scale == 0.0 {
                1
            } else {
                10
            }
        }
        DensityFunction::ShiftedNoise(_)
        | DensityFunction::Shift(_)
        | DensityFunction::ShiftA(_)
        | DensityFunction::ShiftB(_)
        | DensityFunction::BlendedNoise(_)
        | DensityFunction::EndIslands => 10,
        DensityFunction::WeirdScaledSampler(ws) => {
            20 + expr_cost_inner(&ws.input, input, flat_cached, visiting)
        }
        DensityFunction::TwoArgumentSimple(t) => {
            1 + expr_cost_inner(&t.argument1, input, flat_cached, visiting)
                + expr_cost_inner(&t.argument2, input, flat_cached, visiting)
        }
        DensityFunction::Lerp(l) => {
            1 + expr_cost_inner(&l.alpha, input, flat_cached, visiting)
                + expr_cost_inner(&l.first, input, flat_cached, visiting)
                + expr_cost_inner(&l.second, input, flat_cached, visiting)
        }
        DensityFunction::Mapped(m) => 1 + expr_cost_inner(&m.input, input, flat_cached, visiting),
        DensityFunction::Clamp(c) => 1 + expr_cost_inner(&c.input, input, flat_cached, visiting),
        DensityFunction::BlendDensity(bd) => {
            expr_cost_inner(&bd.input, input, flat_cached, visiting)
        }
        DensityFunction::Marker(m) => expr_cost_inner(&m.wrapped, input, flat_cached, visiting),
        DensityFunction::Slice(s) => expr_cost_inner(&s.input, input, flat_cached, visiting),
        DensityFunction::RangeChoice(rc) => {
            2 + expr_cost_inner(&rc.input, input, flat_cached, visiting)
                + expr_cost_inner(&rc.when_in_range, input, flat_cached, visiting).max(
                    expr_cost_inner(&rc.when_out_of_range, input, flat_cached, visiting),
                )
        }
        DensityFunction::IntervalSelect(interval) => {
            let branches: u32 = interval
                .functions
                .iter()
                .map(|f| expr_cost_inner(f, input, flat_cached, visiting))
                .sum();
            4 + expr_cost_inner(&interval.input, input, flat_cached, visiting) + branches
        }
        DensityFunction::Reference(r) => {
            if flat_cached.contains(&r.id) || visiting.iter().any(|name| name == &r.id) {
                return 1;
            }
            let Some(target) = input.registry.get(&r.id) else {
                return 1;
            };
            visiting.push(r.id.clone());
            let cost = expr_cost_inner(target, input, flat_cached, visiting);
            visiting.pop();
            cost
        }
        DensityFunction::Spline(_) | DensityFunction::FindTopSurface(_) => 8,
    }
}
pub(super) fn fingerprint(df: &DensityFunction) -> u64 {
    let mut hasher = FxHasher::default();
    hash_df(df, &mut hasher);
    hasher.finish()
}

/// Hash a `DensityFunction` tree into the given hasher. Each variant is
/// discriminated by a unique tag byte so structurally different trees never
/// collide (within the limits of the hash).
pub(super) fn hash_df(df: &DensityFunction, h: &mut impl Hasher) {
    mem::discriminant(df).hash(h);
    match df {
        DensityFunction::Constant(c) => c.value.to_bits().hash(h),
        DensityFunction::Reference(r) => r.id.hash(h),
        DensityFunction::YClampedGradient(g) => {
            g.from_y.hash(h);
            g.to_y.hash(h);
            g.from_value.to_bits().hash(h);
            g.to_value.to_bits().hash(h);
        }
        DensityFunction::Noise(n) => {
            n.noise_id.hash(h);
            n.xz_scale.to_bits().hash(h);
            n.y_scale.to_bits().hash(h);
        }
        DensityFunction::ShiftedNoise(sn) => {
            hash_df(&sn.shift_x, h);
            hash_df(&sn.shift_y, h);
            hash_df(&sn.shift_z, h);
            sn.xz_scale.to_bits().hash(h);
            sn.y_scale.to_bits().hash(h);
            sn.noise_id.hash(h);
        }
        DensityFunction::ShiftA(s) => s.noise_id.hash(h),
        DensityFunction::ShiftB(s) => s.noise_id.hash(h),
        DensityFunction::Shift(s) => s.noise_id.hash(h),
        DensityFunction::TwoArgumentSimple(t) => {
            mem::discriminant(&t.op).hash(h);
            hash_df(&t.argument1, h);
            hash_df(&t.argument2, h);
        }
        DensityFunction::Lerp(l) => {
            hash_df(&l.alpha, h);
            hash_df(&l.first, h);
            hash_df(&l.second, h);
        }
        DensityFunction::Mapped(m) => {
            mem::discriminant(&m.op).hash(h);
            hash_df(&m.input, h);
        }
        DensityFunction::Clamp(c) => {
            c.min.to_bits().hash(h);
            c.max.to_bits().hash(h);
            hash_df(&c.input, h);
        }
        DensityFunction::RangeChoice(rc) => {
            rc.min_inclusive.to_bits().hash(h);
            rc.max_exclusive.to_bits().hash(h);
            hash_df(&rc.input, h);
            hash_df(&rc.when_in_range, h);
            hash_df(&rc.when_out_of_range, h);
        }
        DensityFunction::IntervalSelect(interval) => {
            hash_df(&interval.input, h);
            for threshold in &interval.thresholds {
                threshold.to_bits().hash(h);
            }
            for function in &interval.functions {
                hash_df(function, h);
            }
        }
        DensityFunction::WeirdScaledSampler(ws) => {
            mem::discriminant(&ws.rarity_value_mapper).hash(h);
            ws.noise_id.hash(h);
            hash_df(&ws.input, h);
        }
        DensityFunction::Spline(_)
        | DensityFunction::BlendedNoise(_)
        | DensityFunction::EndIslands
        | DensityFunction::BlendAlpha(_)
        | DensityFunction::BlendOffset(_) => {}
        DensityFunction::BlendDensity(bd) => hash_df(&bd.input, h),
        DensityFunction::Marker(m) => {
            mem::discriminant(&m.kind).hash(h);
            hash_df(&m.wrapped, h);
        }
        DensityFunction::FindTopSurface(fts) => {
            hash_df(&fts.density, h);
            hash_df(&fts.upper_bound, h);
        }
        DensityFunction::Slice(s) => {
            mem::discriminant(&s.axis).hash(h);
            s.coordinate.hash(h);
            hash_df(&s.input, h);
        }
        DensityFunction::DistanceToPoint(d) => {
            d.point.hash(h);
            mem::discriminant(&d.metric).hash(h);
        }
    }
}
