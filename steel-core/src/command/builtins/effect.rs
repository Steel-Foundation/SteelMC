//! Vanilla command to give an effect to an entity.

use std::slice;

use text_components::TextComponent;

use steel_registry::REGISTRY;
use steel_registry::mob_effect::MobEffectRef;
use steel_registry::mob_effect_instance::INFINITE_EFFECT_DURATION;
use steel_utils::{Identifier, TICKS_PER_SECOND, translations};

use crate::behavior::MOB_EFFECT_BEHAVIORS;
use crate::command::brigadier::CommandSyntaxError;
use crate::command::execution::{SteelCommandContext, argument};
use crate::command::{
    brigadier::{ArgumentType, CommandNodeBuilder},
    execution::{CommandSource, SteelArgumentType, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};
use crate::entity::EntityCast as _;
use crate::entity::{
    Living, MAX_EFFECT_AMPLIFIER, MIN_EFFECT_AMPLIFIER, MobEffectInstance, SharedEntity,
};

const DEFAULT_DURATION_TICKS: i32 = 600;
const DEFAULT_AMPLIFIER: i32 = 0;
const DEFAULT_VISIBLE: bool = true;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("effect"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("effect")
        .then(clear_subcommand())
        .then(give_subcommand())
}

fn clear_subcommand() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("clear").executes(clear_self).then(
        argument("targets", SteelArgumentType::entities())
            .executes(clear_multiple)
            .then(
                argument("effect", SteelArgumentType::mob_effect_or_tag()).executes(clear_specific),
            ),
    )
}

fn give_subcommand() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("give").then(
        argument("targets", SteelArgumentType::entities()).then(
            argument("effect", SteelArgumentType::mob_effect_or_tag())
                .executes(|ctx| give(ctx, None, DEFAULT_AMPLIFIER, DEFAULT_VISIBLE))
                .then(
                    argument("seconds", ArgumentType::integer(1, 1_000_000))
                        .executes(|ctx| {
                            give(
                                ctx,
                                Some(ctx.integer("seconds")?),
                                DEFAULT_AMPLIFIER,
                                DEFAULT_VISIBLE,
                            )
                        })
                        .then(
                            argument(
                                "amplifier",
                                ArgumentType::integer(MIN_EFFECT_AMPLIFIER, MAX_EFFECT_AMPLIFIER),
                            )
                            .executes(|ctx| {
                                give(
                                    ctx,
                                    Some(ctx.integer("seconds")?),
                                    ctx.integer("amplifier")?,
                                    DEFAULT_VISIBLE,
                                )
                            })
                            .then(
                                argument("hideParticles", ArgumentType::bool()).executes(|ctx| {
                                    give(
                                        ctx,
                                        Some(ctx.integer("seconds")?),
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
                                Some(INFINITE_EFFECT_DURATION),
                                DEFAULT_AMPLIFIER,
                                DEFAULT_VISIBLE,
                            )
                        })
                        .then(
                            argument(
                                "amplifier",
                                ArgumentType::integer(MIN_EFFECT_AMPLIFIER, MAX_EFFECT_AMPLIFIER),
                            )
                            .executes(|ctx| {
                                give(
                                    ctx,
                                    Some(INFINITE_EFFECT_DURATION),
                                    ctx.integer("amplifier")?,
                                    DEFAULT_VISIBLE,
                                )
                            })
                            .then(
                                argument("hideParticles", ArgumentType::bool()).executes(|ctx| {
                                    give(
                                        ctx,
                                        Some(INFINITE_EFFECT_DURATION),
                                        ctx.integer("amplifier")?,
                                        !ctx.boolean("hideParticles")?,
                                    )
                                }),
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
    clear_all(ctx, slice::from_ref(entity))
}

fn clear_multiple(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let entities = ctx.entities("targets")?;
    clear_all(ctx, entities.as_slice())
}

fn clear_all(
    ctx: &SteelCommandContext<CommandSource>,
    entities: &[SharedEntity],
) -> Result<i32, CommandSyntaxError> {
    let changes =
        EffectChanges::apply(entities, |living| i32::from(living.remove_all_mob_effect()));
    let message = match changes.changed_entities.as_slice() {
        [] => {
            return Err(CommandSyntaxError::dynamic(TextComponent::from(
                &translations::COMMANDS_EFFECT_CLEAR_EVERYTHING_FAILED,
            )));
        }
        [entity] => translations::COMMANDS_EFFECT_CLEAR_EVERYTHING_SUCCESS_SINGLE
            .message([entity.display_name()])
            .component(),
        several => translations::COMMANDS_EFFECT_CLEAR_EVERYTHING_SUCCESS_MULTIPLE
            .message([count_component(several.len())])
            .component(),
    };

    ctx.source().send_success(&message, true);
    Ok(changes.total)
}

fn clear_specific(ctx: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let entities = ctx.entities("targets")?;
    let effects = requested_effects(ctx)?;

    let changes = EffectChanges::apply(&entities, |living| {
        effects
            .iter()
            .filter(|effect| living.remove_mob_effect(effect))
            .count() as i32
    });
    let removed = TextComponent::plain(changes.total.to_string());
    let message = match changes.changed_entities.as_slice() {
        [] => {
            return Err(CommandSyntaxError::dynamic(match entities.as_slice() {
                [entity] => translations::COMMANDS_EFFECT_CLEAR_SPECIFIC_FAILED_SINGLE
                    .message([entity.display_name()])
                    .component(),
                _ => translations::COMMANDS_EFFECT_CLEAR_SPECIFIC_FAILED_MULTIPLE
                    .message([count_component(entities.len())])
                    .component(),
            }));
        }
        [entity] => translations::COMMANDS_EFFECT_CLEAR_SPECIFIC_SUCCESS_SINGLE
            .message([removed, entity.display_name()])
            .component(),
        several => translations::COMMANDS_EFFECT_CLEAR_SPECIFIC_SUCCESS_MULTIPLE
            .message([removed, count_component(several.len())])
            .component(),
    };

    ctx.source().send_success(&message, true);
    Ok(changes.total)
}

fn give(
    ctx: &SteelCommandContext<CommandSource>,
    seconds: Option<i32>,
    amplifier: i32,
    visible: bool,
) -> Result<i32, CommandSyntaxError> {
    let entities = ctx.entities("targets")?;
    let effects = requested_effects(ctx)?;

    let changes = EffectChanges::apply(&entities, |living| {
        effects
            .iter()
            .filter(|effect| {
                let duration = duration_in_ticks(seconds, effect);
                living.add_mob_effect(
                    MobEffectInstance::with_duration(effect, duration, amplifier)
                        .with_visible(visible)
                        .with_show_icon(visible),
                )
            })
            .count() as i32
    });
    let applied = TextComponent::plain(changes.total.to_string());
    let message = match changes.changed_entities.as_slice() {
        [] => {
            let requested = count_component(effects.len());
            return Err(CommandSyntaxError::dynamic(match entities.as_slice() {
                [entity] => translations::COMMANDS_EFFECT_GIVE_FAILED_SINGLE
                    .message([requested, entity.display_name()])
                    .component(),
                _ => translations::COMMANDS_EFFECT_GIVE_FAILED_MULTIPLE
                    .message([requested, count_component(entities.len())])
                    .component(),
            }));
        }
        [entity] => translations::COMMANDS_EFFECT_GIVE_SUCCESS_SINGLE
            .message([applied, entity.display_name()])
            .component(),
        several => translations::COMMANDS_EFFECT_GIVE_SUCCESS_MULTIPLE
            .message([applied, count_component(several.len())])
            .component(),
    };

    ctx.source().send_success(&message, true);
    Ok(changes.total)
}

fn requested_effects(
    ctx: &SteelCommandContext<CommandSource>,
) -> Result<Vec<MobEffectRef>, CommandSyntaxError> {
    let effects = ctx
        .mob_effect_or_tag("effect")?
        .resolve(&REGISTRY.mob_effects);
    if effects.is_empty() {
        return Err(CommandSyntaxError::dynamic(TextComponent::from(
            &translations::COMMANDS_EFFECT_NO_EFFECTS,
        )));
    }
    Ok(effects)
}

fn duration_in_ticks(seconds: Option<i32>, effect: MobEffectRef) -> i32 {
    let is_instant = MOB_EFFECT_BEHAVIORS
        .get_behavior(effect)
        .as_instantaneous()
        .is_some();

    match seconds {
        None if is_instant => 1,
        None => DEFAULT_DURATION_TICKS,
        Some(INFINITE_EFFECT_DURATION) => INFINITE_EFFECT_DURATION,
        Some(seconds) if is_instant => seconds,
        Some(seconds) => seconds * TICKS_PER_SECOND,
    }
}

fn count_component(count: usize) -> TextComponent {
    TextComponent::plain(count.to_string())
}

/// Effects changed by one command, summed over its targets.
struct EffectChanges<'a> {
    total: i32,
    /// Targets with at least one changed effect.
    changed_entities: Vec<&'a SharedEntity>,
}

impl<'a> EffectChanges<'a> {
    /// Runs `change` on every living target; it returns how many effects changed.
    fn apply(entities: &'a [SharedEntity], change: impl Fn(&Living<'_>) -> i32) -> Self {
        let mut changes = Self {
            total: 0,
            changed_entities: Vec::new(),
        };
        for entity in entities {
            let count = entity
                .cast::<Living<'_>>()
                .map_or(0, |living| change(&living));
            if count > 0 {
                changes.total += count;
                changes.changed_entities.push(entity);
            }
        }
        changes
    }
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
            Some(&SteelArgumentType::mob_effect_or_tag())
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
            Some(&SteelArgumentType::mob_effect_or_tag())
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
