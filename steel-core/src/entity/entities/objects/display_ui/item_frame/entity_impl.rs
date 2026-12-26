use glam::DVec3;
use simdnbt::{borrow::NbtCompound as BorrowedNbtCompoundView, owned::NbtCompound};

use steel_registry::{
    data_components::vanilla_components::MAP_ID, item_stack::ItemStack, sound_events,
    vanilla_damage_type_tags::DamageTypeTag, vanilla_entities, vanilla_game_events,
};
use steel_utils::{
    Direction,
    nbt::{NbtNumeric, NbtValueInput},
    types::InteractionHand,
};

use super::ItemFrameEntity;
use crate::{
    behavior::InteractionResult,
    entity::{
        EntityProps, EntityTable, HangingEntity, ItemFrame, block_attached, damage::DamageSource,
        entity, prelude::*,
    },
    maps::MapItemSavedData,
    physics::{MoveResult, MoverType},
    player::Player,
    world::World,
};

impl EntityTable for ItemFrameEntity {
    type Layer = BlockAttachedLayer;
    const ENTITY: EntityProps<Self> = EntityProps {
        spawn_data: |frame| frame.direction().get_3d_data_value(),
        hurt: Self::entity_hurt,
        kill: Self::entity_kill,
        interact: Self::entity_interact,
        get_pick_result: Self::entity_get_pick_result,
        push_impulse: Self::entity_push_impulse,
        move_entity: Self::entity_move_entity,
        ..block_attached::entity_props()
    };
}

impl ItemFrameEntity {
    fn entity_hurt(&self, world: &World, source: &DamageSource, amount: f32) -> bool {
        if self.frame_state.lock().fixed {
            return (source.bypasses_invulnerability() || source.is_creative_player())
                && block_attached::hurt(self, world, source, amount);
        }
        if self.is_invulnerable_to_base(source) {
            return false;
        }
        if !source.is(DamageTypeTag::IS_EXPLOSION) && !self.item().is_empty() {
            self.drop_contents(source.causing_entity().map(AsRef::as_ref), false);
            self.game_event_with_source_entity(
                &vanilla_game_events::BLOCK_CHANGE,
                source.causing_entity().map(AsRef::as_ref),
            );
            self.play_sound(
                if self.entity_type == &vanilla_entities::GLOW_ITEM_FRAME {
                    &sound_events::ENTITY_GLOW_ITEM_FRAME_REMOVE_ITEM
                } else {
                    &sound_events::ENTITY_ITEM_FRAME_REMOVE_ITEM
                },
                1.0,
                1.0,
            );
            return true;
        }
        block_attached::hurt(self, world, source, amount)
    }

    fn entity_kill(&self, world: &World) {
        self.remove_framed_map(&self.item());
        entity::kill(self, world);
    }

    fn entity_interact(
        &self,
        player: &Player,
        hand: InteractionHand,
        _location: DVec3,
    ) -> InteractionResult {
        if self.frame_state.lock().fixed {
            return InteractionResult::Pass;
        }
        if self.item().is_empty() {
            let item = player.inventory.lock().get_item_in_hand(hand).clone();
            if item.is_empty() || self.is_removed() {
                return InteractionResult::Pass;
            }
            if let Some(world) = self.level()
                && let Some(id) = item.get(MAP_ID)
                && let Some(data) = world.get_map_data(*id)
                && data
                    .lock()
                    .is_tracked_count_over_limit(MapItemSavedData::TRACKED_DECORATION_LIMIT)
            {
                return InteractionResult::Fail;
            }
            self.set_item(item);
            self.game_event_with_source_entity(&vanilla_game_events::BLOCK_CHANGE, Some(player));
            if !player.has_infinite_materials() {
                player.inventory.lock().shrink_item_in_hand(hand, 1);
            }
        } else {
            self.play_sound(
                if self.entity_type == &vanilla_entities::GLOW_ITEM_FRAME {
                    &sound_events::ENTITY_GLOW_ITEM_FRAME_ROTATE_ITEM
                } else {
                    &sound_events::ENTITY_ITEM_FRAME_ROTATE_ITEM
                },
                1.0,
                1.0,
            );
            let rotation = *self.entity_data.lock().rotation.get();
            self.set_rotation(rotation.wrapping_add(1));
            self.game_event_with_source_entity(&vanilla_game_events::BLOCK_CHANGE, Some(player));
        }
        InteractionResult::Success
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "the table entry fixes the signature"
    )]
    fn entity_get_pick_result(&self) -> Option<ItemStack> {
        let item = self.item();
        Some(if item.is_empty() {
            self.frame_item()
        } else {
            item
        })
    }

    fn entity_push_impulse(&self, impulse: DVec3) {
        if !self.frame_state.lock().fixed {
            block_attached::push_impulse(self, impulse);
        }
    }

    fn entity_move_entity(&self, mover_type: MoverType, delta: DVec3) -> Option<MoveResult> {
        if self.frame_state.lock().fixed {
            return None;
        }
        block_attached::move_entity(self, mover_type, delta)
    }

    pub(super) fn save_item_frame(&self, nbt: &mut NbtCompound) {
        let entity_data = self.entity_data.lock();
        let item = entity_data.item.get();
        if !item.is_empty() {
            nbt.insert("Item", item.to_nbt_tag_ref());
        }
        nbt.insert("ItemRotation", *entity_data.rotation.get() as i8);
        nbt.insert("ItemDropChance", self.frame_state.lock().drop_chance);
        nbt.insert(
            "Facing",
            entity_data
                .hanging_entity
                .direction
                .get()
                .get_3d_data_value() as i8,
        );
        drop(entity_data);
        nbt.insert("Invisible", i8::from(self.is_invisible()));
        nbt.insert("Fixed", i8::from(self.frame_state.lock().fixed));
    }

    pub(super) fn load_item_frame(&self, nbt: BorrowedNbtCompoundView<'_, '_>) {
        let item = nbt
            .compound("Item")
            .and_then(|tag| ItemStack::from_borrowed_compound(&tag))
            .unwrap_or_else(ItemStack::empty);
        let previous = self.item();
        if !previous.is_empty() && !ItemStack::matches(&item, &previous) {
            self.remove_framed_map(&previous);
        }
        self.set_item_with_update(item, false);
        self.entity_data
            .lock()
            .rotation
            .set(i32::from(nbt.byte_value("ItemRotation").unwrap_or(0)) % Self::NUM_ROTATIONS);
        self.frame_state.lock().drop_chance = nbt
            .get("ItemDropChance")
            .and_then(|value| value.codec_f32())
            .unwrap_or(1.0);
        self.frame_state.lock().fixed = nbt.byte_value("Fixed").is_some_and(|value| value != 0);
        if let Some(synced) = self.synced_data() {
            synced.set_base_invisible_flag(
                nbt.byte_value("Invisible").is_some_and(|value| value != 0),
            );
        }

        let facing = nbt
            .get("Facing")
            .and_then(|tag| tag.codec_i8())
            .map_or(Direction::Down, |value| {
                Direction::from_3d_data_value(i32::from(value))
            });
        self.set_direction(facing);

        self.recalculate_position_or_warn();
    }
}
