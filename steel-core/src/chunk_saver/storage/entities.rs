use std::{collections::BTreeSet, sync::Arc};

use simdnbt::{
    borrow::{BaseNbtCompound as BorrowedNbtCompound, NbtCompound as BorrowedNbtCompoundView},
    owned::{NbtList, NbtTag},
};

use steel_registry::entity_type::EntityTypeRef;
use steel_utils::nbt::NbtValueInput as _;

use super::*;
use crate::entity::clamp_loaded_entity_position;
use crate::entity::prelude::*;

fn nbt_bool(value: bool) -> NbtTag {
    NbtTag::Byte(i8::from(value))
}

fn read_nbt_dvec3(nbt: &BorrowedNbtCompoundView<'_, '_>, key: &str) -> Option<DVec3> {
    let doubles = nbt.list(key)?.doubles()?;
    Some(DVec3::new(
        *doubles.first()?,
        *doubles.get(1)?,
        *doubles.get(2)?,
    ))
}

fn read_nbt_rotation(nbt: &BorrowedNbtCompoundView<'_, '_>, key: &str) -> Option<(f32, f32)> {
    let floats = nbt.list(key)?.floats()?;
    Some((*floats.first()?, *floats.get(1)?))
}

fn insert_short_or_int(nbt: &mut NbtCompound, key: &str, value: i32) {
    if let Ok(short) = i16::try_from(value) {
        nbt.insert(key, NbtTag::Short(short));
    } else {
        nbt.insert(key, NbtTag::Int(value));
    }
}

impl PersistentEntity {
    fn edit_nbt(&mut self, edit: impl FnOnce(&mut NbtCompound)) {
        let mut compound = if self.nbt_data.is_empty() {
            NbtCompound::new()
        } else if let Ok(borrowed) = read_borrowed_compound(&mut Cursor::new(&self.nbt_data)) {
            BorrowedNbtCompoundView::from(&borrowed).to_owned()
        } else {
            NbtCompound::new()
        };
        edit(&mut compound);
        self.nbt_data.clear();
        if !compound.is_empty() {
            compound.write(&mut self.nbt_data);
        }
    }

    /// Updates the persisted `Rotation` tag in `nbt_data`.
    pub(crate) fn set_rotation(&mut self, rotation: [f32; 2]) {
        self.edit_nbt(|nbt| {
            if rotation == [0.0, 0.0] {
                nbt.remove("Rotation");
            } else {
                nbt.insert("Rotation", NbtList::Float(vec![rotation[0], rotation[1]]));
            }
        });
    }

    /// Updates the persisted `Motion` tag in `nbt_data`.
    pub(crate) fn set_motion(&mut self, motion: [f64; 3]) {
        self.edit_nbt(|nbt| {
            if motion == [0.0, 0.0, 0.0] {
                nbt.remove("Motion");
            } else {
                nbt.insert(
                    "Motion",
                    NbtList::Double(vec![motion[0], motion[1], motion[2]]),
                );
            }
        });
    }

    /// Reads the persisted `Rotation` tag, defaulting to `[0.0, 0.0]`.
    #[cfg(test)]
    pub(crate) fn rotation(&self) -> [f32; 2] {
        if self.nbt_data.is_empty() {
            return [0.0, 0.0];
        }
        let Ok(borrowed) = read_borrowed_compound(&mut Cursor::new(&self.nbt_data)) else {
            return [0.0, 0.0];
        };
        let (yaw, pitch) = read_nbt_rotation(&BorrowedNbtCompoundView::from(&borrowed), "Rotation")
            .unwrap_or((0.0, 0.0));
        [yaw, pitch]
    }

    /// Reads the persisted `Motion` tag, defaulting to `[0.0, 0.0, 0.0]`.
    #[cfg(test)]
    pub(crate) fn motion(&self) -> [f64; 3] {
        if self.nbt_data.is_empty() {
            return [0.0, 0.0, 0.0];
        }
        let Ok(borrowed) = read_borrowed_compound(&mut Cursor::new(&self.nbt_data)) else {
            return [0.0, 0.0, 0.0];
        };
        read_nbt_dvec3(&BorrowedNbtCompoundView::from(&borrowed), "Motion")
            .unwrap_or(DVec3::ZERO)
            .to_array()
    }
}

impl ChunkStorage {
    pub(crate) fn entities_to_persistent(entities: &[SharedEntity]) -> Vec<PersistentEntity> {
        let mut visited = FxHashSet::default();
        entities
            .iter()
            .filter(|entity| !entity.is_passenger())
            .filter_map(|entity| {
                Self::entity_to_persistent(entity, &mut visited, EntityPersistenceMode::ChunkSave)
            })
            .collect()
    }

    pub(crate) fn entity_tree_to_persistent(entity: &SharedEntity) -> Option<PersistentEntity> {
        let mut visited = FxHashSet::default();
        Self::entity_to_persistent(entity, &mut visited, EntityPersistenceMode::ChunkSave)
    }

    pub(crate) fn entity_to_dimension_transition_persistent(
        entity: &SharedEntity,
    ) -> Option<PersistentEntity> {
        let mut visited = FxHashSet::default();
        Self::entity_to_persistent(
            entity,
            &mut visited,
            EntityPersistenceMode::DimensionTransition,
        )
    }

    fn save_data_from_nbt(
        nbt: &BorrowedNbtCompoundView<'_, '_>,
        uuid: uuid::Uuid,
    ) -> EntityBaseSaveData {
        let mut save_data = EntityBaseSaveData::new();
        if let Some(air_supply) = nbt.int_value("Air") {
            save_data.air_supply = air_supply;
        }
        save_data.portal_cooldown = nbt.int_value("PortalCooldown").unwrap_or(0);
        save_data.no_gravity = nbt.byte_value("NoGravity").is_some_and(|v| v != 0);
        save_data.invulnerable = nbt.byte_value("Invulnerable").is_some_and(|v| v != 0);
        if let Some(tag) = nbt.get("CustomName") {
            let custom_name = TextComponent::from_nbt(&tag.to_owned());
            if custom_name.is_none() {
                tracing::warn!(
                    ?uuid,
                    "Failed to decode entity custom name, defaulting to no custom name"
                );
            }
            save_data.custom_name = custom_name;
        }
        save_data.custom_name_visible = nbt.byte_value("CustomNameVisible").is_some_and(|v| v != 0);
        save_data.silent = nbt.byte_value("Silent").is_some_and(|v| v != 0);
        save_data.glowing = nbt.byte_value("Glowing").is_some_and(|v| v != 0);
        if let Some(tags) = nbt.list("Tags").and_then(|list| list.strings()) {
            save_data.tags = tags
                .iter()
                .take(MAX_ENTITY_TAGS)
                .map(|tag| tag.to_str().into_owned())
                .collect::<BTreeSet<_>>();
        }
        save_data.custom_data = nbt.compound("data").map_or_default(|data| data.to_owned());
        save_data
    }

    fn write_base_entity_nbt(
        nbt: &mut NbtCompound,
        velocity: DVec3,
        (yaw, pitch): (f32, f32),
        fall_distance: f64,
        fire_freeze: EntityFireFreezeState,
        on_ground: bool,
        save_data: &EntityBaseSaveData,
    ) {
        if velocity != DVec3::ZERO {
            nbt.insert(
                "Motion",
                NbtList::Double(vec![velocity.x, velocity.y, velocity.z]),
            );
        }
        if yaw != 0.0 || pitch != 0.0 {
            nbt.insert("Rotation", NbtList::Float(vec![yaw, pitch]));
        }
        if fall_distance != 0.0 {
            nbt.insert("fall_distance", fall_distance);
        }
        if fire_freeze.remaining_fire_ticks() != 0 {
            insert_short_or_int(nbt, "Fire", fire_freeze.remaining_fire_ticks());
        }
        insert_short_or_int(nbt, "Air", save_data.air_supply);
        if on_ground {
            nbt.insert("OnGround", nbt_bool(true));
        }
        if save_data.invulnerable {
            nbt.insert("Invulnerable", nbt_bool(true));
        }
        if save_data.portal_cooldown != 0 {
            nbt.insert("PortalCooldown", save_data.portal_cooldown);
        }
        if let Some(custom_name) = &save_data.custom_name {
            nbt.insert("CustomName", custom_name.to_codec_nbt());
        }
        if save_data.custom_name_visible {
            nbt.insert("CustomNameVisible", nbt_bool(true));
        }
        if save_data.silent {
            nbt.insert("Silent", nbt_bool(true));
        }
        if save_data.no_gravity {
            nbt.insert("NoGravity", nbt_bool(true));
        }
        if save_data.glowing {
            nbt.insert("Glowing", nbt_bool(true));
        }
        if fire_freeze.ticks_frozen() != 0 {
            nbt.insert("TicksFrozen", fire_freeze.ticks_frozen());
        }
        if fire_freeze.has_visual_fire() {
            nbt.insert("HasVisualFire", nbt_bool(true));
        }
        if !save_data.tags.is_empty() {
            nbt.insert(
                "Tags",
                NbtList::from(save_data.tags.iter().cloned().collect::<Vec<_>>()),
            );
        }
        if !save_data.custom_data.is_empty() {
            nbt.insert("data", NbtTag::Compound(save_data.custom_data.clone()));
        }
    }

    pub(super) fn entity_to_persistent(
        entity: &SharedEntity,
        visited: &mut FxHashSet<i32>,
        mode: EntityPersistenceMode,
    ) -> Option<PersistentEntity> {
        if !Self::entity_should_persist(entity.as_ref(), mode) {
            return None;
        }

        if !visited.insert(entity.id()) {
            tracing::warn!(
                uuid = ?entity.uuid(),
                "Entity passenger tree contains duplicate entity id {}, skipping duplicate save",
                entity.id()
            );
            return None;
        }

        let pos = entity.position();
        let stored_pos = if let Some(vehicle) = entity.vehicle() {
            let vehicle_pos = vehicle.position();
            DVec3::new(vehicle_pos.x, pos.y, vehicle_pos.z)
        } else {
            pos
        };

        if !stored_pos.x.is_finite() || !stored_pos.y.is_finite() || !stored_pos.z.is_finite() {
            tracing::warn!(
                uuid = ?entity.uuid(),
                "Entity has non-finite position {:?}, skipping save",
                stored_pos
            );
            return None;
        }

        let passengers = entity
            .passengers()
            .iter()
            .filter_map(|passenger| Self::entity_to_persistent(passenger, visited, mode))
            .collect();

        Some(PersistentEntity {
            passengers,
            ..Self::entity_alone_to_persistent(entity.as_ref(), stored_pos)
        })
    }

    /// Captures `entity` at `stored_pos` without its passengers, whether or
    /// not its type is saved with chunks.
    pub(crate) fn entity_alone_to_persistent(
        entity: &dyn Entity,
        stored_pos: DVec3,
    ) -> PersistentEntity {
        let mut nbt = NbtCompound::new();
        Self::write_base_entity_nbt(
            &mut nbt,
            entity.velocity(),
            entity.rotation(),
            entity.fall_distance(),
            entity.fire_freeze_state(),
            entity.on_ground(),
            &entity.base().save_data(),
        );
        entity.save_additional(&mut nbt);
        let nbt_data = if nbt.is_empty() {
            Vec::new()
        } else {
            let mut bytes = Vec::new();
            nbt.write(&mut bytes);
            bytes
        };

        PersistentEntity {
            entity_type: entity.entity_type().key.clone(),
            uuid: *entity.uuid().as_bytes(),
            pos: [stored_pos.x, stored_pos.y, stored_pos.z],
            nbt_data,
            passengers: Vec::new(),
        }
    }

    /// The saved form of a newly created entity of `entity_type` that has not
    /// been placed anywhere.
    pub(crate) fn new_persistent_entity(entity_type: EntityTypeRef) -> PersistentEntity {
        PersistentEntity {
            entity_type: entity_type.key.clone(),
            uuid: *uuid::Uuid::nil().as_bytes(),
            pos: [0.0, 0.0, 0.0],
            nbt_data: Vec::new(),
            passengers: Vec::new(),
        }
    }

    pub(super) fn entity_should_save(entity: &dyn Entity) -> bool {
        (!entity.is_removed()
            || entity
                .removal_reason()
                .is_some_and(RemovalReason::should_save))
            && entity.entity_type().can_serialize
    }

    pub(super) fn entity_should_persist(entity: &dyn Entity, mode: EntityPersistenceMode) -> bool {
        match mode {
            EntityPersistenceMode::ChunkSave => Self::entity_should_save(entity),
            EntityPersistenceMode::DimensionTransition => !entity.is_removed(),
        }
    }

    /// Converts a runtime section to persistent format.
    pub(super) fn persistent_block_entity_pos(
        persistent: &PersistentBlockEntity,
        chunk_pos: ChunkPos,
    ) -> BlockPos {
        let abs_x = chunk_pos.0.x * 16 + i32::from(persistent.x);
        let abs_z = chunk_pos.0.y * 16 + i32::from(persistent.z);
        BlockPos::new(abs_x, i32::from(persistent.y), abs_z)
    }

    /// Converts a persistent block entity to runtime format.
    pub(super) fn persistent_to_block_entity(
        persistent: &PersistentBlockEntity,
        chunk_pos: ChunkPos,
        chunk: FullChunkRef<'_>,
    ) -> Option<SharedBlockEntity> {
        let pos = Self::persistent_block_entity_pos(persistent, chunk_pos);
        let state = chunk.get_block_state(pos);
        Self::persistent_to_block_entity_at(persistent, pos, chunk.level_weak(), state)
    }

    pub(super) fn persistent_to_block_entity_at(
        persistent: &PersistentBlockEntity,
        pos: BlockPos,
        level: Weak<World>,
        state: BlockStateId,
    ) -> Option<SharedBlockEntity> {
        // Look up the block entity type
        let block_entity_type_key = persistent.entity_type.as_ref()?;
        let block_entity_type = REGISTRY.block_entity_types.by_key(block_entity_type_key)?;

        if !block_entity_type.is_valid(state.get_block()) {
            log::warn!(
                "Skipping block entity {} at {pos:?}: block {} does not accept that type",
                block_entity_type.key,
                state.get_block().key,
            );
            return None;
        }

        // Parse and load NBT data
        if persistent.nbt_data.is_empty() {
            // No NBT data, just create the entity without loading
            Some(BLOCK_ENTITIES.create_or_unimplemented(block_entity_type, level, pos, state))
        } else {
            // Parse NBT from bytes as borrowed
            let Ok(nbt) = read_borrowed_compound(&mut Cursor::new(&persistent.nbt_data)) else {
                log::warn!(
                    "Skipping block entity {} at {pos:?}: malformed NBT",
                    block_entity_type.key,
                );
                return None;
            };

            // Create the block entity and load NBT
            Some(BLOCK_ENTITIES.create_and_load_or_unimplemented(
                block_entity_type,
                level,
                pos,
                state,
                &nbt,
            ))
        }
    }

    /// Converts a persistent entity tree to runtime format.
    pub(crate) fn persistent_to_entity_tree_at_level(
        persistent: &PersistentEntity,
        chunk_pos: ChunkPos,
        level: &Weak<World>,
    ) -> Vec<SharedEntity> {
        let mut entities = Vec::new();
        let Some(entity) = Self::persistent_to_entity_at_level(persistent, chunk_pos, level) else {
            return entities;
        };

        entities.push(Arc::clone(&entity));
        for persistent_passenger in &persistent.passengers {
            Self::load_persistent_passenger_tree(
                persistent_passenger,
                chunk_pos,
                level,
                &entity,
                &mut entities,
            );
        }
        entities
    }

    pub(super) fn load_persistent_passenger_tree(
        persistent: &PersistentEntity,
        chunk_pos: ChunkPos,
        level: &Weak<World>,
        vehicle: &SharedEntity,
        entities: &mut Vec<SharedEntity>,
    ) {
        let Some(passenger) = Self::persistent_to_entity_at_level(persistent, chunk_pos, level)
        else {
            return;
        };

        EntityBase::restore_passenger_relationship(vehicle, &passenger);
        entities.push(Arc::clone(&passenger));
        for persistent_passenger in &persistent.passengers {
            Self::load_persistent_passenger_tree(
                persistent_passenger,
                chunk_pos,
                level,
                &passenger,
                entities,
            );
        }
    }

    /// Converts one persistent entity to runtime format without loading passengers.
    pub(super) fn persistent_to_entity_at_level(
        persistent: &PersistentEntity,
        chunk_pos: ChunkPos,
        level: &Weak<World>,
    ) -> Option<SharedEntity> {
        let uuid = uuid::Uuid::from_bytes(persistent.uuid);
        Self::with_entity_nbt(persistent, uuid, |nbt| {
            let request =
                Self::entity_load_request(persistent, &BorrowedNbtCompoundView::from(nbt), level)?;

            // Validate position is within expected chunk (sanity check)
            let expected_chunk = ChunkPos::from_entity_pos(request.position);
            if chunk_pos != expected_chunk {
                tracing::warn!(
                    ?uuid,
                    "Entity position {:?} doesn't match chunk {:?}, loading anyway",
                    request.position,
                    chunk_pos
                );
            }

            ENTITIES.create_and_load(request, nbt)
        })?
    }

    /// Replaces the saved state of the live `entity` with `persistent`: its
    /// base fields and everything [`Entity::load_additional`] reads. With
    /// `restore_location` the entity also returns to where it was saved.
    ///
    /// Returns `false`, leaving `entity` untouched, when `persistent` cannot
    /// be read.
    pub(crate) fn restore_entity(
        entity: &dyn Entity,
        persistent: &PersistentEntity,
        restore_location: bool,
    ) -> bool {
        Self::with_entity_nbt(persistent, entity.uuid(), |nbt| {
            let Some(request) = Self::entity_load_request(
                persistent,
                &BorrowedNbtCompoundView::from(nbt),
                &Weak::new(),
            ) else {
                return false;
            };
            // The live entity keeps its own type, identity and world.
            let EntityLoadRequest {
                entity_type: _,
                position,
                uuid: _,
                velocity,
                rotation,
                fall_distance,
                fire_freeze,
                on_ground,
                save_data,
                world: _,
            } = request;

            if restore_location {
                entity.base().set_position_local(position);
                entity.set_rotation(rotation);
                entity.set_velocity(velocity);
                entity.set_on_ground(on_ground);
            }
            entity.set_fall_distance(if restore_location { fall_distance } else { 0.0 });
            entity.base().set_fire_freeze_state(fire_freeze);
            entity.sync_base_fire_freeze_entity_data();
            entity.base().replace_save_data(save_data);
            entity.load_additional(nbt.into());
            entity.sync_base_entity_data();
            true
        })
        .unwrap_or(false)
    }

    /// Validates the base fields of a saved entity.
    fn entity_load_request(
        persistent: &PersistentEntity,
        nbt: &BorrowedNbtCompoundView<'_, '_>,
        level: &Weak<World>,
    ) -> Option<EntityLoadRequest> {
        use uuid::Uuid;

        let stored_pos = DVec3::new(persistent.pos[0], persistent.pos[1], persistent.pos[2]);
        let mut velocity = read_nbt_dvec3(nbt, "Motion").unwrap_or(DVec3::ZERO);
        let rotation = read_nbt_rotation(nbt, "Rotation").unwrap_or((0.0, 0.0));
        let uuid = Uuid::from_bytes(persistent.uuid);

        if !stored_pos.x.is_finite() || !stored_pos.y.is_finite() || !stored_pos.z.is_finite() {
            tracing::warn!(
                ?uuid,
                "Entity has non-finite position {:?}, skipping load",
                stored_pos
            );
            return None;
        }

        if !rotation.0.is_finite() || !rotation.1.is_finite() {
            tracing::warn!(
                ?uuid,
                "Entity has non-finite rotation {rotation:?}, skipping load"
            );
            return None;
        }

        // Clamp non-finite or > 10.0 motion values to 0 (vanilla behavior to prevent corruption)
        if !velocity.x.is_finite() || velocity.x.abs() > 10.0 {
            velocity.x = 0.0;
        }
        if !velocity.y.is_finite() || velocity.y.abs() > 10.0 {
            velocity.y = 0.0;
        }
        if !velocity.z.is_finite() || velocity.z.abs() > 10.0 {
            velocity.z = 0.0;
        }
        let raw_fall_distance = nbt.double_value("fall_distance").unwrap_or(0.0);
        let fall_distance = if raw_fall_distance.is_finite() {
            raw_fall_distance
        } else {
            0.0
        };

        Some(EntityLoadRequest {
            entity_type: REGISTRY.entity_types.by_key(&persistent.entity_type)?,
            position: clamp_loaded_entity_position(stored_pos),
            uuid,
            velocity,
            rotation,
            fall_distance,
            fire_freeze: EntityFireFreezeState::from_parts(
                nbt.int_value("Fire").unwrap_or(0),
                nbt.int_value("TicksFrozen").unwrap_or(0),
                false,
                false,
                nbt.byte_value("HasVisualFire").is_some_and(|v| v != 0),
            ),
            on_ground: nbt.byte_value("OnGround").is_some_and(|v| v != 0),
            save_data: Self::save_data_from_nbt(nbt, uuid),
            world: Weak::clone(level),
        })
    }

    /// Runs `f` with the saved type-specific NBT of `persistent`, or returns
    /// `None` when it cannot be parsed.
    fn with_entity_nbt<R>(
        persistent: &PersistentEntity,
        uuid: uuid::Uuid,
        f: impl FnOnce(&BorrowedNbtCompound<'_>) -> R,
    ) -> Option<R> {
        let nbt_bytes = if persistent.nbt_data.is_empty() {
            // Empty compound body for `simdnbt::borrow::read_compound`.
            &[0x00][..]
        } else {
            &persistent.nbt_data[..]
        };

        let Ok(nbt) = read_borrowed_compound(&mut Cursor::new(nbt_bytes)) else {
            tracing::warn!(?uuid, "Failed to parse entity NBT, skipping");
            return None;
        };
        Some(f(&nbt))
    }
}
