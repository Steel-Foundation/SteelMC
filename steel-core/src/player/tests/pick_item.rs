use glam::DVec3;
use text_components::TextComponent;

use steel_protocol::packet_traits::EncodedPacket;
use steel_protocol::packets::game::{CSetHeldSlot, SPickItemFromEntity};
use steel_protocol::utils::ConnectionProtocol;
use steel_registry::data_components::vanilla_components::CUSTOM_NAME;
use steel_registry::{item_stack::ItemStack, vanilla_entities, vanilla_items};
use steel_utils::types::GameType;

use super::MeleeFixture;
use crate::entity::prelude::*;
use crate::inventory::container::Container as _;
use crate::player::player_inventory::PlayerInventory;

#[test]
fn survival_pick_syncs_a_miss_and_moves_only_a_matching_stack() {
    let fixture = MeleeFixture::new("pick_survival");
    let player = &fixture.attacker;
    let pig = fixture.spawn_pig(DVec3::new(2.0, 1.0, 0.0));
    let pick = || {
        player.handle_pick_item_from_entity(SPickItemFromEntity {
            entity_id: pig.id(),
            include_data: false,
        });
    };
    let mut named = ItemStack::new(&vanilla_items::PIG_SPAWN_EGG);
    named.set(CUSTOM_NAME, TextComponent::plain("Truffle"));
    {
        let mut inventory = player.inventory.lock();
        inventory.set_item(0, named);
        inventory.set_selected_slot(2);
    }
    fixture.sent_packets.lock().clear();
    pick();
    assert!(player.inventory.lock().get_selected_item().is_empty());
    let held_slot =
        EncodedPacket::from_bare(CSetHeldSlot { slot: 2 }, None, ConnectionProtocol::Play)
            .expect("held slot should encode");
    assert_eq!(
        fixture.sent_packets.lock()[0].encoded_data.as_slice(),
        held_slot.encoded_data.as_slice()
    );

    let source = PlayerInventory::MAIN.start;
    player.inventory.lock().set_item(
        source,
        ItemStack::with_count(&vanilla_items::PIG_SPAWN_EGG, 4),
    );
    pick();
    let inventory = player.inventory.lock();
    assert_eq!(inventory.get_selected_slot(), 2);
    assert_eq!(
        inventory.get_selected_item(),
        &ItemStack::with_count(&vanilla_items::PIG_SPAWN_EGG, 4)
    );
    assert!(inventory.get_item(source).is_empty());
}

#[test]
fn creative_pick_preserves_the_displaced_hotbar_stack() {
    let fixture = MeleeFixture::new("pick_creative");
    let player = &fixture.attacker;
    let pig = fixture.spawn_pig(DVec3::new(2.0, 1.0, 0.0));
    player.restore_game_modes(GameType::Creative, Some(GameType::Survival));
    player
        .abilities
        .lock()
        .update_for_game_mode(GameType::Creative);
    {
        let mut inventory = player.inventory.lock();
        for slot in PlayerInventory::HOTBAR {
            inventory.set_item(slot, ItemStack::new(&vanilla_items::STONE));
        }
        inventory.set_selected_slot(3);
        inventory.set_selected_item(ItemStack::with_count(&vanilla_items::DIRT, 8));
    }

    player.handle_pick_item_from_entity(SPickItemFromEntity {
        entity_id: pig.id(),
        include_data: true,
    });
    let inventory = player.inventory.lock();
    assert_eq!(inventory.get_selected_slot(), 3);
    assert_eq!(
        inventory.get_selected_item(),
        &ItemStack::new(&vanilla_items::PIG_SPAWN_EGG)
    );
    assert_eq!(
        inventory.get_item(PlayerInventory::MAIN.start),
        &ItemStack::with_count(&vanilla_items::DIRT, 8)
    );
}

#[test]
fn pick_item_reach_is_strict_and_measured_to_the_nearest_hitbox_face() {
    const SURVIVAL_PICK_RANGE: f64 = 6.0;
    let fixture = MeleeFixture::new("pick_entity_range");
    let half_width = f64::from(vanilla_entities::PIG.dimensions.half_width());
    let at_limit = fixture.spawn_pig(DVec3::new(SURVIVAL_PICK_RANGE + half_width, 1.0, 0.0));
    let in_range = fixture.spawn_pig(DVec3::new(SURVIVAL_PICK_RANGE + half_width / 2.0, 1.0, 0.0));
    let pick = |entity_id| {
        fixture
            .attacker
            .handle_pick_item_from_entity(SPickItemFromEntity {
                entity_id,
                include_data: false,
            });
    };

    fixture.sent_packets.lock().clear();
    pick(at_limit.id());
    assert!(fixture.sent_packets.lock().is_empty());
    pick(in_range.id());
    assert!(!fixture.sent_packets.lock().is_empty());
}
