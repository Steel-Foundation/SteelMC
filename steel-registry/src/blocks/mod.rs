#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        reason = "block registry tests assert required vanilla properties are present"
    )
)]

pub mod behavior;
pub mod block_state_ext;
pub mod properties;
pub mod shapes;

use std::{slice, sync::OnceLock};

use glam::DVec3;
use rustc_hash::FxHashMap;

use steel_utils::{BlockPos, BlockStateId, Direction, DowncastType, DowncastTypeKey};

use crate::blocks::behavior::BlockConfig;
use crate::blocks::properties::Property;
use crate::blocks::shapes::ShapeChannel;
use crate::entity_type::EntityTypeRef;
use crate::fluid::{FluidRef, FluidState};
use crate::{RegistryExt, RegistryTags, TagQuery, TaggedRegistryExt};

/// Function type for shape lookups. Takes a state offset and returns the shape.
pub type ShapeFn = fn(u16) -> shapes::VoxelShape;
/// Function type for light-property lookups. Takes a state offset and returns extracted vanilla properties.
pub type LightPropertiesFn = fn(u16) -> BlockLightProperties;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockLightProperties {
    pub light_emission: u8,
    pub light_dampening: u8,
    pub use_shape_for_light_occlusion: bool,
}

impl BlockLightProperties {
    pub const OPAQUE_FULL_BLOCK: Self = Self {
        light_emission: 0,
        light_dampening: 15,
        use_shape_for_light_occlusion: false,
    };
}

/// Explicit per-block light data. Callbacks run on every valid lookup.
#[derive(Debug, Clone, Copy)]
pub enum LightPropertiesProvider {
    Constant(BlockLightProperties),
    Callback(LightPropertiesFn),
}

#[derive(Debug, Clone, Copy)]
pub struct StateBooleanOverwrite {
    pub offset: u16,
    pub value: bool,
}

impl StateBooleanOverwrite {
    #[must_use]
    pub const fn new(offset: u16, value: bool) -> Self {
        Self { offset, value }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StateBooleanData {
    pub default: bool,
    pub overwrites: &'static [StateBooleanOverwrite],
}

impl StateBooleanData {
    pub const TRUE: Self = Self::new(true, &[]);
    pub const FALSE: Self = Self::new(false, &[]);

    #[must_use]
    pub const fn new(default: bool, overwrites: &'static [StateBooleanOverwrite]) -> Self {
        Self {
            default,
            overwrites,
        }
    }

    #[must_use]
    pub fn value(self, offset: u16) -> bool {
        self.overwrites
            .iter()
            .find(|overwrite| overwrite.offset == offset)
            .map_or(self.default, |overwrite| overwrite.value)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StateFluidOverwrite {
    pub offset: u16,
    pub value: FluidState,
}

impl StateFluidOverwrite {
    #[must_use]
    pub const fn new(offset: u16, value: FluidState) -> Self {
        Self { offset, value }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StateFluidData {
    pub default: FluidState,
    pub overwrites: &'static [StateFluidOverwrite],
}

impl StateFluidData {
    pub const EMPTY: Self = Self::new(FluidState::EMPTY, &[]);

    #[must_use]
    pub const fn new(default: FluidState, overwrites: &'static [StateFluidOverwrite]) -> Self {
        Self {
            default,
            overwrites,
        }
    }

    #[must_use]
    pub fn value(self, offset: u16) -> FluidState {
        self.overwrites
            .iter()
            .find(|overwrite| overwrite.offset == offset)
            .map_or(self.default, |overwrite| overwrite.value)
    }
}

/// Immutable ticking metadata flattened by global block-state ID during registration.
///
/// The fields are packed instead of embedding `FluidState` plus separate booleans, while
/// retaining direct `FluidRef` access on the random-tick hot path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockStateTickingMetadata {
    fluid: FluidRef,
    amount: u8,
    flags: u8,
}

impl BlockStateTickingMetadata {
    const SOURCE: u8 = 1 << 0;
    const RANDOMLY_TICKING_BLOCK: u8 = 1 << 1;
    const RANDOMLY_TICKING_FLUID: u8 = 1 << 2;
    const IS_AIR: u8 = 1 << 3;
    const HAS_FLUID: u8 = 1 << 4;

    #[must_use]
    pub const fn new(fluid_state: FluidState, randomly_ticking_block: bool, is_air: bool) -> Self {
        let mut flags = 0;
        if fluid_state.is_source() {
            flags |= Self::SOURCE;
        }
        if randomly_ticking_block {
            flags |= Self::RANDOMLY_TICKING_BLOCK;
        }
        if fluid_state.fluid_id.is_randomly_ticking {
            flags |= Self::RANDOMLY_TICKING_FLUID;
        }
        if is_air {
            flags |= Self::IS_AIR;
        }
        if !fluid_state.is_empty() {
            flags |= Self::HAS_FLUID;
        }
        Self {
            fluid: fluid_state.fluid_id,
            amount: fluid_state.amount,
            flags,
        }
    }

    #[must_use]
    pub const fn fluid_state(self) -> FluidState {
        FluidState::new(self.fluid, self.amount, self.flags & Self::SOURCE != 0)
    }

    #[must_use]
    pub const fn randomly_ticking_block(self) -> bool {
        self.flags & Self::RANDOMLY_TICKING_BLOCK != 0
    }

    #[must_use]
    pub const fn randomly_ticking_fluid(self) -> bool {
        self.flags & Self::RANDOMLY_TICKING_FLUID != 0
    }

    #[must_use]
    pub const fn is_air(self) -> bool {
        self.flags & Self::IS_AIR != 0
    }

    #[must_use]
    pub const fn has_fluid(self) -> bool {
        self.flags & Self::HAS_FLUID != 0
    }
}

/// the extracted typedependent part of the block spawn predicate
#[derive(Debug, Clone, Copy)]
pub enum BlockSpawnRule {
    /// evaluate the default predicate for the block state and lvl
    Default,
    /// the block always accepts the spawn surface check
    Always,
    /// only these entity types can use the block as a spawn surface
    Allowed(&'static [EntityTypeRef]),
}

pub struct Block {
    pub key: Identifier,
    pub config: BlockConfig,
    pub properties: &'static [&'static dyn Property],
    pub default_state_offset: u16,
    /// Vanilla `BlockState.isSuffocating` values indexed by block-local state offset.
    pub suffocating: StateBooleanData,
    /// Vanilla `BlockState.isRedstoneConductor` values indexed by block-local state offset.
    pub redstone_conductor: StateBooleanData,
    /// Vanilla `BlockState.getFluidState` values indexed by block-local state offset.
    pub fluid_state: StateFluidData,
    /// Vanilla `BlockState.isRandomlyTicking` values indexed by block-local state offset.
    pub randomly_ticking: StateBooleanData,
    /// Extracted vanilla light properties indexed by block-local state offset.
    pub light_properties: LightPropertiesProvider,
    /// Cached per-state map colors; plugins can supply their own state function.
    pub map_color: fn(u16) -> crate::map_color::MapColor,
    /// Function to get collision shape for a state offset
    pub collision_shape: ShapeFn,
    /// Function to get block support shape for a state offset
    pub support_shape: ShapeFn,
    /// Function to get outline shape for a state offset
    pub outline_shape: ShapeFn,
    /// Function to get occlusion shape for a state offset
    pub occlusion_shape: ShapeFn,
    /// Function to get interaction shape for a state offset
    pub interaction_shape: ShapeFn,
    /// Function to get visual shape for a state offset
    pub visual_shape: ShapeFn,
    /// Shape channels whose extracted boxes are normalized and need positional offset.
    pub shape_offsets: shapes::ShapeOffsetFlags,
    /// entitytype restrictions for this block spawn surface.
    pub spawn_rule: BlockSpawnRule,
    /// whether this block advertises a redstone signal during chunk gen
    pub spawn_signal_source: bool,
    /// land pathfindability overrides for the spawn height adjustment
    pub spawn_land_pathfinding: Option<StateBooleanData>,
    /// Cached registry ID, set during registration for O(1) lookup on hot paths.
    pub id: OnceLock<usize>,
}

impl std::fmt::Debug for Block {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Block")
            .field("key", &self.key)
            .field("config", &self.config)
            .field("properties", &self.properties)
            .field("default_state_offset", &self.default_state_offset)
            .finish_non_exhaustive()
    }
}

/// Default shape function that returns a full block.
const fn full_block_shape(_offset: u16) -> shapes::VoxelShape {
    shapes::VoxelShape::FULL_BLOCK
}

/// Default interaction shape function that returns an empty shape.
const fn empty_shape(_offset: u16) -> shapes::VoxelShape {
    shapes::VoxelShape::EMPTY
}

impl Block {
    pub const fn new(
        key: Identifier,
        config: BlockConfig,
        properties: &'static [&'static dyn Property],
    ) -> Self {
        let randomly_ticking = StateBooleanData::new(config.is_randomly_ticking, &[]);
        Self {
            key,
            config,
            properties,
            default_state_offset: 0,
            suffocating: StateBooleanData::TRUE,
            redstone_conductor: StateBooleanData::TRUE,
            fluid_state: StateFluidData::EMPTY,
            randomly_ticking,
            light_properties: LightPropertiesProvider::Constant(
                BlockLightProperties::OPAQUE_FULL_BLOCK,
            ),
            map_color: |_| crate::vanilla_map_colors::NONE,
            collision_shape: full_block_shape,
            support_shape: full_block_shape,
            outline_shape: full_block_shape,
            occlusion_shape: full_block_shape,
            interaction_shape: empty_shape,
            visual_shape: full_block_shape,
            shape_offsets: shapes::ShapeOffsetFlags::NONE,
            spawn_rule: BlockSpawnRule::Default,
            spawn_signal_source: false,
            spawn_land_pathfinding: None,
            id: OnceLock::new(),
        }
    }

    /// sets the extracted predicates needed during mob placement
    pub const fn with_spawn_data(
        mut self,
        rule: BlockSpawnRule,
        signal_source: bool,
        land_pathfinding: Option<StateBooleanData>,
    ) -> Self {
        self.spawn_rule = rule;
        self.spawn_signal_source = signal_source;
        self.spawn_land_pathfinding = land_pathfinding;
        self
    }

    /// Sets the shape functions for this block.
    pub const fn with_shapes(
        mut self,
        collision: ShapeFn,
        support: ShapeFn,
        outline: ShapeFn,
        occlusion: ShapeFn,
        interaction: ShapeFn,
        visual: ShapeFn,
    ) -> Self {
        self.collision_shape = collision;
        self.support_shape = support;
        self.outline_shape = outline;
        self.occlusion_shape = occlusion;
        self.interaction_shape = interaction;
        self.visual_shape = visual;
        self
    }

    /// Sets the extracted vanilla `BlockState.isSuffocating` values for this block.
    pub const fn with_suffocating(mut self, suffocating: StateBooleanData) -> Self {
        self.suffocating = suffocating;
        self
    }

    /// Sets the extracted per-state redstone-conductor predicate.
    pub const fn with_redstone_conductor(mut self, redstone_conductor: StateBooleanData) -> Self {
        self.redstone_conductor = redstone_conductor;
        self
    }

    /// Sets the extracted per-state fluid values.
    pub const fn with_fluid_state(mut self, fluid_state: StateFluidData) -> Self {
        self.fluid_state = fluid_state;
        self
    }

    /// Sets the extracted per-state random-tick predicate.
    pub const fn with_randomly_ticking(mut self, randomly_ticking: StateBooleanData) -> Self {
        self.randomly_ticking = randomly_ticking;
        self
    }

    /// Sets a light callback that is invoked once for every valid lookup.
    pub const fn with_light_properties(mut self, light_properties: LightPropertiesFn) -> Self {
        self.light_properties = LightPropertiesProvider::Callback(light_properties);
        self
    }

    /// Sets light properties that are identical at every block-local state offset.
    pub const fn with_constant_light_properties(
        mut self,
        light_properties: BlockLightProperties,
    ) -> Self {
        self.light_properties = LightPropertiesProvider::Constant(light_properties);
        self
    }

    /// Sets the cached map-color function for this block's state offsets.
    pub const fn with_map_color(
        mut self,
        map_color: fn(u16) -> crate::map_color::MapColor,
    ) -> Self {
        self.map_color = map_color;
        self
    }

    /// Sets which shape channels use the block state's positional offset.
    pub const fn with_shape_offsets(mut self, offsets: shapes::ShapeOffsetFlags) -> Self {
        self.shape_offsets = offsets;
        self
    }

    /// Gets the collision shape for a given state offset.
    #[inline]
    pub fn get_collision_shape(&self, offset: u16) -> shapes::VoxelShape {
        (self.collision_shape)(offset)
    }

    /// Gets the block support shape for a given state offset.
    #[inline]
    pub fn get_support_shape(&self, offset: u16) -> shapes::VoxelShape {
        (self.support_shape)(offset)
    }

    /// Gets the outline shape for a given state offset.
    #[inline]
    pub fn get_outline_shape(&self, offset: u16) -> shapes::VoxelShape {
        (self.outline_shape)(offset)
    }

    /// Gets the occlusion shape for a given state offset.
    #[inline]
    pub fn get_occlusion_shape(&self, offset: u16) -> shapes::VoxelShape {
        (self.occlusion_shape)(offset)
    }

    /// Gets the interaction shape for a given state offset.
    #[inline]
    pub fn get_interaction_shape(&self, offset: u16) -> shapes::VoxelShape {
        (self.interaction_shape)(offset)
    }

    /// Gets the visual shape for a given state offset.
    #[inline]
    pub fn get_visual_shape(&self, offset: u16) -> shapes::VoxelShape {
        (self.visual_shape)(offset)
    }

    #[inline]
    pub fn get_light_properties(&self, offset: u16) -> BlockLightProperties {
        match self.light_properties {
            LightPropertiesProvider::Constant(properties) => properties,
            LightPropertiesProvider::Callback(callback) => callback(offset),
        }
    }

    #[must_use]
    pub fn get_ticking_metadata(&self, offset: u16) -> BlockStateTickingMetadata {
        BlockStateTickingMetadata::new(
            self.fluid_state.value(offset),
            self.randomly_ticking.value(offset),
            self.config.is_air,
        )
    }

    /// Returns the vanilla block-state positional offset for this block.
    #[must_use]
    pub fn offset_at(&self, pos: BlockPos) -> DVec3 {
        self.config.offset_at(pos)
    }

    /// Sets the default state offset for this block.
    /// The offset is relative to the block's base state ID.
    ///
    /// For easier usage, consider using `with_default_state_from_indices` or the
    /// `default_state!` macro instead of calculating the offset manually.
    ///
    /// # Example
    /// ```ignore
    /// const REPEATER: Block = Block::new("repeater", props, &[...])
    ///     .with_default_state(4);
    /// ```
    pub(crate) const fn with_default_state(mut self, offset: u16) -> Self {
        self.default_state_offset = offset;

        self
    }

    /// Const helper to calculate state offset from property indices and counts.
    /// Properties are processed in reverse order to match Minecraft's encoding
    /// (last property = inner loop with multiplier 1).
    #[must_use]
    pub const fn calculate_offset(property_indices: &[usize], property_counts: &[usize]) -> u16 {
        let mut offset = 0u16;
        let mut multiplier = 1u16;
        let len = property_indices.len();

        // Iterate in reverse order: last property first (inner loop)
        let mut i = len;
        while i > 0 {
            i -= 1;
            offset += property_indices[i] as u16 * multiplier;
            multiplier *= property_counts[i] as u16;
        }

        offset
    }

    #[must_use]
    pub fn default_state(&'static self) -> BlockStateId {
        crate::REGISTRY.blocks.get_default_state_id(self)
    }

    /// Total number of distinct states (the product of every property's value count).
    #[must_use]
    pub fn state_count(&self) -> u16 {
        self.properties
            .iter()
            .map(|property| property.value_count() as u16)
            .product()
    }

    /// Returns `true` if this block is tagged with the given tag.
    pub fn has_tag(&'static self, tag: &(impl TagQuery<Self> + ?Sized)) -> bool {
        crate::REGISTRY.blocks.is_in_tag(self, tag)
    }
}

pub type BlockRef = &'static Block;

// The central registry for all blocks.
const SHAPE_FLAG_SUPPORT_FULL_SHIFT: u32 = 0;
const SHAPE_FLAG_SUPPORT_CENTER_SHIFT: u32 = 6;
const SHAPE_FLAG_SUPPORT_RIGID_SHIFT: u32 = 12;
const SHAPE_FLAG_COLLISION_FULL_SHIFT: u32 = 18;
const SHAPE_FLAG_ALL_FACES_MASK: u32 = 0b11_1111;
const SHAPE_FLAG_IS_SOLID: u32 = 1 << 24;
const SHAPE_FLAG_SUPPORT_OFFSET: u32 = 1 << 25;
const SHAPE_FLAG_COLLISION_OFFSET: u32 = 1 << 26;

const fn direction_bit(direction: Direction) -> u32 {
    match direction {
        Direction::Down => 0,
        Direction::Up => 1,
        Direction::North => 2,
        Direction::South => 3,
        Direction::West => 4,
        Direction::East => 5,
    }
}

fn compute_state_shape_flags(block: &Block, offset: u16) -> u32 {
    let support = block.get_support_shape(offset);
    let collision = block.get_collision_shape(offset);
    let mut flags = 0_u32;

    if block.shape_offsets.uses_offset(ShapeChannel::Support) {
        flags |= SHAPE_FLAG_SUPPORT_OFFSET;
    } else if shapes::is_shape_full_block(support) {
        flags |= (SHAPE_FLAG_ALL_FACES_MASK << SHAPE_FLAG_SUPPORT_FULL_SHIFT)
            | (SHAPE_FLAG_ALL_FACES_MASK << SHAPE_FLAG_SUPPORT_CENTER_SHIFT)
            | (SHAPE_FLAG_ALL_FACES_MASK << SHAPE_FLAG_SUPPORT_RIGID_SHIFT);
    } else if !support.is_empty() {
        for direction in Direction::ALL {
            let bit = direction_bit(direction);
            if shapes::is_face_full(support, direction) {
                flags |= 1 << (SHAPE_FLAG_SUPPORT_FULL_SHIFT + bit);
            }
            if shapes::is_face_center_supported(support, direction) {
                flags |= 1 << (SHAPE_FLAG_SUPPORT_CENTER_SHIFT + bit);
            }
            if shapes::is_face_rigid_supported(support, direction) {
                flags |= 1 << (SHAPE_FLAG_SUPPORT_RIGID_SHIFT + bit);
            }
        }
    }

    if block.shape_offsets.uses_offset(ShapeChannel::Collision) {
        flags |= SHAPE_FLAG_COLLISION_OFFSET;
    } else if shapes::is_shape_full_block(collision) {
        flags |= SHAPE_FLAG_ALL_FACES_MASK << SHAPE_FLAG_COLLISION_FULL_SHIFT;
    } else if !collision.is_empty() {
        for direction in Direction::ALL {
            if shapes::is_face_full(collision, direction) {
                flags |= 1 << (SHAPE_FLAG_COLLISION_FULL_SHIFT + direction_bit(direction));
            }
        }
    }

    let is_solid = if block.config.force_solid_on {
        true
    } else if block.config.force_solid_off || collision.is_empty() {
        false
    } else if shapes::is_shape_full_block(collision) {
        true
    } else {
        let bounds = shapes::bounding_box(collision);
        bounds.size() >= 0.729_166_7 || bounds.height() >= 1.0
    };
    if is_solid {
        flags |= SHAPE_FLAG_IS_SOLID;
    }

    flags
}

pub struct BlockRegistry {
    blocks_by_id: Vec<BlockRef>,
    blocks_by_key: FxHashMap<Identifier, usize>,
    tags: RegistryTags,
    allows_registering: bool,
    pub state_to_block_lookup: Vec<BlockRef>,
    /// Maps state IDs to block IDs (parallel to `state_to_block_lookup` for O(1) lookup)
    pub state_to_block_id: Vec<usize>,
    /// Behavior-independent metadata indexed directly by global block-state ID.
    state_ticking_metadata: Vec<BlockStateTickingMetadata>,
    /// Precomputed per-state solid and face-support flags for O(1) lookups.
    state_shape_flags: Vec<u32>,
    /// Maps block IDs to their base state ID
    pub block_to_base_state: Vec<u16>,
    /// The next state ID to be allocated
    pub next_state_id: u16,
}

// SAFETY: This Steel-owned key uniquely identifies the block registry.
unsafe impl DowncastType for BlockRegistry {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:registry/block");
}

impl Default for BlockRegistry {
    fn default() -> Self {
        Self::new()
    }
}

struct StateProperties {
    properties: slice::Iter<'static, &'static dyn Property>,
    offset: u16,
    stride: u16,
}

impl Iterator for StateProperties {
    type Item = (&'static str, &'static str);

    fn next(&mut self) -> Option<Self::Item> {
        let property = *self.properties.next()?;
        let count = property.value_count() as u16;
        self.stride /= count;
        let value_index = usize::from(self.offset / self.stride % count);
        Some((
            property.get_name(),
            property.value_name_from_index(value_index),
        ))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.properties.size_hint()
    }
}

impl ExactSizeIterator for StateProperties {}

impl BlockRegistry {
    // Creates a new, empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            blocks_by_id: Vec::new(),
            blocks_by_key: FxHashMap::default(),
            tags: RegistryTags::default(),
            allows_registering: true,
            state_to_block_lookup: Vec::new(),
            state_to_block_id: Vec::new(),
            state_ticking_metadata: Vec::new(),
            state_shape_flags: Vec::new(),
            block_to_base_state: Vec::new(),
            next_state_id: 0,
        }
    }

    pub fn register(&mut self, block: BlockRef) -> usize {
        assert!(
            self.allows_registering,
            "Cannot register blocks after the registry has been frozen"
        );

        let id = self.blocks_by_id.len();
        let base_state_id = self.next_state_id;

        let cached = block.id.get_or_init(|| id);
        assert_eq!(*cached, id, "block registered with conflicting id");
        self.blocks_by_key.insert(block.key.clone(), id);
        self.blocks_by_id.push(block);
        self.block_to_base_state.push(base_state_id);

        let state_count = block.state_count();
        for offset in 0..state_count {
            self.state_to_block_lookup.push(block);
            self.state_to_block_id.push(id);
            self.state_ticking_metadata
                .push(block.get_ticking_metadata(offset));
            self.state_shape_flags
                .push(compute_state_shape_flags(block, offset));
        }

        self.next_state_id += state_count;

        id
    }

    fn try_block_index(&self, block: BlockRef) -> Option<usize> {
        if let Some(id) = block.id.get().copied()
            && self
                .blocks_by_id
                .get(id)
                .is_some_and(|registered| *registered == block)
        {
            return Some(id);
        }

        self.blocks_by_key.get(&block.key).copied()
    }

    fn block_index(&self, block: BlockRef) -> usize {
        let Some(id) = self.try_block_index(block) else {
            panic!("Block not found");
        };
        id
    }

    #[must_use]
    pub fn get_base_state_id(&self, block: BlockRef) -> BlockStateId {
        let id = self.block_index(block);
        BlockStateId(self.block_to_base_state[id])
    }

    /// Gets the default state ID for a block (base state + default offset)
    #[must_use]
    pub fn get_default_state_id(&self, block: BlockRef) -> BlockStateId {
        let id = self.block_index(block);
        let base = self.block_to_base_state[id];
        BlockStateId(base + block.default_state_offset)
    }

    #[must_use]
    pub fn by_state_id(&self, state_id: BlockStateId) -> Option<BlockRef> {
        self.state_to_block_lookup.get(state_id.0 as usize).copied()
    }

    #[must_use]
    pub fn get_ticking_metadata(
        &self,
        state_id: BlockStateId,
    ) -> Option<BlockStateTickingMetadata> {
        self.state_ticking_metadata
            .get(state_id.0 as usize)
            .copied()
    }

    /// Iterates over property names and values in the block property order without allocating
    ///
    /// # Panics
    /// Panics if the state ID is invalid
    #[inline]
    pub fn properties(
        &self,
        id: BlockStateId,
    ) -> impl ExactSizeIterator<Item = (&'static str, &'static str)> + '_ {
        let Some(block) = self.by_state_id(id) else {
            panic!("Invalid state ID");
        };
        if block.properties.is_empty() {
            return StateProperties {
                properties: block.properties.iter(),
                offset: 0,
                stride: 1,
            };
        }
        let block_id = self.state_to_block_id[id.0 as usize];
        let base_state_id = self.block_to_base_state[block_id];
        let relative_index = id.0 - base_state_id;
        StateProperties {
            properties: block.properties.iter(),
            offset: relative_index,
            stride: block.state_count(),
        }
    }

    /// Gets a named property serialized value without decoding the other property values
    ///
    /// # Panics
    /// Panics if the state ID is invalid
    #[must_use]
    #[inline]
    pub fn get_property_str(&self, id: BlockStateId, name: &str) -> Option<&'static str> {
        let Some(block) = self.by_state_id(id) else {
            panic!("Invalid state ID");
        };
        if block.properties.is_empty() {
            return None;
        }
        self.find_property_str(block, id, name)
    }

    fn find_property_str(
        &self,
        block: BlockRef,
        id: BlockStateId,
        name: &str,
    ) -> Option<&'static str> {
        let property_index = block
            .properties
            .iter()
            .position(|property| property.get_name() == name)?;
        let property = block.properties[property_index];
        let block_id = self.state_to_block_id[id.0 as usize];
        let relative_index = id.0 - self.block_to_base_state[block_id];
        let stride = Self::property_stride(block, property_index);
        let value_index = usize::from(relative_index / stride % property.value_count() as u16);
        Some(property.value_name_from_index(value_index))
    }

    /// Gets the state ID for a block with the given properties.
    ///
    /// Returns `None` if the block key is unknown or if any property name/value is invalid.
    ///
    /// Properties can be provided in any order. Missing properties will use the block's
    /// default values (typically index 0 for each property).
    #[must_use]
    pub fn state_id_from_properties(
        &self,
        key: &Identifier,
        properties: &[(&str, &str)],
    ) -> Option<BlockStateId> {
        let block = self.by_key(key)?;
        self.state_id_from_block_properties(block, properties)
    }

    /// Gets the state ID for a block with the given properties.
    ///
    /// Returns `None` if the block is not registered or if any property
    /// name/value is invalid.
    #[must_use]
    pub fn state_id_from_block_properties(
        &self,
        block: BlockRef,
        properties: &[(&str, &str)],
    ) -> Option<BlockStateId> {
        let block_id = self.try_block_index(block)?;
        let base_state_id = self.block_to_base_state[block_id];

        let mut property_indices = vec![0usize; block.properties.len()];
        Self::apply_property_overrides(block, &mut property_indices, properties.iter().copied())?;

        Some(BlockStateId(
            base_state_id + Self::encode_property_indices(block, &property_indices),
        ))
    }

    /// Gets the state ID for a block by applying properties over that block's
    /// registered default state.
    ///
    /// Returns `None` if the block is not registered or if any property
    /// name/value is invalid.
    #[must_use]
    pub fn state_id_from_block_defaulted_properties<'a>(
        &self,
        block: BlockRef,
        properties: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Option<BlockStateId> {
        let block_id = self.try_block_index(block)?;
        let base_state_id = self.block_to_base_state[block_id];

        let mut property_indices = Self::decode_property_indices(block, block.default_state_offset);
        Self::apply_property_overrides(block, &mut property_indices, properties)?;

        Some(BlockStateId(
            base_state_id + Self::encode_property_indices(block, &property_indices),
        ))
    }

    /// Applies one dynamically named property value to an existing state.
    ///
    /// Returns `None` when the state is invalid or the state's block does not
    /// define the named property/value pair. This mirrors Vanilla's
    /// `StateHolder.trySetValue` path used by parsed command block inputs.
    #[must_use]
    pub fn try_set_property_by_name(
        &self,
        id: BlockStateId,
        name: &str,
        value: &str,
    ) -> Option<BlockStateId> {
        let block = self.by_state_id(id)?;
        let block_id = *self.state_to_block_id.get(id.0 as usize)?;
        let base_state_id = *self.block_to_base_state.get(block_id)?;
        let property_index = block
            .properties
            .iter()
            .position(|property| property.get_name() == name)?;
        let property = block.properties[property_index];
        let new_value_index = (0..property.value_count())
            .find(|&index| property.value_name_from_index(index) == value)?;
        let relative_index = id.0.checked_sub(base_state_id)?;
        let stride = Self::property_stride(block, property_index);
        let old_value_index = usize::from(relative_index / stride % property.value_count() as u16);
        let new_relative_index = if new_value_index >= old_value_index {
            relative_index.checked_add((new_value_index - old_value_index) as u16 * stride)?
        } else {
            relative_index.checked_sub((old_value_index - new_value_index) as u16 * stride)?
        };

        Some(BlockStateId(base_state_id + new_relative_index))
    }

    /// Returns every state id of `block` whose properties match all `(name, value)` pairs
    /// in `filter`. An empty filter yields all states of the block (vanilla's
    /// `getStatesOfBlock`); a non-empty filter keeps only matching states (vanilla's
    /// `BED_HEADS`-style predicate).
    #[must_use]
    pub fn matching_states(&self, block: BlockRef, filter: &[(&str, &str)]) -> Vec<BlockStateId> {
        let block_id = self.block_index(block);
        let base_state_id = self.block_to_base_state[block_id];

        (0..block.state_count())
            .map(|offset| BlockStateId(base_state_id + offset))
            .filter(|&state_id| {
                filter
                    .iter()
                    .all(|(name, value)| self.get_property_str(state_id, name) == Some(*value))
            })
            .collect()
    }

    fn decode_property_indices(block: BlockRef, mut offset: u16) -> Vec<usize> {
        let mut property_indices = vec![0; block.properties.len()];

        for (i, prop) in block.properties.iter().enumerate().rev() {
            let count = prop.value_count() as u16;
            property_indices[i] = (offset % count) as usize;
            offset /= count;
        }

        property_indices
    }

    fn apply_property_overrides<'a>(
        block: BlockRef,
        property_indices: &mut [usize],
        properties: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Option<()> {
        for (prop_name, prop_value) in properties {
            let prop_idx = block
                .properties
                .iter()
                .position(|p| p.get_name() == prop_name)?;

            let prop = block.properties[prop_idx];
            let value_idx = (0..prop.value_count())
                .find(|&index| prop.value_name_from_index(index) == prop_value)?;

            property_indices[prop_idx] = value_idx;
        }

        Some(())
    }

    fn encode_property_indices(block: BlockRef, property_indices: &[usize]) -> u16 {
        let mut offset = 0u16;
        let mut multiplier = 1u16;
        for (idx, prop) in property_indices.iter().zip(block.properties.iter()).rev() {
            offset += *idx as u16 * multiplier;
            multiplier *= prop.value_count() as u16;
        }

        offset
    }

    fn property_stride(block: BlockRef, property_index: usize) -> u16 {
        block.properties[property_index + 1..]
            .iter()
            .map(|property| property.value_count() as u16)
            .product()
    }

    // Panics if that property isn't supposed to be on this block.
    pub fn get_property<P: Property>(&self, id: BlockStateId, property: &P) -> P::Value {
        self.try_get_property(id, property)
            .expect("Property not found on this block")
    }

    /// Gets the value of a property, returning `None` if the block doesn't have this property.
    #[must_use]
    pub fn try_get_property<P: Property>(
        &self,
        id: BlockStateId,
        property: &P,
    ) -> Option<P::Value> {
        let block = self.by_state_id(id).expect("Invalid state ID");

        // Find the property index in the block's property list
        let property_index = block
            .properties
            .iter()
            .position(|prop| prop.get_name() == property.get_name())?;

        // Get the base state ID for this block (O(1) lookup)
        let block_id = self.state_to_block_id[id.0 as usize];
        let base_state_id = self.block_to_base_state[block_id];

        // Calculate the relative state index
        let relative_index = id.0 - base_state_id;

        let block_property = block.properties[property_index];
        let stride = Self::property_stride(block, property_index);
        let value_index =
            usize::from(relative_index / stride % block_property.value_count() as u16);
        let block_value = block_property.value_name_from_index(value_index);

        property.get_value(block_value)
    }

    // Panics if that property isn't supposed to be on this block.
    pub fn set_property<P: Property>(
        &self,
        id: BlockStateId,
        property: &P,
        value: P::Value,
    ) -> BlockStateId {
        let block = self.by_state_id(id).expect("Invalid state ID");

        // Find the property index in the block's property list
        let property_index = block
            .properties
            .iter()
            .position(|prop| prop.get_name() == property.get_name())
            .unwrap_or_else(|| {
                panic!(
                    "Property {} not found on block {}",
                    property.get_name(),
                    block.key
                )
            });

        // Get the base state ID for this block (O(1) lookup)
        let block_id = self.state_to_block_id[id.0 as usize];
        let base_state_id = self.block_to_base_state[block_id];

        // Calculate the relative state index
        let relative_index = id.0 - base_state_id;

        let caller_value_index = property.get_internal_index(&value);
        let value_name = property.value_name_from_index(caller_value_index);
        let block_property = block.properties[property_index];
        let Some(new_value_index) = (0..block_property.value_count())
            .find(|&index| block_property.value_name_from_index(index) == value_name)
        else {
            panic!(
                "Value {} for property {} not found on block {}",
                value_name,
                property.get_name(),
                block.key
            );
        };
        let stride = Self::property_stride(block, property_index);
        let old_value_index =
            usize::from(relative_index / stride % block_property.value_count() as u16);
        let new_relative_index = if new_value_index >= old_value_index {
            relative_index + (new_value_index - old_value_index) as u16 * stride
        } else {
            relative_index - (old_value_index - new_value_index) as u16 * stride
        };

        BlockStateId(base_state_id + new_relative_index)
    }

    pub fn iter(&self) -> impl Iterator<Item = (usize, BlockRef)> + '_ {
        self.blocks_by_id
            .iter()
            .enumerate()
            .map(|(id, &block)| (id, block))
    }
}

crate::impl_registry_ext!(BlockRegistry, Block, blocks_by_id, blocks_by_key);

crate::impl_registry_entry_eq!(Block);

impl crate::RegistryEntry for Block {
    fn key(&self) -> &Identifier {
        &self.key
    }

    fn try_id(&self) -> Option<usize> {
        self.id.get().copied()
    }
}
crate::impl_tagged_registry!(BlockRegistry, "block");

// Shape lookup methods
impl BlockRegistry {
    fn block_and_state_offset(&self, state_id: BlockStateId) -> Option<(BlockRef, u16)> {
        let block = self
            .state_to_block_lookup
            .get(state_id.0 as usize)
            .copied()?;
        let block_id = self
            .state_to_block_id
            .get(state_id.0 as usize)
            .copied()
            .unwrap_or(0);
        let base_state = self.block_to_base_state.get(block_id).copied().unwrap_or(0);
        let offset = state_id.0.saturating_sub(base_state);
        Some((block, offset))
    }

    /// whether worldgen on ground spawn placement should move down into this state
    #[must_use]
    pub fn is_land_pathfindable_for_spawn(&self, state_id: BlockStateId) -> bool {
        let Some((block, offset)) = self.block_and_state_offset(state_id) else {
            return false;
        };

        if let Some(data) = block.spawn_land_pathfinding {
            return data.value(offset);
        }

        let translation = if block.shape_offsets.uses_offset(ShapeChannel::Collision) {
            block.offset_at(BlockPos::ZERO)
        } else {
            DVec3::ZERO
        };

        let shape = shapes::OffsetVoxelShape::new(block.get_collision_shape(offset), translation);
        !shapes::is_offset_shape_full_block(shape)
    }

    fn static_shape_for_state(
        &self,
        state_id: BlockStateId,
        shape: fn(&Block, u16) -> shapes::VoxelShape,
    ) -> shapes::VoxelShape {
        let Some((block, offset)) = self.block_and_state_offset(state_id) else {
            return shapes::VoxelShape::FULL_BLOCK;
        };
        shape(block, offset)
    }

    fn offset_shape_for_state(
        &self,
        state_id: BlockStateId,
        pos: BlockPos,
        channel: ShapeChannel,
        shape: fn(&Block, u16) -> shapes::VoxelShape,
    ) -> shapes::OffsetVoxelShape {
        let Some((block, offset)) = self.block_and_state_offset(state_id) else {
            return shapes::OffsetVoxelShape::without_offset(shapes::VoxelShape::FULL_BLOCK);
        };

        let shape = shape(block, offset);
        let offset = if block.shape_offsets.uses_offset(channel) {
            block.offset_at(pos)
        } else {
            DVec3::ZERO
        };
        shapes::OffsetVoxelShape::new(shape, offset)
    }

    /// Gets the collision shape for a block state.
    ///
    /// For simple blocks this is typically a single full-block box.
    /// For complex blocks like fences, this may be multiple boxes.
    #[must_use]
    pub fn get_static_collision_shape(&self, state_id: BlockStateId) -> shapes::VoxelShape {
        self.static_shape_for_state(state_id, Block::get_collision_shape)
    }

    #[must_use]
    pub fn is_suffocating(&self, state_id: BlockStateId) -> bool {
        let Some((block, offset)) = self.block_and_state_offset(state_id) else {
            return false;
        };
        block.suffocating.value(offset)
    }

    /// Returns the extracted static `BlockState.isRedstoneConductor` value.
    ///
    /// Dynamic block behaviors may override this value using the live level and position.
    #[must_use]
    pub fn is_static_redstone_conductor(&self, state_id: BlockStateId) -> bool {
        let Some((block, offset)) = self.block_and_state_offset(state_id) else {
            return false;
        };
        block.redstone_conductor.value(offset)
    }

    #[must_use]
    pub fn get_collision_shape_at(
        &self,
        state_id: BlockStateId,
        pos: BlockPos,
    ) -> shapes::OffsetVoxelShape {
        self.offset_shape_for_state(
            state_id,
            pos,
            ShapeChannel::Collision,
            Block::get_collision_shape,
        )
    }

    /// Gets the block support shape for a block state.
    ///
    /// Vanilla support checks use `BlockState.getBlockSupportShape`, not collision shape,
    /// for `isFaceSturdy` and multiface side attachment.
    #[must_use]
    pub fn get_static_support_shape(&self, state_id: BlockStateId) -> shapes::VoxelShape {
        self.static_shape_for_state(state_id, Block::get_support_shape)
    }

    #[must_use]
    pub fn get_support_shape_at(
        &self,
        state_id: BlockStateId,
        pos: BlockPos,
    ) -> shapes::OffsetVoxelShape {
        self.offset_shape_for_state(
            state_id,
            pos,
            ShapeChannel::Support,
            Block::get_support_shape,
        )
    }

    /// Gets the outline shape for a block state.
    ///
    /// This is the shape shown when the player targets the block.
    /// Often the same as collision shape, but can differ (e.g., fences).
    #[must_use]
    pub fn get_static_outline_shape(&self, state_id: BlockStateId) -> shapes::VoxelShape {
        self.static_shape_for_state(state_id, Block::get_outline_shape)
    }

    #[must_use]
    pub fn get_outline_shape_at(
        &self,
        state_id: BlockStateId,
        pos: BlockPos,
    ) -> shapes::OffsetVoxelShape {
        self.offset_shape_for_state(
            state_id,
            pos,
            ShapeChannel::Outline,
            Block::get_outline_shape,
        )
    }

    /// Gets the occlusion shape for a block state.
    ///
    /// Vanilla caches this as `BlockState.getOcclusionShape()` and uses it for
    /// `isSolidRender`, light occlusion, and face occlusion.
    #[must_use]
    pub fn get_occlusion_shape(&self, state_id: BlockStateId) -> shapes::VoxelShape {
        self.static_shape_for_state(state_id, Block::get_occlusion_shape)
    }

    /// Gets the interaction shape for a block state.
    ///
    /// Vanilla uses this as an interaction hit override after the primary raycast
    /// shape has already hit.
    #[must_use]
    pub fn get_static_interaction_shape(&self, state_id: BlockStateId) -> shapes::VoxelShape {
        self.static_shape_for_state(state_id, Block::get_interaction_shape)
    }

    #[must_use]
    pub fn get_interaction_shape_at(
        &self,
        state_id: BlockStateId,
        pos: BlockPos,
    ) -> shapes::OffsetVoxelShape {
        self.offset_shape_for_state(
            state_id,
            pos,
            ShapeChannel::Interaction,
            Block::get_interaction_shape,
        )
    }

    /// Gets the visual shape for a block state.
    ///
    /// Vanilla uses this for visual raycasts; it defaults to collision shape but
    /// differs for a few blocks such as fences, mud, soul sand, and powder snow.
    #[must_use]
    pub fn get_static_visual_shape(&self, state_id: BlockStateId) -> shapes::VoxelShape {
        self.static_shape_for_state(state_id, Block::get_visual_shape)
    }

    #[must_use]
    pub fn get_visual_shape_at(
        &self,
        state_id: BlockStateId,
        pos: BlockPos,
    ) -> shapes::OffsetVoxelShape {
        self.offset_shape_for_state(state_id, pos, ShapeChannel::Visual, Block::get_visual_shape)
    }

    /// Gets all static shape channels for a block state.
    #[must_use]
    pub fn get_static_shapes(&self, state_id: BlockStateId) -> shapes::BlockShapes {
        shapes::BlockShapes::new(
            self.get_static_collision_shape(state_id),
            self.get_static_support_shape(state_id),
            self.get_static_outline_shape(state_id),
            self.get_occlusion_shape(state_id),
            self.get_static_interaction_shape(state_id),
            self.get_static_visual_shape(state_id),
        )
    }

    #[must_use]
    pub fn get_light_properties(&self, state_id: BlockStateId) -> BlockLightProperties {
        let Some((block, offset)) = self.block_and_state_offset(state_id) else {
            return BlockLightProperties::OPAQUE_FULL_BLOCK;
        };
        block.get_light_properties(offset)
    }

    /// Returns whether `state_id` is solid (cached per state at registration).
    #[inline]
    #[must_use]
    pub fn is_solid(&self, state_id: BlockStateId) -> bool {
        self.state_shape_flags
            .get(state_id.0 as usize)
            .copied()
            .is_some_and(|flags| flags & SHAPE_FLAG_IS_SOLID != 0)
    }

    /// Returns whether `state_id`'s support shape provides `support_type` on `direction`.
    #[inline]
    #[must_use]
    pub fn is_face_sturdy_for_at(
        &self,
        state_id: BlockStateId,
        pos: BlockPos,
        direction: Direction,
        support_type: shapes::SupportType,
    ) -> bool {
        let Some(&flags) = self.state_shape_flags.get(state_id.0 as usize) else {
            return true;
        };
        if flags & SHAPE_FLAG_SUPPORT_OFFSET == 0 {
            let shift = match support_type {
                shapes::SupportType::Full => SHAPE_FLAG_SUPPORT_FULL_SHIFT,
                shapes::SupportType::Center => SHAPE_FLAG_SUPPORT_CENTER_SHIFT,
                shapes::SupportType::Rigid => SHAPE_FLAG_SUPPORT_RIGID_SHIFT,
            };
            return flags & (1 << (shift + direction_bit(direction))) != 0;
        }
        shapes::is_offset_face_sturdy(
            self.get_support_shape_at(state_id, pos),
            direction,
            support_type,
        )
    }

    /// Returns whether `state_id`'s collision shape fully covers `direction`.
    #[inline]
    #[must_use]
    pub fn is_collision_face_full_at(
        &self,
        state_id: BlockStateId,
        pos: BlockPos,
        direction: Direction,
    ) -> bool {
        let Some(&flags) = self.state_shape_flags.get(state_id.0 as usize) else {
            return true;
        };
        if flags & SHAPE_FLAG_COLLISION_OFFSET == 0 {
            return flags & (1 << (SHAPE_FLAG_COLLISION_FULL_SHIFT + direction_bit(direction)))
                != 0;
        }
        shapes::is_offset_face_full(self.get_collision_shape_at(state_id, pos), direction)
    }

    /// Returns the cached map color using a block-local state offset.
    #[must_use]
    pub fn get_map_color(&self, state_id: BlockStateId) -> crate::map_color::MapColor {
        let Some((block, offset)) = self.block_and_state_offset(state_id) else {
            panic!("invalid block state id {}", state_id.0);
        };
        (block.map_color)(offset)
    }

    pub fn copy_matching_properties(&self, source: BlockStateId, target: BlockRef) -> BlockStateId {
        self.with_properties_of(self.get_default_state_id(target), source)
    }

    /// Copies matching properties preserving other target values
    #[must_use]
    pub fn with_properties_of(&self, target: BlockStateId, source: BlockStateId) -> BlockStateId {
        let Some((target_block, target_offset)) = self.block_and_state_offset(target) else {
            panic!("cannot copy properties onto invalid block state {target:?}");
        };

        let Some((source_block, source_offset)) = self.block_and_state_offset(source) else {
            panic!("cannot copy properties from invalid block state {source:?}");
        };

        let mut target_indices = Self::decode_property_indices(target_block, target_offset);
        let source_indices = Self::decode_property_indices(source_block, source_offset);

        for (target_index, target_property) in target_block.properties.iter().enumerate() {
            let Some(source_index) = source_block.properties.iter().position(|source_property| {
                source_property.get_name() == target_property.get_name()
                    && source_property.value_count() == target_property.value_count()
                    && (0..target_property.value_count()).all(|index| {
                        source_property.value_name_from_index(index)
                            == target_property.value_name_from_index(index)
                    })
            }) else {
                continue;
            };

            target_indices[target_index] = source_indices[source_index];
        }

        BlockStateId(
            target.0 - target_offset + Self::encode_property_indices(target_block, &target_indices),
        )
    }
}

/// Macro to generate offset calculation from property values in all positions.
///
/// Takes property objects and their values, automatically converts to indices.
/// All properties must be specified in order.
///
/// # Note
/// For boolean properties, use `.index_of(value)` to handle the inverted encoding
/// (true=0, false=1 for Java compatibility).
///
/// # Example
/// ```ignore
/// use steel_registry::{offset, properties::{BlockStateProperties as Props, RedstoneSide}};
///
/// const WIRE: Block = Block::new("wire", behavior, PROPS)
///     .with_default_state(offset!(
///         Props::EAST_REDSTONE => RedstoneSide::Up,
///         Props::NORTH_REDSTONE => RedstoneSide::None,
///         Props::POWER => 10,
///         Props::ATTACHED => Props::ATTACHED.index_of(false)  // Bools need .index_of()
///     ));
/// ```
#[macro_export]
macro_rules! offset {
    ($($prop:expr => $value:expr),* $(,)?) => {{
        const INDICES: &[usize] = &[$($value as usize),*];
        const COUNTS: &[usize] = &[$($prop.value_count()),*];
        $crate::blocks::Block::calculate_offset(INDICES, COUNTS)
    }};
}

/// Re-export for easier access
pub use offset;

use steel_utils::Identifier;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::properties::{BlockStateProperties, Direction};
    use crate::{Tag, vanilla_blocks};

    fn create_test_registry() -> BlockRegistry {
        let mut registry = BlockRegistry::new();
        vanilla_blocks::register_blocks(&mut registry);
        registry.freeze();
        registry
    }

    #[test]
    fn tag_modification_keeps_order_and_membership_in_sync() {
        let mut registry = BlockRegistry::new();
        vanilla_blocks::register_blocks(&mut registry);
        static ORDERED_MEMBERSHIP: Tag<Block> =
            Tag::new(Identifier::new_static("test", "ordered_membership"));
        let tag = ORDERED_MEMBERSHIP.key();
        registry.register_tag(&ORDERED_MEMBERSHIP, &["stone", "dirt"]);

        assert!(registry.is_in_tag(&vanilla_blocks::STONE, tag));
        assert_eq!(
            registry
                .iter_tag(tag)
                .map(|block| block.key.path.as_ref())
                .collect::<Vec<_>>(),
            ["stone", "dirt"]
        );

        registry.modify_tag(tag, |_| {
            vec![
                Identifier::vanilla_static("oak_log"),
                Identifier::vanilla_static("dirt"),
            ]
        });
        registry.freeze();

        assert!(!registry.is_in_tag(&vanilla_blocks::STONE, tag));
        assert!(registry.is_in_tag(&vanilla_blocks::OAK_LOG, tag));
        assert!(registry.is_in_tag(&vanilla_blocks::DIRT, tag));
        assert_eq!(
            registry
                .iter_tag(tag)
                .map(|block| block.key.path.as_ref())
                .collect::<Vec<_>>(),
            ["oak_log", "dirt"]
        );
    }

    #[test]
    fn test_redstone_wire_properties() {
        let registry = create_test_registry();
        let redstone_wire = registry
            .by_key(&Identifier::vanilla_static("redstone_wire"))
            .expect("redstone_wire should exist");

        // Redstone wire has 5 properties
        assert_eq!(redstone_wire.properties.len(), 5);

        // Check property names
        let prop_names: Vec<&str> = redstone_wire
            .properties
            .iter()
            .map(|p| p.get_name())
            .collect();
        assert!(prop_names.contains(&"east"));
        assert!(prop_names.contains(&"north"));
        assert!(prop_names.contains(&"south"));
        assert!(prop_names.contains(&"west"));
        assert!(prop_names.contains(&"power"));
    }

    #[test]
    fn test_redstone_wire_state_count() {
        let registry = create_test_registry();

        // Redstone wire: 3 sides × 3 sides × 3 sides × 3 sides × 16 power levels = 1296 states
        // Actually checking the state count
        let redstone_wire = registry
            .by_key(&Identifier::vanilla_static("redstone_wire"))
            .expect("redstone_wire should exist");

        let mut state_count = 1;
        for prop in redstone_wire.properties {
            state_count *= prop.get_possible_value_names().len();
        }
        assert_eq!(state_count, 3 * 3 * 3 * 3 * 16); // 1296
    }

    #[test]
    fn property_iterator_preserves_mixed_radix_values_when_skipping() {
        let registry = create_test_registry();
        let block = registry
            .by_key(&Identifier::vanilla_static("oak_stairs"))
            .expect("oak_stairs should exist");
        let base = registry.get_base_state_id(block);

        for offset in 0..block.state_count() {
            let state = BlockStateId(base.0 + offset);
            let indices = BlockRegistry::decode_property_indices(block, offset);
            let expected = block
                .properties
                .iter()
                .zip(indices)
                .map(|(property, index)| {
                    (property.get_name(), property.value_name_from_index(index))
                })
                .collect::<Vec<_>>();

            assert_eq!(registry.properties(state).collect::<Vec<_>>(), expected);
            for (skip, &value) in expected.iter().enumerate() {
                assert_eq!(registry.properties(state).nth(skip), Some(value));
            }
            assert_eq!(registry.properties(state).last(), expected.last().copied());
        }
    }

    #[test]
    fn test_properties_default_state() {
        let registry = create_test_registry();
        let redstone_wire = registry
            .by_key(&Identifier::vanilla_static("redstone_wire"))
            .expect("redstone_wire should exist");

        let default_state = registry.get_default_state_id(redstone_wire);
        let properties = registry.properties(default_state).collect::<Vec<_>>();

        // Default state should have all sides "none" and power 0
        assert_eq!(properties.len(), 5);

        for (name, value) in &properties {
            match *name {
                "east" | "north" | "south" | "west" => {
                    assert_eq!(*value, "none", "Default side should be 'none'");
                }
                "power" => {
                    assert_eq!(*value, "0", "Default power should be '0'");
                }
                _ => panic!("Unexpected property: {name}"),
            }
        }
    }

    #[test]
    fn test_state_id_from_properties_roundtrip() {
        let registry = create_test_registry();
        let key = Identifier::vanilla_static("redstone_wire");

        // Test with specific properties
        let properties = [
            ("east", "up"),
            ("north", "side"),
            ("south", "none"),
            ("west", "up"),
            ("power", "15"),
        ];

        let state_id = registry
            .state_id_from_properties(&key, &properties)
            .expect("Should find state");

        // Get properties back and verify
        let retrieved = registry.properties(state_id).collect::<Vec<_>>();
        assert_eq!(retrieved.len(), 5);

        for (name, value) in &properties {
            let found = retrieved
                .iter()
                .find(|(n, _)| n == name)
                .expect("Property should exist");
            assert_eq!(found.1, *value, "Property {name} mismatch");
        }
    }

    #[test]
    fn test_state_id_from_properties_partial() {
        let registry = create_test_registry();
        let key = Identifier::vanilla_static("redstone_wire");

        // Only specify some properties - others should default to index 0
        let partial_props = [("power", "10"), ("east", "side")];

        let state_id = registry
            .state_id_from_properties(&key, &partial_props)
            .expect("Should find state");

        let retrieved = registry.properties(state_id).collect::<Vec<_>>();

        // Verify specified properties
        let power = retrieved.iter().find(|(n, _)| *n == "power").unwrap();
        assert_eq!(power.1, "10");

        let east = retrieved.iter().find(|(n, _)| *n == "east").unwrap();
        assert_eq!(east.1, "side");

        // Unspecified properties should be at index 0 (first value in enum)
        let north = retrieved.iter().find(|(n, _)| *n == "north").unwrap();
        assert_eq!(north.1, "up"); // Index 0 is "up" for RedstoneSide
    }

    #[test]
    fn dynamically_named_property_update_preserves_other_state_values() {
        let registry = create_test_registry();
        let wire = registry
            .state_id_from_block_defaulted_properties(
                &vanilla_blocks::REDSTONE_WIRE,
                [("east", "side"), ("power", "7")],
            )
            .expect("redstone wire state should exist");

        let updated = registry
            .try_set_property_by_name(wire, "east", "up")
            .expect("dynamic property should update");

        let properties = registry.properties(updated).collect::<Vec<_>>();
        assert!(properties.contains(&("east", "up")));
        assert!(properties.contains(&("power", "7")));
        assert!(
            registry
                .try_set_property_by_name(updated, "missing", "value")
                .is_none()
        );
    }

    #[test]
    fn test_state_id_from_block_defaulted_properties_keeps_missing_defaults() {
        let registry = create_test_registry();
        let key = Identifier::vanilla_static("redstone_wire");
        let block = registry.by_key(&key).expect("redstone_wire should exist");

        let state_id = registry
            .state_id_from_block_defaulted_properties(block, [("power", "10")])
            .expect("Should find state");

        let retrieved = registry.properties(state_id).collect::<Vec<_>>();

        let power = retrieved.iter().find(|(n, _)| *n == "power").unwrap();
        assert_eq!(power.1, "10");

        for direction in ["east", "north", "south", "west"] {
            let side = retrieved.iter().find(|(n, _)| *n == direction).unwrap();
            assert_eq!(side.1, "none");
        }
    }

    #[test]
    fn test_state_id_from_properties_empty() {
        let registry = create_test_registry();
        let key = Identifier::vanilla_static("redstone_wire");

        // Empty properties - should get base state with all defaults at index 0
        let state_id = registry
            .state_id_from_properties(&key, &[])
            .expect("Should find state");

        let retrieved = registry.properties(state_id).collect::<Vec<_>>();

        // All should be at index 0
        for (name, value) in &retrieved {
            match *name {
                "east" | "north" | "south" | "west" => {
                    assert_eq!(*value, "up", "Empty props should use index 0 = 'up'");
                }
                "power" => {
                    assert_eq!(*value, "0", "Empty props should use index 0 = '0'");
                }
                _ => {}
            }
        }
    }

    #[test]
    fn test_state_id_from_properties_invalid_block() {
        let registry = create_test_registry();
        let key = Identifier::vanilla_static("nonexistent_block");

        let result = registry.state_id_from_properties(&key, &[]);
        assert!(result.is_none(), "Should return None for invalid block");
    }

    #[test]
    fn test_state_id_from_properties_invalid_property() {
        let registry = create_test_registry();
        let key = Identifier::vanilla_static("redstone_wire");

        let invalid_props = [("invalid_property", "value")];
        let result = registry.state_id_from_properties(&key, &invalid_props);
        assert!(result.is_none(), "Should return None for invalid property");
    }

    #[test]
    fn test_state_id_from_properties_invalid_value() {
        let registry = create_test_registry();
        let key = Identifier::vanilla_static("redstone_wire");

        let invalid_props = [("power", "999")]; // Power only goes 0-15
        let result = registry.state_id_from_properties(&key, &invalid_props);
        assert!(result.is_none(), "Should return None for invalid value");
    }

    #[test]
    fn same_named_direction_properties_translate_by_value_name() {
        let registry = create_test_registry();
        let wall_torch = registry.get_default_state_id(&vanilla_blocks::WALL_TORCH);

        let south_torch = registry.set_property(
            wall_torch,
            &BlockStateProperties::HORIZONTAL_FACING,
            Direction::South,
        );
        let facing_from_six_way_property =
            registry.try_get_property(south_torch, &BlockStateProperties::FACING);
        assert_eq!(facing_from_six_way_property, Some(Direction::South));

        let west_torch =
            registry.set_property(south_torch, &BlockStateProperties::FACING, Direction::West);
        let facing_from_horizontal_property =
            registry.try_get_property(west_torch, &BlockStateProperties::HORIZONTAL_FACING);
        assert_eq!(facing_from_horizontal_property, Some(Direction::West));

        let dispenser = registry.get_default_state_id(&vanilla_blocks::DISPENSER);
        let upward_dispenser =
            registry.set_property(dispenser, &BlockStateProperties::FACING, Direction::Up);
        let horizontal_facing =
            registry.try_get_property(upward_dispenser, &BlockStateProperties::HORIZONTAL_FACING);
        assert_eq!(horizontal_facing, None);
    }

    #[test]
    fn test_state_id_from_properties_rejects_properties_on_propertyless_block() {
        let registry = create_test_registry();
        let key = Identifier::vanilla_static("stone");
        let stone = registry.by_key(&key).expect("stone should exist");

        let result = registry.state_id_from_properties(&key, &[("power", "1")]);
        assert!(
            result.is_none(),
            "Should return None for invalid property on propertyless block"
        );

        let result = registry.state_id_from_block_defaulted_properties(stone, [("power", "1")]);
        assert!(
            result.is_none(),
            "Should return None for invalid defaulted property on propertyless block"
        );
    }

    #[test]
    fn test_stone_no_properties() {
        let registry = create_test_registry();
        let key = Identifier::vanilla_static("stone");

        // Stone has no properties
        let stone = registry.by_key(&key).expect("stone should exist");
        assert!(stone.properties.is_empty());

        // Should still work with empty properties
        let state_id = registry
            .state_id_from_properties(&key, &[])
            .expect("Should find state");

        let retrieved = registry.properties(state_id).collect::<Vec<_>>();
        assert_eq!(retrieved.len(), 0);
    }

    #[test]
    fn test_all_redstone_power_levels() {
        let registry = create_test_registry();
        let key = Identifier::vanilla_static("redstone_wire");

        // Test all 16 power levels
        for power in 0..=15 {
            let power_str = power.to_string();
            let props = [("power", power_str.as_str())];

            let state_id = registry
                .state_id_from_properties(&key, &props)
                .unwrap_or_else(|| panic!("Should find state for power {power}"));

            let retrieved = registry.properties(state_id).collect::<Vec<_>>();
            let found_power = retrieved.iter().find(|(n, _)| *n == "power").unwrap();
            assert_eq!(
                found_power.1,
                power_str.as_str(),
                "Power level {power} mismatch"
            );
        }
    }

    #[test]
    #[cfg(feature = "minecraft-src")]
    fn test_all_block_state_ids_match_minecraft() {
        use std::fs;

        use rustc_hash::FxHashMap as HashMap;

        #[derive(serde::Deserialize)]
        struct BlockState {
            id: u16,
            #[serde(default)]
            properties: HashMap<String, String>,
            #[serde(default)]
            default: bool,
        }

        #[derive(serde::Deserialize)]
        struct BlockData {
            states: Vec<BlockState>,
        }

        // Try multiple paths to find blocks.json
        let possible_paths = [
            "minecraft-src/minecraft/resources/datagen-reports/blocks.json",
            "../minecraft-src/minecraft/resources/datagen-reports/blocks.json",
        ];
        let json_content = possible_paths
            .iter()
            .find_map(|path| fs::read_to_string(path).ok())
            .expect("Failed to read blocks.json - run tools/update-minecraft-src.sh --with-assets");
        let blocks: HashMap<String, BlockData> =
            serde_json::from_str(&json_content).expect("Failed to parse blocks.json");

        let registry = create_test_registry();
        let mut errors = Vec::new();

        for (block_name, block_data) in &blocks {
            // Strip "minecraft:" prefix
            let key = Identifier::vanilla_static(
                block_name
                    .strip_prefix("minecraft:")
                    .unwrap_or(block_name)
                    .to_string()
                    .leak(),
            );

            let Some(block) = registry.by_key(&key) else {
                errors.push(format!("Block {block_name} not found in registry"));
                continue;
            };

            // Verify default state
            for state in &block_data.states {
                if state.default {
                    let our_default = registry.get_default_state_id(block);
                    if our_default.0 != state.id {
                        errors.push(format!(
                            "{}: default state mismatch - expected {}, got {}",
                            block_name, state.id, our_default.0
                        ));
                    }
                }
            }

            // Verify all states
            for state in &block_data.states {
                let props: Vec<(&str, &str)> = state
                    .properties
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();

                let Some(our_state_id) = registry.state_id_from_properties(&key, &props) else {
                    errors.push(format!(
                        "{block_name}: failed to get state for properties {props:?}"
                    ));
                    continue;
                };

                if our_state_id.0 != state.id {
                    errors.push(format!(
                        "{}: state mismatch for {:?} - expected {}, got {}",
                        block_name, props, state.id, our_state_id.0
                    ));
                }
            }
        }

        if !errors.is_empty() {
            // Print first 20 errors for readability
            let display_errors: String = errors
                .iter()
                .take(20)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n");
            panic!(
                "Found {} state ID mismatches:\n{}{}",
                errors.len(),
                display_errors,
                if errors.len() > 20 {
                    format!("\n... and {} more", errors.len() - 20)
                } else {
                    String::new()
                }
            );
        }
    }
}
