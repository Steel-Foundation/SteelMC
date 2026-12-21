use std::collections::BTreeMap;
use std::path::Path;
use std::string::String;
use std::sync::Arc;
use std::{fs, path::PathBuf};

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde::Deserialize;

use super::surface_rules::{SurfaceRuleJson, collect_ore_veins, generate_surface_rule_function};
use super::transpiler::material_ore;

/// Parsed density function from datapack JSON.
///
/// Values in the datapack format are polymorphic:
/// - Bare number -> `Constant`
/// - Bare string -> `Reference`
/// - Object with `"type"` field -> `Data` (tag-based dispatch via `DensityFunctionData`)
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum DensityFunctionJson {
    Constant(f64),
    Reference(String),
    Data(DensityFunctionData),
}

/// Internally-tagged serde representation of typed density function objects.
///
/// Uses `#[serde(tag = "type")]` to dispatch on the `"type"` field, with
/// `#[serde(rename)]` on each variant to match the `minecraft:` prefixed names.
/// Field names are mapped with `#[serde(rename)]` where the JSON key differs
/// from the Rust field name.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
pub enum DensityFunctionData {
    #[serde(rename = "minecraft:constant")]
    Constant {
        #[serde(alias = "argument")]
        value: f64,
    },
    #[serde(rename = "minecraft:y_clamped_gradient")]
    YClampedGradient {
        from_y: i32,
        to_y: i32,
        from_value: f64,
        to_value: f64,
    },
    #[serde(rename = "minecraft:gradient")]
    Gradient {
        axis: String,
        #[serde(default)]
        tiling: Option<String>,
        from_coordinate: i32,
        to_coordinate: i32,
        from_value: f64,
        to_value: f64,
    },
    #[serde(rename = "minecraft:noise")]
    Noise {
        xz_scale: f64,
        y_scale: f64,
        noise: String,
        #[serde(default)]
        shift_x: Option<Box<DensityFunctionJson>>,
        #[serde(default)]
        shift_y: Option<Box<DensityFunctionJson>>,
        #[serde(default)]
        shift_z: Option<Box<DensityFunctionJson>>,
    },
    #[serde(rename = "minecraft:shifted_noise")]
    ShiftedNoise {
        shift_x: Box<DensityFunctionJson>,
        shift_y: Box<DensityFunctionJson>,
        shift_z: Box<DensityFunctionJson>,
        xz_scale: f64,
        y_scale: f64,
        noise: String,
    },
    #[serde(rename = "minecraft:shift_a")]
    ShiftA { noise: String },
    #[serde(rename = "minecraft:shift_b")]
    ShiftB { noise: String },
    #[serde(rename = "minecraft:shift")]
    Shift { noise: String },
    #[serde(rename = "minecraft:clamp")]
    Clamp {
        input: Box<DensityFunctionJson>,
        min: f64,
        max: f64,
    },
    #[serde(rename = "minecraft:abs")]
    Abs { input: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:square")]
    Square { input: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:cube")]
    Cube { input: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:half_negative")]
    HalfNegative { input: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:quarter_negative")]
    QuarterNegative { input: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:invert")]
    Invert { input: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:squeeze")]
    Squeeze { input: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:negate")]
    Negate { input: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:add")]
    Add {
        left: Box<DensityFunctionJson>,
        right: Box<DensityFunctionJson>,
    },
    #[serde(rename = "minecraft:sub")]
    Sub {
        left: Box<DensityFunctionJson>,
        right: Box<DensityFunctionJson>,
    },
    #[serde(rename = "minecraft:mul")]
    Mul {
        left: Box<DensityFunctionJson>,
        right: Box<DensityFunctionJson>,
    },
    #[serde(rename = "minecraft:div")]
    Div {
        left: Box<DensityFunctionJson>,
        right: Box<DensityFunctionJson>,
    },
    #[serde(rename = "minecraft:min")]
    Min {
        left: Box<DensityFunctionJson>,
        right: Box<DensityFunctionJson>,
    },
    #[serde(rename = "minecraft:max")]
    Max {
        left: Box<DensityFunctionJson>,
        right: Box<DensityFunctionJson>,
    },
    #[serde(rename = "minecraft:lerp")]
    Lerp {
        alpha: Box<DensityFunctionJson>,
        first: Box<DensityFunctionJson>,
        second: Box<DensityFunctionJson>,
    },
    #[serde(rename = "minecraft:spline")]
    Spline { spline: SplineJson },
    #[serde(rename = "minecraft:range_choice")]
    RangeChoice {
        input: Box<DensityFunctionJson>,
        min_inclusive: f64,
        max_exclusive: f64,
        when_in_range: Box<DensityFunctionJson>,
        when_out_of_range: Box<DensityFunctionJson>,
    },
    #[serde(rename = "minecraft:interval_select")]
    IntervalSelect {
        input: Box<DensityFunctionJson>,
        thresholds: Vec<f64>,
        functions: Vec<DensityFunctionJson>,
    },
    #[serde(rename = "minecraft:interpolated")]
    Interpolated {
        input: Box<DensityFunctionJson>,
        cell_size_xz: i32,
        cell_size_y: i32,
    },
    #[serde(rename = "minecraft:flat_cache")]
    FlatCache { argument: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:cache_once")]
    CacheOnce { argument: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:cache_2d")]
    Cache2d { argument: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:cache_all_in_cell")]
    CacheAllInCell { argument: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:cache")]
    Cache { input: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:blend_offset")]
    BlendOffset {},
    #[serde(rename = "minecraft:blend_alpha")]
    BlendAlpha {},
    #[serde(rename = "minecraft:blend_density")]
    BlendDensity { input: Box<DensityFunctionJson> },
    #[serde(rename = "minecraft:beardifier")]
    Beardifier {},
    #[serde(rename = "minecraft:end_islands")]
    EndIslands {},
    #[serde(rename = "minecraft:end_outer_islands")]
    EndOuterIslands {},
    #[serde(rename = "minecraft:slice")]
    Slice {
        axis: String,
        coordinate: i32,
        input: Box<DensityFunctionJson>,
    },
    #[serde(rename = "minecraft:distance_to_point")]
    DistanceToPoint { point: [i32; 3], metric: String },
    #[serde(rename = "minecraft:weird_scaled_sampler")]
    WeirdScaledSampler {
        input: Box<DensityFunctionJson>,
        noise: String,
        rarity_value_mapper: String,
    },
    #[serde(rename = "minecraft:old_blended_noise")]
    OldBlendedNoise {
        xz_scale: f64,
        y_scale: f64,
        xz_factor: f64,
        y_factor: f64,
        smear_scale_multiplier: f64,
    },
    #[serde(rename = "minecraft:find_top_surface")]
    FindTopSurface {
        density: Box<DensityFunctionJson>,
        upper_bound: Box<DensityFunctionJson>,
        lower_bound: i32,
        cell_height: i32,
    },
}
/// Parsed spline from datapack JSON.
///
/// In the datapack format, a spline value can be:
/// - A bare number -> Constant
/// - An object with {coordinate, points} -> Multipoint
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum SplineJson {
    Constant(f32),
    Multipoint {
        coordinate: String,
        #[serde(default)]
        points: Vec<SplinePointJson>,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct SplinePointJson {
    pub location: f32,
    pub value: SplineJson,
    pub derivative: f32,
}

/// Parsed noise router from a `noise_settings` datapack file.
#[derive(Deserialize)]
pub struct NoiseRouterJson {
    temperature: DensityFunctionJson,
    vegetation: DensityFunctionJson,
    continents: DensityFunctionJson,
    erosion: DensityFunctionJson,
    depth: DensityFunctionJson,
    ridges: DensityFunctionJson,
    #[serde(default)]
    preliminary_surface_level: Option<DensityFunctionJson>,
    final_density: DensityFunctionJson,
    #[serde(default)]
    vein_toggle: Option<DensityFunctionJson>,
    #[serde(default)]
    vein_ridged: Option<DensityFunctionJson>,
    #[serde(default)]
    vein_gap: Option<DensityFunctionJson>,
}

/// Noise configuration from a `noise_settings` datapack file.
#[derive(Deserialize)]
struct NoiseConfigJson {
    min_y: i32,
    height: i32,
}

/// Aquifer density functions from a `noise_settings` datapack file.
#[derive(Deserialize)]
struct AquifersJson {
    barrier: DensityFunctionJson,
    fluid_level_floodedness: DensityFunctionJson,
    fluid_level_spread: DensityFunctionJson,
    lava: DensityFunctionJson,
    #[serde(default)]
    surface_level: Option<DensityFunctionJson>,
}

/// Full noise settings from a datapack file.
#[derive(Deserialize)]
struct NoiseSettingsJson {
    sea_level: i32,
    #[serde(default)]
    aquifers: Option<AquifersJson>,
    #[serde(default)]
    legacy_random_source: bool,
    disable_mob_generation: bool,
    default_block: String,
    default_fluid: String,
    noise: NoiseConfigJson,
    noise_router: NoiseRouterJson,
    #[serde(default)]
    surface_rule: Option<SurfaceRuleJson>,
    #[serde(default)]
    material_rule: Option<String>,
}

// ── Datapack file reading ───────────────────────────────────────────────────

const DATAPACK_BASE: &str = "../steel-utils/build_assets/builtin_datapacks/minecraft/worldgen";

/// Recursively collect all .json files under a directory.
fn collect_json_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                files.extend(collect_json_files(&path));
            } else if path.extension().is_some_and(|ext| ext == "json") {
                files.push(path);
            }
        }
    }
    files
}

/// Convert a `density_function` file path to a registry ID.
///
/// e.g. `.../density_function/overworld/continents.json` -> `minecraft:overworld/continents`
fn path_to_id(path: &Path, base_dir: &Path) -> String {
    let relative = path
        .strip_prefix(base_dir)
        .expect("density function path should be under the density function directory");
    let without_ext = relative.with_extension("");
    // Convert OS path separators to forward slashes
    let id_path = without_ext
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/");
    format!("minecraft:{id_path}")
}

/// Read all density function files from the datapack into a registry.
fn read_density_function_registry() -> BTreeMap<String, DensityFunctionJson> {
    let df_dir = format!("{DATAPACK_BASE}/density_function");
    let df_path = Path::new(&df_dir);
    let mut registry = BTreeMap::new();

    for file in collect_json_files(df_path) {
        println!("cargo:rerun-if-changed={}", file.display());
        let content = fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("Failed to read {}: {e}", file.display()));
        let df: DensityFunctionJson = serde_json::from_str(&content)
            .unwrap_or_else(|e| panic!("Failed to parse {}: {e}", file.display()));
        let id = path_to_id(&file, df_path);
        registry.insert(id, df);
    }

    registry
}

/// Read noise settings for a dimension from the datapack.
fn read_noise_settings(dimension: &str) -> NoiseSettingsJson {
    let path = format!("{DATAPACK_BASE}/noise_settings/{dimension}.json");
    println!("cargo:rerun-if-changed={path}");
    let content =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("Failed to read {path}: {e}"));
    serde_json::from_str(&content).unwrap_or_else(|e| panic!("Failed to parse {path}: {e}"))
}

fn material_registry_path(registry: &str, id: &str) -> PathBuf {
    let path = id
        .strip_prefix("minecraft:")
        .unwrap_or_else(|| panic!("unsupported {registry} namespace: {id}"));
    Path::new(DATAPACK_BASE)
        .join(registry)
        .join(path)
        .with_extension("json")
}

fn resolve_material_registry_entry(
    registry: &str,
    value: &mut serde_json::Value,
    stack: &mut Vec<String>,
) {
    match value {
        serde_json::Value::String(id) => {
            let id = id.clone();
            let stack_id = format!("{registry}:{id}");
            assert!(
                !stack.contains(&stack_id),
                "cyclic {registry} reference: {} -> {id}",
                stack.join(" -> ")
            );
            let path = material_registry_path(registry, &id);
            println!("cargo:rerun-if-changed={}", path.display());
            let content = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("Failed to read {}: {error}", path.display()));
            let mut resolved: serde_json::Value = serde_json::from_str(&content)
                .unwrap_or_else(|error| panic!("Failed to parse {}: {error}", path.display()));
            stack.push(stack_id);
            resolve_material_rule(&mut resolved, stack);
            stack.pop();
            *value = resolved;
        }
        serde_json::Value::Object(rule) => {
            match rule.get("type").and_then(serde_json::Value::as_str) {
                Some("minecraft:sequence") => {
                    for child in rule
                        .get_mut("sequence")
                        .and_then(serde_json::Value::as_array_mut)
                        .expect("material rule sequence must contain an array")
                    {
                        resolve_material_rule(child, stack);
                    }
                }
                Some("minecraft:condition") => {
                    resolve_material_registry_entry(
                        "material_condition",
                        rule.get_mut("if_true")
                            .expect("material rule condition must contain if_true"),
                        stack,
                    );
                    resolve_material_rule(
                        rule.get_mut("then_run")
                            .expect("material rule condition must contain then_run"),
                        stack,
                    );
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn resolve_material_rule(value: &mut serde_json::Value, stack: &mut Vec<String>) {
    resolve_material_registry_entry("material_rule", value, stack);
}

fn read_material_rule(id: &str) -> SurfaceRuleJson {
    let mut value = serde_json::Value::String(id.to_owned());
    resolve_material_rule(&mut value, &mut Vec::new());
    serde_json::from_value(value).unwrap_or_else(|error| {
        panic!("Failed to deserialize resolved material rule {id}: {error}")
    })
}

fn surface_rule(settings: &NoiseSettingsJson) -> Option<SurfaceRuleJson> {
    settings
        .surface_rule
        .clone()
        .or_else(|| settings.material_rule.as_deref().map(read_material_rule))
}

fn material_ore_router_entries(
    rule: Option<&SurfaceRuleJson>,
) -> BTreeMap<String, DensityFunction> {
    let mut entries = BTreeMap::new();
    let Some(rule) = rule else {
        return entries;
    };

    let mut ore_veins = Vec::new();
    collect_ore_veins(rule, &mut ore_veins);
    for (index, ore_vein) in ore_veins.into_iter().enumerate() {
        entries.insert(
            format!("material_ore_vein_{index}_density"),
            json_to_df(&ore_vein.density),
        );
        entries.insert(
            format!("material_ore_vein_{index}_richness"),
            json_to_df(&ore_vein.richness),
        );
        entries.insert(
            format!("material_ore_vein_{index}_filler_gap"),
            json_to_df(&ore_vein.filler_gap),
        );
    }
    entries
}

// ── JSON → DensityFunction conversion ───────────────────────────────────────

use crate::density::{
    Axis, BlendAlpha, BlendDensity, BlendOffset, BlendedNoise, Clamp, Constant, CubicSpline,
    DensityFunction, DistanceMetric, DistanceToPoint, FindTopSurface, IntervalSelect, Lerp, Mapped,
    MappedType, Marker, MarkerType, Noise, RangeChoice, RarityValueMapper, Reference, Shift,
    ShiftA, ShiftB, ShiftedNoise, Slice, Spline, SplinePoint, SplineValue, TwoArgType,
    TwoArgumentSimple, WeirdScaledSampler, YClampedGradient,
};

/// Convert a JSON density function to a runtime `DensityFunction` value.
///
/// Noises are left as `None` (baked at runtime from seed).
/// References are left unresolved (the transpiler handles them via the registry).
fn json_to_df(json: &DensityFunctionJson) -> DensityFunction {
    match json {
        DensityFunctionJson::Constant(value) => {
            DensityFunction::Constant(Constant { value: *value })
        }
        DensityFunctionJson::Reference(id) => DensityFunction::Reference(Reference {
            id: id.clone(),
            resolved: None,
        }),
        DensityFunctionJson::Data(data) => json_data_to_df(data),
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one match arm per vanilla density function JSON variant is clearer here"
)]
fn json_data_to_df(data: &DensityFunctionData) -> DensityFunction {
    match data {
        DensityFunctionData::Constant { value } => {
            DensityFunction::Constant(Constant { value: *value })
        }

        DensityFunctionData::YClampedGradient {
            from_y,
            to_y,
            from_value,
            to_value,
        } => DensityFunction::YClampedGradient(YClampedGradient {
            from_y: *from_y,
            to_y: *to_y,
            from_value: *from_value,
            to_value: *to_value,
        }),

        DensityFunctionData::Gradient {
            axis,
            tiling,
            from_coordinate,
            to_coordinate,
            from_value,
            to_value,
        } => {
            assert!(
                axis == "y" && tiling.as_deref().is_none_or(|t| t == "clamp_to_edge"),
                "minecraft:gradient with axis {axis:?} tiling {tiling:?} is not yet supported"
            );
            DensityFunction::YClampedGradient(YClampedGradient {
                from_y: *from_coordinate,
                to_y: *to_coordinate,
                from_value: *from_value,
                to_value: *to_value,
            })
        }

        DensityFunctionData::Noise {
            xz_scale,
            y_scale,
            noise,
            shift_x,
            shift_y,
            shift_z,
        } => {
            if shift_x.is_none() && shift_y.is_none() && shift_z.is_none() {
                DensityFunction::Noise(Noise {
                    noise_id: noise.clone(),
                    xz_scale: *xz_scale,
                    y_scale: *y_scale,
                    noise: None,
                })
            } else {
                let zero = || DensityFunction::Constant(Constant { value: 0.0 });
                DensityFunction::ShiftedNoise(ShiftedNoise {
                    shift_x: Arc::new(shift_x.as_deref().map_or_else(zero, json_to_df)),
                    shift_y: Arc::new(shift_y.as_deref().map_or_else(zero, json_to_df)),
                    shift_z: Arc::new(shift_z.as_deref().map_or_else(zero, json_to_df)),
                    xz_scale: *xz_scale,
                    y_scale: *y_scale,
                    noise_id: noise.clone(),
                    noise: None,
                })
            }
        }

        DensityFunctionData::ShiftedNoise {
            shift_x,
            shift_y,
            shift_z,
            xz_scale,
            y_scale,
            noise,
        } => DensityFunction::ShiftedNoise(ShiftedNoise {
            shift_x: Arc::new(json_to_df(shift_x)),
            shift_y: Arc::new(json_to_df(shift_y)),
            shift_z: Arc::new(json_to_df(shift_z)),
            xz_scale: *xz_scale,
            y_scale: *y_scale,
            noise_id: noise.clone(),
            noise: None,
        }),

        DensityFunctionData::ShiftA { noise } => DensityFunction::ShiftA(ShiftA {
            noise_id: noise.clone(),
            noise: None,
        }),
        DensityFunctionData::ShiftB { noise } => DensityFunction::ShiftB(ShiftB {
            noise_id: noise.clone(),
            noise: None,
        }),
        DensityFunctionData::Shift { noise } => DensityFunction::Shift(Shift {
            noise_id: noise.clone(),
            noise: None,
        }),

        DensityFunctionData::Clamp { input, min, max } => DensityFunction::Clamp(Clamp {
            input: Arc::new(json_to_df(input)),
            min: *min,
            max: *max,
        }),

        DensityFunctionData::Abs { input } => json_mapped(MappedType::Abs, input),
        DensityFunctionData::Square { input } => json_mapped(MappedType::Square, input),
        DensityFunctionData::Cube { input } => json_mapped(MappedType::Cube, input),
        DensityFunctionData::HalfNegative { input } => json_mapped(MappedType::HalfNegative, input),
        DensityFunctionData::QuarterNegative { input } => {
            json_mapped(MappedType::QuarterNegative, input)
        }
        DensityFunctionData::Invert { input } => json_mapped(MappedType::Invert, input),
        DensityFunctionData::Squeeze { input } => json_mapped(MappedType::Squeeze, input),
        DensityFunctionData::Negate { input } => json_mapped(MappedType::Negate, input),

        DensityFunctionData::Add { left, right } => json_two_arg(TwoArgType::Add, left, right),
        DensityFunctionData::Sub { left, right } => json_two_arg(TwoArgType::Sub, left, right),
        DensityFunctionData::Mul { left, right } => json_two_arg(TwoArgType::Mul, left, right),
        DensityFunctionData::Div { left, right } => json_two_arg(TwoArgType::Div, left, right),
        DensityFunctionData::Min { left, right } => json_two_arg(TwoArgType::Min, left, right),
        DensityFunctionData::Max { left, right } => json_two_arg(TwoArgType::Max, left, right),

        DensityFunctionData::Lerp {
            alpha,
            first,
            second,
        } => DensityFunction::Lerp(Lerp {
            alpha: Arc::new(json_to_df(alpha)),
            first: Arc::new(json_to_df(first)),
            second: Arc::new(json_to_df(second)),
        }),

        DensityFunctionData::Spline { spline } => DensityFunction::Spline(Spline {
            spline: Arc::new(json_spline_to_cubic(spline)),
        }),

        DensityFunctionData::RangeChoice {
            input,
            min_inclusive,
            max_exclusive,
            when_in_range,
            when_out_of_range,
        } => DensityFunction::RangeChoice(RangeChoice {
            input: Arc::new(json_to_df(input)),
            min_inclusive: *min_inclusive,
            max_exclusive: *max_exclusive,
            when_in_range: Arc::new(json_to_df(when_in_range)),
            when_out_of_range: Arc::new(json_to_df(when_out_of_range)),
        }),

        DensityFunctionData::IntervalSelect {
            input,
            thresholds,
            functions,
        } => json_interval_select(input, thresholds, functions),

        DensityFunctionData::Interpolated {
            input,
            cell_size_xz,
            cell_size_y,
        } => json_marker(MarkerType::Interpolated, input, *cell_size_xz, *cell_size_y),
        DensityFunctionData::FlatCache { argument } => {
            json_marker(MarkerType::FlatCache, argument, 0, 0)
        }
        DensityFunctionData::CacheOnce { argument } => {
            json_marker(MarkerType::CacheOnce, argument, 0, 0)
        }
        DensityFunctionData::Cache2d { argument } => {
            json_marker(MarkerType::Cache2D, argument, 0, 0)
        }
        DensityFunctionData::CacheAllInCell { argument } => {
            json_marker(MarkerType::CacheAllInCell, argument, 0, 0)
        }
        DensityFunctionData::Cache { input } => {
            json_marker(MarkerType::CacheAllInCell, input, 0, 0)
        }

        DensityFunctionData::BlendOffset {} => DensityFunction::BlendOffset(BlendOffset),
        DensityFunctionData::BlendAlpha {} => DensityFunction::BlendAlpha(BlendAlpha),
        DensityFunctionData::BlendDensity { input } => {
            DensityFunction::BlendDensity(BlendDensity {
                input: Arc::new(json_to_df(input)),
            })
        }

        // TODO: Implement Beardifier for structure terrain adaptation.
        // Constant(0.0) is correct when structures are not yet generated.
        DensityFunctionData::Beardifier {} => DensityFunction::Constant(Constant { value: 0.0 }),
        DensityFunctionData::EndIslands {} | DensityFunctionData::EndOuterIslands {} => {
            DensityFunction::EndIslands
        }

        DensityFunctionData::Slice {
            axis,
            coordinate,
            input,
        } => DensityFunction::Slice(Slice {
            axis: match axis.as_str() {
                "x" => Axis::X,
                "y" => Axis::Y,
                "z" => Axis::Z,
                other => panic!("minecraft:slice has unknown axis {other:?}"),
            },
            coordinate: *coordinate,
            input: Arc::new(json_to_df(input)),
        }),

        DensityFunctionData::DistanceToPoint { point, metric } => {
            DensityFunction::DistanceToPoint(DistanceToPoint {
                point: *point,
                metric: match metric.as_str() {
                    "euclidean" => DistanceMetric::Euclidean,
                    "euclidean_squared" => DistanceMetric::EuclideanSquared,
                    "manhattan" => DistanceMetric::Manhattan,
                    "chebyshev" => DistanceMetric::Chebyshev,
                    other => panic!("minecraft:distance_to_point has unknown metric {other:?}"),
                },
            })
        }

        DensityFunctionData::WeirdScaledSampler {
            input,
            noise,
            rarity_value_mapper,
        } => {
            let mapper = match rarity_value_mapper.as_str() {
                "type_1" => RarityValueMapper::Tunnels,
                _ => RarityValueMapper::Caves,
            };
            DensityFunction::WeirdScaledSampler(WeirdScaledSampler {
                input: Arc::new(json_to_df(input)),
                noise_id: noise.clone(),
                rarity_value_mapper: mapper,
                noise: None,
            })
        }

        DensityFunctionData::OldBlendedNoise {
            xz_scale,
            y_scale,
            xz_factor,
            y_factor,
            smear_scale_multiplier,
        } => DensityFunction::BlendedNoise(BlendedNoise {
            xz_scale: *xz_scale,
            y_scale: *y_scale,
            xz_factor: *xz_factor,
            y_factor: *y_factor,
            smear_scale_multiplier: *smear_scale_multiplier,
            noise: None,
        }),

        DensityFunctionData::FindTopSurface {
            density,
            upper_bound,
            lower_bound,
            cell_height,
        } => DensityFunction::FindTopSurface(FindTopSurface {
            density: Arc::new(json_to_df(density)),
            upper_bound: Arc::new(json_to_df(upper_bound)),
            lower_bound: *lower_bound,
            cell_height: *cell_height,
        }),
    }
}

fn json_mapped(op: MappedType, input: &DensityFunctionJson) -> DensityFunction {
    DensityFunction::Mapped(Mapped {
        op,
        input: Arc::new(json_to_df(input)),
    })
}

fn json_two_arg(
    op: TwoArgType,
    a: &DensityFunctionJson,
    b: &DensityFunctionJson,
) -> DensityFunction {
    DensityFunction::TwoArgumentSimple(TwoArgumentSimple {
        op,
        argument1: Arc::new(json_to_df(a)),
        argument2: Arc::new(json_to_df(b)),
    })
}

fn json_marker(
    kind: MarkerType,
    argument: &DensityFunctionJson,
    cell_size_xz: i32,
    cell_size_y: i32,
) -> DensityFunction {
    DensityFunction::Marker(Marker {
        kind,
        wrapped: Arc::new(json_to_df(argument)),
        cell_size_xz,
        cell_size_y,
    })
}

fn json_interval_select(
    input: &DensityFunctionJson,
    thresholds: &[f64],
    functions: &[DensityFunctionJson],
) -> DensityFunction {
    assert!(
        functions.len() >= 2,
        "minecraft:interval_select requires at least two functions, got {}",
        functions.len()
    );
    assert!(
        thresholds.len() == functions.len().saturating_sub(1),
        "minecraft:interval_select requires exactly one more function than thresholds, got {} thresholds and {} functions",
        thresholds.len(),
        functions.len()
    );
    assert!(
        thresholds.windows(2).all(|pair| pair[0] <= pair[1]),
        "minecraft:interval_select thresholds must be ordered from smallest to largest"
    );

    DensityFunction::IntervalSelect(IntervalSelect {
        input: Arc::new(json_to_df(input)),
        thresholds: thresholds.to_vec(),
        functions: functions
            .iter()
            .map(|function| Arc::new(json_to_df(function)))
            .collect(),
    })
}

fn json_spline_to_cubic(spline: &SplineJson) -> CubicSpline {
    match spline {
        SplineJson::Constant(v) => CubicSpline::new(
            Arc::new(DensityFunction::constant(0.0)),
            vec![SplinePoint {
                location: 0.0,
                value: SplineValue::Constant(*v),
                derivative: 0.0,
            }],
        ),
        SplineJson::Multipoint { coordinate, points } => CubicSpline::new(
            Arc::new(DensityFunction::Reference(Reference {
                id: coordinate.clone(),
                resolved: None,
            })),
            points.iter().map(json_spline_point).collect(),
        ),
    }
}

fn json_spline_point(p: &SplinePointJson) -> SplinePoint {
    SplinePoint {
        location: p.location,
        value: match &p.value {
            SplineJson::Constant(v) => SplineValue::Constant(*v),
            multi @ SplineJson::Multipoint { .. } => {
                SplineValue::Spline(Arc::new(json_spline_to_cubic(multi)))
            }
        },
        derivative: p.derivative,
    }
}

// ── Build entry point ───────────────────────────────────────────────────────

use crate::density::{TranspilerInput, transpile};

/// Convert a noise router JSON into a `BTreeMap` of router entries.
fn router_to_entries(
    router: &NoiseRouterJson,
    aquifers: Option<&AquifersJson>,
) -> BTreeMap<String, DensityFunction> {
    let mut entries = BTreeMap::new();
    entries.insert("temperature".to_string(), json_to_df(&router.temperature));
    entries.insert("vegetation".to_string(), json_to_df(&router.vegetation));
    entries.insert(
        "continentalness".to_string(),
        json_to_df(&router.continents),
    );
    entries.insert("erosion".to_string(), json_to_df(&router.erosion));
    entries.insert("depth".to_string(), json_to_df(&router.depth));
    entries.insert("ridges".to_string(), json_to_df(&router.ridges));
    entries.insert(
        "final_density".to_string(),
        json_to_df(&router.final_density),
    );
    if let Some(aquifers) = aquifers {
        entries.insert("barrier".to_string(), json_to_df(&aquifers.barrier));
        entries.insert(
            "fluid_level_floodedness".to_string(),
            json_to_df(&aquifers.fluid_level_floodedness),
        );
        entries.insert(
            "fluid_level_spread".to_string(),
            json_to_df(&aquifers.fluid_level_spread),
        );
        entries.insert("lava".to_string(), json_to_df(&aquifers.lava));
        if let Some(surface_level) = &aquifers.surface_level {
            entries.insert(
                "preliminary_surface_level".to_string(),
                json_to_df(surface_level),
            );
        }
    }
    for (name, field) in [
        ("vein_toggle", &router.vein_toggle),
        ("vein_ridged", &router.vein_ridged),
        ("vein_gap", &router.vein_gap),
        (
            "preliminary_surface_level",
            &router.preliminary_surface_level,
        ),
    ] {
        if !entries.contains_key(name)
            && let Some(json) = field
        {
            entries.insert(name.to_string(), json_to_df(json));
        }
    }
    entries
}

/// Find the `cell_size_xz`/`cell_size_y` of the first `minecraft:interpolated`
/// marker reachable from `df` (through `Reference`s via `registry`).
///
/// The interpolation cell size is no longer a fixed per-dimension setting —
/// it's declared per-node — but in practice every reachable `Interpolated`
/// node within one dimension's router uses the same size.
fn find_interpolated_cell_size(
    df: &DensityFunction,
    registry: &BTreeMap<String, DensityFunction>,
) -> Option<(i32, i32)> {
    match df {
        DensityFunction::Marker(m) => {
            if m.kind == MarkerType::Interpolated {
                Some((m.cell_size_xz, m.cell_size_y))
            } else {
                find_interpolated_cell_size(&m.wrapped, registry)
            }
        }
        DensityFunction::Reference(r) => registry
            .get(&r.id)
            .and_then(|target| find_interpolated_cell_size(target, registry)),
        DensityFunction::TwoArgumentSimple(t) => {
            find_interpolated_cell_size(&t.argument1, registry)
                .or_else(|| find_interpolated_cell_size(&t.argument2, registry))
        }
        DensityFunction::Lerp(l) => find_interpolated_cell_size(&l.alpha, registry)
            .or_else(|| find_interpolated_cell_size(&l.first, registry))
            .or_else(|| find_interpolated_cell_size(&l.second, registry)),
        DensityFunction::Mapped(m) => find_interpolated_cell_size(&m.input, registry),
        DensityFunction::Clamp(c) => find_interpolated_cell_size(&c.input, registry),
        DensityFunction::Slice(s) => find_interpolated_cell_size(&s.input, registry),
        DensityFunction::BlendDensity(bd) => find_interpolated_cell_size(&bd.input, registry),
        DensityFunction::WeirdScaledSampler(ws) => find_interpolated_cell_size(&ws.input, registry),
        DensityFunction::RangeChoice(rc) => find_interpolated_cell_size(&rc.input, registry)
            .or_else(|| find_interpolated_cell_size(&rc.when_in_range, registry))
            .or_else(|| find_interpolated_cell_size(&rc.when_out_of_range, registry)),
        DensityFunction::IntervalSelect(i) => find_interpolated_cell_size(&i.input, registry)
            .or_else(|| {
                i.functions
                    .iter()
                    .find_map(|f| find_interpolated_cell_size(f, registry))
            }),
        DensityFunction::ShiftedNoise(sn) => find_interpolated_cell_size(&sn.shift_x, registry)
            .or_else(|| find_interpolated_cell_size(&sn.shift_y, registry))
            .or_else(|| find_interpolated_cell_size(&sn.shift_z, registry)),
        DensityFunction::FindTopSurface(fts) => find_interpolated_cell_size(&fts.density, registry)
            .or_else(|| find_interpolated_cell_size(&fts.upper_bound, registry)),
        _ => None,
    }
}

/// Transpile density functions for a single dimension.
fn transpile_dimension(
    dimension: &str,
    prefix: &str,
    registry: &BTreeMap<String, DensityFunction>,
) -> TokenStream {
    let settings = read_noise_settings(dimension);
    let mut router_entries = router_to_entries(&settings.noise_router, settings.aquifers.as_ref());
    router_entries.extend(material_ore_router_entries(
        surface_rule(&settings).as_ref(),
    ));

    let (cell_width, cell_height) = router_entries
        .values()
        .find_map(|df| find_interpolated_cell_size(df, registry))
        .unwrap_or((4, 8));
    let input = TranspilerInput {
        registry: registry.clone(),
        router_entries,
        prefix: prefix.to_string(),
        cell_width,
        cell_height,
        legacy_random_source: settings.legacy_random_source,
    };

    transpile(&input)
}

/// Generate noise settings constants and trait impls for a dimension.
#[expect(
    clippy::too_many_lines,
    reason = "generated noise settings include all trait glue in one quoted block"
)]
fn generate_noise_settings(dimension: &str, prefix: &str) -> TokenStream {
    let settings = read_noise_settings(dimension);

    let settings_struct = Ident::new(&format!("{prefix}NoiseSettings"), Span::call_site());
    let noises_struct = Ident::new(&format!("{prefix}Noises"), Span::call_site());
    let cache_struct = Ident::new(&format!("{prefix}ColumnCache"), Span::call_site());

    let material_rule = surface_rule(&settings);
    let mut material_ore_veins = Vec::new();
    if let Some(rule) = material_rule.as_ref() {
        collect_ore_veins(rule, &mut material_ore_veins);
    }

    // Generate surface rule function, noise IDs, and block-state cache.
    let (
        surface_rule_body,
        surface_noise_ids_tokens,
        surface_gradient_ids_tokens,
        surface_block_states_tokens,
        surface_biome_sets_tokens,
        surface_partial_rule_tokens,
        surface_rule_uses_biome,
        surface_rule_uses_preliminary_surface,
        surface_rule_uses_surface_secondary,
        surface_rule_uses_steep,
    ) = if let Some(rule) = material_rule.as_ref() {
        let artifacts =
            generate_surface_rule_function(rule, settings.noise.min_y, settings.noise.height);
        let noise_id_literals: Vec<_> = artifacts.noise_ids.iter().map(String::as_str).collect();
        let gradient_id_literals: Vec<_> =
            artifacts.gradient_ids.iter().map(String::as_str).collect();
        let biome_set_tokens = artifacts.biome_sets.iter().map(|set| {
            let idents = set.iter().map(|name| {
                let biome_name = name.strip_prefix("minecraft:").unwrap_or(name);
                Ident::new(&biome_name.to_uppercase(), Span::call_site())
            });
            quote! {
                Box::from([#(steel_registry::RegistryEntry::id(&*steel_registry::vanilla_biomes::#idents) as u16),*])
            }
        });
        let block_state_idents: Vec<_> = artifacts
            .block_state_names
            .iter()
            .map(|name| {
                let block_name = name.strip_prefix("minecraft:").unwrap_or(name);
                Ident::new(&block_name.to_uppercase(), Span::call_site())
            })
            .collect();
        (
            artifacts.func,
            quote! { &[#(#noise_id_literals),*] },
            quote! { &[#(#gradient_id_literals),*] },
            quote! {
                {
                    static BLOCK_STATES: std::sync::OnceLock<Box<[steel_utils::BlockStateId]>> =
                        std::sync::OnceLock::new();
                    BLOCK_STATES.get_or_init(|| {
                        Box::from([
                            #(steel_registry::vanilla_blocks::#block_state_idents.default_state()),*
                        ])
                    })
                }
            },
            quote! {
                {
                    static BIOME_SETS: std::sync::OnceLock<Box<[Box<[u16]>]>> =
                        std::sync::OnceLock::new();
                    BIOME_SETS.get_or_init(|| Box::from([#(#biome_set_tokens),*]))
                }
            },
            artifacts.partial_rule,
            artifacts.uses_biome,
            artifacts.uses_preliminary_surface,
            artifacts.uses_surface_secondary,
            artifacts.uses_steep,
        )
    } else {
        let empty_func = quote! {
            /// No surface rule for this dimension.
            #[allow(clippy::needless_return)]
            fn apply_surface_rule_impl(
                _ctx: &mut steel_worldgen::surface::SurfaceRuleContext<'_>,
            ) -> Option<steel_utils::BlockStateId> {
                None
            }
        };
        (
            empty_func,
            quote! { &[] },
            quote! { &[] },
            quote! { &[] },
            quote! { &[] },
            quote! { steel_worldgen::surface_partial::PartialSurfaceRule::Sequence(&[]) },
            false,
            false,
            false,
            false,
        )
    };

    let min_y = settings.noise.min_y;
    let height = settings.noise.height;
    let sea_level = settings.sea_level;
    let aquifers_enabled = settings.aquifers.is_some();
    let ore_veins_enabled = false;
    let material_ore_veins_enabled = !material_ore_veins.is_empty();
    let material_ore_vein_count = material_ore_veins.len();
    let material_ore_vein_value_count = material_ore_vein_count * 2;
    let legacy_random_source = settings.legacy_random_source;
    let disable_mob_generation = settings.disable_mob_generation;

    let registry: BTreeMap<String, DensityFunction> = read_density_function_registry()
        .iter()
        .map(|(id, json)| (id.clone(), json_to_df(json)))
        .collect();

    let material_ore_vein_value_height = material_ore::value_height(
        &material_ore_veins
            .iter()
            .map(|rule| json_to_df(&rule.density))
            .collect::<Vec<_>>(),
        &registry,
        min_y,
        height as usize,
    );

    let mut router_entries = router_to_entries(&settings.noise_router, settings.aquifers.as_ref());
    router_entries.extend(material_ore_router_entries(material_rule.as_ref()));
    let (cell_width, cell_height) = router_entries
        .values()
        .find_map(|df| find_interpolated_cell_size(df, &registry))
        .unwrap_or((4, 8));

    let overworld_tiered_fns = if dimension == "overworld" {
        quote! {
            #[inline]
            fn channel_dependency_gates() -> Option<steel_worldgen::density::ChannelDependencyGates> {
                Some(steel_worldgen::density::ChannelDependencyGates {
                    blended_y_max_exclusive: 256,
                    min_air_cull_y: -40,
                    noodle_gate_channel: 1,
                    noodle_inactive_min: -999_999.0,
                    noodle_inactive_max: -1e-4,
                    ore_vein_gate_channel: 5,
                    ore_vein_inactive_abs: 0.3999,
                    iron_y_min: -60,
                    iron_y_max_exclusive: -8,
                    copper_y_min: 0,
                    copper_y_max_exclusive: 50,
                })
            }

            #[inline]
            fn fill_sloped_cheese_base_column(
                &self,
                cache: &Self::ColumnCache,
                block_ys: &[i32],
                out: &mut [f32],
            ) -> bool {
                let j = cache.df_overworld__jaggedness
                    * if cache.inline_noise_1 > 0.0 {
                        cache.inline_noise_1
                    } else {
                        cache.inline_noise_1 * 0.5
                    };
                let f = cache.df_overworld__factor;
                let offset = cache.df_overworld__offset;
                for (dst, &y) in out.iter_mut().zip(block_ys) {
                    if y >= 256 {
                        *dst = -100.0;
                    } else {
                        let depth =
                            1.5 + ((y.clamp(-64, 320) + 64) as f32) * (-3.0 / 384.0) + offset;
                        let v = (depth + j) * f;
                        *dst = if v > 0.0 { v } else { v * 0.25 } * 4.0;
                    }
                }
                true
            }
        }
    } else {
        quote! {}
    };

    // Dimensions without a router entry for these (e.g. nether, end) return `0.0`;
    // callers are expected to check `AQUIFERS_ENABLED`/`ORE_VEINS_ENABLED` first.
    let optional_router_fns: TokenStream = [
        "barrier",
        "fluid_level_floodedness",
        "fluid_level_spread",
        "lava",
        "vein_toggle",
        "vein_ridged",
        "vein_gap",
        "preliminary_surface_level",
    ]
    .into_iter()
    .map(|name| {
        let fn_ident = format_ident!("router_{name}");
        let body = if router_entries.contains_key(name) {
            quote! { #fn_ident(self, cache, x as f64, y as f64, z as f64) }
        } else {
            quote! { 0.0 }
        };
        quote! {
            #[inline]
            fn #fn_ident(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32 {
                #body
            }
        }
    })
    .collect();

    // Extract block name without minecraft: prefix for lookup
    let default_block = settings
        .default_block
        .strip_prefix("minecraft:")
        .unwrap_or(&settings.default_block);
    let default_fluid = settings
        .default_fluid
        .strip_prefix("minecraft:")
        .unwrap_or(&settings.default_fluid);

    let default_block_upper = default_block.to_uppercase();
    let default_fluid_upper = default_fluid.to_uppercase();

    let default_block_ident = Ident::new(&default_block_upper, Span::call_site());
    let default_fluid_ident = Ident::new(&default_fluid_upper, Span::call_site());
    let material_ore_vein_values_body: TokenStream = material_ore_veins
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let combined_density = format_ident!("combine_material_ore_vein_{index}_density");
            let combined_richness = format_ident!("combine_material_ore_vein_{index}_richness");
            let value_index = index * 2;
            quote! {
                let density = #combined_density(self, cache, interpolated, x, y, z) as f32;
                out[#value_index] = density;
                out[#value_index + 1] = if density > 0.0 {
                    #combined_richness(self, cache, interpolated, x, y, z) as f32
                } else {
                    0.0
                };
            }
        })
        .collect();
    let material_ore_vein_apply_body: TokenStream = material_ore_veins
        .iter()
        .enumerate()
        .map(|(index, rule)| {
            let filler_gap = format_ident!("router_material_ore_vein_{index}_filler_gap");
            let value_index = index * 2;
            let raw_ore_chance = rule.raw_ore_chance;
            quote! {
                let density = values[#value_index];
                let state = if density <= 0.0 {
                    None
                } else {
                    let [ore, raw_ore, filler] = ore_vein_states()[#index];
                    ore_veinifier.try_apply_material_rule(
                        x,
                        y,
                        z,
                        density,
                        values[#value_index + 1],
                        || {
                            cache.ensure(x, z, self);
                            #filler_gap(self, cache, x as f64, y as f64, z as f64) as f32
                        },
                        ore,
                        raw_ore,
                        filler,
                        #raw_ore_chance,
                    )
                };
                if let Some(state) = state {
                    out[#index] = Some(state);
                }
            }
        })
        .collect();
    let material_ore_vein_states: Vec<TokenStream> = material_ore_veins
        .iter()
        .map(|rule| {
            let ore = Ident::new(
                &rule
                    .ore_block
                    .strip_prefix("minecraft:")
                    .unwrap_or(&rule.ore_block)
                    .to_uppercase(),
                Span::call_site(),
            );
            let raw_ore = Ident::new(
                &rule
                    .raw_ore_block
                    .strip_prefix("minecraft:")
                    .unwrap_or(&rule.raw_ore_block)
                    .to_uppercase(),
                Span::call_site(),
            );
            let filler = Ident::new(
                &rule
                    .filler_block
                    .strip_prefix("minecraft:")
                    .unwrap_or(&rule.filler_block)
                    .to_uppercase(),
                Span::call_site(),
            );
            quote! {
                [
                    steel_registry::vanilla_blocks::#ore.default_state(),
                    steel_registry::vanilla_blocks::#raw_ore.default_state(),
                    steel_registry::vanilla_blocks::#filler.default_state(),
                ]
            }
        })
        .collect();

    quote! {
        /// Noise settings for this dimension, parsed from the datapack.
        pub struct #settings_struct;

        impl #settings_struct {
            /// Minimum Y coordinate for this dimension.
            pub const MIN_Y: i32 = #min_y;
            /// Total height of the world in blocks.
            pub const HEIGHT: i32 = #height;
            /// Sea level Y coordinate.
            pub const SEA_LEVEL: i32 = #sea_level;
            /// Cell width in blocks (XZ).
            pub const CELL_WIDTH: i32 = #cell_width;
            /// Cell height in blocks (Y).
            pub const CELL_HEIGHT: i32 = #cell_height;
            /// Whether aquifers are enabled.
            pub const AQUIFERS_ENABLED: bool = #aquifers_enabled;
            /// Whether ore veins are enabled.
            pub const ORE_VEINS_ENABLED: bool = #ore_veins_enabled;
            /// Whether the material rule contains ore veins.
            pub const MATERIAL_ORE_VEINS_ENABLED: bool = #material_ore_veins_enabled;
            /// Whether this dimension uses Java's LCG random (true) or Xoroshiro (false).
            pub const LEGACY_RANDOM_SOURCE: bool = #legacy_random_source;

            /// Get the default block state ID for this dimension.
            #[inline]
            pub fn default_block_id() -> steel_utils::BlockStateId {
                steel_registry::REGISTRY.blocks.get_default_state_id(&steel_registry::vanilla_blocks::#default_block_ident)
            }

            /// Get the default fluid state ID for this dimension.
            #[inline]
            pub fn default_fluid_id() -> steel_utils::BlockStateId {
                steel_registry::REGISTRY.blocks.get_default_state_id(&steel_registry::vanilla_blocks::#default_fluid_ident)
            }
        }

        impl steel_worldgen::density::NoiseSettings for #settings_struct {
            const MIN_Y: i32 = #min_y;
            const HEIGHT: i32 = #height;
            const SEA_LEVEL: i32 = #sea_level;
            const CELL_WIDTH: i32 = #cell_width;
            const CELL_HEIGHT: i32 = #cell_height;
            const AQUIFERS_ENABLED: bool = #aquifers_enabled;
            const ORE_VEINS_ENABLED: bool = #ore_veins_enabled;
            const MATERIAL_ORE_VEINS_ENABLED: bool = #material_ore_veins_enabled;
            const LEGACY_RANDOM_SOURCE: bool = #legacy_random_source;
            const DISABLE_MOB_GENERATION: bool = #disable_mob_generation;

            #[inline]
            fn default_block_id() -> steel_utils::BlockStateId {
                #settings_struct::default_block_id()
            }

            #[inline]
            fn default_fluid_id() -> steel_utils::BlockStateId {
                #settings_struct::default_fluid_id()
            }
        }

        impl Default for #cache_struct {
            fn default() -> Self {
                Self::new()
            }
        }

        impl steel_worldgen::density::ColumnCache for #cache_struct {
            type Noises = #noises_struct;

            #[inline]
            fn ensure(&mut self, x: i32, z: i32, noises: &Self::Noises) {
                #cache_struct::ensure(self, x, z, noises)
            }

            #[inline]
            fn init_grid(&mut self, chunk_block_x: i32, chunk_block_z: i32, noises: &Self::Noises) {
                #cache_struct::init_grid(self, chunk_block_x, chunk_block_z, noises)
            }

            #[inline]
            fn init_biome_grid(
                &mut self,
                chunk_block_x: i32,
                chunk_block_z: i32,
                noises: &Self::Noises,
            ) {
                #cache_struct::init_biome_grid(self, chunk_block_x, chunk_block_z, noises)
            }

            #[inline]
            fn init_terrain_grid(
                &mut self,
                chunk_block_x: i32,
                chunk_block_z: i32,
                noises: &Self::Noises,
            ) {
                #cache_struct::init_terrain_grid(self, chunk_block_x, chunk_block_z, noises)
            }

            #[inline]
            fn complete_terrain_grid_from_biome(
                &mut self,
                chunk_block_x: i32,
                chunk_block_z: i32,
                noises: &Self::Noises,
            ) {
                #cache_struct::complete_terrain_grid_from_biome(
                    self,
                    chunk_block_x,
                    chunk_block_z,
                    noises,
                )
            }
        }

        impl steel_worldgen::density::DimensionNoises for #noises_struct {
            type ColumnCache = #cache_struct;
            type Settings = #settings_struct;

            fn create(
                seed: u64,
                splitter: &steel_utils::random::RandomSplitter,
                params: &rustc_hash::FxHashMap<String, steel_worldgen::density::NoiseParameters>,
            ) -> Self {
                #noises_struct::create(seed, splitter, params)
            }

            #[inline]
            fn router_final_density(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32 {
                router_final_density(self, cache, x as f64, y as f64, z as f64)
            }

            #[inline]
            fn router_depth(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32 {
                router_depth(self, cache, x as f64, y as f64, z as f64)
            }

            #[inline]
            fn aquifer_needs_column_cache() -> bool {
                AQUIFER_NEEDS_COLUMN_CACHE
            }

            #optional_router_fns

            #[inline]
            fn router_erosion(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32 {
                router_erosion(self, cache, x as f64, y as f64, z as f64)
            }

            #[inline]
            fn router_continentalness(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32 {
                router_continentalness(self, cache, x as f64, y as f64, z as f64)
            }

            #[inline]
            fn router_temperature(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32 {
                router_temperature(self, cache, x as f64, y as f64, z as f64)
            }

            #[inline]
            fn router_vegetation(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32 {
                router_vegetation(self, cache, x as f64, y as f64, z as f64)
            }

            #[inline]
            fn router_ridges(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32) -> f32 {
                router_ridges(self, cache, x as f64, y as f64, z as f64)
            }

            #[inline]
            fn interpolated_count() -> usize {
                INTERPOLATED_COUNT
            }

            fn vein_interp_enabled() -> bool {
                VEIN_INTERP_ENABLED
            }

            #[inline]
            fn final_density_nonpositive_channels() -> Option<&'static [usize]> {
                FINAL_DENSITY_NONPOSITIVE_CHANNELS
            }

            #[inline]
            fn compute_noise_column(&self, x: i32, block_ys: &[i32], z: i32, out: &mut [f32]) {
                self.blended_noise.compute_grid_column::<#settings_struct>(x, block_ys, z, out);
            }

            #[inline]
            fn fill_cell_corner_densities(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32, blended_noise_value: f32, out: &mut [f32]) {
                fill_cell_corner_densities(self, cache, x, y, z, blended_noise_value, out)
            }

            #[inline]
            fn fill_cell_corner_densities_y_simd<const N: usize>(&self, cache: &mut Self::ColumnCache, x: i32, ys: [i32; N], z: i32, blended_noise_values: [f32; N], out: &mut [f32]) {
                fill_cell_corner_densities_y_simd::<N>(self, cache, x, ys, z, blended_noise_values, out)
            }

            #[inline]
            fn fill_cell_corner_densities_masked<const CHANNEL_MASK: u16>(&self, cache: &mut Self::ColumnCache, x: i32, y: i32, z: i32, blended_noise_value: f32, out: &mut [f32]) {
                fill_cell_corner_densities_masked::<CHANNEL_MASK>(self, cache, x, y, z, blended_noise_value, out)
            }

            #[inline]
            fn fill_cell_corner_densities_masked_y_simd<const N: usize, const CHANNEL_MASK: u16>(&self, cache: &mut Self::ColumnCache, x: i32, ys: [i32; N], z: i32, blended_noise_values: [f32; N], out: &mut [f32]) {
                fill_cell_corner_densities_masked_y_simd::<N, CHANNEL_MASK>(self, cache, x, ys, z, blended_noise_values, out)
            }

            #overworld_tiered_fns

            #[inline]
            fn combine_interpolated(&self, cache: &mut Self::ColumnCache, interpolated: &[f32], x: i32, y: i32, z: i32) -> f32 {
                combine_interpolated(self, cache, interpolated, x, y, z)
            }

            #[inline]
            fn combine_vein_toggle(&self, cache: &mut Self::ColumnCache, interpolated: &[f32], x: i32, y: i32, z: i32) -> f32 {
                combine_vein_toggle(self, cache, interpolated, x, y, z)
            }

            #[inline]
            fn combine_vein_ridged(&self, cache: &mut Self::ColumnCache, interpolated: &[f32], x: i32, y: i32, z: i32) -> f32 {
                combine_vein_ridged(self, cache, interpolated, x, y, z)
            }

            fn surface_noise_ids() -> &'static [&'static str] {
                #surface_noise_ids_tokens
            }

            fn surface_gradient_ids() -> &'static [&'static str] {
                #surface_gradient_ids_tokens
            }

            fn surface_rule_block_states() -> &'static [steel_utils::BlockStateId] {
                #surface_block_states_tokens
            }

            fn surface_rule_uses_biome() -> bool {
                #surface_rule_uses_biome
            }

            fn surface_rule_biome_sets() -> &'static [Box<[u16]>] {
                #surface_biome_sets_tokens
            }

            fn surface_rule_below_preliminary_surface()
                -> &'static steel_worldgen::surface_partial::PartialSurfaceRule
            {
                static RULE: steel_worldgen::surface_partial::PartialSurfaceRule =
                    #surface_partial_rule_tokens;
                &RULE
            }

            fn surface_rule_uses_preliminary_surface() -> bool {
                #surface_rule_uses_preliminary_surface
            }

            fn surface_rule_uses_surface_secondary() -> bool {
                #surface_rule_uses_surface_secondary
            }

            fn surface_rule_uses_steep() -> bool {
                #surface_rule_uses_steep
            }

            fn try_apply_surface_rule(
                ctx: &mut steel_worldgen::surface::SurfaceRuleContext<'_>,
            ) -> Option<steel_utils::BlockStateId> {
                Self::apply_surface_rule_impl(ctx)
            }

            fn material_ore_vein_value_count() -> usize {
                #material_ore_vein_value_count
            }

            fn material_ore_vein_value_height() -> usize {
                #material_ore_vein_value_height
            }

            #[inline]
            fn fill_material_ore_vein_values(
                &self,
                cache: &mut Self::ColumnCache,
                interpolated: &[f32],
                x: i32,
                y: i32,
                z: i32,
                out: &mut [f32],
            ) {
                #material_ore_vein_values_body
            }

            #[inline]
            fn fill_prefilled_material_ore_vein_results(
                &self,
                cache: &mut Self::ColumnCache,
                ore_veinifier: &steel_worldgen::noise::OreVeinifier,
                values: &[f32],
                x: i32,
                y: i32,
                z: i32,
                out: &mut [Option<steel_utils::BlockStateId>],
            ) {
                let ore_vein_states = || {
                    static ORE_VEIN_STATES: std::sync::OnceLock<
                        [[steel_utils::BlockStateId; 3]; #material_ore_vein_count],
                    > = std::sync::OnceLock::new();
                    ORE_VEIN_STATES.get_or_init(|| [
                        #(#material_ore_vein_states),*
                    ])
                };
                #material_ore_vein_apply_body
            }
        }

        impl #noises_struct {
            #surface_rule_body
        }
    }
}

use proc_macro2::{Ident, Span};

/// Output of the density functions build step: one `TokenStream` per dimension,
/// plus an index file that declares the submodules.
pub(crate) struct DensityFunctionFiles {
    /// Contents for `vanilla_density_functions/overworld.rs`.
    pub overworld: TokenStream,
    /// Contents for `vanilla_density_functions/nether.rs`.
    pub nether: TokenStream,
    /// Contents for `vanilla_density_functions/end.rs`.
    pub end: TokenStream,
    /// Contents for `vanilla_density_functions.rs` (declares the three submodules).
    pub index: TokenStream,
}

/// Generate density function code for all dimensions, split into one file per dimension.
pub(crate) fn build() -> DensityFunctionFiles {
    let registry_json = read_density_function_registry();

    // Convert JSON registry to DensityFunction values (shared across dimensions)
    let registry: BTreeMap<String, DensityFunction> = registry_json
        .iter()
        .map(|(id, json)| (id.clone(), json_to_df(json)))
        .collect();

    let overworld_df = transpile_dimension("overworld", "Overworld", &registry);
    let overworld_settings = generate_noise_settings("overworld", "Overworld");
    let nether_df = transpile_dimension("nether", "Nether", &registry);
    let nether_settings = generate_noise_settings("nether", "Nether");
    let end_df = transpile_dimension("end", "End", &registry);
    let end_settings = generate_noise_settings("end", "End");

    // Note: the transpiler already emits `use` imports in #overworld_df / #nether_df / #end_df.
    let overworld = quote! {
        use steel_registry::RegistryExt;
        use steel_registry::blocks::block_state_ext::BlockStateExt;

        #overworld_df
        #overworld_settings
    };

    let nether = quote! {
        use steel_registry::RegistryExt;
        use steel_registry::blocks::block_state_ext::BlockStateExt;

        #nether_df
        #nether_settings
    };

    let end = quote! {
        use steel_registry::RegistryExt;
        use steel_registry::blocks::block_state_ext::BlockStateExt;

        #end_df
        #end_settings
    };

    let index = quote! {
        /// Overworld density functions.
        pub mod overworld;

        /// Nether density functions.
        pub mod nether;

        /// End density functions.
        pub mod end;
    };

    DensityFunctionFiles {
        overworld,
        nether,
        end,
        index,
    }
}
