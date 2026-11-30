//! Vanilla command to give an effect to an entity.

use super::super::{
    brigadier::{ArgumentType, CommandNodeBuilder},
    execution::{CommandSource, SteelArgumentType, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};
use crate::behavior::MOB_EFFECT_BEHAVIORS;
use crate::command::brigadier::CommandSyntaxError;
use crate::command::execution::{SteelCommandContext, argument};
use crate::entity::{MobEffectInstance, SharedEntity};
use std::borrow::Cow;
use std::slice;
use steel_registry::mob_effect::MobEffectRef;
use steel_registry::mob_effect_instance::INFINITE_EFFECT_DURATION;
use steel_utils::{Identifier, TICKS_PER_SECOND, translations};
use text_components::TextComponent;
use text_components::translation::TranslatedMessage;

const BASE_DURATION: i32 = 600;
const BASE_AMPLIFIER: i32 = 0;
const BASE_HIDE_PARTICLES: bool = true;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("effect"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("effect")
        .then(
            literal("clear").executes(clear_self).then(
                argument("targets", SteelArgumentType::entities())
                    .executes(clear_multiple)
                    .then(
                        argument("effect", SteelArgumentType::mob_effect())
                            .executes(clear_multiple_with_effect),
                    ),
            ),
        )
        .then(
            literal("give").then(
                argument("targets", SteelArgumentType::entities()).then(
                    argument("effect", SteelArgumentType::mob_effect())
                        .executes(|ctx| {
                            give(ctx, BASE_DURATION, BASE_AMPLIFIER, BASE_HIDE_PARTICLES)
                        })
                        .then(
                            argument("seconds", ArgumentType::integer(1, 1_000_000))
                                .executes(|ctx| {
                                    give(
                                        ctx,
                                        ctx.integer("seconds")?,
                                        BASE_AMPLIFIER,
                                        BASE_HIDE_PARTICLES,
                                    )
                                })
                                .then(
                                    argument("amplifier", ArgumentType::integer(0, 255))
                                        .executes(|ctx| {
                                            give(
                                                ctx,
                                                ctx.integer("seconds")?,
                                                ctx.integer("amplifier")?,
                                                BASE_HIDE_PARTICLES,
                                            )
                                        })
                                        .then(
                                            argument("hideParticles", ArgumentType::bool())
                                                .executes(|ctx| {
                                                    give(
                                                        ctx,
                                                        ctx.integer("seconds")?,
                                                        ctx.integer("amplifier")?,
                                                        !ctx.boolean("hideParticles")?,
                                                    )
                                                }),
                                        ),
                                ),
                        )
                        .then(
                            literal("infinite")
                                .executes(|ctx| {
                                    give(
                                        ctx,
                                        INFINITE_EFFECT_DURATION,
                                        BASE_AMPLIFIER,
                                        BASE_HIDE_PARTICLES,
                                    )
                                })
                                .then(
                                    argument("amplifier", ArgumentType::integer(0, 255))
                                        .executes(|ctx| {
                                            give(
                                                ctx,
                                                INFINITE_EFFECT_DURATION,
                                                ctx.integer("amplifier")?,
                                                BASE_HIDE_PARTICLES,
                                            )
                                        })
                                        .then(
                                            argument("hideParticles", ArgumentType::bool())
                                                .executes(|ctx| {
                                                    give(
                                                        ctx,
                                                        INFINITE_EFFECT_DURATION,
                                                        ctx.integer("amplifier")?,
                                                        !ctx.boolean("hideParticles")?,
                                                    )
                                                }),
                                        ),
                                ),
                        ),
                ),
            ),
        )
}

fn clear_self(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let Some(entity) = ctx.source().entity() else {
        return Err(CommandSyntaxError::dynamic(TextComponent::from(
            &translations::PERMISSIONS_REQUIRES_ENTITY,
        )));
    };
    clear(ctx, slice::from_ref(entity), None)
}

fn clear_multiple(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let entities = ctx.entities("targets")?;
    clear(ctx, entities.as_slice(), None)
}

fn clear_multiple_with_effect(
    ctx: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    let entities = ctx.entities("targets")?;
    let effect = ctx.mob_effect("effect")?;
    clear(ctx, entities.as_slice(), Some(effect))
}
fn clear(
    ctx: &SteelCommandContext<CommandSource>,
    entities: &[SharedEntity],
    effect: Option<MobEffectRef>,
) -> Result<i32, CommandSyntaxError> {
    let (message, target_count) = if let Some(eff) = effect {
        let mut target_count = 0;
        for living_entity in entities
            .iter()
            .filter_map(|entity| entity.as_living_entity())
        {
            if living_entity.remove_mob_effect(eff) {
                target_count += 1;
            }
        }

        if target_count == 0 {
            return Err(CommandSyntaxError::dynamic(TextComponent::from(
                &translations::COMMANDS_EFFECT_CLEAR_SPECIFIC_FAILED,
            )));
        }

        let effect_component = create_effect_component(eff);

        let msg = if target_count == 1 {
            translations::COMMANDS_EFFECT_CLEAR_SPECIFIC_SUCCESS_SINGLE
                .message([
                    effect_component,
                    entities
                        .first()
                        .expect("At least one entity should exist")
                        .display_name(),
                ])
                .component()
        } else {
            translations::COMMANDS_EFFECT_CLEAR_SPECIFIC_SUCCESS_MULTIPLE
                .message([
                    effect_component,
                    TextComponent::plain(target_count.to_string()),
                ])
                .component()
        };

        (msg, target_count)
    } else {
        let target_count = entities
            .iter()
            .filter_map(|entity| entity.as_living_entity())
            .filter(|living| living.remove_all_mob_effect())
            .count() as i32;

        if target_count == 0 {
            return Err(CommandSyntaxError::dynamic(TextComponent::from(
                &translations::COMMANDS_EFFECT_CLEAR_EVERYTHING_FAILED,
            )));
        }

        let msg = if target_count == 1 {
            translations::COMMANDS_EFFECT_CLEAR_EVERYTHING_SUCCESS_SINGLE
                .message([entities
                    .first()
                    .expect("At least one entity should exist")
                    .display_name()])
                .component()
        } else {
            translations::COMMANDS_EFFECT_CLEAR_EVERYTHING_SUCCESS_MULTIPLE
                .message([TextComponent::plain(target_count.to_string())])
                .component()
        };

        (msg, target_count)
    };

    ctx.source().send_success(&message, true);

    Ok(target_count)
}

fn give(
    ctx: &SteelCommandContext<CommandSource>,
    duration_in_tick: i32,
    amplifier: i32,
    hide_particles: bool,
) -> Result<i32, CommandSyntaxError> {
    let entities = ctx.entities("targets")?;
    let effect = ctx.mob_effect("effect")?;

    let is_instant = MOB_EFFECT_BEHAVIORS
        .get_behavior(effect)
        .as_instantaneous()
        .is_some();

    let duration = match duration_in_tick {
        INFINITE_EFFECT_DURATION => -1,
        BASE_DURATION if is_instant => 1,
        BASE_DURATION => BASE_DURATION,
        val if is_instant => val,
        val => val * TICKS_PER_SECOND,
    };

    let target_count = entities
        .iter()
        .filter_map(|entity| entity.as_living_entity())
        .filter(|living| {
            living.add_mob_effect(
                MobEffectInstance::with_duration(effect, duration, amplifier)
                    .with_visible(hide_particles)
                    .with_show_icon(hide_particles),
            )
        })
        .count() as i32;

    if target_count == 0 {
        return Err(CommandSyntaxError::dynamic(
            translations::COMMANDS_EFFECT_GIVE_FAILED.msg().component(),
        ));
    }

    let effect_component = create_effect_component(effect);
    let message = if target_count == 1 {
        translations::COMMANDS_EFFECT_GIVE_SUCCESS_SINGLE
            .message([
                effect_component,
                entities
                    .first()
                    .expect("entities should contain exactly one element")
                    .display_name(),
            ])
            .component()
    } else {
        translations::COMMANDS_EFFECT_GIVE_SUCCESS_MULTIPLE
            .message([
                effect_component,
                TextComponent::plain(entities.len().to_string()),
            ])
            .component()
    };

    ctx.source().send_success(&message, true);

    Ok(target_count)
}

fn create_effect_component(effect: MobEffectRef) -> TextComponent {
    TextComponent::translated(TranslatedMessage {
        key: Cow::Owned(format!(
            "effect.{}.{}",
            effect.key.namespace, effect.key.path
        )),
        args: None,
        fallback: None,
    })
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;

    use super::super::create_dispatcher;
    use super::*;
    use crate::command::brigadier::{CommandDispatcher, NodeId};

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
    fn give_graph_matches_vanilla_argument_shape() {
        init_vanilla_registry();
        let Ok(dispatcher) = create_dispatcher() else {
            panic!("built-in commands should register");
        };
        let give = child(&dispatcher, dispatcher.root(), "effect");
        let Some(give_node) = dispatcher.node(give) else {
            panic!("give node should exist");
        };
        assert!(give_node.is_restricted());

        effect_clear_node(&dispatcher, give);
        effect_give_node(&dispatcher, give);
    }

    fn effect_clear_node(
        dispatcher: &CommandDispatcher<CommandSource, SteelCommandRuntime>,
        give_node: NodeId,
    ) {
        let clear = child(dispatcher, give_node, "clear");

        let targets = child(dispatcher, clear, "targets");
        assert_eq!(
            dispatcher
                .node(targets)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::entities())
        );
        assert!(matches!(
            dispatcher.node(targets),
            Some(node) if node.is_executable()
        ));

        let effect = child(dispatcher, targets, "effect");
        assert_eq!(
            dispatcher
                .node(effect)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::mob_effect())
        );
        assert!(matches!(
            dispatcher.node(effect),
            Some(node) if node.is_executable()
        ));
    }

    fn effect_give_node(
        dispatcher: &CommandDispatcher<CommandSource, SteelCommandRuntime>,
        give_node: NodeId,
    ) {
        let give = child(dispatcher, give_node, "give");
        let targets = child(dispatcher, give, "targets");

        let effect = child(dispatcher, targets, "effect");
        assert_eq!(
            dispatcher
                .node(effect)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::mob_effect())
        );
        assert!(matches!(
            dispatcher.node(effect),
            Some(node) if node.is_executable()
        ));

        let infinite = child(dispatcher, effect, "infinite");
        assert!(matches!(
            dispatcher.node(infinite),
            Some(node) if node.is_executable()
        ));
        effect_give_infinite_or_second_node(dispatcher, infinite);

        let seconds = child(dispatcher, effect, "seconds");
        assert_eq!(
            dispatcher
                .node(seconds)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::from(ArgumentType::integer(
                1, 1_000_000
            )))
        );
        assert!(matches!(
            dispatcher.node(effect),
            Some(node) if node.is_executable()
        ));
        effect_give_infinite_or_second_node(dispatcher, seconds);
    }

    fn effect_give_infinite_or_second_node(
        dispatcher: &CommandDispatcher<CommandSource, SteelCommandRuntime>,
        parent_node: NodeId,
    ) {
        let amplifier = child(dispatcher, parent_node, "amplifier");
        assert_eq!(
            dispatcher
                .node(amplifier)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::from(ArgumentType::integer(0, 255)))
        );
        assert!(matches!(
            dispatcher.node(amplifier),
            Some(node) if node.is_executable()
        ));

        let hide_particles = child(dispatcher, amplifier, "hideParticles");
        assert_eq!(
            dispatcher
                .node(hide_particles)
                .and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::from(ArgumentType::bool()))
        );
        assert!(matches!(
            dispatcher.node(hide_particles),
            Some(node) if node.is_executable()
        ));
    }
}
