//! Vanilla say command.

use super::super::{
    brigadier::CommandNodeBuilder,
    execution::{CommandSource, SteelArgumentType, SteelCommandRuntime, argument, literal},
    registration::CommandRegistration,
};
use crate::command::brigadier::CommandSyntaxError;
use crate::command::execution::SteelCommandContext;
use crate::entity::Entity;
use crate::player::Player;
use steel_utils::Identifier;
use steel_utils::translations::{
    COMMANDS_SPECTATE_CANNOT_SPECTATE, COMMANDS_SPECTATE_NOT_SPECTATOR, COMMANDS_SPECTATE_SELF,
    COMMANDS_SPECTATE_SUCCESS_STARTED, COMMANDS_SPECTATE_SUCCESS_STOPPED,
    PERMISSIONS_REQUIRES_PLAYER,
};

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("spectate"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("spectate").executes(stop_spectate).then(
        argument("target", SteelArgumentType::entity())
            .executes(spectate_target)
            .then(
                argument("player", SteelArgumentType::entity())
                    .executes(spectate_target_with_spectator),
            ),
    )
}

fn stop_spectate(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    if let Some(player) = ctx.source().player() {
        if player.is_spectator() {
            player.set_camera(player.id());
            ctx.source()
                .send_success(&COMMANDS_SPECTATE_SUCCESS_STOPPED.msg().component(), false);

            Ok(1)
        } else {
            Err(CommandSyntaxError::dynamic(
                COMMANDS_SPECTATE_NOT_SPECTATOR
                    .message([player.display_name()])
                    .component(),
            ))
        }
    } else {
        Err(CommandSyntaxError::dynamic(
            PERMISSIONS_REQUIRES_PLAYER.msg().component(),
        ))
    }
}

fn spectate_target(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    if let Some(player) = ctx.source().player() {
        spectate(ctx, player)
    } else {
        Err(CommandSyntaxError::dynamic(&PERMISSIONS_REQUIRES_PLAYER))
    }
}

fn spectate_target_with_spectator(
    ctx: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    let spectator = ctx.entity("player")?;
    if let Some(spectator) = spectator.as_player() {
        spectate(ctx, spectator)
    } else {
        Err(CommandSyntaxError::dynamic(&PERMISSIONS_REQUIRES_PLAYER))
    }
}

fn spectate(
    ctx: &SteelCommandContext<CommandSource>,
    spectator: &Player,
) -> Result<i32, CommandSyntaxError> {
    let target = ctx.entity("target")?;

    if target.is_same_entity(spectator) {
        return Err(CommandSyntaxError::dynamic(&COMMANDS_SPECTATE_SELF));
    }

    if !spectator.is_spectator() {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_SPECTATE_NOT_SPECTATOR
                .message([spectator.display_name()])
                .component(),
        ));
    }

    if !target.is_pickable() {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_SPECTATE_CANNOT_SPECTATE
                .message([target.display_name()])
                .component(),
        ));
    }

    spectator.set_camera(target.id());
    ctx.source().send_success(
        &COMMANDS_SPECTATE_SUCCESS_STARTED
            .message([target.display_name()])
            .component(),
        false,
    );

    Ok(1)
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
    fn spectate_graph_matches_vanilla_argument_shape() {
        init_vanilla_registry();
        let Ok(dispatcher) = create_dispatcher() else {
            panic!("built-in commands should register");
        };
        let spectate = child(&dispatcher, dispatcher.root(), "spectate");
        let Some(spectate_node) = dispatcher.node(spectate) else {
            panic!("spectate node should exist");
        };
        assert!(spectate_node.is_restricted());
        assert!(spectate_node.is_executable());

        let target = child(&dispatcher, spectate, "target");
        assert_eq!(
            dispatcher
                .node(target)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::entity())
        );
        assert!(matches!(
            dispatcher.node(target),
            Some(node) if node.is_executable()
        ));

        let player = child(&dispatcher, target, "player");
        assert_eq!(
            dispatcher
                .node(player)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::entity())
        );
        assert!(matches!(
            dispatcher.node(player),
            Some(node) if node.is_executable()
        ));
    }
}
