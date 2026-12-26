use glam::DVec3;

use steel_macros::entity_behavior;
use steel_registry::entity_type::EntityTypeRef;
use steel_registry::vanilla_entity_data::IceBallEntityData;
use steel_registry::{sound_events, vanilla_items};
use steel_utils::locks::SyncMutex;

use crate::entity::prelude::*;
use crate::entity::projectile::throwable_item::ThrownItem;
use crate::entity::projectile::{
    ProjectileBase, ProjectileProps, ProjectileTable, throwable, throwable_ball,
};
use crate::entity::{Entity, EntityBase, EntityProps, EntityTable, SharedEntity};

const BASE_DAMAGE: f32 = 1.3;

/// A thrown ice ball
#[entity_behavior(class = "IceBall")]
#[derive(Entity)]
pub struct IceBallEntity {
    base: EntityBase,
    entity_type: EntityTypeRef,
    #[entity(component)]
    projectile: ProjectileBase,
    #[entity(component)]
    thrown_item: ThrownItem,
    entity_data: SyncMutex<IceBallEntityData>,
}

impl FromEntityBase for IceBallEntity {
    fn from_base(base: EntityBase, entity_type: EntityTypeRef) -> Self {
        let mut entity_data = IceBallEntityData::new();
        let thrown_item = ThrownItem::new(&vanilla_items::ICE_BALL, &mut entity_data);

        Self {
            base,
            entity_type,
            projectile: ProjectileBase::new(),
            thrown_item,
            entity_data: SyncMutex::new(entity_data),
        }
    }
}

impl EntityTable for IceBallEntity {
    type Layer = ThrowableLayer;
    const ENTITY: EntityProps<Self> = throwable_ball::entity_props();
}

impl IceBallEntity {
    fn projectile_on_hit_entity(&self, target: &SharedEntity, location: DVec3) {
        let speed = self.velocity().length() as f32;
        let damage = (speed * BASE_DAMAGE).clamp(0.0, i32::MAX as f32).ceil() as i32;

        throwable_ball::on_hit_entity(self, target, location, damage as f32);
    }
}

impl ProjectileTable for IceBallEntity {
    const PROJECTILE: ProjectileProps<Self> = ProjectileProps {
        on_hit: |ball, hit| {
            throwable_ball::on_hit(ball, hit, Some(&sound_events::ENTITY_ICE_BALL_BREAK));
        },
        on_hit_entity: Self::projectile_on_hit_entity,
        ..throwable::projectile_props()
    };
}
