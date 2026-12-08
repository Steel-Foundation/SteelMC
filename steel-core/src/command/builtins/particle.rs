//! Vanilla particle command.

use super::super::{
    brigadier::CommandNodeBuilder,
    execution::{CommandSource, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};
use crate::command::execution::{SteelArgumentType, argument};
use steel_utils::Identifier;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("particle"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("particle").then(
        argument("particle", SteelArgumentType::particle_type())
            .executes(|ctx| {
                let particle = ctx.particle_type("particle")?;

                Ok(1)
            })
            .then(
                argument("pos", SteelArgumentType::vec3(true)).executes(|ctx| {
                    let particle = ctx.particle_type("particle")?;
                    let pos = ctx.coordinates("pos")?;

                    Ok(1)
                }),
            ),
    )
}
