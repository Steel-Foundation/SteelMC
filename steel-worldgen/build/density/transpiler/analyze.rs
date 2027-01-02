//! Phase 1 analysis for the density function transpiler.
//!
//! Walks the registry and router entry graphs to discover used noise IDs, infer
//! xz-only (flat) functions and router entries, collect inline flat noises for
//! column caching, and compute a topological order for named function emission.

use std::collections::{BTreeMap, BTreeSet};

use super::TranspilerInput;
use super::context::TranspileContext;
use super::fingerprint::{collect_inline_flat_noises, fingerprint};
use super::graph::{
    collect_references, has_blended_noise, has_interpolated_markers, is_flat_cached,
    unwrap_markers, uses_y,
};
use crate::density::{
    CubicSpline, DensityFunction, MappedType, MarkerType, SplineValue, TwoArgType,
};

impl TranspileContext {
    /// Conservatively retain cache preparation unless all remaining inputs
    /// are constants, Y, or already-interpolated values.
    pub(super) fn combine_needs_column_cache(
        &self,
        df: &DensityFunction,
        input: &TranspilerInput,
    ) -> bool {
        match df {
            DensityFunction::Constant(_) | DensityFunction::YClampedGradient(_) => false,
            DensityFunction::Marker(marker) if marker.kind == MarkerType::Upscale => false,
            DensityFunction::Marker(marker) => {
                self.combine_needs_column_cache(&marker.wrapped, input)
            }
            DensityFunction::Reference(reference) => {
                if self.flat_cached.contains(&reference.id)
                    && !self.interpolated_refs.contains(&reference.id)
                {
                    return true;
                }
                input
                    .registry
                    .get(&reference.id)
                    .is_none_or(|target| self.combine_needs_column_cache(target, input))
            }
            DensityFunction::TwoArgumentSimple(binary) => {
                self.combine_needs_column_cache(&binary.argument1, input)
                    || self.combine_needs_column_cache(&binary.argument2, input)
            }
            DensityFunction::Lerp(lerp) => {
                self.combine_needs_column_cache(&lerp.alpha, input)
                    || self.combine_needs_column_cache(&lerp.first, input)
                    || self.combine_needs_column_cache(&lerp.second, input)
            }
            DensityFunction::Mapped(mapped) => {
                self.combine_needs_column_cache(&mapped.input, input)
            }
            DensityFunction::Clamp(clamp) => self.combine_needs_column_cache(&clamp.input, input),
            DensityFunction::RangeChoice(choice) => {
                self.combine_needs_column_cache(&choice.input, input)
                    || self.combine_needs_column_cache(&choice.when_in_range, input)
                    || self.combine_needs_column_cache(&choice.when_out_of_range, input)
            }
            DensityFunction::IntervalSelect(interval) => {
                self.combine_needs_column_cache(&interval.input, input)
                    || interval
                        .functions
                        .iter()
                        .any(|function| self.combine_needs_column_cache(function, input))
            }
            DensityFunction::BlendDensity(blend) => {
                self.combine_needs_column_cache(&blend.input, input)
            }
            _ => true,
        }
    }

    pub(super) fn analyze(&mut self, input: &TranspilerInput) {
        for df in input.router_entries.values() {
            self.walk_df(df, input);
        }

        // Mark explicitly flat-cached functions
        for name in &self.used_names {
            if let Some(df) = input.registry.get(name)
                && is_flat_cached(df)
            {
                self.flat_cached.insert(name.clone());
            }
        }

        // Infer flatness: a function is flat if it doesn't use y and all its
        // Reference dependencies are also flat. Iterate until convergence.
        loop {
            let mut changed = false;
            for name in &self.used_names.clone() {
                if self.flat_cached.contains(name) {
                    continue;
                }
                let Some(df) = input.registry.get(name) else {
                    continue;
                };
                let inner = unwrap_markers(df);
                if !uses_y(inner)
                    && collect_references(inner)
                        .iter()
                        .all(|dep| self.flat_cached.contains(dep))
                {
                    self.flat_cached.insert(name.clone());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        // Infer flatness for router entries: a router entry is flat if it doesn't
        // use y and all its Reference dependencies are flat-cached named functions.
        // This catches cases like temperature/vegetation that are Y-independent but
        // lack explicit FlatCache markers in vanilla's JSON.
        for (name, df) in &input.router_entries {
            let inner = unwrap_markers(df);
            if is_flat_cached(df)
                || (!uses_y(inner)
                    && collect_references(inner)
                        .iter()
                        .all(|dep| self.flat_cached.contains(dep)))
            {
                self.flat_routers.insert(name.clone());
            }
        }

        // Collect Y-independent inline Noise nodes inside non-flat functions.
        // These get cached in the column cache to avoid per-Y-corner recomputation.
        {
            let mut seen = BTreeMap::new();
            for name in &self.used_names {
                if self.flat_cached.contains(name) {
                    continue;
                }
                if let Some(df) = input.registry.get(name) {
                    collect_inline_flat_noises(unwrap_markers(df), &mut seen);
                }
            }
            for (name, df) in &input.router_entries {
                if self.flat_routers.contains(name) {
                    continue;
                }
                collect_inline_flat_noises(unwrap_markers(df), &mut seen);
            }
            for (fp, (noise_id, xz_scale)) in seen {
                let idx = self.inline_flat_noises.len();
                self.inline_flat_noises
                    .insert(fp, (idx, noise_id, xz_scale));
            }
            self.detect_inline_flat_noise_guards(input);
        }

        // Compute which named functions transitively contain Interpolated markers.
        // These must be inlined (not called) when generating combine_interpolated.
        for name in &self.used_names {
            if let Some(df) = input.registry.get(name) {
                let mut visited = BTreeSet::new();
                if has_interpolated_markers(df, &input.registry, &mut visited) {
                    self.interpolated_refs.insert(name.clone());
                }
                let mut visited = BTreeSet::new();
                if has_blended_noise(df, &input.registry, &mut visited) {
                    self.blended_noise_refs.insert(name.clone());
                }
            }
        }

        self.topo_order = self.topological_sort(input);
    }

    /// Finds flat-cached references that multiply every occurrence of an inline flat noise
    /// (optionally through zero-preserving unary maps), so grid and column evaluation can
    /// skip the noise whenever the guard value is `0.0`.
    fn detect_inline_flat_noise_guards(&mut self, input: &TranspilerInput) {
        if self.inline_flat_noises.is_empty() {
            return;
        }

        let mut candidates: BTreeMap<usize, Option<BTreeSet<String>>> = BTreeMap::new();
        for name in &self.used_names {
            if self.flat_cached.contains(name) {
                continue;
            }
            if let Some(df) = input.registry.get(name) {
                self.collect_inline_noise_guards(unwrap_markers(df), &[], &mut candidates);
            }
        }
        for (name, df) in &input.router_entries {
            if self.flat_routers.contains(name) {
                continue;
            }
            self.collect_inline_noise_guards(unwrap_markers(df), &[], &mut candidates);
        }

        for (idx, guards) in candidates {
            if let Some(guards) = guards
                && let Some(guard_name) = guards.into_iter().next()
            {
                self.inline_flat_noise_guards.insert(idx, guard_name);
            }
        }
    }

    fn collect_inline_noise_guards(
        &self,
        df: &DensityFunction,
        active_guards: &[String],
        candidates: &mut BTreeMap<usize, Option<BTreeSet<String>>>,
    ) {
        if let DensityFunction::Noise(n) = df
            && n.y_scale == 0.0
            && let Some(&(idx, _, _)) = self.inline_flat_noises.get(&fingerprint(df))
        {
            let current: BTreeSet<String> = active_guards.iter().cloned().collect();
            match candidates.get_mut(&idx) {
                None => {
                    candidates.insert(idx, Some(current));
                }
                Some(Some(existing)) => {
                    existing.retain(|g| current.contains(g));
                }
                Some(None) => {}
            }
            return;
        }

        match df {
            DensityFunction::TwoArgumentSimple(t) if t.op == TwoArgType::Mul => {
                let mut left_guards = active_guards.to_vec();
                if let DensityFunction::Reference(r) = unwrap_markers(&t.argument2)
                    && self.flat_cached.contains(&r.id)
                {
                    left_guards.push(r.id.clone());
                }
                let mut right_guards = active_guards.to_vec();
                if let DensityFunction::Reference(r) = unwrap_markers(&t.argument1)
                    && self.flat_cached.contains(&r.id)
                {
                    right_guards.push(r.id.clone());
                }
                self.collect_inline_noise_guards(&t.argument1, &left_guards, candidates);
                self.collect_inline_noise_guards(&t.argument2, &right_guards, candidates);
            }
            DensityFunction::TwoArgumentSimple(t) => {
                self.collect_inline_noise_guards(&t.argument1, &[], candidates);
                self.collect_inline_noise_guards(&t.argument2, &[], candidates);
            }
            DensityFunction::Mapped(m) => {
                let preserves_zero = matches!(
                    m.op,
                    MappedType::Abs
                        | MappedType::Square
                        | MappedType::Cube
                        | MappedType::HalfNegative
                        | MappedType::QuarterNegative
                        | MappedType::Squeeze
                        | MappedType::Negate
                );
                let next_guards = if preserves_zero { active_guards } else { &[] };
                self.collect_inline_noise_guards(&m.input, next_guards, candidates);
            }
            DensityFunction::Marker(m) => {
                self.collect_inline_noise_guards(&m.wrapped, active_guards, candidates);
            }
            DensityFunction::Clamp(c) => {
                self.collect_inline_noise_guards(&c.input, &[], candidates);
            }
            DensityFunction::RangeChoice(rc) => {
                self.collect_inline_noise_guards(&rc.input, &[], candidates);
                self.collect_inline_noise_guards(&rc.when_in_range, &[], candidates);
                self.collect_inline_noise_guards(&rc.when_out_of_range, &[], candidates);
            }
            DensityFunction::IntervalSelect(interval) => {
                self.collect_inline_noise_guards(&interval.input, &[], candidates);
                for function in &interval.functions {
                    self.collect_inline_noise_guards(function, &[], candidates);
                }
            }
            DensityFunction::WeirdScaledSampler(ws) => {
                self.collect_inline_noise_guards(&ws.input, &[], candidates);
            }
            DensityFunction::BlendDensity(bd) => {
                self.collect_inline_noise_guards(&bd.input, &[], candidates);
            }
            DensityFunction::ShiftedNoise(sn) => {
                self.collect_inline_noise_guards(&sn.shift_x, &[], candidates);
                self.collect_inline_noise_guards(&sn.shift_y, &[], candidates);
                self.collect_inline_noise_guards(&sn.shift_z, &[], candidates);
            }
            _ => {}
        }
    }

    pub(super) fn walk_df(&mut self, df: &DensityFunction, input: &TranspilerInput) {
        match df {
            DensityFunction::Constant(_)
            | DensityFunction::BlendAlpha(_)
            | DensityFunction::BlendOffset(_)
            | DensityFunction::YClampedGradient(_)
            | DensityFunction::DistanceToPoint(_) => {}

            DensityFunction::EndIslands => {
                self.uses_end_islands = true;
            }

            DensityFunction::Noise(n) => {
                self.noise_ids.insert(n.noise_id.clone());
            }
            DensityFunction::ShiftedNoise(sn) => {
                self.walk_df(&sn.shift_x, input);
                self.walk_df(&sn.shift_y, input);
                self.walk_df(&sn.shift_z, input);
                self.noise_ids.insert(sn.noise_id.clone());
            }
            DensityFunction::ShiftA(s) => {
                self.noise_ids.insert(s.noise_id.clone());
            }
            DensityFunction::ShiftB(s) => {
                self.noise_ids.insert(s.noise_id.clone());
            }
            DensityFunction::Shift(s) => {
                self.noise_ids.insert(s.noise_id.clone());
            }
            DensityFunction::TwoArgumentSimple(t) => {
                self.walk_df(&t.argument1, input);
                self.walk_df(&t.argument2, input);
            }
            DensityFunction::Lerp(l) => {
                self.walk_df(&l.alpha, input);
                self.walk_df(&l.first, input);
                self.walk_df(&l.second, input);
            }
            DensityFunction::Mapped(m) => self.walk_df(&m.input, input),
            DensityFunction::Clamp(c) => self.walk_df(&c.input, input),
            DensityFunction::RangeChoice(rc) => {
                self.walk_df(&rc.input, input);
                self.walk_df(&rc.when_in_range, input);
                self.walk_df(&rc.when_out_of_range, input);
            }
            DensityFunction::IntervalSelect(interval) => {
                self.walk_df(&interval.input, input);
                for function in &interval.functions {
                    self.walk_df(function, input);
                }
            }
            DensityFunction::Spline(s) => self.walk_spline(&s.spline, input),
            DensityFunction::BlendedNoise(bn) => {
                self.blended_noise_config = Some(bn.clone());
            }
            DensityFunction::WeirdScaledSampler(ws) => {
                self.walk_df(&ws.input, input);
                self.noise_ids.insert(ws.noise_id.clone());
            }
            DensityFunction::BlendDensity(bd) => self.walk_df(&bd.input, input),
            DensityFunction::Marker(m) => {
                if m.kind == MarkerType::Upscale {
                    assert!(
                        m.cell_size_xz == input.cell_width && m.cell_size_y == input.cell_height,
                        "minecraft:interpolated with cell_size_xz {} cell_size_y {} is not yet supported (only the router's default {}/{} grid is wired up)",
                        m.cell_size_xz,
                        m.cell_size_y,
                        input.cell_width,
                        input.cell_height
                    );
                }
                self.walk_df(&m.wrapped, input);
            }
            DensityFunction::FindTopSurface(fts) => {
                self.walk_df(&fts.density, input);
                self.walk_df(&fts.upper_bound, input);
            }
            DensityFunction::Slice(s) => self.walk_df(&s.input, input),
            DensityFunction::Reference(r) => {
                if !self.used_names.contains(&r.id) {
                    self.used_names.insert(r.id.clone());
                    if let Some(ref_df) = input.registry.get(&r.id) {
                        self.walk_df(ref_df, input);
                    }
                }
            }
        }
    }

    pub(super) fn walk_spline(&mut self, spline: &CubicSpline, input: &TranspilerInput) {
        self.walk_df(&spline.coordinate, input);
        for point in &spline.points {
            if let SplineValue::Spline(nested) = &point.value {
                self.walk_spline(nested, input);
            }
        }
    }

    pub(super) fn topological_sort(&self, input: &TranspilerInput) -> Vec<String> {
        let mut visited = BTreeSet::new();
        let mut order = Vec::new();
        for name in &self.used_names {
            self.topo_visit(name, input, &mut visited, &mut order);
        }
        order
    }

    pub(super) fn topo_visit(
        &self,
        name: &str,
        input: &TranspilerInput,
        visited: &mut BTreeSet<String>,
        order: &mut Vec<String>,
    ) {
        if visited.contains(name) {
            return;
        }
        visited.insert(name.to_string());
        if let Some(df) = input.registry.get(name) {
            for dep in collect_references(df) {
                if self.used_names.contains(&dep) {
                    self.topo_visit(&dep, input, visited, order);
                }
            }
        }
        order.push(name.to_string());
    }
}
