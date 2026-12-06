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
