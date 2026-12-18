//! Vanilla say command.

use std::net::IpAddr;
use std::sync::Arc;

use text_components::content::Content;
use text_components::format::Color;
use text_components::{Modifier, TextComponent};

use steel_utils::Identifier;
use steel_utils::translations::{
    COMMANDS_BANIP_FAILED, COMMANDS_BANIP_INFO, COMMANDS_BANIP_INVALID, COMMANDS_BANIP_SUCCESS,
    MULTIPLAYER_DISCONNECT_IP_BANNED,
};

use crate::command::brigadier::{ArgumentType, CommandSyntaxError};
use crate::command::execution::{SteelArgumentType, SteelCommandContext, argument};
use crate::command::{
    brigadier::CommandNodeBuilder,
    execution::{CommandSource, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};
use crate::entity::EntityMethods;
use crate::player::Player;
use crate::player::connection::NetworkConnection;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("ban-ip"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("ban-ip").then(
        argument("target", ArgumentType::word())
            .executes(ban_ip)
            .then(
                literal("forever")
                    .executes(ban_ip)
                    .then(argument("reason", SteelArgumentType::message()).executes(ban_ip)),
            )
            .then(
                argument("duration", SteelArgumentType::duration())
                    .executes(ban_ip)
                    .then(argument("reason", SteelArgumentType::message()).executes(ban_ip)),
            ),
    )
}

fn ban_ip(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let target = ctx.string("target")?;
    let duration = ctx.duration("duration").ok();
    let reason = parse_reason(ctx)?;

    let ip = if let Ok(ip) = target.parse::<IpAddr>() {
        ip
    } else if let Some(player) = ctx.source().server().get_specific_players_by_name(target) {
        player.connection.ip_address()
    } else {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_BANIP_INVALID.msg().component(),
        ));
    };

    let players_with_ip = ctx.source().server().get_players_with_ip(&ip);

    if ctx.source().server().access_control.ban_ip(
        ip,
        ctx.source().sender().to_string(),
        reason.clone(),
        duration,
    ) {
        ctx.source().send_success(
            &COMMANDS_BANIP_SUCCESS
                .message([
                    TextComponent::plain(ip.to_string()),
                    reason.unwrap_or(MULTIPLAYER_DISCONNECT_IP_BANNED.msg().component()),
                ])
                .component(),
            true,
        );

        if !players_with_ip.is_empty() {
            ctx.source().send_success(
                &COMMANDS_BANIP_INFO
                    .message([
                        TextComponent::plain(players_with_ip.len().to_string()),
                        join_player_names(&players_with_ip),
                    ])
                    .component(),
                true,
            );
        }
    } else {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_BANIP_FAILED.msg().component(),
        ));
    }

    for player in players_with_ip {
        player.disconnect(MULTIPLAYER_DISCONNECT_IP_BANNED.msg().component());
    }

    Ok(1)
}

fn parse_reason(
    ctx: &SteelCommandContext<CommandSource>,
) -> Result<Option<TextComponent>, CommandSyntaxError> {
    let Ok(message) = ctx.message("reason") else {
        return Ok(None);
    };

    let parsed = message.resolve_component(ctx.source())?;
    let component = if let Content::Text { text } = &parsed.content {
        TextComponent::from_snbt(text).unwrap_or(parsed)
    } else {
        parsed
    };

    Ok(Some(component))
}

fn join_player_names(players: &[Arc<Player>]) -> TextComponent {
    let mut iter = players.iter();
    let Some(first) = iter.next() else {
        return TextComponent::new();
    };

    let mut result = first.display_name();
    let separator = TextComponent::plain(", ").color(Color::Gray);

    for player in iter {
        result = result
            .add_child(separator.clone())
            .add_child(player.display_name());
    }

    result
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;

    use super::*;
    use crate::command::brigadier::{CommandDispatcher, NodeId};
    use crate::command::builtins::create_dispatcher;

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
    fn ban_ip_graph_matches_vanilla_argument_shape() {
        init_vanilla_registry();
        let Ok(dispatcher) = create_dispatcher() else {
            panic!("built-in commands should register");
        };
        let ban_ip = child(&dispatcher, dispatcher.root(), "ban-ip");
        let Some(ban_ip_node) = dispatcher.node(ban_ip) else {
            panic!("ban-ip node should exist");
        };
        assert!(ban_ip_node.is_restricted());

        let target = child(&dispatcher, ban_ip, "target");
        assert_eq!(
            dispatcher
                .node(target)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::from(ArgumentType::word()))
        );
        assert!(matches!(
            dispatcher.node(target),
            Some(node) if node.is_executable()
        ));

        ban_ip_forever(&dispatcher, target);
        ban_ip_duration(&dispatcher, target);
    }

    fn ban_ip_forever(
        dispatcher: &CommandDispatcher<CommandSource, SteelCommandRuntime>,
        parent_node: NodeId,
    ) {
        let forever = child(dispatcher, parent_node, "forever");
        assert!(matches!(
            dispatcher.node(forever),
            Some(node) if node.is_executable()
        ));

        ban_ip_with_reason(dispatcher, forever);
    }

    fn ban_ip_duration(
        dispatcher: &CommandDispatcher<CommandSource, SteelCommandRuntime>,
        parent_node: NodeId,
    ) {
        let duration = child(dispatcher, parent_node, "duration");
        assert_eq!(
            dispatcher
                .node(duration)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::duration())
        );
        assert!(matches!(
            dispatcher.node(duration),
            Some(node) if node.is_executable()
        ));

        ban_ip_with_reason(dispatcher, duration);
    }

    fn ban_ip_with_reason(
        dispatcher: &CommandDispatcher<CommandSource, SteelCommandRuntime>,
        parent_node: NodeId,
    ) {
        let reason = child(dispatcher, parent_node, "reason");
        assert_eq!(
            dispatcher
                .node(reason)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::message())
        );
        assert!(matches!(
            dispatcher.node(reason),
            Some(node) if node.is_executable()
        ));
    }
}
