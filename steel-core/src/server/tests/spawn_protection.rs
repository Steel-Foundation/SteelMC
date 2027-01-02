use std::{convert::Infallible, slice, sync::Arc};

use tokio::runtime::Builder;
use uuid::Uuid;

use steel_utils::BlockPos;

use super::{
    fresh_test_derived_world, fresh_test_world_in_domain, test_player_with_uuid,
    test_server_with_worlds,
};
use crate::config::ResolvedDomainConfig;
use crate::level_data::RespawnData;
use crate::permission::{PermissionSet, PermissionSubjectIndex, PermissionSubjectState};
use crate::test_support::TestPlayerBuilder;

#[test]
fn spawn_protection_follows_domain_respawn_and_persisted_operators() -> Result<(), String> {
    let default_fixture = fresh_test_world_in_domain("camp", "default");
    let default_world = &default_fixture.world;
    let respawn_fixture = fresh_test_derived_world(default_world, "respawn");
    let respawn_world = &respawn_fixture.world;
    let domain = ResolvedDomainConfig {
        name: default_world.domain().to_owned(),
        default_world: default_world.key.clone(),
        worlds: vec![default_world.key.clone(), respawn_world.key.clone()],
    };
    let worlds = [Arc::clone(default_world), Arc::clone(respawn_world)];
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;

    runtime.block_on(async {
        let server = test_server_with_worlds(
            domain.name.clone(),
            slice::from_ref(&domain),
            &worlds,
            PermissionSubjectIndex::new(),
        )
        .await?;
        let player = test_player_with_uuid(&server, Arc::clone(respawn_world), Uuid::new_v4());
        let spawn = BlockPos::new(100, 64, -100);
        server.set_respawn_data(RespawnData::of(respawn_world.key.clone(), spawn, 0.0, 0.0))?;
        assert!(respawn_world.may_interact(&player, spawn));

        let operator_id = Uuid::new_v4();
        let op_group = server.permissions.op_group();
        server
            .try_update_player_permissions(operator_id, |_| {
                Ok::<_, Infallible>((
                    PermissionSubjectState::new(vec![op_group], PermissionSet::new()),
                    (),
                ))
            })
            .await
            .map_err(|error| error.to_string())?;

        let radius = server.config.spawn_protection_radius;
        let corner = spawn.offset(radius, 1, -radius);
        let outside = corner.offset(1, 0, 0);
        assert!(!respawn_world.may_interact(&player, corner));
        assert!(respawn_world.may_interact(&player, outside));
        assert!(default_world.may_interact(&player, corner));

        let operator = test_player_with_uuid(&server, Arc::clone(respawn_world), operator_id);
        assert!(respawn_world.may_interact(&operator, corner));
        let detached = TestPlayerBuilder::new(Arc::clone(respawn_world), "Detached", 2).build();
        assert!(respawn_world.may_interact(&detached, corner));
        Ok(())
    })
}
