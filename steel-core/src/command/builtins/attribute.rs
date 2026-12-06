//! Vanilla say command.

use super::super::{
    brigadier::CommandNodeBuilder,
    execution::{CommandSource, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};
use crate::command::brigadier::{ArgumentType, CommandSyntaxError};
use crate::command::execution::{SteelArgumentType, SteelCommandContext, argument};
use steel_registry::attribute::AttributeRef;
use steel_utils::Identifier;
use steel_utils::translations::{
    COMMANDS_ATTRIBUTE_FAILED_ENTITY, COMMANDS_ATTRIBUTE_FAILED_NO_ATTRIBUTE,
    COMMANDS_ATTRIBUTE_VALUE_GET_SUCCESS,
};
use text_components::TextComponent;
use text_components::translation::Translation;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("attribute"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("attribute").then(
        argument("target", SteelArgumentType::entity()).then(
            argument("attribute", SteelArgumentType::attribute()).then(
                literal("get").executes(get_attribute_value).then(
                    argument("scale", ArgumentType::double(f64::MIN, f64::MAX))
                        .executes(get_attribute_value),
                ),
            ),
        ),
    )
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "vanilla truncates scaled attribute result to int for command return value"
)]
fn get_attribute_value(
    ctx: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    let target = ctx.entity("target")?;
    let attribute = ctx.attribute("attribute")?;
    let scale = ctx.double("scale").unwrap_or(1.0);

    let living = target.as_living_entity().ok_or_else(|| {
        CommandSyntaxError::dynamic(
            COMMANDS_ATTRIBUTE_FAILED_ENTITY
                .message([target.display_name()])
                .component(),
        )
    })?;

    let Some(result) = living.attributes().lock().get_value(attribute) else {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_ATTRIBUTE_FAILED_NO_ATTRIBUTE
                .message([target.display_name(), get_attribute_description(attribute)])
                .component(),
        ));
    };

    ctx.source().send_success(
        &COMMANDS_ATTRIBUTE_VALUE_GET_SUCCESS
            .message([
                get_attribute_description(attribute),
                target.display_name(),
                TextComponent::plain(result.to_string()),
            ])
            .component(),
        false,
    );

    Ok((result * scale) as i32)
}

fn get_attribute_description(attribute: AttributeRef) -> TextComponent {
    Translation(attribute.translation_key).msg().component()
}
