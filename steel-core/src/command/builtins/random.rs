//! Vanilla random command.

use super::super::{
    brigadier::CommandNodeBuilder,
    execution::{CommandSource, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};
use crate::command::brigadier::{CommandSyntaxError, SuggestionsBuilder};
use crate::command::execution::{
    SteelArgumentType, SteelCommandContext, SteelSuggestionContext, argument, suggest_list,
};
use steel_utils::Identifier;
use steel_utils::random::Random as _;
use steel_utils::random::xoroshiro::Xoroshiro;
use steel_utils::translations::{
    COMMANDS_RANDOM_ERROR_RANGE_TOO_LARGE, COMMANDS_RANDOM_ERROR_RANGE_TOO_SMALL,
    COMMANDS_RANDOM_ROLL, COMMANDS_RANDOM_SAMPLE_SUCCESS,
};

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("random"), |_| command()).default_access()
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("random")
        .then(draw_random_value_tree("value", false))
        .then(draw_random_value_tree("roll", true))
}

fn draw_random_value_tree(
    name: &str,
    announce: bool,
) -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal(name).then(
        argument("range", SteelArgumentType::int_range())
            .executes(move |ctx| random_sample(ctx, announce))
            .then(
                argument("sequence", SteelArgumentType::storage_key())
                    .suggests(
                        |c: &SteelSuggestionContext<'_, CommandSource>,
                         b: &mut SuggestionsBuilder<'_>| {
                            if let Some(sequences) = &*c.source().world().random_sequences.read() {
                                let identifiers: Vec<Identifier> = sequences.sequence_keys();
                                suggest_list(b, identifiers.into_iter().map(|id| id.to_string()))
                            }
                        },
                    )
                    .executes(move |ctx| random_sample(ctx, announce)),
            ),
    )
}

/// Used for /random roll and /random value.
fn random_sample(
    ctx: &SteelCommandContext<CommandSource>,
    announce: bool,
) -> Result<i32, CommandSyntaxError> {
    let range = ctx.int_range("range")?;

    let min = range.minimum().unwrap_or(i32::MIN);
    let max = range.maximum().unwrap_or(i32::MAX);

    // Use i64 to prevent overflow when min is negative and max is large
    let span = i64::from(max) - i64::from(min);
    if span <= 0 {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_RANDOM_ERROR_RANGE_TOO_SMALL.msg().component(),
        ));
    }

    // Bound for next_i32_bounded is (span + 1), which must fit in a positive i32 (<= i32::MAX)
    if span >= i64::from(i32::MAX) {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_RANDOM_ERROR_RANGE_TOO_LARGE.msg().component(),
        ));
    }

    let bound = (span + 1) as i32;

    let value: i32 = if let Ok(identifier) = ctx.identifier("sequence") {
        ctx.source()
            .world()
            .random_sequences
            .read()
            .as_ref()
            .expect("domain random sequences must be initialized")
            .with_sequence(&identifier, |random| random.next_i32_bounded(bound) + min)
    } else {
        Xoroshiro::from_seed(rand::random()).next_i32_bounded(bound) + min
    };

    if announce {
        ctx.source().server().broadcast_system_chat(
            &COMMANDS_RANDOM_ROLL
                .message([
                    ctx.source().sender().to_string(),
                    value.to_string(),
                    min.to_string(),
                    max.to_string(),
                ])
                .component(),
            None,
        )
    } else {
        ctx.source().send_success(
            &COMMANDS_RANDOM_SAMPLE_SUCCESS
                .message([value.to_string()])
                .component(),
            false,
        );
    }

    Ok(value)
}
