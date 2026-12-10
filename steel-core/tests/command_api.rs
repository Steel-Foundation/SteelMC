//! Verifies the command extension surface from outside the `steel-core` crate.

use text_components::TextComponent;

use steel_core::command::{
    CommandArgument, CommandArgumentParser, CommandError, CommandParserSource, CommandReader,
    CommandRegistration, CommandRegistry, CommandSuggestionContext, CommandSuggestions,
    SuspendedCommand, SuspendedCommandPoll, argument, literal,
};
use steel_core::permission::{
    GAMEMASTERS_COLLECTION, PermissionCollectionsConfig, PermissionDeclaration,
    PermissionGroupsConfig, PermissionManager,
};
use steel_protocol::packets::game::{
    ArgumentType as ProtocolArgumentType, SuggestionType as ProtocolSuggestionType,
};
use steel_utils::{DowncastType, DowncastTypeKey, Identifier};

#[derive(Debug, PartialEq, Eq)]
struct NegatedBooleanParser;

// SAFETY: This test-owned key uniquely identifies the concrete parser implementation.
unsafe impl DowncastType for NegatedBooleanParser {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel_test:command/parser/negated_bool");
}

#[derive(Debug)]
struct NegatedBoolean(bool);

// SAFETY: This test-owned key uniquely identifies the concrete parsed value.
unsafe impl DowncastType for NegatedBoolean {
    const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel_test:command/value/negated_bool");
}

impl CommandArgumentParser for NegatedBooleanParser {
    type Value = NegatedBoolean;

    fn parse(
        &self,
        reader: &mut CommandReader<'_, '_>,
        _source: CommandParserSource<'_>,
    ) -> Result<Self::Value, CommandError> {
        reader.read_boolean().map(|value| NegatedBoolean(!value))
    }

    fn list_suggestions(
        &self,
        _context: CommandSuggestionContext<'_>,
        suggestions: &mut CommandSuggestions<'_, '_>,
    ) {
        for value in ["true", "false"] {
            if value.starts_with(suggestions.remaining()) {
                suggestions.suggest(value);
            }
        }
    }

    fn protocol_argument(&self) -> (ProtocolArgumentType, Option<ProtocolSuggestionType>) {
        (ProtocolArgumentType::Bool, None)
    }
}

struct ReadySuspension;

impl SuspendedCommand for ReadySuspension {
    fn poll(&mut self) -> SuspendedCommandPoll {
        SuspendedCommandPoll::Ready(Ok(1))
    }
}

#[test]
fn downstream_commands_can_register_primitive_keyed_and_suspended_nodes() {
    fn assert_send<T: Send>() {}
    assert_send::<CommandRegistry>();

    let command = CommandRegistration::new(Identifier::new("steel_test", "extension"), || {
        literal("extension")
            .then(
                argument("value", CommandArgument::custom(NegatedBooleanParser)).executes(
                    |context| {
                        let Ok(value) = context.value::<NegatedBoolean>("value") else {
                            return Err(CommandError::from("missing parsed negated boolean"));
                        };
                        context.source().send_success(
                            &TextComponent::plain(format!("negated value: {}", value.0)),
                            false,
                        );
                        Ok(i32::from(value.0))
                    },
                ),
            )
            .then(literal("wait").executes_suspended(|_| Ok(ReadySuspension)))
    })
    .alias("extension_alias")
    .permission_collection(GAMEMASTERS_COLLECTION)
    .subcommand_permission(["wait"]);

    let mut permissions = PermissionManager::transient(
        PermissionGroupsConfig::default(),
        PermissionCollectionsConfig::default(),
    );
    assert!(
        permissions
            .declare_permission(
                PermissionDeclaration::new("steel_test:extra")
                    .expect("Could not declare permission key")
            )
            .is_ok()
    );
    permissions
        .collection_mut(&GAMEMASTERS_COLLECTION)
        .expect("declaring manager should expose vanilla collections")
        .expect("gamemasters collection should be declared")
        .push_managed_permission(Identifier::new("steel_test", "extra"));

    let mut registry = CommandRegistry::new();
    assert!(registry.register(command).is_ok());
}
