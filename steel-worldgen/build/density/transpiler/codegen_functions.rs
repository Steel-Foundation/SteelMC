//! Codegen for named and router density functions.
//!
//! Emits private `compute_*` functions in topological order, public `router_*`
//! entry points, and the interpolation fill/combine helpers for
//! `final_density` / vein router channels.

use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use proc_macro2::{Literal, TokenStream};
use quote::{format_ident, quote};

use super::TranspilerInput;
use super::context::TranspileContext;
use super::graph::{
    collect_interpolated_inners, is_flat_cached, same_corner_sampler, unwrap_markers,
};
use super::material_ore::can_batch_density;
use super::material_ore_threshold;
use super::naming::{
    named_fn_ident, named_fn_ident_simd, router_cache_field_ident, router_compute_fn_ident,
    sanitize_name,
};
use super::nonpositive::final_density_nonpositive_channels;
use crate::density::DensityFunction;

const AQUIFER_ROUTERS: [&str; 4] = [
    "barrier",
    "fluid_level_floodedness",
    "fluid_level_spread",
    "lava",
];

/// Only rebuild corners whose expressions have no column or terrain inputs.
fn pure_material_corner(inner: &DensityFunction, input: &TranspilerInput) -> bool {
    let DensityFunction::RangeChoice(choice) = inner else {
        return false;
    };
    let y = match choice.input.as_ref() {
        DensityFunction::Reference(reference) => input.registry.get(&reference.id),
        node => Some(node),
    };
    matches!(y, Some(DensityFunction::YClampedGradient(_)))
        && matches!(choice.when_in_range.as_ref(), DensityFunction::Noise(noise) if noise.y_scale != 0.0)
        && matches!(
            choice.when_out_of_range.as_ref(),
            DensityFunction::Constant(_)
        )
}

impl TranspileContext {
    pub(super) fn gen_named_functions(&mut self, input: &TranspilerInput) -> TokenStream {
        let mut fns = Vec::new();

        for name in self.topo_order.clone() {
            let Some(df) = input.registry.get(&name) else {
                continue;
            };
            let inner = unwrap_markers(df).clone();
            let fn_name = named_fn_ident(&name);
            let is_flat = self.flat_cached.contains(&name);

            let body = self.gen_expr(&inner, input, is_flat);

            let params = self.fn_params(is_flat);

            let doc = Literal::string(&format!("`{name}`"));
            fns.push(quote! {
                #[doc = #doc]
                #[inline]
                fn #fn_name(#params) -> f32 {
                    #body
                }
            });
        }

        let spline_fns = mem::take(&mut self.spline_fns);
        let mut fns_simd = Vec::new();
        for name in self.topo_order.clone() {
            if self.flat_cached.contains(&name) {
                continue;
            }
            let Some(df) = input.registry.get(&name) else {
                continue;
            };
            let inner = unwrap_markers(df);
            let fn_name_simd = named_fn_ident_simd(&name);
            let body_simd = self.gen_expr_simd(inner, input, false);
            let params_simd = self.fn_params_simd_generic();
            fns_simd.push(quote! {
                #[inline]
                fn #fn_name_simd<const N: usize>(#params_simd) -> Simd<f32, N> {
                    #body_simd
                }
            });
        }
        let spline_fns_simd = mem::take(&mut self.spline_fns);

        quote! {
            #(#fns)*
            #(#spline_fns)*
            #(#fns_simd)*
            #(#spline_fns_simd)*
        }
    }

    /// Generate the router entry point functions.
    ///
    /// Flat (Y-independent) routers read their result from the column cache.
    /// A private `compute_router_*` function is also emitted for each flat
    /// router, called by `ensure()` to populate the cache.
    pub(super) fn gen_router_functions(&mut self, input: &TranspilerInput) -> TokenStream {
        let mut fns = Vec::new();
        let aquifer_needs_column_cache = AQUIFER_ROUTERS.iter().any(|name| {
            input
                .router_entries
                .get(*name)
                .is_none_or(Self::router_needs_column_cache)
        });

        for (name, df) in &input.router_entries {
            let fn_name = format_ident!("router_{}", sanitize_name(name));
            let doc = Literal::string(&format!("Noise router entry: `{name}`"));

            if self.flat_routers.contains(name) {
                // Flat router: result is cached in the column cache.
                // Generate private compute function used by ensure().
                let compute_fn_name = router_compute_fn_ident(name);
                let inner = unwrap_markers(df);
                let compute_body = self.gen_expr(inner, input, true);
                let compute_params = self.fn_params(true);

                fns.push(quote! {
                    #[inline]
                    fn #compute_fn_name(#compute_params) -> f32 {
                        #compute_body
                    }
                });

                // Public router function returns the cached value.
                // Keeps the full (noises, cache, x, y, z) signature for API consistency.
                let cache_field = router_cache_field_ident(name);
                let full_params = self.fn_params_router(false, true);
                fns.push(quote! {
                    #[doc = #doc]
                    #[inline]
                    pub fn #fn_name(#full_params) -> f32 {
                        cache.#cache_field
                    }
                });
            } else {
                let inner = unwrap_markers(df);
                let is_flat = is_flat_cached(df);
                let body = self.gen_expr(inner, input, is_flat);
                let needs_cache = !AQUIFER_ROUTERS.contains(&name.as_str())
                    || Self::router_needs_column_cache(df);
                let params = self.fn_params_router(is_flat, needs_cache);
                let cache_coordinates = needs_cache.then(|| {
                    quote! {
                        let x = cache.x as f64;
                        let z = cache.z as f64;
                    }
                });

                fns.push(quote! {
                    #[doc = #doc]
                    #[inline]
                    pub fn #fn_name(#params) -> f32 {
                        #cache_coordinates
                        #body
                    }
                });
            }
        }

        // Generate interpolation functions for all router entries with Interpolated markers.
        let interp_fns = self.gen_all_interpolation_functions(input);
        fns.push(interp_fns);

        let spline_fns = mem::take(&mut self.spline_fns);
        quote! {
            /// Whether any aquifer router needs prepared column values.
            pub const AQUIFER_NEEDS_COLUMN_CACHE: bool = #aquifer_needs_column_cache;

            #(#fns)*
            #(#spline_fns)*
        }
    }

    fn router_needs_column_cache(df: &DensityFunction) -> bool {
        !matches!(df, DensityFunction::Noise(noise) if noise.y_scale != 0.0)
    }

    /// Generate interpolation functions for ALL router entries that contain
    /// `Interpolated` markers: `fill_cell_corner_densities`, `combine_interpolated`,
    /// and per-entry combine functions for `vein_toggle`/`vein_ridged`.
    ///
    /// Marker occurrences follow the combine traversal. Identical corner
    /// samplers share a channel in the physical interpolation array.
    #[expect(clippy::too_many_lines, reason = "splitting would hurt readability")]
    pub(super) fn gen_all_interpolation_functions(
        &mut self,
        input: &TranspilerInput,
    ) -> TokenStream {
        let noises = self.noises_ident.clone();
        let cache = self.cache_ident.clone();

        // Entries that may contain Interpolated markers.
        // Order matters: final_density first, then vein functions.
        let mut entry_names = vec![
            "final_density".to_owned(),
            "vein_toggle".to_owned(),
            "vein_ridged".to_owned(),
        ];
        entry_names.extend(
            input
                .router_entries
                .keys()
                .filter(|name| name.starts_with("material_ore_vein_"))
                .cloned(),
        );

        // Phase 1: Collect ALL interpolated inners across all entries
        #[expect(
            clippy::items_after_statements,
            reason = "struct is local to this code path and defined inline for clarity"
        )]
        struct EntryInfo {
            start: usize,
            end: usize,
            df: DensityFunction,
        }
        let mut all_inners: Vec<DensityFunction> = Vec::new();
        let mut entries: BTreeMap<String, EntryInfo> = BTreeMap::new();

        for name in &entry_names {
            if let Some(df) = input.router_entries.get(name) {
                let start = all_inners.len();
                let inners = collect_interpolated_inners(df, &input.registry);
                if !inners.is_empty() {
                    all_inners.extend(inners);
                    entries.insert(
                        name.clone(),
                        EntryInfo {
                            start,
                            end: all_inners.len(),
                            df: df.clone(),
                        },
                    );
                }
            }
        }

        let mut corner_samplers: Vec<&DensityFunction> = Vec::with_capacity(all_inners.len());
        for inner in &all_inners {
            let inner = unwrap_markers(inner);
            let channel = corner_samplers
                .iter()
                .position(|sampler| same_corner_sampler(sampler, inner))
                .unwrap_or_else(|| {
                    corner_samplers.push(inner);
                    corner_samplers.len() - 1
                });
            self.interpolated_param_channels.push(channel);
        }

        let total_count = corner_samplers.len();
        let total_count_lit = Literal::usize_unsuffixed(total_count);
        let material_channels: BTreeSet<_> = entries
            .iter()
            .filter(|(name, _)| name.starts_with("material_ore_vein_"))
            .flat_map(|(_, info)| {
                self.interpolated_param_channels[info.start..info.end]
                    .iter()
                    .copied()
            })
            .collect();
        let regenerate_material_corners = !material_channels.is_empty()
            && input.cell_width > 0
            && 16 % input.cell_width == 0
            && input.cell_height > 0
            && input.min_y % input.cell_height == 0
            && input.height % input.cell_height == 0
            && material_channels
                .iter()
                .all(|&channel| pure_material_corner(corner_samplers[channel], input));

        // Phase 2: Generate fill_cell_corner_densities with all channels.
        self.fill_mode = true;
        let mut inner_stmts = Vec::with_capacity(total_count);
        for (i, inner) in corner_samplers.iter().enumerate() {
            let idx = Literal::usize_unsuffixed(i);
            let expr = self.gen_expr(inner, input, false);
            inner_stmts.push(quote! { out[#idx] = #expr; });
        }
        let fill_spline_fns = mem::take(&mut self.spline_fns);

        let mut inner_stmts_simd = Vec::with_capacity(total_count);
        let mut material_corner_stmts_simd = Vec::new();
        for (i, inner) in corner_samplers.iter().enumerate() {
            let idx = Literal::usize_unsuffixed(i);
            let expr_simd = self.gen_expr_simd(inner, input, false);
            if regenerate_material_corners && material_channels.contains(&i) {
                material_corner_stmts_simd
                    .push(quote! { out[#idx] = (#expr_simd).to_array()[lane]; });
            }
            let value_simd = format_ident!("__values_simd_{i}");
            inner_stmts_simd.push(quote! {
                let #value_simd = (#expr_simd).to_array();
                for lane in 0..N {
                    out[lane * INTERPOLATED_COUNT + #idx] = #value_simd[lane];
                }
            });
        }
        self.fill_mode = false;
        let fill_spline_fns_simd = mem::take(&mut self.spline_fns);
        let material_corner_sampler = if regenerate_material_corners {
            let material_corner_stmts = material_channels
                .iter()
                .map(|&channel| &inner_stmts[channel]);
            let cell_height = input.cell_height;
            let first_cell_y = input.min_y.div_euclid(cell_height);
            let corners = input.height / cell_height + 1;
            quote! {
                Some(|noises, cache, position, out| {
                    const N: usize = steel_utils::SIMD_BATCH;
                    const CELL_HEIGHT: i32 = #cell_height;
                    const FIRST_CELL_Y: i32 = #first_cell_y;
                    const CORNERS: i32 = #corners;

                    // A named Y gradient shares the generated density function signature.
                    let _ = cache;
                    let x = f64::from(position.x);
                    let z = f64::from(position.z);
                    let corner = position.y.div_euclid(CELL_HEIGHT) - FIRST_CELL_Y;
                    let batch = corner / N as i32;
                    if batch < CORNERS / N as i32 {
                        // Sample the original SIMD batch and select the original lane.
                        let first_y = (FIRST_CELL_Y + batch * N as i32) * CELL_HEIGHT;
                        let ys = Simd::<f64, N>::from_array(std::array::from_fn(|i| f64::from(first_y + i as i32 * CELL_HEIGHT)));
                        let lane = (corner % N as i32) as usize;
                        #(#material_corner_stmts_simd)*
                    } else {
                        let y = f64::from(position.y);
                        #(#material_corner_stmts)*
                    }
                })
            }
        } else {
            quote! { None }
        };

        // Phase 3: Generate combine_interpolated for final_density
        let combine_fd_body = if let Some(info) = entries.get("final_density") {
            self.interpolated_param_mode = true;
            self.interpolated_param_counter = info.start;
            let body = self.gen_expr(&info.df, input, false);
            self.interpolated_param_mode = false;
            body
        } else {
            quote! { 0.0 }
        };
        let combine_fd_splines = mem::take(&mut self.spline_fns);
        let nonpositive_channels = entries
            .get("final_density")
            .and_then(|info| {
                final_density_nonpositive_channels(&info.df, &input.registry, info.start)
            })
            .map_or_else(
                || quote! { None },
                |channels| {
                    let channels = channels
                        .iter()
                        .map(|&c| Literal::usize_unsuffixed(self.interpolated_param_channels[c]));
                    quote! { Some(&[#(#channels),*]) }
                },
            );

        // Phase 4: Generate combine functions for vein entries
        let combine_vein_toggle_body = if let Some(info) = entries.get("vein_toggle") {
            self.interpolated_param_mode = true;
            self.interpolated_param_counter = info.start;
            let body = self.gen_expr(&info.df, input, false);
            self.interpolated_param_mode = false;
            body
        } else {
            // No interpolated markers in vein_toggle — fall back to direct eval
            quote! { 0.0 }
        };
        let combine_vein_toggle_splines = mem::take(&mut self.spline_fns);

        let combine_vein_ridged_body = if let Some(info) = entries.get("vein_ridged") {
            self.interpolated_param_mode = true;
            self.interpolated_param_counter = info.start;
            let body = self.gen_expr(&info.df, input, false);
            self.interpolated_param_mode = false;
            body
        } else {
            quote! { 0.0 }
        };
        let combine_vein_ridged_splines = mem::take(&mut self.spline_fns);

        let mut material_combine_fns = Vec::new();
        let mut material_combine_splines = Vec::new();
        for (name, info) in entries
            .iter()
            .filter(|(name, _)| name.starts_with("material_ore_vein_"))
        {
            let function = format_ident!("combine_{}", sanitize_name(name));
            let prepare_cache = self
                .combine_needs_column_cache(&info.df, input)
                .then(|| quote! { cache.ensure(x, z, noises); });
            self.interpolated_param_mode = true;
            self.interpolated_param_counter = info.start;
            let body = self.gen_expr(&info.df, input, false);
            self.interpolated_param_mode = false;
            material_combine_splines.extend(mem::take(&mut self.spline_fns));
            material_combine_fns.push(quote! {
                #[expect(unused_variables, reason = "generated function has a fixed signature")]
                #[inline]
                pub fn #function(
                    noises: &#noises,
                    cache: &mut #cache,
                    interpolated: &[f32],
                    x: i32,
                    y: i32,
                    z: i32,
                ) -> f32 {
                    #prepare_cache
                    let x = x as f64;
                    let z = z as f64;
                    let y = y as f64;
                    #body
                }
            });
            if name.ends_with("_density") && can_batch_density(&info.df, &input.registry) {
                let function = format_ident!("combine_{}_simd", sanitize_name(name));
                self.interpolated_param_mode = true;
                self.interpolated_param_counter = info.start;
                let body = self.gen_expr_simd(&info.df, input, false);
                self.interpolated_param_mode = false;
                let threshold = material_ore_threshold::generate(&info.df, input, &corner_samplers);
                material_combine_fns.push(quote! {
                    #[expect(unused_variables, reason = "shares the scalar combiner's coordinates and cache")]
                    #[inline]
                    fn #function<const N: usize, const CHANNELS: usize>(
                        noises: &#noises,
                        cache: &mut #cache,
                        interpolated: &[[f32; CHANNELS]; N],
                        x: i32,
                        y: i32,
                        z: i32,
                    ) -> (u64, Simd<f32, N>) {
                        #threshold
                        #prepare_cache
                        let x = f64::from(x);
                        let z = f64::from(z);
                        let ys = Simd::<f64, N>::from_array(std::array::from_fn(|lane| {
                            f64::from(y + lane as i32)
                        }));
                        let density = #body;
                        (!density.simd_le(Simd::splat(0.0)).to_bitmask(), density)
                    }
                });
            }
        }

        // Determine whether vein interpolation is present
        let has_vein_interp =
            entries.contains_key("vein_toggle") || entries.contains_key("vein_ridged");
        let has_vein_interp_tok: TokenStream = if has_vein_interp {
            quote! { true }
        } else {
            quote! { false }
        };

        quote! {
            /// Total number of distinct interpolation channels across all router entries.
            pub const INTERPOLATED_COUNT: usize = #total_count_lit;

            const MATERIAL_ORE_CHANNELS: &[usize] = &[#(#material_channels),*];
            const MATERIAL_ORE_CORNER_SAMPLER: Option<steel_worldgen::density::traits::MaterialOreCornerSampler<#noises>> =
                #material_corner_sampler;

            /// Whether vein functions have interpolation channels.
            pub const VEIN_INTERP_ENABLED: bool = #has_vein_interp_tok;

            /// Channels that, when `<= 0` at a block, prove its combined final
            /// density is not positive. Check actual interpolated block values.
            pub const FINAL_DENSITY_NONPOSITIVE_CHANNELS: Option<&[usize]> = #nonpositive_channels;

            /// Evaluate the inner functions of all `Interpolated` markers at a cell corner.
            ///
            /// `out` must have length `INTERPOLATED_COUNT`.
            #[inline]
            #[expect(unused_variables, reason = "generated function has a fixed signature; blended_noise_value is unused in dimensions without blended noise")]
            pub fn fill_cell_corner_densities(
                noises: &#noises,
                cache: &#cache,
                x: i32,
                y: i32,
                z: i32,
                blended_noise_value: f32,
                out: &mut [f32],
            ) {
                let x = cache.x as f64;
                let z = cache.z as f64;
                let y = y as f64;
                #(#inner_stmts)*
            }

            /// SIMD form of [`fill_cell_corner_densities`] with a generic
            /// compile-time batch width.
            #[inline]
            pub fn fill_cell_corner_densities_y_simd<const N: usize>(
                noises: &#noises,
                cache: &#cache,
                x: i32,
                ys: [i32; N],
                z: i32,
                blended_noise_values: [f32; N],
                out: &mut [f32],
            ) {
                let x = cache.x as f64;
                let z = cache.z as f64;
                let ys = Simd::from_array(ys.map(f64::from));
                let blended_noise_value_v = Simd::from_array(blended_noise_values);
                #(#inner_stmts_simd)*
            }

            /// Combine interpolated values for `final_density`.
            #[inline]
            #[expect(unused_variables, reason = "generated function has a fixed signature; not all parameters are used in every dimension")]
            pub fn combine_interpolated(
                noises: &#noises,
                cache: &#cache,
                interpolated: &[f32],
                _x: i32,
                y: i32,
                _z: i32,
            ) -> f32 {
                let x = cache.x as f64;
                let z = cache.z as f64;
                let y = y as f64;
                #combine_fd_body
            }

            /// Combine interpolated values for `vein_toggle`.
            #[inline]
            #[expect(unused_variables, reason = "generated function has a fixed signature; not all parameters are used in every dimension")]
            pub fn combine_vein_toggle(
                noises: &#noises,
                cache: &#cache,
                interpolated: &[f32],
                _x: i32,
                y: i32,
                _z: i32,
            ) -> f32 {
                let x = cache.x as f64;
                let z = cache.z as f64;
                let y = y as f64;
                #combine_vein_toggle_body
            }

            /// Combine interpolated values for `vein_ridged`.
            #[inline]
            #[expect(unused_variables, reason = "generated function has a fixed signature; not all parameters are used in every dimension")]
            pub fn combine_vein_ridged(
                noises: &#noises,
                cache: &#cache,
                interpolated: &[f32],
                _x: i32,
                y: i32,
                _z: i32,
            ) -> f32 {
                let x = cache.x as f64;
                let z = cache.z as f64;
                let y = y as f64;
                #combine_vein_ridged_body
            }

            #(#fill_spline_fns)*
            #(#fill_spline_fns_simd)*
            #(#combine_fd_splines)*
            #(#combine_vein_toggle_splines)*
            #(#combine_vein_ridged_splines)*
            #(#material_combine_fns)*
            #(#material_combine_splines)*
        }
    }
}
