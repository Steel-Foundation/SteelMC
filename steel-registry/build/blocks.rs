#![expect(
    unused,
    reason = "block generator deserializes extracted fields ahead of full behavior generation"
)]
#![expect(
    clippy::unwrap_used,
    reason = "build script must fail immediately on invalid extracted block data"
)]

use core::panic;
use std::{borrow::Cow, collections::BTreeSet, fs, path::Path};

use heck::{ToShoutySnakeCase, ToUpperCamelCase};
use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;
use rustc_hash::FxHashMap;
use serde::Deserialize;

use steel_utils::Identifier;

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BlockConfig {
    pub has_collision: bool,
    pub can_occlude: bool,
    pub explosion_resistance: f32,
    pub is_randomly_ticking: bool,
    pub force_solid_off: bool,
    pub force_solid_on: bool,
    pub push_reaction: Cow<'static, str>,
    pub friction: f32,
    pub speed_factor: f32,
    pub jump_factor: f32,
    pub bounce_restitution: f32,
    pub fall_distance_reduction: f32,
    pub dynamic_shape: bool,
    pub offset_type: Cow<'static, str>,
    pub max_horizontal_offset: f32,
    pub max_vertical_offset: f32,
    pub destroy_time: f32,
    pub ignited_by_lava: bool,
    pub liquid: bool,
    pub is_air: bool,
    pub requires_correct_tool_for_drops: bool,
    pub instrument: Cow<'static, str>,
    pub replaceable: bool,
    #[serde(default, rename = "block_sound_set")]
    pub block_sound_set: Option<Identifier>,
    pub loot_table: Option<String>,
}

impl BlockConfig {
    /// Starts building a new set of block properties.
    pub const fn new() -> Self {
        Self {
            has_collision: true,
            can_occlude: true,
            explosion_resistance: 0.0,
            is_randomly_ticking: false,
            force_solid_off: false,
            force_solid_on: false,
            push_reaction: Cow::Borrowed("PUSH_PULL"),
            friction: 0.6,
            speed_factor: 1.0,
            jump_factor: 1.0,
            bounce_restitution: 0.0,
            fall_distance_reduction: 0.0,
            dynamic_shape: false,
            offset_type: Cow::Borrowed("NONE"),
            max_horizontal_offset: 0.25,
            max_vertical_offset: 0.2,
            destroy_time: 0.0,
            ignited_by_lava: false,
            liquid: false,
            is_air: false,
            requires_correct_tool_for_drops: false,
            instrument: Cow::Borrowed("HARP"),
            replaceable: false,
            block_sound_set: None,
            loot_table: None,
        }
    }
}

/// Block-local box as `[min_x, min_y, min_z, max_x, max_y, max_z]`.
type BlockBox = [f64; 6];

#[derive(Deserialize, Clone, Debug)]
pub struct ShapeOverwrite {
    pub offset: u16,
    pub shapes: Vec<BlockBox>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct ShapeData {
    #[serde(default, rename = "usesOffset")]
    pub uses_offset: bool,
    pub default: Vec<BlockBox>,
    pub overwrites: Vec<ShapeOverwrite>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub struct LightProperties {
    pub light_emission: u8,
    pub light_dampening: u8,
    pub use_shape_for_light_occlusion: bool,
}

#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LightPropertiesOverwrite {
    pub offset: u16,
    pub light_emission: u8,
    pub light_dampening: u8,
    pub use_shape_for_light_occlusion: bool,
}

#[derive(Deserialize, Clone, Debug)]
pub struct LightPropertiesData {
    pub default: LightProperties,
    pub overwrites: Vec<LightPropertiesOverwrite>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct BooleanOverwrite {
    pub offset: u16,
    pub value: bool,
}

#[derive(Deserialize, Clone, Debug)]
pub struct StateBooleanData {
    pub default: bool,
    pub overwrites: Vec<BooleanOverwrite>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct StateFluidValue {
    pub fluid: String,
    pub amount: u8,
    pub falling: bool,
}

#[derive(Deserialize, Clone, Debug)]
pub struct StateFluidOverwriteData {
    pub offset: u16,
    pub fluid: String,
    pub amount: u8,
    pub falling: bool,
}

#[derive(Deserialize, Clone, Debug)]
pub struct StateFluidData {
    pub default: StateFluidValue,
    pub overwrites: Vec<StateFluidOverwriteData>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct Block {
    #[expect(
        dead_code,
        reason = "extracted block ids are retained for validation context"
    )]
    pub id: u16,
    pub name: String,
    pub properties: Vec<String>,
    // example bool_true, int_5, enum_Direction_Down
    pub default_properties: Vec<String>,
    pub behavior_properties: BlockConfig,
    pub collision_shapes: ShapeData,
    pub support_shapes: ShapeData,
    pub outline_shapes: ShapeData,
    pub occlusion_shapes: ShapeData,
    pub interaction_shapes: ShapeData,
    pub visual_shapes: ShapeData,
    pub light_properties: LightPropertiesData,
    pub fluid_state: StateFluidData,
    pub randomly_ticking: StateBooleanData,
    pub suffocating: StateBooleanData,
    pub redstone_conductor: StateBooleanData,
}

#[derive(Deserialize, Clone, Debug)]
pub struct BlockAssets {
    pub blocks: Vec<Block>,
}

/// Converts a push reaction string to a `TokenStream` representing the enum variant
fn push_reaction_to_tokens(reaction: &str) -> TokenStream {
    match reaction {
        "PUSH_PULL" => quote! { PushReaction::PushPull },
        "POPPED" => quote! { PushReaction::Popped },
        "IMMOVEABLE" => quote! { PushReaction::Immoveable },
        "IGNORE_ENTITY" => quote! { PushReaction::IgnoreEntity },
        "PUSH" => quote! { PushReaction::Push },
        _ => panic!("Unknown push reaction: {reaction}"),
    }
}

/// Converts an instrument string to a `TokenStream` representing the enum variant
fn instrument_to_tokens(instrument: &str) -> TokenStream {
    match instrument.to_uppercase().as_str() {
        "HARP" => quote! { NoteBlockInstrument::Harp },
        "BASEDRUM" => quote! { NoteBlockInstrument::Basedrum },
        "SNARE" => quote! { NoteBlockInstrument::Snare },
        "HAT" => quote! { NoteBlockInstrument::Hat },
        "BASS" => quote! { NoteBlockInstrument::Bass },
        "FLUTE" => quote! { NoteBlockInstrument::Flute },
        "BELL" => quote! { NoteBlockInstrument::Bell },
        "GUITAR" => quote! { NoteBlockInstrument::Guitar },
        "CHIME" => quote! { NoteBlockInstrument::Chime },
        "XYLOPHONE" => quote! { NoteBlockInstrument::Xylophone },
        "IRON_XYLOPHONE" => {
            quote! { NoteBlockInstrument::IronXylophone }
        }
        "COW_BELL" => quote! { NoteBlockInstrument::CowBell },
        "DIDGERIDOO" => quote! { NoteBlockInstrument::Didgeridoo },
        "BIT" => quote! { NoteBlockInstrument::Bit },
        "BANJO" => quote! { NoteBlockInstrument::Banjo },
        "PLING" => quote! { NoteBlockInstrument::Pling },
        "TRUMPET" => quote! { NoteBlockInstrument::Trumpet },
        "TRUMPET_EXPOSED" => quote! { NoteBlockInstrument::TrumpetExposed },
        "TRUMPET_OXIDIZED" => quote! { NoteBlockInstrument::TrumpetOxidized },
        "TRUMPET_WEATHERED" => quote! { NoteBlockInstrument::TrumpetWeathered },
        "ZOMBIE" => quote! { NoteBlockInstrument::Zombie },
        "SKELETON" => quote! { NoteBlockInstrument::Skeleton },
        "CREEPER" => quote! { NoteBlockInstrument::Creeper },
        "DRAGON" => quote! { NoteBlockInstrument::Dragon },
        "WITHER_SKELETON" => {
            quote! { NoteBlockInstrument::WitherSkeleton }
        }
        "PIGLIN" => quote! { NoteBlockInstrument::Piglin },
        "CUSTOM_HEAD" => quote! { NoteBlockInstrument::CustomHead },
        _ => panic!("Unknown instrument: {instrument}"),
    }
}

fn offset_type_to_tokens(offset_type: &str) -> TokenStream {
    match offset_type {
        "NONE" => quote! { OffsetType::None },
        "XZ" => quote! { OffsetType::Xz },
        "XYZ" => quote! { OffsetType::Xyz },
        _ => panic!("Unknown offset type: {offset_type}"),
    }
}

/// Generates builder method calls for properties that differ from defaults
fn generate_builder_calls(bp: &BlockConfig, default_props: &BlockConfig) -> Vec<TokenStream> {
    let mut builder_calls = Vec::new();

    if bp.has_collision != default_props.has_collision {
        let val = bp.has_collision;
        builder_calls.push(quote! { .has_collision(#val) });
    }
    if bp.can_occlude != default_props.can_occlude {
        let val = bp.can_occlude;
        builder_calls.push(quote! { .can_occlude(#val) });
    }
    if bp.explosion_resistance != default_props.explosion_resistance {
        let val = bp.explosion_resistance;
        builder_calls.push(quote! { .explosion_resistance(#val) });
    }
    if bp.is_randomly_ticking != default_props.is_randomly_ticking {
        let val = bp.is_randomly_ticking;
        builder_calls.push(quote! { .set_is_randomly_ticking(#val) });
    }
    if bp.force_solid_off != default_props.force_solid_off {
        let val = bp.force_solid_off;
        builder_calls.push(quote! { .force_solid_off(#val) });
    }
    if bp.force_solid_on != default_props.force_solid_on {
        let val = bp.force_solid_on;
        builder_calls.push(quote! { .force_solid_on(#val) });
    }
    if bp.push_reaction != default_props.push_reaction {
        let reaction = push_reaction_to_tokens(bp.push_reaction.as_ref());
        builder_calls.push(quote! { .push_reaction(#reaction) });
    }
    if bp.friction != default_props.friction {
        let val = bp.friction;
        builder_calls.push(quote! { .friction(#val) });
    }
    if bp.speed_factor != default_props.speed_factor {
        let val = bp.speed_factor;
        builder_calls.push(quote! { .speed_factor(#val) });
    }
    if bp.jump_factor != default_props.jump_factor {
        let val = bp.jump_factor;
        builder_calls.push(quote! { .jump_factor(#val) });
    }
    if bp.bounce_restitution != default_props.bounce_restitution {
        let val = bp.bounce_restitution;
        builder_calls.push(quote! { .bounce_restitution(#val) });
    }
    if bp.fall_distance_reduction != default_props.fall_distance_reduction {
        let val = bp.fall_distance_reduction;
        builder_calls.push(quote! { .fall_distance_reduction(#val) });
    }
    if bp.dynamic_shape != default_props.dynamic_shape {
        let val = bp.dynamic_shape;
        builder_calls.push(quote! { .dynamic_shape(#val) });
    }
    if bp.offset_type != default_props.offset_type {
        let offset_type = offset_type_to_tokens(bp.offset_type.as_ref());
        builder_calls.push(quote! { .offset_type(#offset_type) });
    }
    if bp.max_horizontal_offset != default_props.max_horizontal_offset {
        let val = bp.max_horizontal_offset;
        builder_calls.push(quote! { .max_horizontal_offset(#val) });
    }
    if bp.max_vertical_offset != default_props.max_vertical_offset {
        let val = bp.max_vertical_offset;
        builder_calls.push(quote! { .max_vertical_offset(#val) });
    }
    if bp.destroy_time != default_props.destroy_time {
        let val = bp.destroy_time;
        builder_calls.push(quote! { .destroy_time(#val) });
    }
    if bp.ignited_by_lava != default_props.ignited_by_lava {
        let val = bp.ignited_by_lava;
        builder_calls.push(quote! { .ignited_by_lava(#val) });
    }
    if bp.liquid != default_props.liquid {
        let val = bp.liquid;
        builder_calls.push(quote! { .liquid(#val) });
    }
    if bp.is_air != default_props.is_air {
        let val = bp.is_air;
        builder_calls.push(quote! { .set_is_air(#val) });
    }
    if bp.requires_correct_tool_for_drops != default_props.requires_correct_tool_for_drops {
        let val = bp.requires_correct_tool_for_drops;
        builder_calls.push(quote! { .requires_correct_tool_for_drops(#val) });
    }
    if bp.instrument != default_props.instrument {
        let instrument = instrument_to_tokens(bp.instrument.as_ref());
        builder_calls.push(quote! { .instrument(#instrument) });
    }
    if bp.replaceable != default_props.replaceable {
        let val = bp.replaceable;
        builder_calls.push(quote! { .replaceable(#val) });
    }
    if let Some(sound_set) = &bp.block_sound_set {
        let sound_set = Ident::new(&sound_set.path.to_shouty_snake_case(), Span::call_site());
        builder_calls.push(quote! {
            .block_sound_set(&crate::vanilla_block_sound_sets::#sound_set)
        });
    }

    builder_calls
}

fn fluid_state_token(fluid: &str, amount: u8, falling: bool) -> TokenStream {
    const FULL_AMOUNT: u8 = 8;

    let fluid = Ident::new(&fluid.to_shouty_snake_case(), Span::call_site());
    match amount {
        0 => quote! { FluidState::EMPTY },
        FULL_AMOUNT if !falling => quote! { FluidState::source(&vanilla_fluids::#fluid) },
        _ => quote! { FluidState::flowing(&vanilla_fluids::#fluid, #amount) },
    }
}

fn generate_loot_table_builder_call(loot_table: Option<&str>) -> TokenStream {
    let Some(key) = loot_table else {
        return quote! {};
    };
    let Some(path) = key.strip_prefix("minecraft:") else {
        panic!("Unsupported block loot table key {key}: expected the minecraft namespace");
    };
    if path.is_empty()
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        panic!("Invalid block loot table key {key}");
    }

    let table_path =
        Path::new("../steel-utils/build_assets/builtin_datapacks/minecraft/loot_table")
            .join(format!("{path}.json"));
    assert!(
        table_path.is_file(),
        "Block loot table {key} does not exist at {}",
        table_path.display()
    );

    quote! {
        .loot_table(Some({
            static LOOT_TABLE: Identifier = Identifier::vanilla_static(#path);
            &LOOT_TABLE
        }))
    }
}

/// Generates the default state initialization for blocks with properties
fn generate_default_state(block: &Block) -> TokenStream {
    if block.properties.is_empty() || block.default_properties.is_empty() {
        return quote! {};
    }

    let property_values = block
        .properties
        .iter()
        .zip(block.default_properties.iter())
        .map(|(prop_name, default_val)| {
            let property_ident =
                Ident::new(&prop_name.to_shouty_snake_case(), Span::call_site());

            // Parse the default value format
            let value_expr = if default_val.starts_with("bool_") {
                // Boolean: "bool_true" or "bool_false"
                let bool_val = default_val == "bool_true";
                quote! {
                    BlockStateProperties::#property_ident.index_of(#bool_val)
                }
            } else if default_val.starts_with("int_") {
                // Integer: "int_5" - convert to internal index (value - min)
                let int_val = default_val
                    .strip_prefix("int_")
                    .unwrap()
                    .parse::<u8>()
                    .unwrap();
                quote! { BlockStateProperties::#property_ident.get_internal_index_const(&#int_val) }
            } else if default_val.starts_with("enum_") {
                // Enum: "enum_Direction_Down" -> Direction::Down
                let enum_part = default_val.strip_prefix("enum_").unwrap();
                let parts: Vec<&str> = enum_part.split('_').collect();

                if parts.len() >= 2 {
                    // First part is enum type, rest is variant name
                    let enum_type = parts[0];
                    let variant_name = parts[1..].join("_");

                    let enum_type_ident = Ident::new(enum_type, Span::call_site());
                    let variant_ident =
                        Ident::new(&variant_name.to_upper_camel_case(), Span::call_site());

                    quote! { BlockStateProperties::#property_ident.get_internal_index_const(&properties::#enum_type_ident::#variant_ident) }
                } else {
                    // Fallback if format is unexpected
                    quote! { 0 }
                }
            } else {
                // Unknown format, default to 0
                quote! { 0 }
            };

            quote! {
                BlockStateProperties::#property_ident => #value_expr
            }
        })
        .collect::<Vec<_>>();

    quote! {
        .with_default_state(offset!(
            #(#property_values),*
        ))
    }
}

/// `VoxelShape` pool that deduplicates boxes and shape combinations.
/// Maps block-local box index combinations to a `ShapeId`.
struct VoxelShapePool {
    // Maps the bits of a box's coordinates to its index in `box_list`.
    boxes: FxHashMap<[u64; 6], u16>,
    // Ordered list of boxes for generation
    box_list: Vec<BlockBox>,
    // Maps sorted block-local box indices to ShapeId.
    shapes: FxHashMap<Vec<u16>, u16>,
    // Ordered list of shapes for generation
    shape_list: Vec<Vec<u16>>,
}

impl VoxelShapePool {
    fn new() -> Self {
        let mut pool = Self {
            boxes: FxHashMap::default(),
            box_list: Vec::new(),
            shapes: FxHashMap::default(),
            shape_list: Vec::new(),
        };
        // Reserve ID 0 for empty shape, ID 1 for full block
        pool.get_or_insert(vec![]); // EMPTY = 0
        pool.get_or_insert(vec![u16::MAX]); // FULL_BLOCK = 1 (special marker)
        pool
    }

    fn box_indices(&mut self, boxes: &[BlockBox]) -> Vec<u16> {
        boxes
            .iter()
            .map(|block_box| {
                *self
                    .boxes
                    .entry(block_box.map(f64::to_bits))
                    .or_insert_with(|| {
                        let index = self.box_list.len() as u16;
                        self.box_list.push(*block_box);
                        index
                    })
            })
            .collect()
    }

    fn get_or_insert(&mut self, aabb_indices: Vec<u16>) -> u16 {
        if let Some(&id) = self.shapes.get(&aabb_indices) {
            return id;
        }
        let id = self.shape_list.len() as u16;
        self.shapes.insert(aabb_indices.clone(), id);
        self.shape_list.push(aabb_indices);
        id
    }
}

/// Represents a unique shape function signature (default + match arms).
/// Used to deduplicate identical shape functions across blocks.
#[derive(Clone, PartialEq, Eq, Hash)]
struct ShapeFunctionSignature {
    default_id: u16,
    // Sorted arms: Vec of (sorted offsets, shape_id)
    arms: Vec<(Vec<u16>, u16)>,
}

/// Pool for deduplicating shape functions.
struct ShapeFunctionPool {
    // Maps function signature to function ID
    functions: FxHashMap<ShapeFunctionSignature, u16>,
    // Ordered list of function signatures for generation
    function_list: Vec<ShapeFunctionSignature>,
}

impl ShapeFunctionPool {
    fn new() -> Self {
        Self {
            functions: FxHashMap::default(),
            function_list: Vec::new(),
        }
    }

    fn get_or_insert(&mut self, sig: ShapeFunctionSignature) -> u16 {
        if let Some(&id) = self.functions.get(&sig) {
            return id;
        }
        let id = self.function_list.len() as u16;
        self.functions.insert(sig.clone(), id);
        self.function_list.push(sig);
        id
    }
}

/// Represents a unique light property function signature.
#[derive(Clone, PartialEq, Eq, Hash)]
struct LightFunctionSignature {
    default: LightProperties,
    arms: Vec<(Vec<u16>, LightProperties)>,
}

/// Pool for deduplicating light property functions.
struct LightFunctionPool {
    functions: FxHashMap<LightFunctionSignature, u16>,
    function_list: Vec<LightFunctionSignature>,
}

impl LightFunctionPool {
    fn new() -> Self {
        Self {
            functions: FxHashMap::default(),
            function_list: Vec::new(),
        }
    }

    fn get_or_insert(&mut self, sig: LightFunctionSignature) -> u16 {
        if let Some(&id) = self.functions.get(&sig) {
            return id;
        }
        let id = self.function_list.len() as u16;
        self.functions.insert(sig.clone(), id);
        self.function_list.push(sig);
        id
    }
}

/// Generates a match arm for shape overwrites.
/// Groups offsets with the same shape ID together.
fn generate_shape_match(
    shape_data: &ShapeData,
    voxel_pool: &mut VoxelShapePool,
) -> (u16, Vec<(Vec<u16>, u16)>) {
    // Get default shape ID
    let default_indices = voxel_pool.box_indices(&shape_data.default);
    let default_id = voxel_pool.get_or_insert(default_indices);

    // Group overwrites by their shape (to combine offsets with | patterns)
    let mut shape_to_offsets: FxHashMap<Vec<u16>, Vec<u16>> = FxHashMap::default();
    for overwrite in &shape_data.overwrites {
        shape_to_offsets
            .entry(voxel_pool.box_indices(&overwrite.shapes))
            .or_default()
            .push(overwrite.offset);
    }

    // Convert to (offsets, shape_id) pairs
    let mut arms: Vec<(Vec<u16>, u16)> = shape_to_offsets
        .into_iter()
        .map(|(shapes, mut offsets)| {
            offsets.sort_unstable();
            let shape_id = voxel_pool.get_or_insert(shapes);
            (offsets, shape_id)
        })
        .collect();

    // Sort by first offset for consistent output
    arms.sort_by_key(|(offsets, _)| offsets.first().copied().unwrap_or(0));

    (default_id, arms)
}

fn light_properties_to_tokens(properties: &LightProperties) -> TokenStream {
    let light_emission = properties.light_emission;
    let light_dampening = properties.light_dampening;
    let use_shape_for_light_occlusion = properties.use_shape_for_light_occlusion;
    quote! {
        BlockLightProperties {
            light_emission: #light_emission,
            light_dampening: #light_dampening,
            use_shape_for_light_occlusion: #use_shape_for_light_occlusion,
        }
    }
}

fn generate_light_match(light_data: &LightPropertiesData) -> LightFunctionSignature {
    let mut properties_to_offsets: FxHashMap<LightProperties, Vec<u16>> = FxHashMap::default();
    for overwrite in &light_data.overwrites {
        properties_to_offsets
            .entry(LightProperties {
                light_emission: overwrite.light_emission,
                light_dampening: overwrite.light_dampening,
                use_shape_for_light_occlusion: overwrite.use_shape_for_light_occlusion,
            })
            .or_default()
            .push(overwrite.offset);
    }

    let mut arms: Vec<(Vec<u16>, LightProperties)> = properties_to_offsets
        .into_iter()
        .map(|(properties, mut offsets)| {
            offsets.sort_unstable();
            (offsets, properties)
        })
        .collect();

    arms.sort_by_key(|(offsets, _)| offsets.first().copied().unwrap_or(0));

    LightFunctionSignature {
        default: light_data.default.clone(),
        arms,
    }
}

pub(crate) fn build() -> TokenStream {
    println!("cargo:rerun-if-changed=build_assets/blocks.json");
    let block_assets: BlockAssets =
        serde_json::from_str(&fs::read_to_string("build_assets/blocks.json").unwrap()).unwrap();
    let mut block_spawn_rules = super::block_spawn_rules::BlockSpawnRules::read();
    println!("cargo:rerun-if-changed=build_assets/block_map_colors.json");
    let map_colors: std::collections::BTreeMap<String, Vec<String>> =
        serde_json::from_str(&fs::read_to_string("build_assets/block_map_colors.json").unwrap())
            .unwrap();

    // Create default properties for comparison
    let default_props = BlockConfig::new();

    // VoxelShape pool for deduplication
    let mut voxel_pool = VoxelShapePool::new();

    // Shape function pool for deduplication
    let mut shape_fn_pool = ShapeFunctionPool::new();

    // Light property function pool for deduplication
    let mut light_fn_pool = LightFunctionPool::new();

    // Collect per-block shape function IDs
    struct BlockShapeInfo {
        name: String,
        collision_fn_id: u16,
        support_fn_id: u16,
        outline_fn_id: u16,
        occlusion_fn_id: u16,
        interaction_fn_id: u16,
        visual_fn_id: u16,
        light_fn_id: u16,
        collision_uses_offset: bool,
        support_uses_offset: bool,
        outline_uses_offset: bool,
        occlusion_uses_offset: bool,
        interaction_uses_offset: bool,
        visual_uses_offset: bool,
    }
    let mut block_shape_infos: Vec<BlockShapeInfo> = Vec::new();

    // First pass: collect shape data for all blocks and deduplicate functions
    for block in &block_assets.blocks {
        let (collision_default, collision_arms) =
            generate_shape_match(&block.collision_shapes, &mut voxel_pool);
        let (support_default, support_arms) =
            generate_shape_match(&block.support_shapes, &mut voxel_pool);
        let (outline_default, outline_arms) =
            generate_shape_match(&block.outline_shapes, &mut voxel_pool);
        let (occlusion_default, occlusion_arms) =
            generate_shape_match(&block.occlusion_shapes, &mut voxel_pool);
        let (interaction_default, interaction_arms) =
            generate_shape_match(&block.interaction_shapes, &mut voxel_pool);
        let (visual_default, visual_arms) =
            generate_shape_match(&block.visual_shapes, &mut voxel_pool);

        // Create signatures and get/insert into pool
        let collision_sig = ShapeFunctionSignature {
            default_id: collision_default,
            arms: collision_arms,
        };
        let support_sig = ShapeFunctionSignature {
            default_id: support_default,
            arms: support_arms,
        };
        let outline_sig = ShapeFunctionSignature {
            default_id: outline_default,
            arms: outline_arms,
        };
        let occlusion_sig = ShapeFunctionSignature {
            default_id: occlusion_default,
            arms: occlusion_arms,
        };
        let interaction_sig = ShapeFunctionSignature {
            default_id: interaction_default,
            arms: interaction_arms,
        };
        let visual_sig = ShapeFunctionSignature {
            default_id: visual_default,
            arms: visual_arms,
        };

        let collision_fn_id = shape_fn_pool.get_or_insert(collision_sig);
        let support_fn_id = shape_fn_pool.get_or_insert(support_sig);
        let outline_fn_id = shape_fn_pool.get_or_insert(outline_sig);
        let occlusion_fn_id = shape_fn_pool.get_or_insert(occlusion_sig);
        let interaction_fn_id = shape_fn_pool.get_or_insert(interaction_sig);
        let visual_fn_id = shape_fn_pool.get_or_insert(visual_sig);
        let light_fn_id =
            light_fn_pool.get_or_insert(generate_light_match(&block.light_properties));

        block_shape_infos.push(BlockShapeInfo {
            name: block.name.clone(),
            collision_fn_id,
            support_fn_id,
            outline_fn_id,
            occlusion_fn_id,
            interaction_fn_id,
            visual_fn_id,
            light_fn_id,
            collision_uses_offset: block.collision_shapes.uses_offset,
            support_uses_offset: block.support_shapes.uses_offset,
            outline_uses_offset: block.outline_shapes.uses_offset,
            occlusion_uses_offset: block.occlusion_shapes.uses_offset,
            interaction_uses_offset: block.interaction_shapes.uses_offset,
            visual_uses_offset: block.visual_shapes.uses_offset,
        });
    }

    // Generate block-local box constants.
    let aabb_consts: Vec<TokenStream> = voxel_pool
        .box_list
        .iter()
        .enumerate()
        .map(|(i, &[min_x, min_y, min_z, max_x, max_y, max_z])| {
            let name = Ident::new(&format!("BOX_{i}"), Span::call_site());
            quote! {
                const #name: BlockLocalAabb =
                    BlockLocalAabb::new(#min_x, #min_y, #min_z, #max_x, #max_y, #max_z);
            }
        })
        .collect();

    // Generate VoxelShape constants (deduplicated)
    let voxel_shape_consts: Vec<TokenStream> = voxel_pool
        .shape_list
        .iter()
        .enumerate()
        .map(|(id, aabb_indices)| {
            let name = Ident::new(&format!("VSHAPE_{id}"), Span::call_site());
            if aabb_indices.is_empty() {
                quote! {
                    const #name: VoxelShape = VoxelShape::EMPTY;
                }
            } else if aabb_indices.len() == 1 && aabb_indices[0] == u16::MAX {
                quote! {
                    const #name: VoxelShape = VoxelShape::FULL_BLOCK;
                }
            } else {
                let aabb_refs: Vec<TokenStream> = aabb_indices
                    .iter()
                    .map(|&idx| {
                        let aabb_name = Ident::new(&format!("BOX_{idx}"), Span::call_site());
                        quote! { #aabb_name }
                    })
                    .collect();
                quote! {
                    const #name: VoxelShape = VoxelShape::from_boxes(&[#(#aabb_refs),*]);
                }
            }
        })
        .collect();

    // Generate deduplicated shape functions
    let mut shape_fns = TokenStream::new();

    for (fn_id, sig) in shape_fn_pool.function_list.iter().enumerate() {
        let fn_name = Ident::new(&format!("shape_fn_{fn_id}"), Span::call_site());
        let default_shape = Ident::new(&format!("VSHAPE_{}", sig.default_id), Span::call_site());

        if sig.arms.is_empty() {
            shape_fns.extend(quote! {
                #[inline]
                const fn #fn_name(_offset: u16) -> VoxelShape {
                    #default_shape
                }
            });
        } else {
            let arms: Vec<TokenStream> = sig
                .arms
                .iter()
                .map(|(offsets, shape_id)| {
                    let shape_name = Ident::new(&format!("VSHAPE_{shape_id}"), Span::call_site());
                    let patterns: Vec<TokenStream> = offsets
                        .iter()
                        .map(|&o| {
                            quote! { #o }
                        })
                        .collect();
                    quote! {
                        #(#patterns)|* => #shape_name,
                    }
                })
                .collect();

            shape_fns.extend(quote! {
                #[inline]
                fn #fn_name(offset: u16) -> VoxelShape {
                    match offset {
                        #(#arms)*
                        _ => #default_shape,
                    }
                }
            });
        }
    }

    // Generate callbacks only for state-dependent light properties.
    let mut light_fns = TokenStream::new();

    for (fn_id, sig) in light_fn_pool.function_list.iter().enumerate() {
        if sig.arms.is_empty() {
            continue;
        }

        let fn_name = Ident::new(&format!("light_fn_{fn_id}"), Span::call_site());
        let default_properties = light_properties_to_tokens(&sig.default);

        let arms: Vec<TokenStream> = sig
            .arms
            .iter()
            .map(|(offsets, properties)| {
                let properties = light_properties_to_tokens(properties);
                let patterns: Vec<TokenStream> = offsets.iter().map(|&o| quote! { #o }).collect();

                quote! { #(#patterns)|* => #properties, }
            })
            .collect();

        light_fns.extend(quote! {
            #[inline]
            fn #fn_name(offset: u16) -> BlockLightProperties {
                match offset {
                    #(#arms)*
                    _ => #default_properties,
                }
            }
        });
    }

    let property_names: BTreeSet<_> = block_assets
        .blocks
        .iter()
        .flat_map(|block| &block.properties)
        .collect();
    // Blocks sharing a vanilla property must reference the same definition for identity checks.
    let property_references = property_names.iter().map(|name| {
        let name = Ident::new(&name.to_shouty_snake_case(), Span::call_site());
        quote! { pub(super) static #name: &dyn Property = &BlockStateProperties::#name; }
    });

    // Generate block constants with shape functions
    let mut stream = TokenStream::new();

    for (block, info) in block_assets.blocks.iter().zip(block_shape_infos.iter()) {
        let block_name = Ident::new(&block.name.to_shouty_snake_case(), Span::call_site());
        let block_name_str = block.name.clone();
        let spawn_data = block_spawn_rules.take_tokens(&block.name);
        let properties = block
            .properties
            .iter()
            .map(|p| {
                let property_name = Ident::new(&p.to_shouty_snake_case(), Span::call_site());
                quote! {
                    block_properties::#property_name
                }
            })
            .collect::<Vec<_>>();

        // Generate builder method calls for properties that differ from defaults
        let builder_calls = generate_builder_calls(&block.behavior_properties, &default_props);
        let loot_table_builder_call =
            generate_loot_table_builder_call(block.behavior_properties.loot_table.as_deref());

        // Generate default state if block has properties
        let default_state = generate_default_state(block);
        let colors = map_colors
            .get(&format!("minecraft:{}", block.name))
            .unwrap_or_else(|| panic!("Missing map colors for {}", block.name));
        assert!(!colors.is_empty(), "Empty map colors for {}", block.name);
        let default_color = Ident::new(&colors[0], Span::call_site());
        let color_overrides = colors
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, color)| **color != colors[0])
            .map(|(offset, color)| {
                let offset = u16::try_from(offset).expect("block state offset fits u16");
                let color = Ident::new(color, Span::call_site());
                quote! { #offset => crate::vanilla_map_colors::#color, }
            })
            .collect::<Vec<_>>();

        let suffocating_default = block.suffocating.default;
        let suffocating_overwrites = block
            .suffocating
            .overwrites
            .iter()
            .map(|overwrite| {
                let offset = overwrite.offset;
                let value = overwrite.value;
                quote! { StateBooleanOverwrite::new(#offset, #value) }
            })
            .collect::<Vec<_>>();
        let redstone_conductor_default = block.redstone_conductor.default;
        let redstone_conductor_overwrites = block
            .redstone_conductor
            .overwrites
            .iter()
            .map(|overwrite| {
                let offset = overwrite.offset;
                let value = overwrite.value;
                quote! { StateBooleanOverwrite::new(#offset, #value) }
            })
            .collect::<Vec<_>>();
        let randomly_ticking_default = block.randomly_ticking.default;
        let randomly_ticking_overwrites = block
            .randomly_ticking
            .overwrites
            .iter()
            .map(|overwrite| {
                let offset = overwrite.offset;
                let value = overwrite.value;
                quote! { StateBooleanOverwrite::new(#offset, #value) }
            })
            .collect::<Vec<_>>();
        let default_fluid = &block.fluid_state.default;
        let default_fluid_state = fluid_state_token(
            &default_fluid.fluid,
            default_fluid.amount,
            default_fluid.falling,
        );
        let fluid_overwrites = block
            .fluid_state
            .overwrites
            .iter()
            .map(|overwrite| {
                let offset = overwrite.offset;
                let fluid_state =
                    fluid_state_token(&overwrite.fluid, overwrite.amount, overwrite.falling);
                quote! { StateFluidOverwrite::new(#offset, #fluid_state) }
            })
            .collect::<Vec<_>>();

        // Shape function references (now using deduplicated function IDs)
        let collision_fn = Ident::new(
            &format!("shape_fn_{}", info.collision_fn_id),
            Span::call_site(),
        );
        let support_fn = Ident::new(
            &format!("shape_fn_{}", info.support_fn_id),
            Span::call_site(),
        );
        let outline_fn = Ident::new(
            &format!("shape_fn_{}", info.outline_fn_id),
            Span::call_site(),
        );
        let occlusion_fn = Ident::new(
            &format!("shape_fn_{}", info.occlusion_fn_id),
            Span::call_site(),
        );
        let interaction_fn = Ident::new(
            &format!("shape_fn_{}", info.interaction_fn_id),
            Span::call_site(),
        );
        let visual_fn = Ident::new(
            &format!("shape_fn_{}", info.visual_fn_id),
            Span::call_site(),
        );
        let light_fn = Ident::new(&format!("light_fn_{}", info.light_fn_id), Span::call_site());

        let light_properties_builder = if block.light_properties.overwrites.is_empty() {
            let properties = light_properties_to_tokens(&block.light_properties.default);

            quote! { .with_constant_light_properties(#properties) }
        } else {
            quote! { .with_light_properties(#light_fn) }
        };

        let shape_offsets = if info.collision_uses_offset
            || info.support_uses_offset
            || info.outline_uses_offset
            || info.occlusion_uses_offset
            || info.interaction_uses_offset
            || info.visual_uses_offset
        {
            let collision = info.collision_uses_offset;
            let support = info.support_uses_offset;
            let outline = info.outline_uses_offset;
            let occlusion = info.occlusion_uses_offset;
            let interaction = info.interaction_uses_offset;
            let visual = info.visual_uses_offset;
            quote! {
                .with_shape_offsets(ShapeOffsetFlags::new(
                    #collision,
                    #support,
                    #outline,
                    #occlusion,
                    #interaction,
                    #visual,
                ))
            }
        } else {
            quote! {}
        };

        stream.extend(quote! {
            pub static #block_name: Block = Block::new(
                Identifier::vanilla_static(#block_name_str),
                BlockConfig::new()#(#builder_calls)* #loot_table_builder_call,
                &[
                    #(#properties),*
                ],
            )
            .with_map_color(|offset| match offset {
                #(#color_overrides)*
                _ => crate::vanilla_map_colors::#default_color,
            })
            #light_properties_builder
            .with_shapes(
                #collision_fn,
                #support_fn,
                #outline_fn,
                #occlusion_fn,
                #interaction_fn,
                #visual_fn,
            ).with_suffocating(
                StateBooleanData::new(
                    #suffocating_default,
                    &[#(#suffocating_overwrites),*],
                ),
            ).with_redstone_conductor(
                StateBooleanData::new(
                    #redstone_conductor_default,
                    &[#(#redstone_conductor_overwrites),*],
                ),
            ).with_fluid_state(
                StateFluidData::new(
                    #default_fluid_state,
                    &[#(#fluid_overwrites),*],
                ),
            ).with_randomly_ticking(
                StateBooleanData::new(
                    #randomly_ticking_default,
                    &[#(#randomly_ticking_overwrites),*],
                ),
            ) #shape_offsets #default_state #spawn_data;
        });
    }

    block_spawn_rules.assert_consumed();
    let mut register_stream = TokenStream::new();

    for block in &block_assets.blocks {
        let block_name = Ident::new(&block.name.to_shouty_snake_case(), Span::call_site());

        register_stream.extend(quote! {
            registry.register(&#block_name);
        });
    }

    quote! {
        use crate::{
            blocks::{
                behavior::{BlockConfig, OffsetType, PushReaction},
                shapes::ShapeOffsetFlags,
                Block, BlockLightProperties, BlockRegistry, BlockSpawnRule, StateBooleanData,
                StateBooleanOverwrite, StateFluidData, StateFluidOverwrite, offset,
            },
            blocks::properties::{self, BlockStateProperties, NoteBlockInstrument},
            blocks::shapes::VoxelShape,
            fluid::FluidState,
            vanilla_entities, vanilla_fluids,
        };
        use steel_utils::{BlockLocalAabb, Identifier};

        mod block_properties {
            use crate::blocks::properties::{BlockStateProperties, Property};

            #(#property_references)*
        }

        // Block-local collision primitives.
        #(#aabb_consts)*

        // Deduplicated VoxelShapes
        #(#voxel_shape_consts)*

        // Deduplicated shape functions
        #shape_fns

        // Deduplicated varying light property callbacks.
        #light_fns

        // Block constants
        #stream

        pub fn register_blocks(registry: &mut BlockRegistry) {
            #register_stream
        }
    }
}
