//! Vanilla `/save-all [flush]`, saved off the tick thread.
//!
//! Unlike vanilla, success is reported only after every write finished; `flush` additionally
//! fsyncs. See [`SaveDurability`].

use std::sync::Arc;

use text_components::TextComponent;
use tokio::sync::oneshot;

use steel_utils::{Identifier, translations};

use crate::command::{
    brigadier::{CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandResultSuspension, CommandResultSuspensionPoll, CommandSource,
        CommandSuspensionOrder, SteelCommandContext, SteelCommandRuntime, literal,
    },
    registration::CommandRegistration,
};
use crate::save::SaveDurability;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("save-all"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("save-all")
        .executes_suspended(|context| start_save_all(context, SaveDurability::Written))
        .then(
            literal("flush")
                .executes_suspended(|context| start_save_all(context, SaveDurability::Synced)),
        )
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Command executors use a shared fallible callback signature."
)]
fn start_save_all(
    context: &SteelCommandContext<CommandSource>,
    durability: SaveDurability,
) -> Result<SaveAllCommandSuspension, CommandSyntaxError> {
    let source = context.source().clone();
    source.send_success(
        &TextComponent::from(&translations::COMMANDS_SAVE_SAVING),
        false,
    );

    let server = Arc::clone(source.server());
    let players = server.snapshot_online_players();
    let (sender, receiver) = oneshot::channel();
    tokio::spawn(async move {
        let outcome = server.save_everything(players, durability).await;
        let _ = sender.send(outcome.succeeded());
    });

    Ok(SaveAllCommandSuspension { source, receiver })
}

struct SaveAllCommandSuspension {
    source: CommandSource,
    receiver: oneshot::Receiver<bool>,
}

impl CommandResultSuspension for SaveAllCommandSuspension {
    fn order(&self) -> CommandSuspensionOrder {
        CommandSuspensionOrder::Global
    }

    fn poll(&mut self) -> CommandResultSuspensionPoll {
        match self.receiver.try_recv() {
            Ok(true) => {
                self.source.send_success(
                    &TextComponent::from(&translations::COMMANDS_SAVE_SUCCESS),
                    true,
                );
                CommandResultSuspensionPoll::Ready(Ok(1))
            }
            Ok(false) | Err(oneshot::error::TryRecvError::Closed) => {
                CommandResultSuspensionPoll::Ready(Err(CommandSyntaxError::dynamic(
                    TextComponent::from(&translations::COMMANDS_SAVE_FAILED),
                )))
            }
            Err(oneshot::error::TryRecvError::Empty) => CommandResultSuspensionPoll::Pending,
        }
    }

    fn cancel(&mut self) {
        // Detach without aborting the in-flight save task so disk writes finish cleanly;
        // shutdown synchronizes on `Server::save_lock`.
    }
}
