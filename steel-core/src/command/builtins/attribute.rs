//! Vanilla say command.

use super::super::{
    brigadier::CommandNodeBuilder,
    execution::{CommandSource, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};
use crate::command::brigadier::{ArgumentType, CommandSyntaxError, SuggestionsBuilder};
use crate::command::execution::{
    SteelArgumentType, SteelCommandContext, SteelSuggestionContext, argument,
};
use crate::entity::attribute::{AttributeMap, AttributeModifier};
use crate::entity::{LivingEntity, SharedEntity};
use steel_registry::attribute::{AttributeModifierOperation, AttributeRef};
use steel_utils::Identifier;
use steel_utils::translations::{
    COMMANDS_ATTRIBUTE_BASE_VALUE_GET_SUCCESS, COMMANDS_ATTRIBUTE_BASE_VALUE_RESET_SUCCESS,
    COMMANDS_ATTRIBUTE_BASE_VALUE_SET_SUCCESS, COMMANDS_ATTRIBUTE_FAILED_ENTITY,
    COMMANDS_ATTRIBUTE_FAILED_MODIFIER_ALREADY_PRESENT, COMMANDS_ATTRIBUTE_FAILED_NO_ATTRIBUTE,
    COMMANDS_ATTRIBUTE_FAILED_NO_MODIFIER, COMMANDS_ATTRIBUTE_MODIFIER_ADD_SUCCESS,
    COMMANDS_ATTRIBUTE_MODIFIER_REMOVE_SUCCESS, COMMANDS_ATTRIBUTE_MODIFIER_VALUE_GET_SUCCESS,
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
            argument("attribute", SteelArgumentType::attribute())
                .then(
                    literal("get").executes(get_attribute_value).then(
                        argument("scale", ArgumentType::double(f64::MIN, f64::MAX))
                            .executes(get_attribute_value),
                    ),
                )
                .then(
                    literal("base")
                        .then(
                            literal("set").then(
                                argument("value", ArgumentType::double(f64::MIN, f64::MAX))
                                    .executes(set_attribute_base),
                            ),
                        )
                        .then(
                            literal("get").executes(get_attribute_base).then(
                                argument("scale", ArgumentType::double(f64::MIN, f64::MAX))
                                    .executes(get_attribute_base),
                            ),
                        )
                        .then(literal("reset").executes(reset_attribute_base)),
                )
                .then(
                    literal("modifier")
                        .then(
                            literal("add").then(
                                argument("id", SteelArgumentType::storage_key()).then(
                                    argument("value", ArgumentType::double(f64::MIN, f64::MAX))
                                        .then(literal("add_value").executes(|ctx| {
                                            add_modifier(ctx, AttributeModifierOperation::AddValue)
                                        }))
                                        .then(literal("add_multiplied_base").executes(|ctx| {
                                            add_modifier(
                                                ctx,
                                                AttributeModifierOperation::AddMultipliedBase,
                                            )
                                        }))
                                        .then(literal("add_multiplied_total").executes(|ctx| {
                                            add_modifier(
                                                ctx,
                                                AttributeModifierOperation::AddMultipliedTotal,
                                            )
                                        })),
                                ),
                            ),
                        )
                        .then(
                            literal("remove").then(
                                argument("id", SteelArgumentType::storage_key())
                                    .suggests(suggest_attribute_modifiers)
                                    .executes(remove_modifier),
                            ),
                        )
                        .then(
                            literal("value").then(
                                literal("get").then(
                                    argument("id", SteelArgumentType::storage_key())
                                        .suggests(suggest_attribute_modifiers)
                                        .executes(get_attribute_modifier)
                                        .then(
                                            argument(
                                                "scale",
                                                ArgumentType::double(f64::MIN, f64::MAX),
                                            )
                                            .executes(get_attribute_modifier),
                                        ),
                                ),
                            ),
                        ),
                ),
        ),
    )
}

/// Validates that `target` is a living entity possessing `attribute` and invokes `f` with a mutable lock on its [`AttributeMap`].
///
/// # Errors
///
/// Returns a [`CommandSyntaxError`] if `target` is not a living entity or does not have the requested `attribute`.
fn with_attribute_map<R>(
    target: &SharedEntity,
    attribute: AttributeRef,
    f: impl FnOnce(&mut AttributeMap) -> Result<R, CommandSyntaxError>,
) -> Result<R, CommandSyntaxError> {
    let living = get_living_entity(target)?;
    let mut attributes = living.attributes().lock();

    if !attributes.has_attribute(attribute) {
        return Err(CommandSyntaxError::dynamic(
            COMMANDS_ATTRIBUTE_FAILED_NO_ATTRIBUTE
                .message([target.display_name(), get_attribute_description(attribute)])
                .component(),
        ));
    }

    f(&mut attributes)
}

fn get_living_entity(entity: &SharedEntity) -> Result<&dyn LivingEntity, CommandSyntaxError> {
    entity.as_living_entity().ok_or_else(|| {
        CommandSyntaxError::dynamic(
            COMMANDS_ATTRIBUTE_FAILED_ENTITY
                .message([entity.display_name()])
                .component(),
        )
    })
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

    let result = with_attribute_map(&target, attribute, |map| Ok(map.required_value(attribute)))?;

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

#[expect(
    clippy::cast_possible_truncation,
    reason = "vanilla truncates scaled attribute result to int for command return value"
)]
fn get_attribute_base(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let target = ctx.entity("target")?;
    let attribute = ctx.attribute("attribute")?;
    let scale = ctx.double("scale").unwrap_or(1.0);

    let result = with_attribute_map(&target, attribute, |map| {
        Ok(map.get_base_value(attribute).unwrap_or(0.0))
    })?;

    ctx.source().send_success(
        &COMMANDS_ATTRIBUTE_BASE_VALUE_GET_SUCCESS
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

fn set_attribute_base(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let target = ctx.entity("target")?;
    let attribute = ctx.attribute("attribute")?;
    let value = ctx.double("value")?;

    with_attribute_map(&target, attribute, |map| {
        map.set_base_value(attribute, value);
        Ok(())
    })?;

    ctx.source().send_success(
        &COMMANDS_ATTRIBUTE_BASE_VALUE_SET_SUCCESS
            .message([
                get_attribute_description(attribute),
                target.display_name(),
                TextComponent::plain(value.to_string()),
            ])
            .component(),
        false,
    );
    Ok(1)
}

fn reset_attribute_base(
    ctx: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    let target = ctx.entity("target")?;
    let attribute = ctx.attribute("attribute")?;

    let value = with_attribute_map(&target, attribute, |map| {
        if map.reset_base_value(target.entity_type(), attribute) {
            Ok(map.get_base_value(attribute).unwrap_or(0.0))
        } else {
            Err(CommandSyntaxError::dynamic(
                COMMANDS_ATTRIBUTE_FAILED_NO_ATTRIBUTE
                    .message([target.display_name(), get_attribute_description(attribute)])
                    .component(),
            ))
        }
    })?;

    ctx.source().send_success(
        &COMMANDS_ATTRIBUTE_BASE_VALUE_RESET_SUCCESS
            .message([
                get_attribute_description(attribute),
                target.display_name(),
                TextComponent::plain(value.to_string()),
            ])
            .component(),
        false,
    );
    Ok(1)
}

fn get_attribute_modifier(
    ctx: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    let target = ctx.entity("target")?;
    let attribute = ctx.attribute("attribute")?;
    let id = ctx.identifier("id")?;
    let scale = ctx.double("scale").unwrap_or(1.0);

    let result = with_attribute_map(&target, attribute, |map| {
        let modifier = map.get_modifier(attribute, &id).ok_or_else(|| {
            CommandSyntaxError::dynamic(
                COMMANDS_ATTRIBUTE_FAILED_NO_MODIFIER
                    .message([
                        target.display_name(),
                        get_attribute_description(attribute),
                        TextComponent::plain(id.to_string()),
                    ])
                    .component(),
            )
        })?;

        Ok(modifier.amount)
    })?;

    ctx.source().send_success(
        &COMMANDS_ATTRIBUTE_MODIFIER_VALUE_GET_SUCCESS
            .message([
                TextComponent::plain(id.to_string()),
                get_attribute_description(attribute),
                target.display_name(),
                TextComponent::plain(result.to_string()),
            ])
            .component(),
        false,
    );
    Ok((result * scale) as i32)
}

fn add_modifier(
    ctx: &SteelCommandContext<CommandSource>,
    operation: AttributeModifierOperation,
) -> Result<i32, CommandSyntaxError> {
    let target = ctx.entity("target")?;
    let attribute = ctx.attribute("attribute")?;
    let id = ctx.identifier("id")?;
    let value = ctx.double("value")?;

    with_attribute_map(&target, attribute, |map| {
        let modifier = AttributeModifier {
            id: id.clone(),
            amount: value,
            operation,
        };
        if !map.add_modifier(attribute, modifier, true) {
            return Err(CommandSyntaxError::dynamic(
                COMMANDS_ATTRIBUTE_FAILED_MODIFIER_ALREADY_PRESENT
                    .message([
                        target.display_name(),
                        get_attribute_description(attribute),
                        TextComponent::plain(id.to_string()),
                    ])
                    .component(),
            ));
        }
        Ok(())
    })?;

    ctx.source().send_success(
        &COMMANDS_ATTRIBUTE_MODIFIER_ADD_SUCCESS
            .message([
                TextComponent::plain(id.to_string()),
                get_attribute_description(attribute),
                target.display_name(),
            ])
            .component(),
        false,
    );
    Ok(1)
}

fn remove_modifier(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let target = ctx.entity("target")?;
    let attribute = ctx.attribute("attribute")?;
    let id = ctx.identifier("id")?;

    with_attribute_map(&target, attribute, |map| {
        if map.remove_modifier(attribute, id) {
            ctx.source().send_success(
                &COMMANDS_ATTRIBUTE_MODIFIER_REMOVE_SUCCESS
                    .message([
                        TextComponent::plain(id.to_string()),
                        get_attribute_description(attribute),
                        target.display_name(),
                    ])
                    .component(),
                false,
            );

            Ok(1)
        } else {
            Err(CommandSyntaxError::dynamic(
                COMMANDS_ATTRIBUTE_FAILED_NO_MODIFIER
                    .message([
                        target.display_name(),
                        get_attribute_description(attribute),
                        TextComponent::plain(id.to_string()),
                    ])
                    .component(),
            ))
        }
    })
}

fn suggest_attribute_modifiers(
    c: &SteelSuggestionContext<'_, CommandSource>,
    b: &mut SuggestionsBuilder<'_>,
) {
    let Ok(target) = c.entity("target") else {
        return;
    };
    let Ok(attribute) = c.attribute("attribute") else {
        return;
    };
    let Some(living) = target.as_living_entity() else {
        return;
    };

    let ids = living.attributes().lock().modifier_ids(attribute);
    for id in ids {
        b.suggest(id.to_string());
    }
}

fn get_attribute_description(attribute: AttributeRef) -> TextComponent {
    Translation(attribute.translation_key).msg().component()
}
