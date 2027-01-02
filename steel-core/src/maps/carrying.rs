use std::{slice, sync::Arc};

use rustc_hash::FxHashMap;

use steel_math::DEGREE_90;
use steel_registry::{
    REGISTRY, TaggedRegistryExt,
    data_components::vanilla_components::{MAP_DECORATIONS, MAP_ID},
    equipment::EquipmentSlot,
    item_stack::ItemStack,
    vanilla_map_decoration_types,
};
use steel_utils::{Identifier, locks::SyncMutex};

use super::{MapFrame, MapItemSavedData};
use crate::{
    behavior::ITEM_BEHAVIORS,
    entity::{Entity, ItemFrame},
    inventory::{container::Container, equipment::EntityEquipment},
    player::Player,
};

struct Carrier {
    player: Arc<Player>,
    has_map: bool,
    invisible: bool,
}

type CarrierSnapshot = FxHashMap<*const Player, Carrier>;

impl Carrier {
    fn capture(player: Arc<Player>, map_stack: &ItemStack) -> Self {
        let inventory = player.inventory.lock();
        let has_map = inventory
            .items()
            .iter()
            .any(|stack| stack.is(map_stack.item()) && stack.get(MAP_ID) == map_stack.get(MAP_ID));
        let tag = Identifier::vanilla_static("map_invisibility_equipment");
        let invisible = EquipmentSlot::ALL
            .into_iter()
            .filter(|slot| !matches!(slot, EquipmentSlot::MainHand | EquipmentSlot::OffHand))
            .any(|slot| {
                let item = inventory.get_ref(slot);
                REGISTRY.items.is_in_tag(item.item(), &tag)
            });
        drop(inventory);
        Self {
            player,
            has_map,
            invisible,
        }
    }
}

impl MapItemSavedData {
    /// Updates shared marker state without holding a map lock while reading
    /// player inventories; crafting may acquire these locks in the other order.
    pub fn tick_carried_by(
        data: &Arc<SyncMutex<Self>>,
        player: Arc<Player>,
        stack: &ItemStack,
        frame: Option<MapFrame>,
    ) {
        let carriers = Self::capture_carriers(data, slice::from_ref(&player), stack);
        data.lock()
            .update_carried_by(&player, stack, frame.as_ref(), &carriers);
    }

    fn capture_carriers(
        data: &SyncMutex<Self>,
        viewers: &[Arc<Player>],
        stack: &ItemStack,
    ) -> CarrierSnapshot {
        let tracked = data
            .lock()
            .carried_by
            .iter()
            .filter_map(|holder| holder.player.upgrade())
            .collect::<Vec<_>>();
        let mut carriers = CarrierSnapshot::default();
        for player in tracked.into_iter().chain(viewers.iter().map(Arc::clone)) {
            carriers
                .entry(Arc::as_ptr(&player))
                .or_insert_with(|| Carrier::capture(player, stack));
        }
        carriers
    }

    fn update_carried_by(
        &mut self,
        player: &Arc<Player>,
        stack: &ItemStack,
        frame: Option<&MapFrame>,
        carriers: &CarrierSnapshot,
    ) {
        self.register_holder(player);
        let tracking_position = self.tracking_position && !self.awaits_target();
        if carriers
            .get(&Arc::as_ptr(player))
            .is_some_and(|carrier| !carrier.has_map)
        {
            self.remove_decoration(player.gameprofile.name());
        }
        let mut index = 0;
        while index < self.carried_by.len() {
            let holder = &self.carried_by[index];
            let Some(carrier) = carriers.get(&holder.player.as_ptr()) else {
                // A live holder can register while this update reads inventories.
                if holder.player.strong_count() == 0 {
                    let holder = self.carried_by.remove(index);
                    self.remove_decoration(&holder.name);
                }
                index += 1;
                continue;
            };
            let name = carrier.player.gameprofile.name();
            if carrier.player.is_removed() || (frame.is_none() && !carrier.has_map) {
                self.carried_by.remove(index);
                self.remove_decoration(name);
            } else if frame.is_none() && tracking_position {
                let world = carrier.player.get_world();
                if world.key == self.dimension {
                    let position = carrier.player.position();
                    let nether_time =
                        (self.dimension.path.as_ref() == "the_nether").then(|| world.game_time());
                    self.add_decoration(
                        &vanilla_map_decoration_types::PLAYER,
                        name.to_owned(),
                        position.x,
                        position.z,
                        f64::from(carrier.player.rotation().0),
                        nether_time,
                        None,
                    );
                }
            }
            if carrier.invisible && !Arc::ptr_eq(&carrier.player, player) {
                self.remove_decoration(name);
            }
            index += 1;
        }
        if let Some(frame) = frame.filter(|_| tracking_position) {
            if let Some(previous) = self.frames.get(&frame.pos.0.to_array())
                && previous.entity_id != frame.entity_id
            {
                let key = format!("frame-{}", previous.entity_id);
                self.remove_decoration(&key);
            }
            let nether_time = (self.dimension.path.as_ref() == "the_nether")
                .then(|| player.get_world().game_time());
            self.add_decoration(
                &vanilla_map_decoration_types::FRAME,
                format!("frame-{}", frame.entity_id),
                f64::from(frame.pos.0.x),
                f64::from(frame.pos.0.z),
                f64::from(frame.rotation),
                nether_time,
                None,
            );
            if self.frames.get(&frame.pos.0.to_array()) != Some(frame) {
                self.frames.insert(frame.pos.0.to_array(), frame.clone());
                self.mark_dirty();
            }
        }
        if let Some(decorations) = stack.get(MAP_DECORATIONS) {
            // TODO: Preserve vanilla item decoration order so overlapping markers layer correctly.
            for (key, entry) in decorations.decorations() {
                if self.decorations.iter().any(|(existing, _)| existing == key) {
                    continue;
                }
                let world = player.get_world();
                let nether_time =
                    (self.dimension.path.as_ref() == "the_nether").then(|| world.game_time());
                self.add_decoration(
                    entry.decoration_type().value(),
                    key.to_owned(),
                    entry.x(),
                    entry.z(),
                    f64::from(entry.rotation()),
                    nether_time,
                    None,
                );
            }
        }
    }

    /// Removes a frame marker when its displayed map or attachment is removed.
    pub fn removed_from_frame(&mut self, frame: &MapFrame) {
        self.remove_decoration(&format!("frame-{}", frame.entity_id));
        self.frames.remove(&frame.pos.0.to_array());
        self.mark_dirty();
    }

    pub(crate) fn synchronize_frame(frame: &dyn ItemFrame) {
        let mut stack = frame.item();
        if !ITEM_BEHAVIORS.get_behavior(stack.item()).is_map_item() {
            return;
        }
        let Some(world) = frame.level() else {
            return;
        };
        let Some(id) = stack.get(MAP_ID).copied() else {
            return;
        };
        let Some(data) = world.get_map_data(id) else {
            return;
        };
        if data.lock().apply_exploration_result(&mut stack) {
            frame.replace_map(stack.clone());
            if !stack.has(MAP_ID) {
                return;
            }
        }
        let marker = MapFrame {
            pos: frame.block_position(),
            rotation: frame.direction().get_2d_data_value() * DEGREE_90 as i32,
            entity_id: frame.id(),
        };
        let mut players = Vec::new();
        world.players.iter_players(|_, player| {
            players.push(Arc::clone(player));
            true
        });
        if players.is_empty() {
            return;
        }
        let carriers = Self::capture_carriers(&data, &players, &stack);
        for player in players {
            let packet = {
                let mut data = data.lock();
                data.update_carried_by(&player, &stack, Some(&marker), &carriers);
                data.update_packet(id, &player)
            };
            if let Some(packet) = packet {
                player.send_packet(packet);
            }
        }
    }
}
