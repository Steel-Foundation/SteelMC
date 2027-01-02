use simdnbt::ToNbtTag;
use text_components::content::{ObjectPlayer, PlayerProperties};
use text_components::{Modifier, TextComponent, format::Color, interactivity::ClickEvent};

use steel_protocol::packets::game::{CSetHeldSlot, SPickItemFromEntity};
use steel_registry::ResolvableProfile;
use steel_registry::item_stack::ItemStack;
use steel_utils::nbt::to_canonical_snbt;
use steel_utils::{Identifier, UuidExt as _, translations};

use super::ENTITY_INTERACTION_RANGE_BUFFER;
use crate::entity::{EntityCast as _, EntityMethods as _};
use crate::permission::PermissionExpr;
use crate::player::player_inventory::PlayerInventory;
use crate::player::{GameProfile, Player};

const FETCH_PROFILE_PERMISSION: PermissionExpr =
    PermissionExpr::key(Identifier::vanilla_static("command.fetchprofile"));

impl Player {
    /// Handles the pick item action on an entity.
    pub fn handle_pick_item_from_entity(&self, packet: SPickItemFromEntity) {
        let world = self.get_world();
        let Some(target) = world.get_accessible_entity_or_part_by_id(packet.entity_id) else {
            return;
        };
        if target.is_removed()
            || !self.is_within_entity_interaction_range(
                target.bounding_box(),
                ENTITY_INTERACTION_RANGE_BUFFER,
            )
        {
            return;
        }

        if let Some(stack) = target.get_pick_result()
            && !stack.is_empty()
        {
            self.try_pick_item(stack);
        }

        if packet.include_data
            && let Some(target) = target.cast::<Player>()
            && self.can_pick_entity_profile()
        {
            self.send_picked_entity_profile(target);
        }
    }

    /// Profile picks require Creative and use Steel's permission for the corresponding command.
    fn can_pick_entity_profile(&self) -> bool {
        self.has_infinite_materials() && self.has_permission(&FETCH_PROFILE_PERMISSION)
    }

    fn send_picked_entity_profile(&self, target: &Player) {
        match profile_feedback(&target.gameprofile, target.display_name()) {
            Ok(message) if self.accepts_command_feedback() => self.send_message(&message),
            Ok(_) => {}
            Err(error) => self.send_message(
                &translations::COMMANDS_FETCHPROFILE_FAILED_TO_SERIALIZE
                    .message([error])
                    .color(Color::Red),
            ),
        }
    }

    /// Selects an existing stack or supplies a new one for players with infinite materials.
    pub(super) fn try_pick_item(&self, stack: ItemStack) {
        let infinite_materials = self.has_infinite_materials();
        let selected = {
            let mut inventory = self.inventory.lock();
            match inventory.find_slot_matching_item(&stack) {
                Some(slot) if PlayerInventory::is_hotbar_slot(slot) => {
                    inventory.set_selected_slot(slot);
                }
                Some(slot) => inventory.pick_slot(slot),
                None if infinite_materials => inventory.add_and_pick_item(stack),
                None => {}
            }
            inventory.get_selected_slot()
        };

        self.send_packet(CSetHeldSlot {
            slot: i32::from(selected),
        });
        self.inventory_menu
            .lock()
            .behavior_mut()
            .broadcast_changes(&self.connection);
    }
}

fn profile_feedback(
    profile: &GameProfile,
    display_name: TextComponent,
) -> Result<TextComponent, &'static str> {
    let profile_snbt = to_canonical_snbt(&ResolvableProfile::from(profile.clone()).to_nbt_tag())
        .ok_or("Invalid profile SNBT")?;

    let head = TextComponent::player_head(
        ObjectPlayer {
            name: Some(profile.name().to_owned().into()),
            properties: profile
                .properties()
                .iter()
                .map(|property| PlayerProperties {
                    name: property.name().to_owned().into(),
                    value: property.value().to_owned().into(),
                    signature: property.signature().map(|value| value.to_owned().into()),
                })
                .collect(),
            ..ObjectPlayer::id(profile.id().to_int_array())
        },
        true,
    );

    let head_snbt = to_canonical_snbt(&head.to_codec_nbt()).ok_or("Invalid player head SNBT")?;
    let give_item = format!("give @s minecraft:player_head[profile={profile_snbt}]");
    let summon_mannequin = format!("summon minecraft:mannequin ~ ~ ~ {{profile:{profile_snbt}}}");

    let actions = [
        (
            translations::COMMANDS_FETCHPROFILE_COPY_COMPONENT.msg(),
            ClickEvent::copy_to_clipboard(profile_snbt),
        ),
        (
            translations::COMMANDS_FETCHPROFILE_GIVE_ITEM.msg(),
            ClickEvent::run_command(give_item),
        ),
        (
            translations::COMMANDS_FETCHPROFILE_SUMMON_MANNEQUIN.msg(),
            ClickEvent::run_command(summon_mannequin),
        ),
        (
            translations::COMMANDS_FETCHPROFILE_COPY_TEXT.message([head.color(Color::White)]),
            ClickEvent::copy_to_clipboard(head_snbt),
        ),
    ];

    let mut clickable = TextComponent::new();
    for (index, (label, event)) in actions.into_iter().enumerate() {
        if index != 0 {
            clickable.children.push(TextComponent::const_plain(" "));
        }

        clickable.children.push(
            translations::CHAT_SQUARE_BRACKETS
                .message([label.color(Color::Green).click_event(event)])
                .component(),
        );
    }

    Ok(translations::COMMANDS_FETCHPROFILE_ENTITY_SUCCESS
        .message([display_name, clickable])
        .component())
}
