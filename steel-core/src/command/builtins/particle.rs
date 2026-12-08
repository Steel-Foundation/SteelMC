//! Vanilla particle command.

use super::super::{
    brigadier::CommandNodeBuilder,
    execution::{CommandSource, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};
use crate::command::brigadier::{ArgumentType, CommandSyntaxError};
use crate::command::execution::{SteelArgumentType, SteelCommandContext, argument};
use glam::DVec3;
use steel_utils::translations::{COMMANDS_PARTICLE_FAILED, COMMANDS_PARTICLE_SUCCESS};
use steel_utils::{Identifier, translations};
use text_components::TextComponent;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("particle"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("particle").then(
        argument("name", SteelArgumentType::particle_data())
            .executes(send_particle_normal)
            .then(
                argument("pos", SteelArgumentType::vec3(true))
                    .executes(send_particle_normal)
                    .then(
                        argument("delta", SteelArgumentType::vec3(false)).then(
                            argument("speed", ArgumentType::float(0.0, f32::MAX)).then(
                                argument("count", ArgumentType::integer(0, i32::MAX))
                                    .executes(send_particle_normal)
                                    .then(
                                        literal("force").executes(send_particle_force).then(
                                            argument("viewers", SteelArgumentType::players())
                                                .executes(send_particle_force),
                                        ),
                                    )
                                    .then(
                                        literal("normal").executes(send_particle_normal).then(
                                            argument("viewers", SteelArgumentType::players())
                                                .executes(send_particle_normal),
                                        ),
                                    ),
                            ),
                        ),
                    ),
            ),
    )
}

fn send_particle_force(
    ctx: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    send_particle(ctx, true)
}
fn send_particle_normal(
    ctx: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    send_particle(ctx, false)
}

fn send_particle(
    ctx: &SteelCommandContext<CommandSource>,
    force: bool,
) -> Result<i32, CommandSyntaxError> {
    let particle = ctx.particle_data("name")?;
    let pos = match ctx.coordinates("pos") {
        Ok(coordinates) => coordinates.position(ctx.source()),
        Err(_) => ctx.source().position(),
    };
    let delta = match ctx.coordinates("delta") {
        Ok(coordinates) => coordinates.position(ctx.source()),
        Err(_) => DVec3::ZERO,
    };
    let speed = ctx.float("speed").unwrap_or(0.0);
    let count = ctx.integer("count").unwrap_or(0);
    let viewers = match ctx.players("viewers") {
        Ok(players) => players,
        Err(_) => vec![ctx.source().player().cloned().ok_or_else(|| {
            CommandSyntaxError::dynamic(TextComponent::from(
                &translations::PERMISSIONS_REQUIRES_ENTITY,
            ))
        })?],
    };

    let mut result = 0;

    for player in &viewers {
        if ctx.source().world().send_particles_to(
            player,
            particle.clone(),
            force,
            false,
            pos,
            count,
            delta,
            f64::from(speed),
        ) {
            result += 1;
        }
    }

    if result == 0 {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_PARTICLE_FAILED.msg().component(),
        ));
    }

    ctx.source().send_success(
        &COMMANDS_PARTICLE_SUCCESS
            .message([particle.particle_type().key.to_string()])
            .component(),
        true,
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;

    use super::super::create_dispatcher;
    use super::*;
    use crate::command::brigadier::{CommandDispatcher, NodeId};

    type Dispatcher = CommandDispatcher<CommandSource, SteelCommandRuntime>;

    fn child(dispatcher: &Dispatcher, parent: NodeId, name: &str) -> NodeId {
        let Some(children) = dispatcher.children(parent) else {
            panic!("parent node should exist");
        };
        let Some(child) = children.iter().copied().find(|child| {
            dispatcher
                .node(*child)
                .is_some_and(|node| node.name() == name)
        }) else {
            panic!("child {name} should exist");
        };
        child
    }

    #[test]
    fn particle_graph_matches_vanilla_argument_shape() {
        init_vanilla_registry();
        let Ok(dispatcher) = create_dispatcher() else {
            panic!("built-in commands should register");
        };
        let particle = child(&dispatcher, dispatcher.root(), "particle");
        let Some(particle_node) = dispatcher.node(particle) else {
            panic!("particle node should exist");
        };
        assert!(particle_node.is_restricted());

        let name = child(&dispatcher, particle, "name");
        assert_eq!(
            dispatcher.node(name).and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::particle_data())
        );
        assert!(matches!(
            dispatcher.node(name),
            Some(node) if node.is_executable()
        ));

        let pos = child(&dispatcher, name, "pos");
        assert_eq!(
            dispatcher.node(pos).and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::vec3(true))
        );
        assert!(matches!(
            dispatcher.node(pos),
            Some(node) if node.is_executable()
        ));

        let delta = child(&dispatcher, pos, "delta");
        assert_eq!(
            dispatcher.node(delta).and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::vec3(false))
        );

        let speed = child(&dispatcher, delta, "speed");
        assert_eq!(
            dispatcher.node(speed).and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::from(ArgumentType::float(0.0, f32::MAX)))
        );

        let count = child(&dispatcher, speed, "count");
        assert_eq!(
            dispatcher.node(count).and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::from(ArgumentType::integer(0, i32::MAX)))
        );
        assert!(matches!(
            dispatcher.node(count),
            Some(node) if node.is_executable()
        ));

        let force = child(&dispatcher, count, "force");
        let viewers = child(&dispatcher, force, "viewers");
        assert_eq!(
            dispatcher
                .node(viewers)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::players())
        );
        assert!(matches!(
            dispatcher.node(viewers),
            Some(node) if node.is_executable()
        ));

        let normal = child(&dispatcher, count, "normal");

        let viewers = child(&dispatcher, normal, "viewers");
        assert_eq!(
            dispatcher
                .node(viewers)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::players())
        );
        assert!(matches!(
            dispatcher.node(viewers),
            Some(node) if node.is_executable()
        ));
    }
}
