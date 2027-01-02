//! Codegen for runtime support structs: `{Prefix}Noises` and `{Prefix}ColumnCache`.
//!
//! Emits noise generator fields, seed-based constructors (including legacy-random
//! overrides), and the per-column flat-cache with optional grid backing stores.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{Literal, TokenStream};
use quote::{format_ident, quote};

use super::TranspilerInput;
use super::context::TranspileContext;
use super::fingerprint::collect_inline_flat_noises;
use super::graph::{collect_references, unwrap_markers};
use super::naming::{
    grid_field_ident, named_fn_field_ident, named_fn_ident, noise_field_ident,
    router_cache_field_ident, router_compute_fn_ident, router_grid_field_ident,
};
use crate::density::{DensityFunction, Shift, ShiftA};

const BIOME_ROUTER_NAMES: &[&str] = &[
    "temperature",
    "vegetation",
    "continentalness",
    "erosion",
    "depth",
    "ridges",
];

fn collect_reachable_cache_subsets(
    ctx: &TranspileContext,
    input: &TranspilerInput,
    router_filter: impl Fn(&str) -> bool,
) -> (BTreeSet<String>, BTreeSet<String>, BTreeSet<usize>) {
    let mut visited_names = BTreeSet::new();
    let mut queue = Vec::new();
    let mut used_flat_routers = BTreeSet::new();
    let mut seen_inline = BTreeMap::new();

    for (name, df) in &input.router_entries {
        if !router_filter(name) {
            continue;
        }
        if ctx.flat_routers.contains(name) {
            used_flat_routers.insert(name.clone());
        } else {
            collect_inline_flat_noises(unwrap_markers(df), &mut seen_inline);
        }
        for dep in collect_references(df) {
            if visited_names.insert(dep.clone()) {
                queue.push(dep);
            }
        }
    }

    while let Some(name) = queue.pop() {
        let Some(df) = input.registry.get(&name) else {
            continue;
        };
        if !ctx.flat_cached.contains(&name) {
            collect_inline_flat_noises(unwrap_markers(df), &mut seen_inline);
        }
        for dep in collect_references(df) {
            if visited_names.insert(dep.clone()) {
                queue.push(dep);
            }
        }
    }

    let used_flat_names = visited_names
        .into_iter()
        .filter(|name| ctx.flat_cached.contains(name))
        .collect();
    let used_inline_indices = seen_inline
        .keys()
        .filter_map(|fp| ctx.inline_flat_noises.get(fp).map(|(idx, _, _)| *idx))
        .collect();

    (used_flat_names, used_flat_routers, used_inline_indices)
}

impl TranspileContext {
    pub(super) fn gen_noises_struct(&self) -> TokenStream {
        let fields: Vec<TokenStream> = self
            .noise_ids
            .iter()
            .map(|id| {
                let field = noise_field_ident(id);
                quote! { pub #field: NormalNoise }
            })
            .collect();

        let blended_field = self.blended_noise_config.as_ref().map(|_| {
            quote! { pub blended_noise: steel_worldgen::noise::BlendedNoise, }
        });

        let end_islands_field = if self.uses_end_islands {
            Some(quote! { pub end_islands: steel_worldgen::noise::EndIslands, })
        } else {
            None
        };

        let noises = &self.noises_ident;
        quote! {
            /// All noise generators needed by this dimension's density functions.
            ///
            /// Created at runtime from a seed via the `create` method.
            pub struct #noises {
                #(#fields,)*
                #blended_field
                #end_islands_field
            }
        }
    }

    pub(super) fn gen_noises_impl(&self) -> TokenStream {
        let legacy = self.legacy_random_source;
        let field_inits: Vec<TokenStream> = self
            .noise_ids
            .iter()
            .map(|id| {
                let field = noise_field_ident(id);
                let id_lit = Literal::string(id);

                // Vanilla's RandomState intercepts temperature/vegetation noise creation
                // when useLegacyRandomSource=true: uses createLegacyNetherBiome with
                // hardcoded params (-7, [1.0, 1.0]) and direct LegacyRandom(seed+offset).
                if legacy && id == "minecraft:temperature" {
                    quote! {
                        #field: {
                            let mut rng = steel_worldgen::random::RandomSource::Legacy(
                                steel_worldgen::random::legacy_random::LegacyRandom::from_seed(seed)
                            );
                            NormalNoise::create_legacy_nether_biome(&mut rng, -7, &[1.0, 1.0])
                        }
                    }
                } else if legacy && id == "minecraft:vegetation" {
                    quote! {
                        #field: {
                            let mut rng = steel_worldgen::random::RandomSource::Legacy(
                                steel_worldgen::random::legacy_random::LegacyRandom::from_seed(seed.wrapping_add(1))
                            );
                            NormalNoise::create_legacy_nether_biome(&mut rng, -7, &[1.0, 1.0])
                        }
                    }
                } else {
                    quote! {
                        #field: {
                            let p = params.get(#id_lit).expect(concat!("missing noise params: ", #id_lit));
                            p.create(splitter, #id_lit)
                        }
                    }
                }
            })
            .collect();

        let blended_init = self.blended_noise_config.as_ref().map(|bn| {
            let xz_scale = Literal::f64_unsuffixed(bn.xz_scale);
            let y_scale = Literal::f64_unsuffixed(bn.y_scale);
            let xz_factor = Literal::f64_unsuffixed(bn.xz_factor);
            let y_factor = Literal::f64_unsuffixed(bn.y_factor);
            let smear = Literal::f64_unsuffixed(bn.smear_scale_multiplier);

            if legacy {
                // Vanilla's RandomState uses LegacyRandom(seed) directly for BlendedNoise
                // instead of splitter.fromHashOf("minecraft:terrain").
                quote! {
                    blended_noise: {
                        let mut rng = steel_worldgen::random::RandomSource::Legacy(
                            steel_worldgen::random::legacy_random::LegacyRandom::from_seed(seed)
                        );
                        steel_worldgen::noise::BlendedNoise::new(
                            &mut rng,
                            #xz_scale, #y_scale, #xz_factor, #y_factor, #smear,
                        )
                    },
                }
            } else {
                quote! {
                    blended_noise: {
                        use steel_worldgen::random::PositionalRandom;
                        use steel_worldgen::random::name_hash::NameHash;
                        const TERRAIN_HASH: NameHash = NameHash::new("minecraft:terrain");
                        let mut terrain_random = splitter.with_hash_of(&TERRAIN_HASH);
                        steel_worldgen::noise::BlendedNoise::new(
                            &mut terrain_random,
                            #xz_scale, #y_scale, #xz_factor, #y_factor, #smear,
                        )
                    },
                }
            }
        });

        let end_islands_init = if self.uses_end_islands {
            Some(quote! {
                end_islands: steel_worldgen::noise::EndIslands::new(seed),
            })
        } else {
            None
        };

        let noises = &self.noises_ident;
        quote! {
            impl #noises {
                /// Create all noise generators from a world seed, positional splitter, and noise parameters.
                pub fn create(
                    seed: u64,
                    splitter: &RandomSplitter,
                    params: &rustc_hash::FxHashMap<String, steel_worldgen::density::NoiseParameters>,
                ) -> Self {
                    let _ = seed; // Suppress unused warning when EndIslands is not used
                    Self {
                        #(#field_inits,)*
                        #blended_init
                        #end_islands_init
                    }
                }
            }
        }
    }

    /// Generate the column cache struct with pre-computed grid support.
    ///
    /// Matches vanilla's `NoiseChunk.FlatCache`: when `init_grid()` is called,
    /// all flat-cached values are pre-computed for the chunk's quart grid.
    /// `ensure()` then does O(1) grid lookups for in-bounds positions and
    /// falls back to on-the-fly computation for out-of-bounds positions.
    #[expect(clippy::too_many_lines, reason = "splitting would hurt readability")]
    pub(super) fn gen_column_cache(&mut self, input: &TranspilerInput) -> TokenStream {
        // Grid dimensions: (16 / cell_width + 1)² entries, known at compile time.
        let grid_side = 16 / input.cell_width + 1;
        let grid_total = (grid_side * grid_side) as usize;
        let grid_side_lit = Literal::i32_unsuffixed(grid_side);
        let grid_total_lit = Literal::usize_unsuffixed(grid_total);

        let (end_grid_helpers, batched_flat_names) = self.gen_end_grid_batch_helpers(input);

        let flat_names: Vec<&String> = self
            .topo_order
            .iter()
            .filter(|n| self.flat_cached.contains(*n))
            .collect();

        // Active-value fields (one f32 per flat-cached function)
        let cache_fields: Vec<TokenStream> = flat_names
            .iter()
            .map(|name| {
                let field = named_fn_field_ident(name);
                quote! { pub #field: f32 }
            })
            .collect();

        // Grid storage fields (fixed-size array per flat-cached function)
        let grid_fields: Vec<TokenStream> = flat_names
            .iter()
            .map(|name| {
                let field = grid_field_ident(name);
                quote! { #field: [f32; #grid_total_lit] }
            })
            .collect();

        // Compute statements for ensure() fallback path (same as before)
        let ensure_stmts: Vec<TokenStream> = flat_names
            .iter()
            .map(|name| {
                let field = named_fn_field_ident(name);
                let compute_fn = named_fn_ident(name);
                quote! {
                    let val = #compute_fn(noises, &*self, x, z);
                    self.#field = val;
                }
            })
            .collect();

        // Only init_grid uses the leaf-substituting private helpers.
        // Public scalar functions and every ensure fallback keep their original calls.
        let grid_ensure_stmts: Vec<TokenStream> = flat_names
            .iter()
            .map(|name| {
                let field = named_fn_field_ident(name);
                let compute_fn = named_fn_ident(name);
                if batched_flat_names.contains(name.as_str()) {
                    let grid_fn = format_ident!("{}_grid_end_islands", compute_fn);
                    quote! {
                        let val = Self::#grid_fn(noises, &*self, x, z, end_islands_grid_values[idx]);
                        self.#field = val;
                    }
                } else {
                    quote! {
                        let val = #compute_fn(noises, &*self, x, z);
                        self.#field = val;
                    }
                }
            })
            .collect();

        let end_grid_setup = if batched_flat_names.is_empty() {
            TokenStream::new()
        } else {
            quote! {
                let end_islands_grid_values = {
                    use std::array::from_fn;
                    noises.end_islands.sample_batch::<#grid_total_lit>(from_fn(|idx| {
                        let rel_x = idx as i32 % Self::GRID_SIDE;
                        let rel_z = idx as i32 / Self::GRID_SIDE;
                        let x = ((self.grid_first_quart_x + rel_x) << 2) as f64;
                        let z = ((self.grid_first_quart_z + rel_z) << 2) as f64;
                        (x, z)
                    }))
                };
            }
        };

        // Grid load statements: copy from grid[idx] into active fields
        let grid_load_stmts: Vec<TokenStream> = flat_names
            .iter()
            .map(|name| {
                let active = named_fn_field_ident(name);
                let grid = grid_field_ident(name);
                quote! { self.#active = self.#grid[idx]; }
            })
            .collect();

        // Grid store statements: copy active field into grid[idx]
        let grid_store_stmts: Vec<TokenStream> = flat_names
            .iter()
            .map(|name| {
                let active = named_fn_field_ident(name);
                let grid = grid_field_ident(name);
                quote! { self.#grid[idx] = self.#active; }
            })
            .collect();

        let default_fields: Vec<TokenStream> = flat_names
            .iter()
            .map(|name| {
                let field = named_fn_field_ident(name);
                quote! { #field: 0.0 }
            })
            .collect();

        let grid_default_fields: Vec<TokenStream> = flat_names
            .iter()
            .map(|name| {
                let field = grid_field_ident(name);
                quote! { #field: [0.0; #grid_total_lit] }
            })
            .collect();

        // Flat router entries
        let router_fields: Vec<TokenStream> = self
            .flat_routers
            .iter()
            .map(|name| {
                let field = router_cache_field_ident(name);
                quote! { pub #field: f32 }
            })
            .collect();

        let router_grid_fields: Vec<TokenStream> = self
            .flat_routers
            .iter()
            .map(|name| {
                let field = router_grid_field_ident(name);
                quote! { #field: [f32; #grid_total_lit] }
            })
            .collect();

        let router_ensure_stmts: Vec<TokenStream> = self
            .flat_routers
            .iter()
            .map(|name| {
                let field = router_cache_field_ident(name);
                let compute_fn = router_compute_fn_ident(name);
                quote! {
                    let val = #compute_fn(noises, &*self, x, z);
                    self.#field = val;
                }
            })
            .collect();

        let router_grid_load_stmts: Vec<TokenStream> = self
            .flat_routers
            .iter()
            .map(|name| {
                let active = router_cache_field_ident(name);
                let grid = router_grid_field_ident(name);
                quote! { self.#active = self.#grid[idx]; }
            })
            .collect();

        let router_grid_store_stmts: Vec<TokenStream> = self
            .flat_routers
            .iter()
            .map(|name| {
                let active = router_cache_field_ident(name);
                let grid = router_grid_field_ident(name);
                quote! { self.#grid[idx] = self.#active; }
            })
            .collect();

        let router_default_fields: Vec<TokenStream> = self
            .flat_routers
            .iter()
            .map(|name| {
                let field = router_cache_field_ident(name);
                quote! { #field: 0.0 }
            })
            .collect();

        let router_grid_default_fields: Vec<TokenStream> = self
            .flat_routers
            .iter()
            .map(|name| {
                let field = router_grid_field_ident(name);
                quote! { #field: [0.0; #grid_total_lit] }
            })
            .collect();

        // Inline Y-independent noise cache
        let inline_noise_fields: Vec<TokenStream> = self
            .inline_flat_noises
            .values()
            .map(|(idx, _, _)| {
                let field = format_ident!("inline_noise_{}", idx);
                quote! { pub #field: f32 }
            })
            .collect();

        let inline_noise_grid_fields: Vec<TokenStream> = self
            .inline_flat_noises
            .values()
            .map(|(idx, _, _)| {
                let field = format_ident!("grid_inline_noise_{}", idx);
                quote! { #field: [f32; #grid_total_lit] }
            })
            .collect();

        let inline_noise_ensure_stmts: Vec<TokenStream> = self
            .inline_flat_noises
            .values()
            .map(|(idx, noise_id, xz_scale)| {
                let field = format_ident!("inline_noise_{}", idx);
                let noise_field = noise_field_ident(noise_id);
                let scale = Literal::f64_unsuffixed(*xz_scale);
                if let Some(guard_name) = self.inline_flat_noise_guards.get(idx) {
                    let guard_field = named_fn_field_ident(guard_name);
                    quote! {
                        self.#field = if self.#guard_field != 0.0 {
                            noises.#noise_field.get_value_xz(x * #scale, z * #scale)
                        } else {
                            0.0
                        };
                    }
                } else {
                    quote! {
                        self.#field = noises.#noise_field.get_value_xz(x * #scale, z * #scale);
                    }
                }
            })
            .collect();

        let inline_noise_grid_load_stmts: Vec<TokenStream> = self
            .inline_flat_noises
            .values()
            .map(|(idx, _, _)| {
                let active = format_ident!("inline_noise_{}", idx);
                let grid = format_ident!("grid_inline_noise_{}", idx);
                quote! { self.#active = self.#grid[idx]; }
            })
            .collect();

        let inline_noise_default_fields: Vec<TokenStream> = self
            .inline_flat_noises
            .values()
            .map(|(idx, _, _)| {
                let field = format_ident!("inline_noise_{}", idx);
                quote! { #field: 0.0 }
            })
            .collect();

        let inline_noise_grid_default_fields: Vec<TokenStream> = self
            .inline_flat_noises
            .values()
            .map(|(idx, _, _)| {
                let field = format_ident!("grid_inline_noise_{}", idx);
                quote! { #field: [0.0; #grid_total_lit] }
            })
            .collect();

        let (biome_flat_set, biome_router_set, biome_inline_set) =
            collect_reachable_cache_subsets(self, input, |name| BIOME_ROUTER_NAMES.contains(&name));
        let (terrain_flat_set, terrain_router_set, terrain_inline_set) =
            collect_reachable_cache_subsets(self, input, |name| {
                !BIOME_ROUTER_NAMES.contains(&name)
            });
        let (prelim_flat_set, _prelim_router_set, prelim_inline_set) =
            collect_reachable_cache_subsets(self, input, |name| {
                name == "preliminary_surface_level"
            });

        let filter_flat_stmts =
            |stmts: &[TokenStream], pred: &dyn Fn(&str) -> bool| -> Vec<TokenStream> {
                flat_names
                    .iter()
                    .zip(stmts.iter())
                    .filter(|(name, _)| pred(name.as_str()))
                    .map(|(_, stmt)| stmt.clone())
                    .collect()
            };

        let filter_inline_stmts =
            |stmts: &[TokenStream], pred: &dyn Fn(usize) -> bool| -> Vec<TokenStream> {
                self.inline_flat_noises
                    .values()
                    .zip(stmts.iter())
                    .filter(|((idx, _, _), _)| pred(*idx))
                    .map(|(_, stmt)| stmt.clone())
                    .collect()
            };

        let filter_router_stmts =
            |stmts: &[TokenStream], pred: &dyn Fn(&str) -> bool| -> Vec<TokenStream> {
                self.flat_routers
                    .iter()
                    .zip(stmts.iter())
                    .filter(|(name, _)| pred(name.as_str()))
                    .map(|(_, stmt)| stmt.clone())
                    .collect()
            };

        let biome_ensure_flat_stmts =
            filter_flat_stmts(&ensure_stmts, &|n| biome_flat_set.contains(n));
        let biome_grid_load_stmts =
            filter_flat_stmts(&grid_load_stmts, &|n| biome_flat_set.contains(n));
        let biome_router_ensure_stmts =
            filter_router_stmts(&router_ensure_stmts, &|n| biome_router_set.contains(n));
        let biome_router_load_stmts =
            filter_router_stmts(&router_grid_load_stmts, &|n| biome_router_set.contains(n));
        let biome_router_store_stmts =
            filter_router_stmts(&router_grid_store_stmts, &|n| biome_router_set.contains(n));
        let biome_inline_ensure_stmts = filter_inline_stmts(&inline_noise_ensure_stmts, &|idx| {
            biome_inline_set.contains(&idx)
        });
        let biome_inline_load_stmts = filter_inline_stmts(&inline_noise_grid_load_stmts, &|idx| {
            biome_inline_set.contains(&idx)
        });

        let noises = &self.noises_ident;
        let prelim_ensure_flat_stmts =
            filter_flat_stmts(&ensure_stmts, &|n| prelim_flat_set.contains(n));
        let prelim_inline_ensure_stmts = filter_inline_stmts(&inline_noise_ensure_stmts, &|idx| {
            prelim_inline_set.contains(&idx)
        });
        let (prelim_batch4_stmts, prelim_batch4_simd_flat) =
            self.gen_simd_batch4_passes(input, &flat_names, &prelim_flat_set, &prelim_inline_set);
        let prelim_batch4_lane_flat_stmts: Vec<TokenStream> = flat_names
            .iter()
            .enumerate()
            .filter(|(_, name)| prelim_flat_set.contains(name.as_str()))
            .map(|(i, name)| {
                if prelim_batch4_simd_flat.contains(name.as_str()) {
                    let active = named_fn_field_ident(name);
                    let arr = format_ident!("__b4_{}", active);
                    quote! { self.#active = #arr[__lane]; }
                } else {
                    ensure_stmts[i].clone()
                }
            })
            .collect();
        let prelim_batch4_lane_inline_stmts: Vec<TokenStream> = self
            .inline_flat_noises
            .values()
            .filter(|(idx, _, _)| prelim_inline_set.contains(idx))
            .map(|(idx, _, _)| {
                let active = format_ident!("inline_noise_{}", idx);
                let arr = format_ident!("__b4_inline_noise_{}", idx);
                quote! { self.#active = #arr[__lane]; }
            })
            .collect();

        let prelim_is_flat_router = self.flat_routers.contains("preliminary_surface_level");
        let prelim_methods = if prelim_is_flat_router {
            let batch4_body = if prelim_batch4_simd_flat.is_empty() && prelim_inline_set.is_empty()
            {
                quote! {
                    [
                        self.preliminary_surface_level(xs[0], zs[0], noises),
                        self.preliminary_surface_level(xs[1], zs[1], noises),
                        self.preliminary_surface_level(xs[2], zs[2], noises),
                        self.preliminary_surface_level(xs[3], zs[3], noises),
                    ]
                }
            } else {
                quote! {
                    let __b4_xs = [
                        ((xs[0] >> 2) << 2) as f64,
                        ((xs[1] >> 2) << 2) as f64,
                        ((xs[2] >> 2) << 2) as f64,
                        ((xs[3] >> 2) << 2) as f64,
                    ];
                    let __b4_zs = [
                        ((zs[0] >> 2) << 2) as f64,
                        ((zs[1] >> 2) << 2) as f64,
                        ((zs[2] >> 2) << 2) as f64,
                        ((zs[3] >> 2) << 2) as f64,
                    ];
                    #prelim_batch4_stmts
                    self.valid_mode = Self::VALID_NONE;
                    let mut __out = [0_i32; 4];
                    for __lane in 0..4 {
                        let x = __b4_xs[__lane];
                        let z = __b4_zs[__lane];
                        let _ = (x, z, noises);
                        #(#prelim_batch4_lane_flat_stmts)*
                        #(#prelim_batch4_lane_inline_stmts)*
                        __out[__lane] =
                            compute_router_preliminary_surface_level(noises, &*self, x, z).floor()
                                as i32;
                    }
                    __out
                }
            };
            quote! {
                /// Evaluates the quart-quantized preliminary surface level at `(x, z)`,
                /// using the precomputed grid on hit and only preliminary-surface flat
                /// dependencies on miss.
                pub fn preliminary_surface_level(
                    &mut self,
                    x: i32,
                    z: i32,
                    noises: &#noises,
                ) -> i32 {
                    let quart_x = x >> 2;
                    let quart_z = z >> 2;
                    let qx = quart_x << 2;
                    let qz = quart_z << 2;
                    if self.grid_has_prelim && self.grid_limit > 0 {
                        let rel_x = quart_x - self.grid_first_quart_x;
                        let rel_z = quart_z - self.grid_first_quart_z;
                        if rel_x >= 0
                            && rel_z >= 0
                            && rel_x < self.grid_limit
                            && rel_z < self.grid_limit
                        {
                            let idx = (rel_z * Self::GRID_SIDE + rel_x) as usize;
                            return self.grid_router_preliminary_surface_level[idx].floor() as i32;
                        }
                    }
                    if self.valid_mode == Self::VALID_FULL && self.qx == qx && self.qz == qz {
                        return self.router_preliminary_surface_level.floor() as i32;
                    }
                    self.valid_mode = Self::VALID_NONE;
                    let x = qx as f64;
                    let z = qz as f64;
                    let _ = (x, z, noises);
                    #(#prelim_ensure_flat_stmts)*
                    #(#prelim_inline_ensure_stmts)*
                    compute_router_preliminary_surface_level(noises, &*self, x, z).floor() as i32
                }

                /// Evaluates four quart-quantized preliminary surface levels in 4-wide SIMD.
                pub fn preliminary_surface_levels_4(
                    &mut self,
                    xs: [i32; 4],
                    zs: [i32; 4],
                    noises: &#noises,
                ) -> [i32; 4] {
                    #batch4_body
                }
            }
        } else if input
            .router_entries
            .contains_key("preliminary_surface_level")
        {
            let ensure_if_needed = if prelim_flat_set.is_empty() && prelim_inline_set.is_empty() {
                TokenStream::new()
            } else {
                quote! { self.ensure(qx, qz, noises); }
            };
            quote! {
                pub fn preliminary_surface_level(
                    &mut self,
                    x: i32,
                    z: i32,
                    noises: &#noises,
                ) -> i32 {
                    let qx = (x >> 2) << 2;
                    let qz = (z >> 2) << 2;
                    #ensure_if_needed
                    router_preliminary_surface_level(noises, self, qx as f64, 0.0, qz as f64).floor()
                        as i32
                }

                pub fn preliminary_surface_levels_4(
                    &mut self,
                    xs: [i32; 4],
                    zs: [i32; 4],
                    noises: &#noises,
                ) -> [i32; 4] {
                    [
                        self.preliminary_surface_level(xs[0], zs[0], noises),
                        self.preliminary_surface_level(xs[1], zs[1], noises),
                        self.preliminary_surface_level(xs[2], zs[2], noises),
                        self.preliminary_surface_level(xs[3], zs[3], noises),
                    ]
                }
            }
        } else {
            quote! {
                pub const fn preliminary_surface_level(
                    &mut self,
                    _x: i32,
                    _z: i32,
                    _noises: &#noises,
                ) -> i32 {
                    0
                }

                pub const fn preliminary_surface_levels_4(
                    &mut self,
                    _xs: [i32; 4],
                    _zs: [i32; 4],
                    _noises: &#noises,
                ) -> [i32; 4] {
                    [0; 4]
                }
            }
        };

        let terrain_router_ensure_stmts =
            filter_router_stmts(&router_ensure_stmts, &|n| terrain_router_set.contains(n));
        let terrain_router_store_stmts = filter_router_stmts(&router_grid_store_stmts, &|n| {
            terrain_router_set.contains(n)
        });

        let biome_grid_side = grid_side.min(4);
        let biome_grid_side_lit = Literal::i32_unsuffixed(biome_grid_side);

        let all_flat_set: BTreeSet<String> = flat_names.iter().map(|n| (*n).clone()).collect();
        let all_inline_set: BTreeSet<usize> = self
            .inline_flat_noises
            .values()
            .map(|(idx, _, _)| *idx)
            .collect();

        let (full_simd_stmts, full_simd_flat) = self.gen_simd_grid_passes(
            input,
            &flat_names,
            &all_flat_set,
            &all_inline_set,
            grid_side,
        );
        let full_guarded_inline_stmts =
            self.gen_guarded_inline_grid_passes(&all_flat_set, &all_inline_set, grid_side);
        let (biome_simd_stmts, biome_simd_flat) = self.gen_simd_grid_passes(
            input,
            &flat_names,
            &biome_flat_set,
            &biome_inline_set,
            biome_grid_side,
        );
        let biome_guarded_inline_stmts = self.gen_guarded_inline_grid_passes(
            &biome_flat_set,
            &biome_inline_set,
            biome_grid_side,
        );
        let (terrain_simd_stmts, terrain_simd_flat) = self.gen_simd_grid_passes(
            input,
            &flat_names,
            &terrain_flat_set,
            &terrain_inline_set,
            grid_side,
        );
        let terrain_guarded_inline_stmts =
            self.gen_guarded_inline_grid_passes(&terrain_flat_set, &terrain_inline_set, grid_side);

        let build_scalar_flat_stmts = |ensure_src: &[TokenStream],
                                       flat_set: &BTreeSet<String>,
                                       simd_flat: &BTreeSet<String>|
         -> Vec<TokenStream> {
            flat_names
                .iter()
                .enumerate()
                .filter(|(_, name)| flat_set.contains(name.as_str()))
                .map(|(i, name)| {
                    if simd_flat.contains(name.as_str()) {
                        let active = named_fn_field_ident(name);
                        let grid = grid_field_ident(name);
                        quote! { self.#active = self.#grid[idx]; }
                    } else {
                        let ensure = &ensure_src[i];
                        let store = &grid_store_stmts[i];
                        quote! { #ensure #store }
                    }
                })
                .collect()
        };

        let full_scalar_flat_stmts =
            build_scalar_flat_stmts(&grid_ensure_stmts, &all_flat_set, &full_simd_flat);
        let biome_scalar_flat_stmts =
            build_scalar_flat_stmts(&ensure_stmts, &biome_flat_set, &biome_simd_flat);
        let terrain_scalar_flat_stmts =
            build_scalar_flat_stmts(&grid_ensure_stmts, &terrain_flat_set, &terrain_simd_flat);

        let cache = &self.cache_ident;
        quote! {
            #end_grid_helpers

            /// Column-level cache for xz-only density function results.
            ///
            /// Supports two modes:
            /// - **Grid mode** (`init_grid()` called): Pre-computes a 2D grid of all
            ///   in-chunk quart positions. `ensure()` does O(1) grid lookups for exact
            ///   grid points and evaluates other positions on the fly.
            /// - **No-grid mode** (default): Single-entry lazy cache that recomputes
            ///   when the exact coordinates change.
            #[derive(Clone)]
            pub struct #cache {
                /// Raw x block coordinate (for non-flat router functions).
                pub x: i32,
                /// Raw z block coordinate (for non-flat router functions).
                pub z: i32,
                /// X coordinate used to evaluate the cached values.
                qx: i32,
                /// Z coordinate used to evaluate the cached values.
                qz: i32,
                valid_mode: u8,
                // ── Grid backing store ──
                grid_first_quart_x: i32,
                grid_first_quart_z: i32,
                grid_limit: i32,
                grid_has_prelim: bool,
                // Active value fields (read by compute functions)
                #(#cache_fields,)*
                #(#router_fields,)*
                #(#inline_noise_fields,)*
                // Grid arrays (SoA layout, fixed-size per dimension)
                #(#grid_fields,)*
                #(#router_grid_fields,)*
                #(#inline_noise_grid_fields),*
            }

            impl #cache {
                /// Grid side length (quart positions per axis).
                const GRID_SIDE: i32 = #grid_side_lit;
                const VALID_NONE: u8 = 0;
                const VALID_BIOMES: u8 = 1;
                const VALID_FULL: u8 = 2;

                /// Create a new column cache without a pre-computed grid.
                #[must_use]
                pub fn new() -> Self {
                    Self {
                        x: 0,
                        z: 0,
                        qx: i32::MIN,
                        qz: i32::MIN,
                        valid_mode: Self::VALID_NONE,
                        grid_first_quart_x: 0,
                        grid_first_quart_z: 0,
                        grid_limit: 0,
                        grid_has_prelim: false,
                        #(#default_fields,)*
                        #(#router_default_fields,)*
                        #(#inline_noise_default_fields,)*
                        #(#grid_default_fields,)*
                        #(#router_grid_default_fields,)*
                        #(#inline_noise_grid_default_fields),*
                    }
                }

                /// Pre-compute flat-cached values for all quart positions in a chunk.
                ///
                /// After this call, `ensure()` for matching grid points copies from
                /// the grid (O(1)). Other positions are evaluated at their exact
                /// coordinates.
                pub fn init_grid(&mut self, chunk_block_x: i32, chunk_block_z: i32,
                                 noises: &#noises) {
                    self.grid_first_quart_x = chunk_block_x >> 2;
                    self.grid_first_quart_z = chunk_block_z >> 2;
                    self.grid_limit = Self::GRID_SIDE;
                    self.grid_has_prelim = true;
                    self.valid_mode = Self::VALID_NONE;

                    #end_grid_setup
                    #full_simd_stmts

                    // Pre-compute remaining grid positions in topological order.
                    for rel_z in 0..Self::GRID_SIDE {
                        for rel_x in 0..Self::GRID_SIDE {
                            let x = ((self.grid_first_quart_x + rel_x) << 2) as f64;
                            let z = ((self.grid_first_quart_z + rel_z) << 2) as f64;
                            let idx = (rel_z * Self::GRID_SIDE + rel_x) as usize;
                            let _ = (x, z, idx, noises);

                            #(#full_scalar_flat_stmts)*
                            #(#router_ensure_stmts)*
                            #(#router_grid_store_stmts)*
                        }
                    }

                    #full_guarded_inline_stmts
                }

                /// Pre-compute only the 4×4 in-chunk biome-router grid entries.
                pub fn init_biome_grid(&mut self, chunk_block_x: i32, chunk_block_z: i32,
                                       noises: &#noises) {
                    self.grid_first_quart_x = chunk_block_x >> 2;
                    self.grid_first_quart_z = chunk_block_z >> 2;
                    self.grid_limit = #biome_grid_side_lit;
                    self.grid_has_prelim = false;
                    self.valid_mode = Self::VALID_NONE;

                    #biome_simd_stmts

                    for rel_z in 0..#biome_grid_side_lit {
                        for rel_x in 0..#biome_grid_side_lit {
                            let x = ((self.grid_first_quart_x + rel_x) << 2) as f64;
                            let z = ((self.grid_first_quart_z + rel_z) << 2) as f64;
                            let idx = (rel_z * Self::GRID_SIDE + rel_x) as usize;
                            let _ = (x, z, idx, noises);

                            #(#biome_scalar_flat_stmts)*
                            #(#biome_router_ensure_stmts)*
                            #(#biome_router_store_stmts)*
                        }
                    }

                    #biome_guarded_inline_stmts
                }

                /// Pre-compute only terrain/aquifer/ore grid entries (skipping biome-only noises).
                pub fn init_terrain_grid(&mut self, chunk_block_x: i32, chunk_block_z: i32,
                                         noises: &#noises) {
                    self.grid_first_quart_x = chunk_block_x >> 2;
                    self.grid_first_quart_z = chunk_block_z >> 2;
                    self.grid_limit = Self::GRID_SIDE;
                    self.grid_has_prelim = true;
                    self.valid_mode = Self::VALID_NONE;

                    #end_grid_setup
                    #terrain_simd_stmts

                    for rel_z in 0..Self::GRID_SIDE {
                        for rel_x in 0..Self::GRID_SIDE {
                            let x = ((self.grid_first_quart_x + rel_x) << 2) as f64;
                            let z = ((self.grid_first_quart_z + rel_z) << 2) as f64;
                            let idx = (rel_z * Self::GRID_SIDE + rel_x) as usize;
                            let _ = (x, z, idx, noises);

                            #(#terrain_scalar_flat_stmts)*
                            #(#terrain_router_ensure_stmts)*
                            #(#terrain_router_store_stmts)*
                        }
                    }

                    #terrain_guarded_inline_stmts
                }

                /// Ensure the cache is populated for the given `(x, z)` block coordinates.
                ///
                /// Grid-aligned in-bounds positions load from the pre-computed grid.
                /// Every other position is evaluated at its exact coordinates.
                pub fn ensure(&mut self, x: i32, z: i32, noises: &#noises) {
                    self.x = x;
                    self.z = z;

                    let quart_x = x >> 2;
                    let quart_z = z >> 2;

                    if self.grid_limit > 0 {
                        let rel_x = quart_x - self.grid_first_quart_x;
                        let rel_z = quart_z - self.grid_first_quart_z;
                        if x & 3 == 0 && z & 3 == 0
                            && rel_x >= 0 && rel_z >= 0
                            && rel_x < self.grid_limit
                            && rel_z < self.grid_limit
                        {
                            // In-bounds: load from grid
                            let eval_x = quart_x << 2;
                            let eval_z = quart_z << 2;
                            if self.valid_mode == Self::VALID_FULL
                                && self.qx == eval_x
                                && self.qz == eval_z
                            {
                                return;
                            }
                            let idx = (rel_z * Self::GRID_SIDE + rel_x) as usize;
                            #(#grid_load_stmts)*
                            #(#router_grid_load_stmts)*
                            #(#inline_noise_grid_load_stmts)*
                            self.qx = eval_x;
                            self.qz = eval_z;
                            self.valid_mode = Self::VALID_FULL;
                            return;
                        }
                    }

                    // Non-grid position or no grid: compute lazily at exact coordinates.
                    if self.valid_mode == Self::VALID_FULL && self.qx == x && self.qz == z {
                        return;
                    }
                    self.qx = x;
                    self.qz = z;
                    let x = x as f64;
                    let z = z as f64;
                    #(#ensure_stmts)*
                    #(#router_ensure_stmts)*
                    #(#inline_noise_ensure_stmts)*
                    self.valid_mode = Self::VALID_FULL;
                }

                /// Ensure only biome-router flat values are populated for `(x, z)`.
                pub fn ensure_biomes(&mut self, x: i32, z: i32, noises: &#noises) {
                    self.x = x;
                    self.z = z;

                    let quart_x = x >> 2;
                    let quart_z = z >> 2;

                    if self.grid_limit > 0 {
                        let rel_x = quart_x - self.grid_first_quart_x;
                        let rel_z = quart_z - self.grid_first_quart_z;
                        if x & 3 == 0 && z & 3 == 0
                            && rel_x >= 0 && rel_z >= 0
                            && rel_x < self.grid_limit
                            && rel_z < self.grid_limit
                        {
                            let eval_x = quart_x << 2;
                            let eval_z = quart_z << 2;
                            if self.valid_mode >= Self::VALID_BIOMES
                                && self.qx == eval_x
                                && self.qz == eval_z
                            {
                                return;
                            }
                            let idx = (rel_z * Self::GRID_SIDE + rel_x) as usize;
                            #(#biome_grid_load_stmts)*
                            #(#biome_router_load_stmts)*
                            #(#biome_inline_load_stmts)*
                            self.qx = eval_x;
                            self.qz = eval_z;
                            self.valid_mode = Self::VALID_BIOMES;
                            return;
                        }
                    }

                    if self.valid_mode >= Self::VALID_BIOMES && self.qx == x && self.qz == z {
                        return;
                    }
                    self.qx = x;
                    self.qz = z;
                    let x = x as f64;
                    let z = z as f64;
                    let _ = (x, z, noises);
                    #(#biome_ensure_flat_stmts)*
                    #(#biome_router_ensure_stmts)*
                    #(#biome_inline_ensure_stmts)*
                    self.valid_mode = Self::VALID_BIOMES;
                }

                #prelim_methods
            }
        }
    }

    /// Generates 4-wide SIMD passes into local `[f32; 4]` arrays (`__b4_<field>`)
    /// for 4 arbitrary `(x, z)` points stored in `__b4_xs` and `__b4_zs`.
    #[expect(
        clippy::too_many_lines,
        reason = "emits 4-wide SIMD passes across shift, shifted-noise, and inline noise shapes"
    )]
    fn gen_simd_batch4_passes(
        &self,
        input: &TranspilerInput,
        flat_names: &[&String],
        flat_set: &BTreeSet<String>,
        inline_set: &BTreeSet<usize>,
    ) -> (TokenStream, BTreeSet<String>) {
        enum ShiftOperand {
            Batch(proc_macro2::Ident),
            Const(f32),
        }

        let mut simd_done = BTreeSet::new();
        let mut passes = Vec::new();

        let classify_shift =
            |df: &DensityFunction, done: &BTreeSet<String>| -> Option<ShiftOperand> {
                match unwrap_markers(df) {
                    DensityFunction::Reference(r) if done.contains(&r.id) => Some(
                        ShiftOperand::Batch(format_ident!("__b4_{}", named_fn_field_ident(&r.id))),
                    ),
                    DensityFunction::Constant(c) => Some(ShiftOperand::Const(c.value as f32)),
                    _ => None,
                }
            };

        for &name in flat_names {
            if !flat_set.contains(name.as_str()) {
                continue;
            }
            let Some(df) = input.registry.get(name.as_str()) else {
                continue;
            };
            let arr_ident = format_ident!("__b4_{}", named_fn_field_ident(name));
            let pass = match unwrap_markers(df) {
                DensityFunction::ShiftA(ShiftA { noise_id, .. })
                | DensityFunction::Shift(Shift { noise_id, .. }) => {
                    let noise_field = noise_field_ident(noise_id);
                    Some(quote! {
                        let #arr_ident = {
                            let __xs = std::simd::Simd::<f64, 4>::from_array([
                                __b4_xs[0] * 0.25,
                                __b4_xs[1] * 0.25,
                                __b4_xs[2] * 0.25,
                                __b4_xs[3] * 0.25,
                            ]);
                            let __zs = std::simd::Simd::<f64, 4>::from_array([
                                __b4_zs[0] * 0.25,
                                __b4_zs[1] * 0.25,
                                __b4_zs[2] * 0.25,
                                __b4_zs[3] * 0.25,
                            ]);
                            (noises.#noise_field.get_value_xz_simd(__xs, __zs)
                                * std::simd::Simd::<f32, 4>::splat(4.0))
                            .to_array()
                        };
                    })
                }
                DensityFunction::ShiftB(s) => {
                    let noise_field = noise_field_ident(&s.noise_id);
                    Some(quote! {
                        let #arr_ident = {
                            let __xs = std::simd::Simd::<f64, 4>::from_array([
                                __b4_zs[0] * 0.25,
                                __b4_zs[1] * 0.25,
                                __b4_zs[2] * 0.25,
                                __b4_zs[3] * 0.25,
                            ]);
                            let __ys = std::simd::Simd::<f64, 4>::from_array([
                                __b4_xs[0] * 0.25,
                                __b4_xs[1] * 0.25,
                                __b4_xs[2] * 0.25,
                                __b4_xs[3] * 0.25,
                            ]);
                            (noises.#noise_field.get_value_xy_simd(__xs, __ys)
                                * std::simd::Simd::<f32, 4>::splat(4.0))
                            .to_array()
                        };
                    })
                }
                DensityFunction::Noise(n) => {
                    let noise_field = noise_field_ident(&n.noise_id);
                    let xz_scale = Literal::f64_unsuffixed(n.xz_scale);
                    Some(quote! {
                        let #arr_ident = {
                            let __xs = std::simd::Simd::<f64, 4>::from_array([
                                __b4_xs[0] * #xz_scale,
                                __b4_xs[1] * #xz_scale,
                                __b4_xs[2] * #xz_scale,
                                __b4_xs[3] * #xz_scale,
                            ]);
                            let __zs = std::simd::Simd::<f64, 4>::from_array([
                                __b4_zs[0] * #xz_scale,
                                __b4_zs[1] * #xz_scale,
                                __b4_zs[2] * #xz_scale,
                                __b4_zs[3] * #xz_scale,
                            ]);
                            noises.#noise_field.get_value_xz_simd(__xs, __zs).to_array()
                        };
                    })
                }
                DensityFunction::ShiftedNoise(sn) => {
                    let sx = classify_shift(&sn.shift_x, &simd_done);
                    let sz = classify_shift(&sn.shift_z, &simd_done);
                    if let (Some(sx), Some(sz)) = (sx, sz) {
                        let noise_field = noise_field_ident(&sn.noise_id);
                        let xz_scale = Literal::f64_unsuffixed(sn.xz_scale);
                        let shift_lane = |op: &ShiftOperand, lane: usize| match op {
                            ShiftOperand::Batch(arr) => quote! { f64::from(#arr[#lane]) },
                            ShiftOperand::Const(c) => {
                                let lit = Literal::f32_suffixed(*c);
                                quote! { f64::from(#lit) }
                            }
                        };
                        let dx0 = shift_lane(&sx, 0);
                        let dx1 = shift_lane(&sx, 1);
                        let dx2 = shift_lane(&sx, 2);
                        let dx3 = shift_lane(&sx, 3);
                        let dz0 = shift_lane(&sz, 0);
                        let dz1 = shift_lane(&sz, 1);
                        let dz2 = shift_lane(&sz, 2);
                        let dz3 = shift_lane(&sz, 3);
                        Some(quote! {
                            let #arr_ident = {
                                let __xs = std::simd::Simd::<f64, 4>::from_array([
                                    __b4_xs[0] * #xz_scale + #dx0,
                                    __b4_xs[1] * #xz_scale + #dx1,
                                    __b4_xs[2] * #xz_scale + #dx2,
                                    __b4_xs[3] * #xz_scale + #dx3,
                                ]);
                                let __zs = std::simd::Simd::<f64, 4>::from_array([
                                    __b4_zs[0] * #xz_scale + #dz0,
                                    __b4_zs[1] * #xz_scale + #dz1,
                                    __b4_zs[2] * #xz_scale + #dz2,
                                    __b4_zs[3] * #xz_scale + #dz3,
                                ]);
                                noises.#noise_field.get_value_xz_simd(__xs, __zs).to_array()
                            };
                        })
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(tokens) = pass {
                simd_done.insert(name.clone());
                passes.push(tokens);
            }
        }

        for (idx, noise_id, xz_scale) in self.inline_flat_noises.values() {
            if !inline_set.contains(idx) {
                continue;
            }
            let arr_ident = format_ident!("__b4_inline_noise_{}", idx);
            let noise_field = noise_field_ident(noise_id);
            let scale = Literal::f64_unsuffixed(*xz_scale);
            passes.push(quote! {
                let #arr_ident = {
                    let __xs = std::simd::Simd::<f64, 4>::from_array([
                        __b4_xs[0] * #scale,
                        __b4_xs[1] * #scale,
                        __b4_xs[2] * #scale,
                        __b4_xs[3] * #scale,
                    ]);
                    let __zs = std::simd::Simd::<f64, 4>::from_array([
                        __b4_zs[0] * #scale,
                        __b4_zs[1] * #scale,
                        __b4_zs[2] * #scale,
                        __b4_zs[3] * #scale,
                    ]);
                    noises.#noise_field.get_value_xz_simd(__xs, __zs).to_array()
                };
            });
        }

        (quote! { #(#passes)* }, simd_done)
    }

    /// Generates 4-wide SIMD passes for pure 2D flat noises and shifted noises
    /// in `init_grid` / `init_biome_grid` / `init_terrain_grid`, returning the
    /// generated statements and the set of flat-cached names populated by SIMD.
    #[expect(
        clippy::too_many_lines,
        reason = "keeps SIMD batching patterns together"
    )]
    fn gen_simd_grid_passes(
        &self,
        input: &TranspilerInput,
        flat_names: &[&String],
        flat_set: &BTreeSet<String>,
        inline_set: &BTreeSet<usize>,
        side_len: i32,
    ) -> (TokenStream, BTreeSet<String>) {
        enum ShiftOperand {
            Grid(proc_macro2::Ident),
            Const(f32),
        }

        let count = (side_len * side_len) as usize;
        let full_chunks = count / 4;
        let tail_start = full_chunks * 4;
        if full_chunks == 0 {
            return (TokenStream::new(), BTreeSet::new());
        }

        let side_lit = Literal::i32_unsuffixed(side_len);
        let count_lit = Literal::usize_unsuffixed(count);
        let full_chunks_lit = Literal::usize_unsuffixed(full_chunks);
        let tail_start_lit = Literal::usize_unsuffixed(tail_start);

        let mut simd_done = BTreeSet::new();
        let mut passes = Vec::new();

        let classify_shift =
            |df: &DensityFunction, done: &BTreeSet<String>| -> Option<ShiftOperand> {
                match unwrap_markers(df) {
                    DensityFunction::Reference(r) if done.contains(&r.id) => {
                        Some(ShiftOperand::Grid(grid_field_ident(&r.id)))
                    }
                    DensityFunction::Constant(c) => Some(ShiftOperand::Const(c.value as f32)),
                    _ => None,
                }
            };

        for &name in flat_names {
            if !flat_set.contains(name.as_str()) {
                continue;
            }
            let Some(df) = input.registry.get(name.as_str()) else {
                continue;
            };
            let grid_field = grid_field_ident(name);
            let pass = match unwrap_markers(df) {
                DensityFunction::ShiftA(ShiftA { noise_id, .. })
                | DensityFunction::Shift(Shift { noise_id, .. }) => {
                    let noise_field = noise_field_ident(noise_id);
                    Some(quote! {
                        for __chunk in 0..#full_chunks_lit {
                            let __base = __chunk * 4;
                            let __xs = std::simd::Simd::<f64, 4>::from_array([
                                __grid_xs[__base] * 0.25,
                                __grid_xs[__base + 1] * 0.25,
                                __grid_xs[__base + 2] * 0.25,
                                __grid_xs[__base + 3] * 0.25,
                            ]);
                            let __zs = std::simd::Simd::<f64, 4>::from_array([
                                __grid_zs[__base] * 0.25,
                                __grid_zs[__base + 1] * 0.25,
                                __grid_zs[__base + 2] * 0.25,
                                __grid_zs[__base + 3] * 0.25,
                            ]);
                            let __vals = (noises.#noise_field.get_value_xz_simd(__xs, __zs)
                                * std::simd::Simd::<f32, 4>::splat(4.0))
                                .to_array();
                            self.#grid_field[__grid_idxs[__base]] = __vals[0];
                            self.#grid_field[__grid_idxs[__base + 1]] = __vals[1];
                            self.#grid_field[__grid_idxs[__base + 2]] = __vals[2];
                            self.#grid_field[__grid_idxs[__base + 3]] = __vals[3];
                        }
                        for __i in #tail_start_lit..#count_lit {
                            self.#grid_field[__grid_idxs[__i]] =
                                noises.#noise_field.get_value_xz(__grid_xs[__i] * 0.25, __grid_zs[__i] * 0.25) * 4.0;
                        }
                    })
                }
                DensityFunction::ShiftB(s) => {
                    let noise_field = noise_field_ident(&s.noise_id);
                    Some(quote! {
                        for __chunk in 0..#full_chunks_lit {
                            let __base = __chunk * 4;
                            let __xs = std::simd::Simd::<f64, 4>::from_array([
                                __grid_zs[__base] * 0.25,
                                __grid_zs[__base + 1] * 0.25,
                                __grid_zs[__base + 2] * 0.25,
                                __grid_zs[__base + 3] * 0.25,
                            ]);
                            let __ys = std::simd::Simd::<f64, 4>::from_array([
                                __grid_xs[__base] * 0.25,
                                __grid_xs[__base + 1] * 0.25,
                                __grid_xs[__base + 2] * 0.25,
                                __grid_xs[__base + 3] * 0.25,
                            ]);
                            let __vals = (noises.#noise_field.get_value_xy_simd(__xs, __ys)
                                * std::simd::Simd::<f32, 4>::splat(4.0))
                                .to_array();
                            self.#grid_field[__grid_idxs[__base]] = __vals[0];
                            self.#grid_field[__grid_idxs[__base + 1]] = __vals[1];
                            self.#grid_field[__grid_idxs[__base + 2]] = __vals[2];
                            self.#grid_field[__grid_idxs[__base + 3]] = __vals[3];
                        }
                        for __i in #tail_start_lit..#count_lit {
                            self.#grid_field[__grid_idxs[__i]] =
                                noises.#noise_field.get_value_xy(__grid_zs[__i] * 0.25, __grid_xs[__i] * 0.25) * 4.0;
                        }
                    })
                }
                DensityFunction::Noise(n) => {
                    let noise_field = noise_field_ident(&n.noise_id);
                    let xz_scale = Literal::f64_unsuffixed(n.xz_scale);
                    Some(quote! {
                        for __chunk in 0..#full_chunks_lit {
                            let __base = __chunk * 4;
                            let __xs = std::simd::Simd::<f64, 4>::from_array([
                                __grid_xs[__base] * #xz_scale,
                                __grid_xs[__base + 1] * #xz_scale,
                                __grid_xs[__base + 2] * #xz_scale,
                                __grid_xs[__base + 3] * #xz_scale,
                            ]);
                            let __zs = std::simd::Simd::<f64, 4>::from_array([
                                __grid_zs[__base] * #xz_scale,
                                __grid_zs[__base + 1] * #xz_scale,
                                __grid_zs[__base + 2] * #xz_scale,
                                __grid_zs[__base + 3] * #xz_scale,
                            ]);
                            let __vals = noises.#noise_field.get_value_xz_simd(__xs, __zs).to_array();
                            self.#grid_field[__grid_idxs[__base]] = __vals[0];
                            self.#grid_field[__grid_idxs[__base + 1]] = __vals[1];
                            self.#grid_field[__grid_idxs[__base + 2]] = __vals[2];
                            self.#grid_field[__grid_idxs[__base + 3]] = __vals[3];
                        }
                        for __i in #tail_start_lit..#count_lit {
                            self.#grid_field[__grid_idxs[__i]] =
                                noises.#noise_field.get_value_xz(__grid_xs[__i] * #xz_scale, __grid_zs[__i] * #xz_scale);
                        }
                    })
                }
                DensityFunction::ShiftedNoise(sn) => {
                    let sx = classify_shift(&sn.shift_x, &simd_done);
                    let sz = classify_shift(&sn.shift_z, &simd_done);
                    if let (Some(sx), Some(sz)) = (sx, sz) {
                        let noise_field = noise_field_ident(&sn.noise_id);
                        let xz_scale = Literal::f64_unsuffixed(sn.xz_scale);
                        let shift_lane = |op: &ShiftOperand, idx_expr: TokenStream| match op {
                            ShiftOperand::Grid(g) => quote! { f64::from(self.#g[#idx_expr]) },
                            ShiftOperand::Const(c) => {
                                let lit = Literal::f32_suffixed(*c);
                                quote! { f64::from(#lit) }
                            }
                        };
                        let dx0 = shift_lane(&sx, quote! { __grid_idxs[__base] });
                        let dx1 = shift_lane(&sx, quote! { __grid_idxs[__base + 1] });
                        let dx2 = shift_lane(&sx, quote! { __grid_idxs[__base + 2] });
                        let dx3 = shift_lane(&sx, quote! { __grid_idxs[__base + 3] });
                        let dz0 = shift_lane(&sz, quote! { __grid_idxs[__base] });
                        let dz1 = shift_lane(&sz, quote! { __grid_idxs[__base + 1] });
                        let dz2 = shift_lane(&sz, quote! { __grid_idxs[__base + 2] });
                        let dz3 = shift_lane(&sz, quote! { __grid_idxs[__base + 3] });
                        let dxt = shift_lane(&sx, quote! { __grid_idxs[__i] });
                        let dzt = shift_lane(&sz, quote! { __grid_idxs[__i] });
                        Some(quote! {
                            for __chunk in 0..#full_chunks_lit {
                                let __base = __chunk * 4;
                                let __xs = std::simd::Simd::<f64, 4>::from_array([
                                    __grid_xs[__base] * #xz_scale + #dx0,
                                    __grid_xs[__base + 1] * #xz_scale + #dx1,
                                    __grid_xs[__base + 2] * #xz_scale + #dx2,
                                    __grid_xs[__base + 3] * #xz_scale + #dx3,
                                ]);
                                let __zs = std::simd::Simd::<f64, 4>::from_array([
                                    __grid_zs[__base] * #xz_scale + #dz0,
                                    __grid_zs[__base + 1] * #xz_scale + #dz1,
                                    __grid_zs[__base + 2] * #xz_scale + #dz2,
                                    __grid_zs[__base + 3] * #xz_scale + #dz3,
                                ]);
                                let __vals = noises.#noise_field.get_value_xz_simd(__xs, __zs).to_array();
                                self.#grid_field[__grid_idxs[__base]] = __vals[0];
                                self.#grid_field[__grid_idxs[__base + 1]] = __vals[1];
                                self.#grid_field[__grid_idxs[__base + 2]] = __vals[2];
                                self.#grid_field[__grid_idxs[__base + 3]] = __vals[3];
                            }
                            for __i in #tail_start_lit..#count_lit {
                                self.#grid_field[__grid_idxs[__i]] =
                                    noises.#noise_field.get_value_xz(
                                        __grid_xs[__i] * #xz_scale + #dxt,
                                        __grid_zs[__i] * #xz_scale + #dzt,
                                    );
                            }
                        })
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(tokens) = pass {
                simd_done.insert(name.clone());
                passes.push(tokens);
            }
        }

        for (idx, noise_id, xz_scale) in self.inline_flat_noises.values() {
            if !inline_set.contains(idx) {
                continue;
            }
            if self
                .inline_flat_noise_guards
                .get(idx)
                .is_some_and(|guard| flat_set.contains(guard))
            {
                continue;
            }
            let grid_field = format_ident!("grid_inline_noise_{}", idx);
            let noise_field = noise_field_ident(noise_id);
            let scale = Literal::f64_unsuffixed(*xz_scale);
            passes.push(quote! {
                for __chunk in 0..#full_chunks_lit {
                    let __base = __chunk * 4;
                    let __xs = std::simd::Simd::<f64, 4>::from_array([
                        __grid_xs[__base] * #scale,
                        __grid_xs[__base + 1] * #scale,
                        __grid_xs[__base + 2] * #scale,
                        __grid_xs[__base + 3] * #scale,
                    ]);
                    let __zs = std::simd::Simd::<f64, 4>::from_array([
                        __grid_zs[__base] * #scale,
                        __grid_zs[__base + 1] * #scale,
                        __grid_zs[__base + 2] * #scale,
                        __grid_zs[__base + 3] * #scale,
                    ]);
                    let __vals = noises.#noise_field.get_value_xz_simd(__xs, __zs).to_array();
                    self.#grid_field[__grid_idxs[__base]] = __vals[0];
                    self.#grid_field[__grid_idxs[__base + 1]] = __vals[1];
                    self.#grid_field[__grid_idxs[__base + 2]] = __vals[2];
                    self.#grid_field[__grid_idxs[__base + 3]] = __vals[3];
                }
                for __i in #tail_start_lit..#count_lit {
                    self.#grid_field[__grid_idxs[__i]] =
                        noises.#noise_field.get_value_xz(__grid_xs[__i] * #scale, __grid_zs[__i] * #scale);
                }
            });
        }

        if passes.is_empty() {
            return (TokenStream::new(), simd_done);
        }

        let tokens = quote! {
            let mut __grid_xs = [0.0_f64; #count_lit];
            let mut __grid_zs = [0.0_f64; #count_lit];
            let mut __grid_idxs = [0_usize; #count_lit];
            let mut __p = 0_usize;
            for rel_z in 0..#side_lit {
                let z = ((self.grid_first_quart_z + rel_z) << 2) as f64;
                for rel_x in 0..#side_lit {
                    __grid_xs[__p] = ((self.grid_first_quart_x + rel_x) << 2) as f64;
                    __grid_zs[__p] = z;
                    __grid_idxs[__p] = (rel_z * Self::GRID_SIDE + rel_x) as usize;
                    __p += 1;
                }
            }
            #(#passes)*
        };
        (tokens, simd_done)
    }

    /// Generates post-flat-loop passes for inline flat noises guarded by a flat reference
    /// (such as `overworld/jaggedness` multiplying 16-octave `n_jagged`), evaluating only
    /// grid points where the guard is non-zero.
    fn gen_guarded_inline_grid_passes(
        &self,
        flat_set: &BTreeSet<String>,
        inline_set: &BTreeSet<usize>,
        side: i32,
    ) -> TokenStream {
        let count = (side * side) as usize;
        let side_lit = Literal::i32_unsuffixed(side);
        let count_lit = Literal::usize_unsuffixed(count);
        let mut passes = Vec::new();

        for (idx, noise_id, xz_scale) in self.inline_flat_noises.values() {
            if !inline_set.contains(idx) {
                continue;
            }
            let Some(guard_name) = self.inline_flat_noise_guards.get(idx) else {
                continue;
            };
            if !flat_set.contains(guard_name) {
                continue;
            }
            let grid_field = format_ident!("grid_inline_noise_{}", idx);
            let guard_grid_field = grid_field_ident(guard_name);
            let noise_field = noise_field_ident(noise_id);
            let scale = Literal::f64_unsuffixed(*xz_scale);
            passes.push(quote! {
                {
                    let mut __nz_xs = [0.0_f64; #count_lit];
                    let mut __nz_zs = [0.0_f64; #count_lit];
                    let mut __nz_idxs = [0_usize; #count_lit];
                    let mut __nz_len = 0_usize;
                    for rel_z in 0..#side_lit {
                        let z = ((self.grid_first_quart_z + rel_z) << 2) as f64;
                        for rel_x in 0..#side_lit {
                            let idx = (rel_z * Self::GRID_SIDE + rel_x) as usize;
                            if self.#guard_grid_field[idx] != 0.0 {
                                __nz_xs[__nz_len] = ((self.grid_first_quart_x + rel_x) << 2) as f64;
                                __nz_zs[__nz_len] = z;
                                __nz_idxs[__nz_len] = idx;
                                __nz_len += 1;
                            } else {
                                self.#grid_field[idx] = 0.0;
                            }
                        }
                    }
                    let mut __i = 0_usize;
                    while __i + 4 <= __nz_len {
                        let __xs = std::simd::Simd::<f64, 4>::from_array([
                            __nz_xs[__i] * #scale,
                            __nz_xs[__i + 1] * #scale,
                            __nz_xs[__i + 2] * #scale,
                            __nz_xs[__i + 3] * #scale,
                        ]);
                        let __zs = std::simd::Simd::<f64, 4>::from_array([
                            __nz_zs[__i] * #scale,
                            __nz_zs[__i + 1] * #scale,
                            __nz_zs[__i + 2] * #scale,
                            __nz_zs[__i + 3] * #scale,
                        ]);
                        let __vals = noises.#noise_field.get_value_xz_simd(__xs, __zs).to_array();
                        self.#grid_field[__nz_idxs[__i]] = __vals[0];
                        self.#grid_field[__nz_idxs[__i + 1]] = __vals[1];
                        self.#grid_field[__nz_idxs[__i + 2]] = __vals[2];
                        self.#grid_field[__nz_idxs[__i + 3]] = __vals[3];
                        __i += 4;
                    }
                    while __i < __nz_len {
                        self.#grid_field[__nz_idxs[__i]] = noises
                            .#noise_field
                            .get_value_xz(__nz_xs[__i] * #scale, __nz_zs[__i] * #scale);
                        __i += 1;
                    }
                }
            });
        }

        quote! { #(#passes)* }
    }

    /// Generate the function parameter list for a density function.
    pub(super) fn fn_params(&self, is_flat: bool) -> TokenStream {
        let noises = &self.noises_ident;
        let cache = &self.cache_ident;
        if is_flat {
            quote! { noises: &#noises, cache: &#cache, x: f64, z: f64 }
        } else {
            quote! { noises: &#noises, cache: &#cache, x: f64, y: f64, z: f64 }
        }
    }

    /// Generate the generic SIMD parameter list for a non-flat density
    /// function.
    pub(super) fn fn_params_simd_generic(&self) -> TokenStream {
        let noises = &self.noises_ident;
        let cache = &self.cache_ident;
        quote! { noises: &#noises, cache: &#cache, x: f64, ys: Simd<f64, N>, z: f64 }
    }

    /// Generate the function parameter list for a router entry point.
    /// Flat variants omit explicit coordinates; cache-free entries keep an unused cache slot.
    pub(super) fn fn_params_router(&self, is_flat: bool, needs_cache: bool) -> TokenStream {
        let noises = &self.noises_ident;
        let cache = &self.cache_ident;
        let cache_arg = format_ident!("{}", if needs_cache { "cache" } else { "_cache" });
        if is_flat {
            quote! { noises: &#noises, #cache_arg: &#cache }
        } else {
            quote! { noises: &#noises, #cache_arg: &#cache, x: f64, y: f64, z: f64 }
        }
    }
}
