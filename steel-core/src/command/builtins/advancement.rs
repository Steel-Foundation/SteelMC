use std::sync::Arc;

use text_components::TextComponent;

use steel_registry::REGISTRY;
use steel_registry::advancement::registry::{AdvancementNode, FrozenAdvancementRegistry};
use steel_utils::{Identifier, translations};

use crate::command::brigadier::{
    ArgumentType, CommandNodeBuilder, CommandSyntaxError, SuggestionsBuilder,
};
use crate::command::execution::{
    CommandSource, SteelArgumentType, SteelCommandRuntime, SteelSuggestionContext, argument,
    literal, suggest_list,
};
use crate::command::registration::CommandRegistration;
use crate::entity::EntityMethods;
use crate::player::Player;
use crate::player::advancement::PlayerAdvancement;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("advancement"), |_| command())
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    macro_rules! build_action {
        ($name:expr, $action:expr) => {
            literal($name)
                .then(argument("targets", SteelArgumentType::players())
                .then(literal("only")
                    .then(
                        argument("advancement", SteelArgumentType::advancement())
                        .executes(
                            |c| {
                                let snap = &REGISTRY.advancements.snapshot();
                                perform_and_show(
                                    c.source(),
                                    snap,
                                    &c.players("targets")?,
                                    $action,
                                    &get_advancements(
                                        snap,
                                        c.advancement("advancement")?,
                                        Mode::Only,
                                    ),
                                )
                            },
                        )
                        .then(
                            argument("criterion", ArgumentType::greedy_string())
                            .suggests(
                                |c: &SteelSuggestionContext<'_, CommandSource>,
                                b: &mut SuggestionsBuilder<'_>| {
                                    if let Ok(advancement) = c.advancement("advancement")  {
                                        REGISTRY.advancements.with_value_by_key(&advancement,
                                        |adv| suggest_list(b,adv.criteria_ids()));
                                    };
                                },
                            )
                            .executes(|c| {
                                let snap = &REGISTRY.advancements.snapshot();
                                perform_criterion(
                                    c.source(),
                                    snap,
                                    &c.players("targets")?,
                                    $action,
                                    &c.advancement("advancement")?,
                                    c.string("criterion")?,
                                )
                            }),
                        ),
                    ),
                )
                .then(literal("from").then(
                    argument("advancement", SteelArgumentType::advancement()).executes(|c| {
                        let snap = &REGISTRY.advancements.snapshot();
                        perform_and_show(
                            c.source(),
                            snap,
                            &c.players("targets")?,
                            $action,
                            &get_advancements(snap,c.advancement("advancement")?, Mode::From),
                        )
                    }),
                ))
                .then(literal("until").then(
                    argument("advancement", SteelArgumentType::advancement()).executes(|c| {
                        let snap = &REGISTRY.advancements.snapshot();
                        perform_and_show(
                            c.source(),
                            snap,
                            &c.players("targets")?,
                            $action,
                            &get_advancements(snap,c.advancement("advancement")?, Mode::Until),
                        )
                    }),
                ))
                .then(literal("through").then(
                    argument("advancement", SteelArgumentType::advancement()).executes(|c| {
                        let snap = &REGISTRY.advancements.snapshot();
                        perform_and_show(
                            c.source(),
                            snap,
                            &c.players("targets")?,
                            $action,
                            &get_advancements(snap,c.advancement("advancement")?, Mode::Through),
                        )
                    }),
                ))
                .then(literal("everything").executes(|c| {
                    let snap = &REGISTRY.advancements.snapshot();
                    perform(
                        c.source(),
                        snap,
                        &c.players("targets")?,
                        $action,
                        &snap.get_all_key(),
                        false,
                    )
                })))
        };
    }
    literal("advancement")
        .then(build_action!("grant", Action::Grant))
        .then(build_action!("revoke", Action::Revoke))
}

#[derive(Clone, Copy)]
pub enum Action {
    Grant,
    Revoke,
}

impl Action {
    /// inner function that directly take the locked [`PlayerAdvancement`]
    fn perform_single_inner(
        self,
        player: &Player,
        guard: &mut PlayerAdvancement,
        advancement: &Identifier,
    ) -> bool {
        let Some(advancement_idx) = guard.registry().get_idx_by_key(advancement) else {
            return false;
        };
        let progress = guard
            .progress
            .get_mut_or_start_progress(&Arc::clone(guard.registry()), advancement_idx);
        match self {
            Self::Grant => {
                if progress.is_done() {
                    return false;
                }
                let criteria: Vec<String> = progress
                    .get_remaining_criteria()
                    .map(str::to_owned)
                    .collect();
                for criterion in criteria {
                    guard.award(player, advancement, &criterion);
                }
                true
            }
            Self::Revoke => {
                if !progress.has_progress() {
                    return false;
                }
                let criteria: Vec<String> = progress
                    .get_completed_criteria()
                    .map(str::to_owned)
                    .collect();
                for criterion in criteria {
                    guard.revoke(advancement, &criterion);
                }
                true
            }
        }
    }

    fn perform(
        self,
        player: &Arc<Player>,
        advancements: &[Identifier],
        show_advancement: bool,
    ) -> i32 {
        let mut guard = player.session.advancements.lock();
        if !show_advancement {
            guard.flush_dirty(player, true);
        }
        let count = advancements
            .iter()
            .filter(|advancement| self.perform_single_inner(player, &mut guard, advancement))
            .count() as i32;
        if !show_advancement {
            guard.flush_dirty(player, false);
        }
        count
    }

    fn perform_criterion(
        self,
        player: &Arc<Player>,
        advancement: &Identifier,
        criterion: &str,
    ) -> bool {
        let mut guard = player.session.advancements.lock();
        match self {
            Self::Grant => guard.award(player, advancement, criterion),
            Self::Revoke => guard.revoke(advancement, criterion),
        }
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Only,
    Through,
    From,
    Until,
    #[expect(unused, reason = "to match vanilla")]
    Everything,
}

impl Mode {
    const fn parents(self) -> bool {
        match self {
            Self::Only | Self::From => false,
            Self::Through | Self::Until | Self::Everything => true,
        }
    }

    const fn children(self) -> bool {
        match self {
            Self::Only | Self::Until => false,
            Self::Through | Self::From | Self::Everything => true,
        }
    }
}

fn get_advancements(
    registry: &FrozenAdvancementRegistry,
    target: Identifier,
    mode: Mode,
) -> Vec<Identifier> {
    let target_node = registry.get_by_key(&target);
    target_node.map_or_else(
        || vec![target.clone()],
        |target_node| {
            let mut advancements = Vec::new();
            if mode.parents() {
                let mut parent = target_node.parent();
                while let Some(parent_id) = parent {
                    let current_node = registry.get_by_idx(parent_id);
                    advancements.push(current_node.value().key().clone());
                    parent = current_node.parent();
                }
            }
            advancements.push(target.clone());
            if mode.children() {
                add_children(registry, target_node, &mut advancements);
            }
            advancements
        },
    )
}

fn add_children(
    registry: &FrozenAdvancementRegistry,
    parent: &AdvancementNode,
    output: &mut Vec<Identifier>,
) {
    for child in parent.children() {
        let node = registry.get_by_idx(child);
        output.push(node.value().key().clone());
        add_children(registry, node, output);
    }
}

#[inline]
fn perform_and_show(
    context: &CommandSource,
    registry: &FrozenAdvancementRegistry,
    players: &[Arc<Player>],
    action: Action,
    advancements: &[Identifier],
) -> Result<i32, CommandSyntaxError> {
    perform(context, registry, players, action, advancements, true)
}

#[inline]
fn perform_error_generator(
    registry: &FrozenAdvancementRegistry,
    targets: &[Arc<Player>],
    action: Action,
    advancements: &[Identifier],
) -> Result<i32, CommandSyntaxError> {
    if let [first_advancement] = &advancements {
        let advancement_name = registry.get_by_key(first_advancement).map_or_else(
            || first_advancement.to_string().into(),
            |adv| adv.value().name(),
        );
        if let [first_player] = targets {
            Err(CommandSyntaxError::dynamic(
                match action {
                    Action::Grant => &translations::COMMANDS_ADVANCEMENT_GRANT_ONE_TO_ONE_FAILURE,
                    Action::Revoke => &translations::COMMANDS_ADVANCEMENT_REVOKE_ONE_TO_ONE_FAILURE,
                }
                .message([advancement_name, first_player.display_name()]),
            ))
        } else {
            Err(CommandSyntaxError::dynamic(
                match action {
                    Action::Grant => &translations::COMMANDS_ADVANCEMENT_GRANT_ONE_TO_MANY_FAILURE,
                    Action::Revoke => {
                        &translations::COMMANDS_ADVANCEMENT_REVOKE_ONE_TO_MANY_FAILURE
                    }
                }
                .message([advancement_name, targets.len().to_string().into()]),
            ))
        }
    } else if let [first_player] = targets {
        Err(CommandSyntaxError::dynamic(
            match action {
                Action::Grant => &translations::COMMANDS_ADVANCEMENT_GRANT_MANY_TO_ONE_FAILURE,
                Action::Revoke => &translations::COMMANDS_ADVANCEMENT_REVOKE_MANY_TO_ONE_FAILURE,
            }
            .message([
                advancements.len().to_string().into(),
                first_player.display_name(),
            ]),
        ))
    } else {
        Err(CommandSyntaxError::dynamic(
            match action {
                Action::Grant => &translations::COMMANDS_ADVANCEMENT_GRANT_MANY_TO_MANY_FAILURE,
                Action::Revoke => &translations::COMMANDS_ADVANCEMENT_REVOKE_MANY_TO_MANY_FAILURE,
            }
            .message([
                TextComponent::from(advancements.len().to_string()),
                TextComponent::from(targets.len().to_string()),
            ]),
        ))
    }
}
fn perform(
    context: &CommandSource,
    registry: &FrozenAdvancementRegistry,
    targets: &[Arc<Player>],
    action: Action,
    advancements: &[Identifier],
    show_advancement: bool,
) -> Result<i32, CommandSyntaxError> {
    let mut player_count = 0;
    let mut advancement_count = 0;
    let mut players = Vec::new();
    for player in targets {
        let count = action.perform(player, advancements, show_advancement);
        if count > 0 {
            player_count += 1;
            players.push(player);
        }
        advancement_count += count;
    }
    if advancement_count == 0 {
        return perform_error_generator(registry, targets, action, advancements);
    }
    let translate = if let [first_advancement] = &advancements {
        let advancement_name = registry.get_by_key(first_advancement).map_or_else(
            || first_advancement.to_string().into(),
            |adv| adv.value().name(),
        );
        if let [first_player] = players[..] {
            match action {
                Action::Grant => &translations::COMMANDS_ADVANCEMENT_GRANT_ONE_TO_ONE_SUCCESS,
                Action::Revoke => &translations::COMMANDS_ADVANCEMENT_REVOKE_ONE_TO_ONE_SUCCESS,
            }
            .message([advancement_name, first_player.display_name()])
            .component()
        } else {
            match action {
                Action::Grant => &translations::COMMANDS_ADVANCEMENT_GRANT_ONE_TO_MANY_SUCCESS,
                Action::Revoke => &translations::COMMANDS_ADVANCEMENT_REVOKE_ONE_TO_MANY_SUCCESS,
            }
            .message([advancement_name, player_count.to_string().into()])
            .component()
        }
    } else if let [first_player] = players[..] {
        match action {
            Action::Grant => &translations::COMMANDS_ADVANCEMENT_GRANT_MANY_TO_ONE_SUCCESS,
            Action::Revoke => &translations::COMMANDS_ADVANCEMENT_REVOKE_MANY_TO_ONE_SUCCESS,
        }
        .message([
            advancements.len().to_string().into(),
            first_player.display_name(),
        ])
        .component()
    } else {
        match action {
            Action::Grant => &translations::COMMANDS_ADVANCEMENT_GRANT_MANY_TO_MANY_SUCCESS,
            Action::Revoke => &translations::COMMANDS_ADVANCEMENT_REVOKE_MANY_TO_MANY_SUCCESS,
        }
        .message([
            TextComponent::from(advancements.len().to_string()),
            TextComponent::from(player_count.to_string()),
        ])
        .component()
    };
    context.send_success(&translate, true);
    Ok(advancement_count)
}

pub fn perform_criterion(
    context: &CommandSource,
    registry: &FrozenAdvancementRegistry,
    targets: &[Arc<Player>],
    action: Action,
    advancement_key: &Identifier,
    criterion: &str,
) -> Result<i32, CommandSyntaxError> {
    let Some(advancement) = registry.value_by_key(advancement_key) else {
        return Err(CommandSyntaxError::dynamic(
            translations::ARGUMENT_RESOURCE_NOT_FOUND.message([
                TextComponent::from("advancement"),
                advancement_key.to_string().into(),
            ]),
        ));
    };
    if !advancement.has_criterion(criterion) {
        return Err(CommandSyntaxError::dynamic(
            translations::COMMANDS_ADVANCEMENT_CRITERION_NOT_FOUND
                .message([advancement.name(), criterion.to_owned().into()]),
        ));
    }

    let changed_targets = targets
        .iter()
        .filter(|player| action.perform_criterion(player, advancement_key, criterion))
        .collect::<Vec<_>>();
    let player_count = changed_targets.len() as i32;

    if player_count == 0 {
        if let [first_player] = targets {
            Err(CommandSyntaxError::dynamic(
                match action {
                    Action::Grant => {
                        &translations::COMMANDS_ADVANCEMENT_GRANT_CRITERION_TO_ONE_FAILURE
                    }
                    Action::Revoke => {
                        &translations::COMMANDS_ADVANCEMENT_REVOKE_CRITERION_TO_ONE_FAILURE
                    }
                }
                .message([
                    criterion.to_owned().into(),
                    advancement.name(),
                    first_player.display_name(),
                ]),
            ))
        } else {
            Err(CommandSyntaxError::dynamic(
                match action {
                    Action::Grant => {
                        &translations::COMMANDS_ADVANCEMENT_GRANT_CRITERION_TO_MANY_FAILURE
                    }
                    Action::Revoke => {
                        &translations::COMMANDS_ADVANCEMENT_REVOKE_CRITERION_TO_MANY_FAILURE
                    }
                }
                .message([
                    criterion.to_owned().into(),
                    advancement.name(),
                    targets.len().to_string().into(),
                ]),
            ))
        }
    } else {
        let targets = changed_targets.as_slice();
        let translate = if let [first_player] = targets {
            match action {
                Action::Grant => &translations::COMMANDS_ADVANCEMENT_GRANT_CRITERION_TO_ONE_SUCCESS,
                Action::Revoke => {
                    &translations::COMMANDS_ADVANCEMENT_REVOKE_CRITERION_TO_ONE_SUCCESS
                }
            }
            .message([
                criterion.to_owned().into(),
                advancement.name(),
                first_player.display_name(),
            ])
            .component()
        } else {
            match action {
                Action::Grant => {
                    &translations::COMMANDS_ADVANCEMENT_GRANT_CRITERION_TO_MANY_SUCCESS
                }
                Action::Revoke => {
                    &translations::COMMANDS_ADVANCEMENT_REVOKE_CRITERION_TO_MANY_SUCCESS
                }
            }
            .message([
                criterion.to_owned().into(),
                advancement.name(),
                player_count.to_string().into(),
            ])
            .component()
        };
        context.send_success(&translate, true);
        Ok(player_count)
    }
}
