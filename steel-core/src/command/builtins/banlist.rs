//! Vanilla banlist command.

use text_components::TextComponent;

use steel_utils::Identifier;
use steel_utils::translations::{
    COMMANDS_BANLIST_ENTRY, COMMANDS_BANLIST_LIST, COMMANDS_BANLIST_NONE,
    MULTIPLAYER_DISCONNECT_BANNED_REASON_DEFAULT,
};

use crate::command::{
    brigadier::CommandNodeBuilder,
    execution::{CommandSource, SteelCommandContext, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};
use crate::server::access::AccessControl;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("banlist"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("banlist")
        .executes(|ctx: &SteelCommandContext<CommandSource>| {
            Ok(show_banlist(ctx, TargetDisplay::All))
        })
        .then(
            literal("ips").executes(|ctx: &SteelCommandContext<CommandSource>| {
                Ok(show_banlist(ctx, TargetDisplay::Ips))
            }),
        )
        .then(
            literal("players").executes(|ctx: &SteelCommandContext<CommandSource>| {
                Ok(show_banlist(ctx, TargetDisplay::Players))
            }),
        )
}

fn show_banlist(ctx: &SteelCommandContext<CommandSource>, targets: TargetDisplay) -> i32 {
    let ban_list = targets.collect_entries(&ctx.source().server().access_control);
    let count = ban_list.len();

    if count == 0 {
        ctx.source()
            .send_success(&COMMANDS_BANLIST_NONE.msg().component(), false);
    } else {
        ctx.source().send_success(
            &COMMANDS_BANLIST_LIST
                .message([TextComponent::plain(count.to_string())])
                .component(),
            false,
        );

        for entry in ban_list {
            ctx.source().send_success(
                &COMMANDS_BANLIST_ENTRY
                    .message([
                        TextComponent::plain(entry.target),
                        TextComponent::plain(entry.source),
                        entry.reason,
                    ])
                    .component(),
                false,
            );
        }
    }
    i32::try_from(count).unwrap_or(i32::MAX)
}

struct BanDisplayEntry {
    target: String,
    source: String,
    reason: TextComponent,
}

#[derive(Clone, Copy)]
enum TargetDisplay {
    Players,
    Ips,
    All,
}

impl TargetDisplay {
    fn collect_entries(self, access: &AccessControl) -> Vec<BanDisplayEntry> {
        let mut entries = Vec::new();

        if matches!(self, Self::Players | Self::All) {
            entries.extend(access.banned_player().into_iter().map(|e| BanDisplayEntry {
                target: e.name.unwrap_or_else(|| e.target.to_string()), // Vanilla displays the player's username, not UUID
                source: e.source,
                reason: e.reason.unwrap_or_else(|| {
                    MULTIPLAYER_DISCONNECT_BANNED_REASON_DEFAULT
                        .msg()
                        .component()
                }),
            }));
        }

        if matches!(self, Self::Ips | Self::All) {
            entries.extend(access.banned_ips().into_iter().map(|e| BanDisplayEntry {
                target: e.target.to_string(),
                source: e.source,
                reason: e.reason.unwrap_or_else(|| {
                    MULTIPLAYER_DISCONNECT_BANNED_REASON_DEFAULT
                        .msg()
                        .component()
                }),
            }));
        }

        entries
    }
}
