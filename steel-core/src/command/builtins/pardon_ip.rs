use std::net::IpAddr;

use text_components::TextComponent;

use steel_utils::Identifier;
use steel_utils::translations::{
    COMMANDS_PARDONIP_FAILED, COMMANDS_PARDONIP_INVALID, COMMANDS_PARDONIP_SUCCESS,
};

use crate::command::brigadier::{ArgumentType, CommandSyntaxError, SuggestionsBuilder};
use crate::command::execution::{SteelCommandContext, SteelSuggestionContext, argument};
use crate::command::{
    brigadier::CommandNodeBuilder,
    execution::{CommandSource, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("pardon-ip"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("pardon-ip").then(
        argument("target", ArgumentType::word())
            .suggests(
                |c: &SteelSuggestionContext<'_, CommandSource>, b: &mut SuggestionsBuilder<'_>| {
                    let remaining = b.remaining().to_ascii_lowercase();
                    for ban_entry in c.source().server().access_control.banned_ips() {
                        if ban_entry
                            .target
                            .to_string()
                            .to_ascii_lowercase()
                            .starts_with(&remaining)
                        {
                            b.suggest(ban_entry.target.to_string());
                        }
                    }
                },
            )
            .executes(unban),
    )
}

fn unban(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let target = ctx.string("target")?;

    let ip: IpAddr = match target.parse() {
        Ok(ip) => ip,
        Err(_) => {
            return Err(CommandSyntaxError::dynamic(
                COMMANDS_PARDONIP_INVALID.msg().component(),
            ));
        }
    };

    if !ctx.source().server().access_control.pardon_ip(&ip) {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_PARDONIP_FAILED.msg().component(),
        ));
    }

    ctx.source().send_success(
        &COMMANDS_PARDONIP_SUCCESS
            .message([TextComponent::plain(ip.to_string())])
            .component(),
        true,
    );

    Ok(1)
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;

    use crate::command::brigadier::{ArgumentType, CommandDispatcher, NodeId};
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

        let pardon_ip = child(&dispatcher, dispatcher.root(), "pardon-ip");
        let Some(pardon_ip_node) = dispatcher.node(pardon_ip) else {
            panic!("pardon-ip node should exist");
        };
        assert!(pardon_ip_node.is_restricted());

        let target = child(&dispatcher, pardon_ip, "target");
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
    }
}
