//! Vanilla ride command.

use steel_utils::Identifier;
use steel_utils::translations::{
    COMMANDS_RIDE_ALREADY_RIDING, COMMANDS_RIDE_DISMOUNT_SUCCESS,
    COMMANDS_RIDE_MOUNT_FAILURE_CANT_RIDE_PLAYERS, COMMANDS_RIDE_MOUNT_FAILURE_GENERIC,
    COMMANDS_RIDE_MOUNT_FAILURE_LOOP, COMMANDS_RIDE_MOUNT_FAILURE_WRONG_DIMENSION,
    COMMANDS_RIDE_MOUNT_SUCCESS, COMMANDS_RIDE_NOT_RIDING,
};

use crate::command::brigadier::{CommandNodeBuilder, CommandSyntaxError};
use crate::command::execution::{
    CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime, argument, literal,
};
use crate::command::registration::CommandRegistration;
use crate::entity::{EntityCast, EntityRiding};
use crate::player::Player;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("ride"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("ride").then(
        argument("target", SteelArgumentType::entity())
            .then(
                literal("mount")
                    .then(argument("vehicle", SteelArgumentType::entity()).executes(mount)),
            )
            .then(literal("dismount").executes(dismount)),
    )
}

fn mount(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let target = ctx.entity("target")?;
    let vehicle = ctx.entity("vehicle")?;

    if let Some(current_vehicle) = target.vehicle() {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_RIDE_ALREADY_RIDING
                .message([target.display_name(), current_vehicle.display_name()])
                .component(),
        ));
    }

    if let Some(_player) = vehicle.cast::<Player>() {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_RIDE_MOUNT_FAILURE_CANT_RIDE_PLAYERS
                .msg()
                .component(),
        ));
    };

    if target.id() == vehicle.id() || target.has_indirect_passenger(vehicle.as_ref()) {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_RIDE_MOUNT_FAILURE_LOOP.msg().component(),
        ));
    }

    if let Some(target_world) = target.level()
        && let Some(vehicle_world) = vehicle.level()
        && target_world.key != vehicle_world.key
    {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_RIDE_MOUNT_FAILURE_WRONG_DIMENSION
                .msg()
                .component(),
        ));
    }

    if !target.start_riding(&vehicle, true) {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_RIDE_MOUNT_FAILURE_GENERIC
                .message([target.display_name(), vehicle.display_name()])
                .component(),
        ));
    }

    ctx.source().send_success(
        &COMMANDS_RIDE_MOUNT_SUCCESS
            .message([target.display_name(), vehicle.display_name()])
            .component(),
        true,
    );

    Ok(1)
}

fn dismount(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let target = ctx.entity("target")?;
    let target_name = target.display_name();
    let Some(vehicle) = target.vehicle() else {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_RIDE_NOT_RIDING.message([target_name]).component(),
        ));
    };

    target.stop_riding();
    ctx.source().send_success(
        &COMMANDS_RIDE_DISMOUNT_SUCCESS
            .message([target_name, vehicle.display_name()])
            .component(),
        true,
    );

    Ok(1)
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;

    use crate::command::{
        brigadier::{CommandDispatcher, NodeId},
        builtins::create_dispatcher,
        execution::{CommandSource, SteelArgumentType, SteelCommandRuntime},
    };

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
    fn ride_graph_matches_vanilla_argument_shape() {
        init_vanilla_registry();
        let Ok(dispatcher) = create_dispatcher() else {
            panic!("built-in commands should register");
        };
        let ride = child(&dispatcher, dispatcher.root(), "ride");
        let Some(ride_node) = dispatcher.node(ride) else {
            panic!("ride node should exist");
        };
        assert!(ride_node.is_restricted());

        let target = child(&dispatcher, ride, "target");
        assert_eq!(
            dispatcher
                .node(target)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::entity())
        );
        let mount = child(&dispatcher, target, "mount");

        let vehicle = child(&dispatcher, mount, "vehicle");
        assert_eq!(
            dispatcher
                .node(vehicle)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::entity())
        );
        assert!(matches!(
            dispatcher.node(vehicle),
            Some(node) if node.is_executable()
        ));

        let dismount = child(&dispatcher, target, "dismount");
        assert!(matches!(
            dispatcher.node(dismount),
            Some(node) if node.is_executable()
        ));
    }
}
