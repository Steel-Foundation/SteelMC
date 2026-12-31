//! Block item behavior implementation.

use steel_macros::item_behavior;
use steel_registry::{
    blocks::{BlockRef, block_state_ext::BlockStateExt, shapes::OffsetVoxelShape},
    data_components::{
        ItemContainerContents,
        vanilla_components::{BLOCK_ENTITY_DATA, CONTAINER},
    },
    sound_event::SoundEventRef,
    vanilla_blocks, vanilla_game_events,
};
use steel_utils::{BlockPos, BlockStateId, types::UpdateFlags};

use crate::behavior::{BLOCK_BEHAVIORS, BlockCollisionContext, ItemBehavior};
use crate::entity::Entity;
use crate::entity::entities::ItemEntity;
use crate::entity::prelude::*;
use crate::fluid::{FluidStateExt as _, get_fluid_state};
use crate::world::game_event::GameEventContext;
use crate::{
    behavior::context::{BlockPlaceContext, InteractionResult, UseOnContext},
    player::Player,
};

pub(super) enum SurvivalCheck {
    Required,
    Skipped,
}

/// Behavior for items that place blocks.
#[item_behavior]
pub struct BlockItem {
    /// The block this item places.
    #[json_arg(vanilla_blocks, json = "block")]
    pub block: BlockRef,
}

impl BlockItem {
    const PLACE_BLOCK_FLAGS: UpdateFlags = UpdateFlags::UPDATE_ALL_IMMEDIATE;

    /// Creates a new block item behavior for the given block.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self { block }
    }

    pub(super) fn place_with(
        &self,
        context: BlockPlaceContext<'_>,
        place_block: impl FnOnce(&BlockPlaceContext<'_>, BlockStateId) -> bool,
    ) -> InteractionResult {
        self.place_with_policy(
            context,
            Some,
            SurvivalCheck::Required,
            place_block,
            self.block.config.sound_type.place_sound,
            |place_context| self.get_state_for_placement(place_context),
        )
    }

    pub(super) fn place_with_sound_and_block(
        &self,
        context: BlockPlaceContext<'_>,
        place_block: impl FnOnce(&BlockPlaceContext<'_>, BlockStateId) -> bool,
        place_sound: SoundEventRef,
    ) -> InteractionResult {
        self.place_with_policy(
            context,
            Some,
            SurvivalCheck::Required,
            place_block,
            place_sound,
            |place_context| self.get_state_for_placement(place_context),
        )
    }

    #[expect(
        clippy::manual_midpoint,
        reason = "Matches vanilla BlockItem::place's sound volume formula"
    )]
    pub(super) fn place_with_policy<'a>(
        &self,
        context: BlockPlaceContext<'a>,
        update_context: impl FnOnce(BlockPlaceContext<'a>) -> Option<BlockPlaceContext<'a>>,
        survival_check: SurvivalCheck,
        place_block: impl FnOnce(&BlockPlaceContext<'a>, BlockStateId) -> bool,
        place_sound: SoundEventRef,
        get_state_for_placement: impl FnOnce(&BlockPlaceContext<'a>) -> Option<BlockStateId>,
    ) -> InteractionResult {
        if !context.can_place() {
            return InteractionResult::Fail;
        }
        let Some(mut context) = update_context(context) else {
            return InteractionResult::Fail;
        };
        let place_pos = context.place_pos();

        let Some(new_state) = get_state_for_placement(&context) else {
            return InteractionResult::Fail;
        };

        let behavior = BLOCK_BEHAVIORS.get_behavior(new_state.get_block());
        if matches!(survival_check, SurvivalCheck::Required)
            && !behavior.can_survive(new_state, context.world.as_ref(), place_pos)
        {
            return InteractionResult::Fail;
        }

        let collision_context = context.player().map_or_else(
            BlockCollisionContext::placement_without_entity,
            |player| {
                BlockCollisionContext::with_position(player.position().y, player.is_descending())
            },
        );
        let collision_shape = OffsetVoxelShape::new(
            behavior.get_collision_shape(
                new_state,
                context.world.as_ref(),
                place_pos,
                collision_context,
            ),
            behavior.get_collision_shape_offset(
                new_state,
                context.world.as_ref(),
                place_pos,
                collision_context,
            ),
        );
        if !context.world.is_unobstructed(collision_shape, place_pos) {
            return InteractionResult::Fail;
        }

        if !place_block(&context, new_state) {
            return InteractionResult::Fail;
        }

        let placed_state = context.world.get_block_state(place_pos);
        if placed_state.get_block() == new_state.get_block() {
            Self::update_custom_block_entity_data(&context, place_pos);
            Self::update_block_entity_components(&context, place_pos);
            let placed_behavior = BLOCK_BEHAVIORS.get_behavior(placed_state.get_block());
            placed_behavior.set_placed_by(placed_state, context.world, place_pos, context.source());
        }

        // Play place sound (exclude the placing player, they hear it client-side)
        context.world.play_block_sound(
            place_sound,
            place_pos,
            (self.block.config.sound_type.volume + 1.0) / 2.0,
            self.block.config.sound_type.pitch * 0.8,
            context.player().map(Entity::id),
        );
        context.world.game_event(
            &vanilla_game_events::BLOCK_PLACE,
            place_pos,
            &GameEventContext::new(
                context.player().map(|player| player as &dyn Entity),
                Some(placed_state),
            ),
        );

        let has_infinite_materials = context.player().is_some_and(Player::has_infinite_materials);
        context.with_item_mut(|item| item.consume_one(has_infinite_materials));

        InteractionResult::Success
    }

    /// Places this block using an already constructed placement context.
    pub fn place(&self, context: BlockPlaceContext<'_>) -> InteractionResult {
        self.place_with(context, Self::place_block)
    }

    /// Loads the item's `block_entity_data` when its type matches the placed entity
    /// and the placer may set that type's data.
    fn update_custom_block_entity_data(context: &BlockPlaceContext<'_>, pos: BlockPos) {
        let Some((data_type, data)) = context.with_item(|stack| {
            stack
                .get(BLOCK_ENTITY_DATA)
                .map(|data| (data.block_entity_type(), data.data().copy_tag()))
        }) else {
            return;
        };
        let Some(block_entity) = context.world.get_block_entity(pos) else {
            return;
        };
        let block_entity_type = block_entity.get_type();
        if block_entity_type != data_type {
            return;
        }
        if block_entity_type.only_op_can_set_nbt()
            && !context
                .player()
                .is_some_and(|player| player.has_infinite_materials() && player.is_operator())
        {
            return;
        }
        block_entity.merge_custom_data(&data);
    }

    fn update_block_entity_components(context: &BlockPlaceContext<'_>, pos: BlockPos) {
        let Some(block_entity) = context.world.get_block_entity(pos) else {
            return;
        };
        context
            .source()
            .with_item(|stack| block_entity.apply_components_from_item_stack(stack));
        block_entity.set_changed();
    }

    pub(super) fn place_block(context: &BlockPlaceContext<'_>, state: BlockStateId) -> bool {
        context
            .world
            .set_block(context.place_pos(), state, Self::PLACE_BLOCK_FLAGS)
    }

    pub(super) fn get_state_for_placement(
        &self,
        context: &BlockPlaceContext<'_>,
    ) -> Option<BlockStateId> {
        let behavior = BLOCK_BEHAVIORS.get_behavior(self.block);
        behavior.get_state_for_placement(context)
    }
}

impl ItemBehavior for BlockItem {
    fn use_on(&self, context: &mut UseOnContext) -> InteractionResult {
        self.place(context.build_place_context())
    }

    fn can_fit_inside_container_items(&self) -> bool {
        BLOCK_BEHAVIORS
            .get_behavior(self.block)
            .fits_inside_container_items()
    }

    fn on_destroyed(&self, item_entity: &ItemEntity) {
        let mut stack = item_entity.item();
        let Some(contents) = stack.get(CONTAINER).cloned() else {
            return;
        };
        stack.set(CONTAINER, ItemContainerContents::empty());
        item_entity.set_item(stack);
        item_entity.on_container_destroyed(contents.items().iter().flatten());
    }
}

/// Behavior for double-high block items (doors, tall flowers, etc.).
///
/// Vanilla's `DoubleHighBlockItem` extends `BlockItem` and overrides `placeBlock`
/// to place the upper half block above the lower half.
///
/// The `_block` field is read by the build script via `#[json_arg]` to generate constructor
/// calls from `classes.json`. The actual value is forwarded into `base`.
#[item_behavior]
pub struct DoubleHighBlockItem {
    #[json_arg(vanilla_blocks, json = "block")]
    _block: BlockRef,
    base: BlockItem,
}

impl DoubleHighBlockItem {
    const PREPARE_UPPER_FLAGS: UpdateFlags =
        UpdateFlags::UPDATE_ALL_IMMEDIATE.union(UpdateFlags::UPDATE_KNOWN_SHAPE);

    /// Creates a new double-high block item behavior for the given block.
    #[must_use]
    pub const fn new(block: BlockRef) -> Self {
        Self {
            _block: block,
            base: BlockItem::new(block),
        }
    }

    fn place_block(context: &BlockPlaceContext<'_>, state: BlockStateId) -> bool {
        let above = context.place_pos().above();
        let above_state = if get_fluid_state(context.world, above).is_water() {
            vanilla_blocks::WATER.default_state()
        } else {
            vanilla_blocks::AIR.default_state()
        };
        let _ = context
            .world
            .set_block(above, above_state, Self::PREPARE_UPPER_FLAGS);

        BlockItem::place_block(context, state)
    }
}

impl ItemBehavior for DoubleHighBlockItem {
    fn use_on(&self, context: &mut UseOnContext) -> InteractionResult {
        self.base
            .place_with(context.build_place_context(), Self::place_block)
    }

    fn on_destroyed(&self, item_entity: &ItemEntity) {
        self.base.on_destroyed(item_entity);
    }
}
