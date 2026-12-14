//! Vanilla pardon command.

use text_components::TextComponent;
use tokio::{sync::oneshot, task::JoinHandle};

use steel_utils::Identifier;
use steel_utils::translations::{COMMANDS_PARDON_FAILED, COMMANDS_PARDON_SUCCESS};

use crate::command::CommandSuspensionOrder;
use crate::command::brigadier::{CommandSyntaxError, SuggestionsBuilder};
use crate::command::execution::{
    CommandResultSuspension, CommandResultSuspensionPoll, GameProfileArgument, SteelCommandContext,
    SteelSuggestionContext,
};
use crate::command::{
    brigadier::CommandNodeBuilder,
    execution::{CommandSource, SteelArgumentType, SteelCommandRuntime, argument, literal},
    registration::CommandRegistration,
};

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("pardon"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("pardon").then(
        argument("targets", SteelArgumentType::game_profile())
            .suggests(
                |c: &SteelSuggestionContext<'_, CommandSource>, b: &mut SuggestionsBuilder<'_>| {
                    let remaining = b.remaining().to_ascii_lowercase();
                    for ban_entry in c.source().server().access_control.banned_player() {
                        if let Some(name) = &ban_entry.name
                            && name.to_ascii_lowercase().starts_with(&remaining)
                        {
                            b.suggest(name.clone());
                        }
                    }
                },
            )
            .executes_suspended(start_pardon),
    )
}

fn start_pardon(
    ctx: &SteelCommandContext<CommandSource>,
) -> Result<PardonCommandSuspension, CommandSyntaxError> {
    let game_profile_arg = ctx.game_profile_argument("targets").cloned()?;
    let source = ctx.source().clone();
    let task_source = source.clone();
    let (sender, receiver) = oneshot::channel();

    let task = tokio::spawn(async move {
        let result = run_pardon(&task_source, game_profile_arg).await;
        let _ = sender.send(result);
    });

    Ok(PardonCommandSuspension {
        source,
        receiver,
        task: Some(task),
    })
}

async fn run_pardon(
    source: &CommandSource,
    game_profile_arg: GameProfileArgument,
) -> Result<Vec<String>, CommandSyntaxError> {
    let targets = game_profile_arg.resolve(source).await?;
    let mut pardoned = Vec::new();

    for profile in targets {
        if source.server().access_control.pardon_player(&profile.uuid) {
            pardoned.push(profile.name);
        }
    }

    if pardoned.is_empty() {
        return Err(CommandSyntaxError::dynamic(TextComponent::from(
            &COMMANDS_PARDON_FAILED,
        )));
    }

    Ok(pardoned)
}

struct PardonCommandSuspension {
    source: CommandSource,
    receiver: oneshot::Receiver<Result<Vec<String>, CommandSyntaxError>>,
    task: Option<JoinHandle<()>>,
}

impl CommandResultSuspension for PardonCommandSuspension {
    fn order(&self) -> CommandSuspensionOrder {
        CommandSuspensionOrder::Global
    }

    fn poll(&mut self) -> CommandResultSuspensionPoll {
        match self.receiver.try_recv() {
            Ok(result) => {
                self.task = None;
                CommandResultSuspensionPoll::Ready(result.map(|names| {
                    let count = names.len().min(i32::MAX as usize) as i32;
                    for name in names {
                        self.source.send_success(
                            &COMMANDS_PARDON_SUCCESS.message([name]).component(),
                            true,
                        );
                    }
                    count
                }))
            }
            Err(oneshot::error::TryRecvError::Empty) => CommandResultSuspensionPoll::Pending,
            Err(oneshot::error::TryRecvError::Closed) => {
                self.task = None;
                CommandResultSuspensionPoll::Ready(Err(CommandSyntaxError::dynamic(
                    "pardon command task ended without a result",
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

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;

    use crate::command::brigadier::{CommandDispatcher, NodeId};
    use crate::command::builtins::create_dispatcher;
    use crate::command::execution::{CommandSource, SteelArgumentType, SteelCommandRuntime};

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
    fn pardon_graph_matches_vanilla_argument_shape() {
        init_vanilla_registry();
        let Ok(dispatcher) = create_dispatcher() else {
            panic!("built-in commands should register");
        };

        let pardon = child(&dispatcher, dispatcher.root(), "pardon");
        let Some(pardon_node) = dispatcher.node(pardon) else {
            panic!("pardon node should exist");
        };
        assert!(pardon_node.is_restricted());

        let targets = child(&dispatcher, pardon, "targets");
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
    }
}
