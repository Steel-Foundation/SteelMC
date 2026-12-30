//! Vanilla player ban command with optional duration support.

use chrono::{DateTime, Utc};
use text_components::TextComponent;
use text_components::content::Content;
use tokio::{sync::oneshot, task::JoinHandle};
use uuid::Uuid;

use steel_utils::translations::MULTIPLAYER_DISCONNECT_BANNED_REASON_DEFAULT;
use steel_utils::{
    Identifier,
    translations::{COMMANDS_BAN_FAILED, COMMANDS_BAN_SUCCESS, MULTIPLAYER_DISCONNECT_BANNED},
};

use crate::command::{
    brigadier::{CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandResultSuspension, CommandResultSuspensionPoll, CommandSource,
        CommandSuspensionOrder, GameProfileArgument, SteelArgumentType, SteelCommandContext,
        SteelCommandRuntime, argument, literal,
    },
    registration::CommandRegistration,
};

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("ban"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("ban").then(
        argument("targets", SteelArgumentType::game_profile())
            .executes_suspended(|ctx| start_ban(ctx, None))
            .then(
                argument("duration", SteelArgumentType::duration())
                    .executes_suspended(|ctx| {
                        let duration = ctx.duration("duration")?;
                        start_ban(ctx, Some(duration))
                    })
                    .then(
                        argument("reason", SteelArgumentType::message()).executes_suspended(
                            |ctx| {
                                let duration = ctx.duration("duration")?;
                                start_ban(ctx, Some(duration))
                            },
                        ),
                    ),
            )
            .then(
                literal("forever")
                    .executes_suspended(|ctx| start_ban(ctx, None))
                    .then(
                        argument("reason", SteelArgumentType::message())
                            .executes_suspended(|ctx| start_ban(ctx, None)),
                    ),
            ),
    )
}

fn start_ban(
    ctx: &SteelCommandContext<CommandSource>,
    duration: Option<DateTime<Utc>>,
) -> Result<BanCommandSuspension, CommandSyntaxError> {
    let argument = ctx.game_profile_argument("targets").cloned()?;
    let source = ctx.source().clone();
    let task_source = source.clone();
    let (sender, receiver) = oneshot::channel();
    let reason = parse_reason(ctx)?;

    let task = tokio::spawn(async move {
        let result = run_ban(&task_source, argument, duration, reason).await;
        let _ = sender.send(result);
    });

    Ok(BanCommandSuspension {
        source,
        receiver,
        task: Some(task),
    })
}

struct BannedPlayerEntry {
    uuid: Uuid,
    name: String,
    disconnect_reason: TextComponent,
}

async fn run_ban(
    source: &CommandSource,
    argument: GameProfileArgument,
    duration: Option<DateTime<Utc>>,
    reason: Option<TextComponent>,
) -> Result<Vec<BannedPlayerEntry>, CommandSyntaxError> {
    let targets = argument.resolve(source).await?;
    let banner_name = source.sender().to_string();
    let mut banned = Vec::new();

    let disconnect_reason = reason.clone().unwrap_or_else(|| {
        MULTIPLAYER_DISCONNECT_BANNED_REASON_DEFAULT
            .msg()
            .component()
    });

    for profile in targets {
        if source.server().access_control.ban_player(
            profile.uuid,
            Some(profile.name.clone()),
            banner_name.clone(),
            reason.clone(),
            duration,
        ) {
            banned.push(BannedPlayerEntry {
                uuid: profile.uuid,
                name: profile.name,
                disconnect_reason: disconnect_reason.clone(),
            });
        }
    }

    if banned.is_empty() {
        return Err(CommandSyntaxError::dynamic(TextComponent::from(
            &COMMANDS_BAN_FAILED,
        )));
    }

    Ok(banned)
}

struct BanCommandSuspension {
    source: CommandSource,
    receiver: oneshot::Receiver<Result<Vec<BannedPlayerEntry>, CommandSyntaxError>>,
    task: Option<JoinHandle<()>>,
}

impl CommandResultSuspension for BanCommandSuspension {
    fn order(&self) -> CommandSuspensionOrder {
        CommandSuspensionOrder::Global
    }

    fn poll(&mut self) -> CommandResultSuspensionPoll {
        match self.receiver.try_recv() {
            Ok(result) => {
                self.task = None;
                CommandResultSuspensionPoll::Ready(result.map(|entries| {
                    let count = entries.len().min(i32::MAX as usize) as i32;
                    for entry in entries {
                        self.source.send_success(
                            &COMMANDS_BAN_SUCCESS
                                .message([
                                    TextComponent::plain(entry.name),
                                    entry.disconnect_reason,
                                ])
                                .component(),
                            true,
                        );
                        if let Some(player) = self
                            .source
                            .server()
                            .get_specific_players_by_uuid(&entry.uuid)
                        {
                            player.disconnect(MULTIPLAYER_DISCONNECT_BANNED.msg().component());
                        }
                    }
                    count
                }))
            }
            Err(oneshot::error::TryRecvError::Empty) => CommandResultSuspensionPoll::Pending,
            Err(oneshot::error::TryRecvError::Closed) => {
                self.task = None;
                CommandResultSuspensionPoll::Ready(Err(CommandSyntaxError::dynamic(
                    "ban command task ended without a result",
                )))
            }
        }
    }

    fn cancel(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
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
    fn ban_graph_matches_vanilla_argument_shape() {
        init_vanilla_registry();
        let Ok(dispatcher) = create_dispatcher() else {
            panic!("built-in commands should register");
        };
        let ban = child(&dispatcher, dispatcher.root(), "ban");
        let Some(ban_node) = dispatcher.node(ban) else {
            panic!("ban node should exist");
        };
        assert!(ban_node.is_restricted());

        let targets = child(&dispatcher, ban, "targets");
        assert_eq!(
            dispatcher
                .node(targets)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::game_profile())
        );
        assert!(matches!(
            dispatcher.node(targets),
            Some(node) if node.is_executable()
        ));

        ban_forever(&dispatcher, targets);
        ban_duration(&dispatcher, targets);
    }

    fn ban_forever(
        dispatcher: &CommandDispatcher<CommandSource, SteelCommandRuntime>,
        parent_node: NodeId,
    ) {
        let forever = child(dispatcher, parent_node, "forever");
        assert!(matches!(
            dispatcher.node(forever),
            Some(node) if node.is_executable()
        ));

        ban_with_reason(dispatcher, forever);
    }

    fn ban_duration(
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

        ban_with_reason(dispatcher, duration);
    }

    fn ban_with_reason(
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
