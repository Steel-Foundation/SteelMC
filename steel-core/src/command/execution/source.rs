use std::{collections::BTreeSet, ptr, sync::Arc};

use glam::DVec3;
use text_components::{Modifier, TextComponent, format::Color};

use steel_math::{DEGREE_90, RAD_TO_DEG_F64, trig, wrap_degrees};
use steel_protocol::packets::game::ChatTypeBound;
use steel_registry::{
    vanilla_game_rules::{
        LOG_ADMIN_COMMANDS, MAX_COMMAND_FORKS, MAX_COMMAND_SEQUENCE_LENGTH, SEND_COMMAND_FEEDBACK,
    },
    world_clock::WorldClockRef,
};
use steel_utils::{Identifier, translations};

use super::{CommandExecutionContext, GameProfileArgument, selector::EntitySelector};
use crate::entity::prelude::*;
use crate::{
    command::{
        brigadier::CommandSyntaxError,
        registration::{entity_selector_advanced_permission_expr, entity_selector_permission_expr},
        sender::CommandSender,
        signing_context::CommandSigningContext,
    },
    entity::{Entity, EntityAnchor, SharedEntity},
    permission::{
        PermissionContext, PermissionExpr, PermissionGroupRule, PermissionKey,
        PermissionMetadataExpression, PermissionRuleExpression, PermissionSet, PermissionState,
    },
    player::{DomainResidenceToken, KnownPlayer, Player},
    scoreboard::Scoreboard,
    server::Server,
    world::World,
};

type CommandResultCallbackFn = dyn Fn(bool, i32) + Send + Sync;

/// A callback invoked after a terminal command returns or fails.
#[derive(Clone, Default)]
pub(crate) struct CommandResultCallback {
    callback: Option<Arc<CommandResultCallbackFn>>,
}

impl CommandResultCallback {
    pub(crate) fn new(callback: impl Fn(bool, i32) + Send + Sync + 'static) -> Self {
        Self {
            callback: Some(Arc::new(callback)),
        }
    }

    pub(crate) const fn empty() -> Self {
        Self { callback: None }
    }

    pub(crate) fn chain(first: Self, second: Self) -> Self {
        match (first.callback, second.callback) {
            (None, None) => Self::empty(),
            (Some(callback), None) | (None, Some(callback)) => Self {
                callback: Some(callback),
            },
            (Some(first), Some(second)) => Self::new(move |success, result| {
                first(success, result);
                second(success, result);
            }),
        }
    }

    pub(crate) fn on_result(&self, success: bool, result: i32) {
        if let Some(callback) = &self.callback {
            callback(success, result);
        }
    }
}

/// Read-only source data exposed to command argument parsers and suggestion providers.
pub(crate) trait CommandArgumentSource: Send + Sync {
    fn default_world_clock(&self) -> Option<WorldClockRef> {
        None
    }

    fn domain_exists(&self, _domain: &str) -> bool {
        false
    }

    fn domain_names(&self) -> Vec<&str> {
        Vec::new()
    }

    fn command_world_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn permission_context_world_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn command_storage_keys(&self) -> Vec<String> {
        Vec::new()
    }

    fn permission_rule_suggestions(&self) -> Vec<String> {
        Vec::new()
    }

    fn permission_metadata_suggestions(&self) -> Vec<String> {
        Vec::new()
    }

    fn user_permission_rule_suggestions(&self, _targets: &GameProfileArgument) -> Vec<String> {
        Vec::new()
    }

    fn user_permission_metadata_suggestions(&self, _targets: &GameProfileArgument) -> Vec<String> {
        Vec::new()
    }

    fn group_permission_rule_suggestions(&self, _group: &str) -> Vec<String> {
        Vec::new()
    }

    fn group_permission_metadata_suggestions(&self, _group: &str) -> Vec<String> {
        Vec::new()
    }

    fn entity_tag_suggestions(&self, _targets: &EntitySelector) -> Vec<String> {
        Vec::new()
    }

    fn permission_group_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn default_permission_group_suggestions(&self) -> Vec<String> {
        Vec::new()
    }

    fn command_block_permission_group_suggestions(&self) -> Vec<String> {
        Vec::new()
    }

    fn permission_collection_namespaces(&self) -> Vec<Identifier> {
        Vec::new()
    }

    /// Returns direct members of one collection, for membership-edit completion only.
    fn permission_collection_member_suggestions(&self, _collection: &Identifier) -> Vec<String> {
        Vec::new()
    }

    /// Returns whether this source may manage one permission key.
    ///
    /// Defaults to denial so suggestion providers never assume authority they were not given.
    fn can_manage_permission_key(&self, _key: &PermissionKey) -> bool {
        false
    }

    /// Returns whether this source may manage one named group.
    fn can_manage_permission_group(&self, _group: &str) -> bool {
        false
    }

    /// Returns group names this source may manage, for completion only.
    fn manageable_permission_group_names(&self) -> Vec<String> {
        self.permission_group_names()
            .into_iter()
            .filter(|group| self.can_manage_permission_group(group))
            .collect()
    }

    /// Returns collection ids this source may manage, for completion only.
    fn manageable_permission_collection_names(&self) -> Vec<Identifier> {
        self.permission_collection_namespaces()
            .into_iter()
            .filter(|collection| {
                self.can_manage_permission_key(&PermissionKey::from_identifier(collection))
            })
            .collect()
    }

    /// Returns permission rules to suggest.
    ///
    /// Completion lists every known key; handlers still check management authority.
    fn manageable_permission_rule_suggestions(&self) -> Vec<String> {
        self.permission_rule_suggestions()
    }

    /// Returns metadata keys to suggest.
    ///
    /// Completion lists every known key; handlers still check management authority.
    fn manageable_permission_metadata_suggestions(&self) -> Vec<String> {
        self.permission_metadata_suggestions()
    }

    fn non_operator_profile_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn all_profile_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn operator_profile_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn selector_player_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn selector_team_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn scoreboard_objective_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn allows_entity_selectors(&self) -> bool {
        false
    }

    fn allows_advanced_entity_selectors(&self) -> bool {
        false
    }
}

/// Source behavior required by the Steel command scheduler.
pub(crate) trait ExecutionCommandSource:
    CommandArgumentSource + Sized + Send + Sync + 'static
{
    /// Returns whether delayed work may still execute for this exact source.
    fn execution_is_current(&self) -> bool {
        true
    }

    fn with_callback(&self, callback: CommandResultCallback) -> Self;

    fn callback(&self) -> CommandResultCallback;

    fn handle_error(&self, error: &CommandSyntaxError, forked: bool);
}

/// Permission lookup required while constructing and traversing Steel command trees.
pub(crate) trait CommandPermissionSource: ExecutionCommandSource {
    fn permission_state(&self, permission: &PermissionExpr) -> Option<PermissionState>;

    /// Resolves one permission pattern, including wildcard rules.
    fn permission_pattern_state(&self, key: &PermissionKey) -> Option<PermissionState>;

    fn has_permission(&self, permission: &PermissionExpr) -> bool {
        self.permission_state(permission) == Some(PermissionState::Allow)
    }

    fn has_permission_pattern(&self, key: &PermissionKey) -> bool {
        self.permission_pattern_state(key) == Some(PermissionState::Allow)
    }

    /// Returns whether this source may manage the given permission expression.
    fn can_manage_permission(&self, permission: &PermissionKey) -> bool {
        self.has_permission_pattern(&permission.manage_authority())
    }

    /// Returns whether this source may manage the given group rule.
    fn can_manage_group_rule(&self, rule: &PermissionGroupRule) -> bool {
        match rule {
            PermissionGroupRule::Expression(expression) => {
                self.can_manage_permission(expression.key())
            }
            PermissionGroupRule::Collection(collection) => {
                self.can_manage_permission(&PermissionKey::from_identifier(collection))
            }
        }
    }

    /// Returns whether this source may manage the raw `allow`/`deny` rule text.
    fn can_manage_rule(&self, rule: &str) -> bool {
        PermissionGroupRule::parse(rule.to_owned())
            .is_ok_and(|rule| self.can_manage_group_rule(&rule))
    }
}

/// Authorization state captured when command execution starts.
///
/// Vanilla keeps the initiating permission state when `/execute` changes the
/// execution entity, position, or world. Keeping this separate from the
/// mutable execution fields prevents source transforms from changing which
/// contextual Steel permissions apply. Player permissions come from the
/// persistence-published server state so delayed client refreshes cannot extend
/// revoked command access.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandAuthorizationContext {
    permission_context: PermissionContext,
    player_permissions: Option<PermissionSet>,
    world_scope: CommandWorldScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CommandWorldScope {
    Global,
    Domain(Box<str>),
}

impl CommandAuthorizationContext {
    fn for_player(world: steel_utils::Identifier, permissions: PermissionSet) -> Self {
        let domain = world.namespace.to_string().into_boxed_str();
        Self {
            permission_context: PermissionContext::for_world(world),
            player_permissions: Some(permissions),
            world_scope: CommandWorldScope::Domain(domain),
        }
    }

    fn unrestricted(world: steel_utils::Identifier) -> Self {
        Self {
            permission_context: PermissionContext::for_world(world),
            player_permissions: None,
            world_scope: CommandWorldScope::Global,
        }
    }

    const fn permission_context(&self) -> &PermissionContext {
        &self.permission_context
    }

    fn permission_state(&self, permission: &PermissionExpr) -> Option<PermissionState> {
        let Some(permissions) = &self.player_permissions else {
            return Some(PermissionState::Allow);
        };
        permissions.resolve_in(permission, self.permission_context())
    }

    fn permission_pattern_state(&self, key: &PermissionKey) -> Option<PermissionState> {
        let Some(permissions) = &self.player_permissions else {
            return Some(PermissionState::Allow);
        };
        permissions.resolve_key_in(key, self.permission_context())
    }

    fn allows_execution_domain(&self, domain: &str) -> bool {
        match &self.world_scope {
            CommandWorldScope::Global => true,
            CommandWorldScope::Domain(execution_domain) => execution_domain.as_ref() == domain,
        }
    }
}

/// Immutable Minecraft command execution source.
#[derive(Clone)]
pub(crate) struct CommandSource {
    sender: CommandSender,
    player: Option<Arc<Player>>,
    entity: Option<SharedEntity>,
    world: Arc<World>,
    server: Arc<Server>,
    position: DVec3,
    rotation: (f32, f32),
    anchor: EntityAnchor,
    authorization: CommandAuthorizationContext,
    sender_residence: Option<DomainResidenceToken>,
    effective_player_residence: Option<DomainResidenceToken>,
    callback: CommandResultCallback,
    silent: bool,
    signing_context: Option<Arc<CommandSigningContext>>,
}

impl CommandSource {
    pub(super) fn for_name_resolution(
        server: Arc<Server>,
        world: Arc<World>,
        entity: SharedEntity,
        position: DVec3,
        rotation: (f32, f32),
    ) -> Self {
        let authorization = CommandAuthorizationContext {
            permission_context: PermissionContext::for_world(world.key.clone()),
            player_permissions: None,
            world_scope: CommandWorldScope::Domain(world.domain().to_owned().into_boxed_str()),
        };
        Self {
            sender: CommandSender::Console,
            player: None,
            entity: Some(entity),
            world,
            server,
            position,
            rotation,
            anchor: EntityAnchor::default(),
            authorization,
            sender_residence: None,
            effective_player_residence: None,
            callback: CommandResultCallback::empty(),
            silent: true,
            signing_context: None,
        }
    }

    pub(crate) fn new(sender: CommandSender, server: Arc<Server>) -> Self {
        let player = sender.get_player().cloned();
        let world = player.as_ref().map_or_else(
            || Arc::clone(server.overworld()),
            |player| player.get_world(),
        );
        let entity = player
            .as_ref()
            .map(|player| Arc::clone(player) as SharedEntity);
        let position = entity.as_ref().map_or_else(
            || {
                let level_data = world.level_data.read();
                let spawn = &level_data.data().spawn;
                DVec3::new(f64::from(spawn.x), f64::from(spawn.y), f64::from(spawn.z))
            },
            |entity| entity.position(),
        );
        let rotation = entity
            .as_ref()
            .map_or((0.0, 0.0), |entity| entity.rotation());
        let sender_residence = sender
            .get_player()
            .map(|player| player.domain_residence_token());
        let effective_player_residence = entity
            .as_ref()
            .and_then(|entity| entity.cast::<Player>())
            .map(Player::domain_residence_token);
        let authorization = match &sender {
            CommandSender::Player(player) => CommandAuthorizationContext::for_player(
                world.key.clone(),
                server.command_permission_snapshot(player.gameprofile.id()),
            ),
            CommandSender::Console | CommandSender::Rcon => {
                CommandAuthorizationContext::unrestricted(world.key.clone())
            }
        };

        Self {
            sender,
            player,
            entity,
            world,
            server,
            position,
            rotation,
            anchor: EntityAnchor::default(),
            authorization,
            sender_residence,
            effective_player_residence,
            callback: CommandResultCallback::empty(),
            silent: false,
            signing_context: None,
        }
    }

    pub(crate) const fn sender(&self) -> &CommandSender {
        &self.sender
    }

    pub(crate) const fn player(&self) -> Option<&Arc<Player>> {
        self.player.as_ref()
    }

    pub(crate) const fn entity(&self) -> Option<&SharedEntity> {
        self.entity.as_ref()
    }

    pub(crate) const fn world(&self) -> &Arc<World> {
        &self.world
    }

    pub(crate) const fn server(&self) -> &Arc<Server> {
        &self.server
    }

    /// Returns whether `/execute` may project this source into `domain`.
    ///
    /// Player-originated command chains remain confined to their initial
    /// domain. Console and Rcon sources are unrestricted.
    pub(crate) fn allows_execution_domain(&self, domain: &str) -> bool {
        self.authorization.allows_execution_domain(domain)
    }

    pub(crate) const fn position(&self) -> DVec3 {
        self.position
    }

    pub(crate) const fn rotation(&self) -> (f32, f32) {
        self.rotation
    }

    pub(crate) const fn anchor(&self) -> EntityAnchor {
        self.anchor
    }

    pub(crate) fn with_entity(&self, entity: SharedEntity) -> Self {
        let mut source = self.clone();
        source.player = entity.cast::<Player>().and_then(|entity_player| {
            self.server
                .get_players()
                .into_iter()
                .find(|player| ptr::eq(player.as_ref(), entity_player))
        });
        source.effective_player_residence =
            entity.cast::<Player>().map(Player::domain_residence_token);
        source.entity = Some(entity);
        source
    }

    pub(crate) fn with_world(&self, world: Arc<World>) -> Result<Self, CommandSyntaxError> {
        if !self.allows_execution_domain(world.domain()) {
            return Err(CommandSyntaxError::dynamic(
                "Players cannot execute commands across Steel domains",
            ));
        }
        let mut source = self.clone();
        if self.world.key != world.key {
            let scale =
                self.world.dimension_type.coordinate_scale / world.dimension_type.coordinate_scale;
            source.position.x *= scale;
            source.position.z *= scale;
        }
        source.world = world;
        Ok(source)
    }

    pub(crate) fn with_position(&self, position: DVec3) -> Self {
        let mut source = self.clone();
        source.position = position;
        source
    }

    pub(crate) fn with_rotation(&self, rotation: (f32, f32)) -> Self {
        let mut source = self.clone();
        source.rotation = normalize_rotation(rotation);
        source
    }

    pub(crate) fn with_anchor(&self, anchor: EntityAnchor) -> Self {
        let mut source = self.clone();
        source.anchor = anchor;
        source
    }

    pub(crate) fn facing_position(&self, target: DVec3) -> Self {
        let delta = target - self.anchor_position();
        let horizontal = delta.x.hypot(delta.z);
        let pitch = (-trig::atan2(delta.y, horizontal) * RAD_TO_DEG_F64) as f32;
        let yaw = (trig::atan2(delta.z, delta.x) * RAD_TO_DEG_F64) as f32 - DEGREE_90;
        self.with_rotation((yaw, pitch))
    }

    pub(crate) fn anchor_position(&self) -> DVec3 {
        if self.anchor == EntityAnchor::Eyes
            && let Some(entity) = &self.entity
        {
            return DVec3::new(
                self.position.x,
                self.position.y + entity.eye_height(),
                self.position.z,
            );
        }
        self.position
    }

    #[expect(
        dead_code,
        reason = "silent command-source derivation is retained for future vanilla command paths"
    )]
    pub(crate) fn with_suppressed_output(&self) -> Self {
        let mut source = self.clone();
        source.silent = true;
        source
    }

    #[expect(
        dead_code,
        reason = "custom executors need to inspect silent command-source state"
    )]
    pub(crate) const fn is_silent(&self) -> bool {
        self.silent
    }

    pub(crate) fn with_signing_context(mut self, context: Option<CommandSigningContext>) -> Self {
        self.signing_context = context.map(Arc::new);
        self
    }

    #[must_use]
    pub fn signing_context(&self) -> Option<&CommandSigningContext> {
        self.signing_context.as_deref()
    }

    /// Sends informational command output straight to the sender.
    ///
    /// Unlike [`Self::send_success`], this ignores the `sendCommandFeedback`
    /// game rule and never broadcasts to admins - it's for output the sender
    /// explicitly asked for (e.g. `/version`), not command-result feedback.
    pub(crate) fn send_system_message(&self, message: &TextComponent) {
        if !self.silent {
            self.sender.send_message(message);
        }
    }

    pub(crate) fn send_success(&self, message: &TextComponent, broadcast_to_admins: bool) {
        if self.silent {
            return;
        }

        let accepts_success = self.sender.accepts_command_feedback();
        if accepts_success {
            self.sender.send_message(message);
        }
        if broadcast_to_admins {
            self.broadcast_to_admins(message);
        }
    }

    pub(crate) fn send_failure(&self, message: TextComponent) {
        if !self.silent {
            self.sender.send_message(&message.color(Color::Red));
        }
    }

    fn sequence_limit(&self) -> usize {
        let value = self.world.get_game_rule(&MAX_COMMAND_SEQUENCE_LENGTH);
        value.max(1) as usize
    }

    fn fork_limit(&self) -> usize {
        let value = self.world.get_game_rule(&MAX_COMMAND_FORKS);
        value.max(0) as usize
    }

    fn broadcast_to_admins(&self, message: &TextComponent) {
        let sender_name = admin_broadcast_source_name(self.entity.as_deref(), &self.sender);
        let broadcast = translations::CHAT_TYPE_ADMIN
            .message([sender_name, message.clone()])
            .component()
            .color(Color::Gray)
            .italic(true);

        if self.world.get_game_rule(&SEND_COMMAND_FEEDBACK) {
            let sender_uuid = self
                .sender
                .get_player()
                .map(|player| player.gameprofile.id());
            for player in self.server.get_players() {
                if Some(player.gameprofile.id()) != sender_uuid
                    && self.server.is_operator(player.gameprofile.id())
                {
                    player.send_message(&broadcast);
                }
            }
        }

        if !matches!(self.sender, CommandSender::Console)
            && self.world.get_game_rule(&LOG_ADMIN_COMMANDS)
        {
            CommandSender::Console.send_message(&broadcast);
        }
    }

    pub fn bind_chat_type(&self, registry_id: i32) -> ChatTypeBound {
        let sender_name = self.entity().map_or_else(
            || TextComponent::plain(self.sender.to_string()),
            |entity| entity.display_name(),
        );

        ChatTypeBound::new(registry_id, sender_name)
    }
}

impl ExecutionCommandSource for CommandSource {
    fn execution_is_current(&self) -> bool {
        let sender_is_current = self.sender.get_player().is_none_or(|player| {
            self.sender_residence.is_some_and(|residence| {
                self.server.command_world_for_player(player).is_some()
                    && player.is_domain_residence_current(residence)
            })
        });
        if !sender_is_current {
            return false;
        }

        self.entity
            .as_ref()
            .and_then(|entity| entity.cast::<Player>())
            .is_none_or(|player| {
                self.effective_player_residence.is_some_and(|residence| {
                    self.server.command_world_for_player(player).is_some()
                        && player.is_domain_residence_current(residence)
                })
            })
    }

    fn with_callback(&self, callback: CommandResultCallback) -> Self {
        let mut source = self.clone();
        source.callback = callback;
        source
    }

    fn callback(&self) -> CommandResultCallback {
        self.callback.clone()
    }

    fn handle_error(&self, error: &CommandSyntaxError, forked: bool) {
        if forked || self.silent {
            return;
        }
        self.send_failure(error.message_component());
        if let Some(context) = error.context_component() {
            self.sender.send_message(&context);
        }
    }
}

impl CommandArgumentSource for CommandSource {
    fn entity_tag_suggestions(&self, targets: &EntitySelector) -> Vec<String> {
        targets
            .find_entities(self)
            .unwrap_or_default()
            .into_iter()
            .flat_map(|entity| entity.tags())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn default_world_clock(&self) -> Option<WorldClockRef> {
        self.world.dimension_type.default_clock
    }

    fn domain_exists(&self, domain: &str) -> bool {
        self.server.worlds.has_domain(domain)
    }

    fn domain_names(&self) -> Vec<&str> {
        self.server.worlds.domain_names().collect()
    }

    fn command_world_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for key in self.server.worlds.keys() {
            names.push(key.to_string());
        }
        names
    }

    fn permission_context_world_names(&self) -> Vec<String> {
        self.server.worlds.keys().map(ToString::to_string).collect()
    }

    fn command_storage_keys(&self) -> Vec<String> {
        self.server
            .command_storage
            .get(self.world.domain())
            .map_or_else(Vec::new, |storage| {
                storage
                    .keys()
                    .into_iter()
                    .map(|key| key.to_string())
                    .collect()
            })
    }

    fn permission_rule_suggestions(&self) -> Vec<String> {
        self.server.permission_rule_suggestions()
    }

    fn permission_metadata_suggestions(&self) -> Vec<String> {
        self.server.permission_metadata_suggestions()
    }

    fn user_permission_rule_suggestions(&self, targets: &GameProfileArgument) -> Vec<String> {
        let mut suggestions = BTreeSet::new();
        for uuid in profile_argument_uuids(self, targets) {
            let Some(state) = self.server.player_permission_state(uuid) else {
                continue;
            };
            suggestions.extend(
                state
                    .overrides()
                    .entries()
                    .iter()
                    .filter(|entry| self.can_manage_permission(entry.key()))
                    .map(|entry| {
                        PermissionRuleExpression::new(entry.key().clone(), entry.context().clone())
                            .to_string()
                    }),
            );
        }
        suggestions.into_iter().collect()
    }

    fn user_permission_metadata_suggestions(&self, targets: &GameProfileArgument) -> Vec<String> {
        if !source_has_permission(self, "steel:permission.metadata") {
            return Vec::new();
        }
        let mut suggestions = BTreeSet::new();
        for uuid in profile_argument_uuids(self, targets) {
            let Some(state) = self.server.player_permission_state(uuid) else {
                continue;
            };
            suggestions.extend(state.metadata_overrides().entries().iter().map(|entry| {
                PermissionMetadataExpression::new(entry.key().clone(), entry.context().clone())
                    .to_string()
            }));
        }
        suggestions.into_iter().collect()
    }

    fn group_permission_rule_suggestions(&self, group: &str) -> Vec<String> {
        if !can_manage_group(self, group) {
            return Vec::new();
        }
        self.server
            .permissions
            .group_config_snapshot()
            .groups
            .get(group)
            .into_iter()
            .flat_map(|group| group.allow.iter().chain(&group.deny))
            .filter(|expression| self.can_manage_rule(expression))
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn group_permission_metadata_suggestions(&self, group: &str) -> Vec<String> {
        if !source_has_permission(self, "steel:permission.metadata")
            || !can_manage_group(self, group)
        {
            return Vec::new();
        }
        self.server
            .permissions
            .group_config_snapshot()
            .groups
            .get(group)
            .into_iter()
            .flat_map(|group| group.metadata.iter().map(|rule| rule.key.clone()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn permission_group_names(&self) -> Vec<String> {
        self.server.permissions.group_names()
    }

    fn default_permission_group_suggestions(&self) -> Vec<String> {
        self.server
            .permissions
            .group_config_snapshot()
            .default_groups
    }

    fn command_block_permission_group_suggestions(&self) -> Vec<String> {
        self.server
            .permissions
            .group_config_snapshot()
            .command_block_groups
    }

    fn permission_collection_namespaces(&self) -> Vec<Identifier> {
        self.server.permissions.collection_names()
    }

    fn permission_collection_member_suggestions(&self, collection: &Identifier) -> Vec<String> {
        self.server
            .permissions
            .collections_snapshot()
            .get(collection)
            .into_iter()
            .flat_map(|collection| collection.members().iter().map(ToString::to_string))
            .collect()
    }

    fn can_manage_permission_key(&self, key: &PermissionKey) -> bool {
        CommandPermissionSource::can_manage_permission(self, key)
    }

    fn can_manage_permission_group(&self, group: &str) -> bool {
        can_manage_group(self, group)
    }

    fn non_operator_profile_names(&self) -> Vec<String> {
        profile_names(self.server(), false, false)
    }

    fn all_profile_names(&self) -> Vec<String> {
        all_profile_names(self.server())
    }

    fn operator_profile_names(&self) -> Vec<String> {
        profile_names(self.server(), true, true)
    }

    fn selector_player_names(&self) -> Vec<String> {
        let domain = self.world.domain();
        self.server
            .get_players()
            .into_iter()
            .filter(|player| {
                self.server
                    .command_world_for_player(player)
                    .is_some_and(|world| world.domain() == domain)
            })
            .map(|player| player.gameprofile.name().to_owned())
            .collect()
    }

    fn selector_team_names(&self) -> Vec<String> {
        self.server
            .scoreboards
            .get(self.world.domain())
            .map_or_else(Vec::new, Scoreboard::team_names)
    }

    fn scoreboard_objective_names(&self) -> Vec<String> {
        self.server
            .scoreboards
            .get(self.world.domain())
            .map_or_else(Vec::new, Scoreboard::objective_names)
    }

    fn allows_entity_selectors(&self) -> bool {
        CommandPermissionSource::has_permission(self, &entity_selector_permission_expr())
    }

    fn allows_advanced_entity_selectors(&self) -> bool {
        CommandPermissionSource::has_permission(self, &entity_selector_advanced_permission_expr())
    }
}

fn profile_argument_uuids(
    source: &CommandSource,
    argument: &GameProfileArgument,
) -> BTreeSet<uuid::Uuid> {
    match argument {
        GameProfileArgument::Selector(selector) => {
            selector.find_online_profile_players(source).map_or_else(
                |_| BTreeSet::new(),
                |players| {
                    players
                        .into_iter()
                        .map(|player| player.gameprofile.id())
                        .collect()
                },
            )
        }
        GameProfileArgument::Direct(value) => {
            let known = source.server.known_players();
            let uuid = uuid::Uuid::parse_str(value)
                .ok()
                .or_else(|| known.by_name(value).map(KnownPlayer::uuid))
                .or_else(|| {
                    source
                        .server
                        .get_players()
                        .into_iter()
                        .find(|player| player.gameprofile.name().eq_ignore_ascii_case(value))
                        .map(|player| player.gameprofile.id())
                });
            uuid.into_iter().collect()
        }
    }
}

fn can_manage_group(source: &CommandSource, group: &str) -> bool {
    source_has_permission(source, &format!("steel:permission.group.{group}"))
}

fn source_has_permission(source: &CommandSource, value: &str) -> bool {
    PermissionKey::parse(value)
        .is_ok_and(|key| CommandPermissionSource::has_permission_pattern(source, &key))
}

fn profile_names(server: &Server, operator: bool, include_known: bool) -> Vec<String> {
    let players = server.get_players();
    let mut names = Vec::new();
    for player in &players {
        if operator == server.is_operator(player.gameprofile.id()) {
            names.push(player.gameprofile.name().to_owned());
        }
    }

    if !include_known {
        return names;
    }

    for known in server.known_players().entries() {
        if names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(known.last_known_name()))
            || players.iter().any(|player| {
                player
                    .gameprofile
                    .name()
                    .eq_ignore_ascii_case(known.last_known_name())
            })
        {
            continue;
        }
        let is_operator = server.is_operator(known.uuid());
        if operator == is_operator {
            names.push(known.last_known_name().to_owned());
        }
    }
    names
}

fn all_profile_names(server: &Server) -> Vec<String> {
    let players = server.get_players();
    let mut names = players
        .iter()
        .map(|player| player.gameprofile.name().to_owned())
        .collect::<Vec<_>>();
    for known in server.known_players().entries() {
        if names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(known.last_known_name()))
        {
            continue;
        }
        names.push(known.last_known_name().to_owned());
    }
    names
}

impl CommandPermissionSource for CommandSource {
    fn permission_state(&self, permission: &PermissionExpr) -> Option<PermissionState> {
        self.authorization.permission_state(permission)
    }

    fn permission_pattern_state(&self, key: &PermissionKey) -> Option<PermissionState> {
        self.authorization.permission_pattern_state(key)
    }
}

impl CommandExecutionContext<CommandSource> {
    pub(crate) fn for_source(source: &CommandSource) -> Self {
        Self::new(source.sequence_limit(), source.fork_limit())
    }
}

fn admin_broadcast_source_name(
    entity: Option<&dyn Entity>,
    sender: &CommandSender,
) -> TextComponent {
    entity.map_or_else(
        || TextComponent::plain(sender.to_string()),
        |entity| TextComponent::plain(entity.plain_text_name()),
    )
}

fn normalize_rotation((yaw, pitch): (f32, f32)) -> (f32, f32) {
    (wrap_degrees(yaw), wrap_degrees(pitch))
}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use glam::DVec3;
    use text_components::TextComponent;

    use steel_registry::{entity_type::EntityTypeRef, vanilla_entities};
    use steel_utils::Identifier;

    use super::{CommandAuthorizationContext, admin_broadcast_source_name, normalize_rotation};
    use crate::command::sender::CommandSender;
    use crate::entity::EntityProps;
    use crate::entity::EntityTable;
    use crate::entity::WeakSelf;
    use crate::entity::layer::EntityLayer;
    use crate::entity::{Entity, EntityBase};
    use crate::permission::{
        PermissionContext, PermissionEntry, PermissionExpr, PermissionKey, PermissionSet,
        PermissionState,
    };

    struct NamedTestEntity {
        base: EntityBase,
    }

    crate::entity::impl_test_downcast_type!(NamedTestEntity);

    impl EntityTable for NamedTestEntity {
        type Layer = EntityLayer;
        const ENTITY: EntityProps<Self> = EntityProps {
            plain_text_name: |_| "Executor".to_owned(),
            ..EntityProps::new()
        };
    }

    impl Entity for NamedTestEntity {
        fn base(&self) -> &EntityBase {
            &self.base
        }

        fn entity_type(&self) -> EntityTypeRef {
            &vanilla_entities::ITEM
        }
    }

    #[test]
    fn rotation_normalization_matches_command_source_stack() {
        assert_eq!(normalize_rotation((540.0, -540.0)), (-180.0, -180.0));
        assert_eq!(normalize_rotation((-181.0, 181.0)), (179.0, -179.0));
    }

    #[test]
    fn admin_broadcast_uses_current_execution_entity_name() {
        let entity = NamedTestEntity {
            base: EntityBase::new(
                1,
                DVec3::ZERO,
                vanilla_entities::ITEM.dimensions,
                Weak::new(),
                WeakSelf::detached(),
            ),
        };

        assert_eq!(
            admin_broadcast_source_name(Some(&entity), &CommandSender::Console),
            TextComponent::plain("Executor")
        );
        assert_eq!(
            admin_broadcast_source_name(None, &CommandSender::Console),
            TextComponent::plain("Server")
        );
    }

    #[test]
    fn authorization_context_captures_initial_world_scope() {
        let world = Identifier::new("lobby", "spawn");
        let authorization =
            CommandAuthorizationContext::for_player(world.clone(), PermissionSet::new());

        assert_eq!(
            authorization.permission_context(),
            &PermissionContext::for_world(world)
        );
        assert!(authorization.allows_execution_domain("lobby"));
        assert!(!authorization.allows_execution_domain("survival"));
    }

    #[test]
    fn authorization_context_uses_published_snapshot_instead_of_stale_player_permissions() {
        let world = Identifier::new("lobby", "spawn");
        let permission = Identifier::vanilla_static("command.stop");
        let key = PermissionKey::from_identifier(&permission);
        let stale_player_permissions =
            PermissionSet::from_entries([PermissionEntry::allow(key.clone())]);
        assert!(stale_player_permissions.allows_key(&key));

        let authorization = CommandAuthorizationContext::for_player(world, PermissionSet::new());

        assert_eq!(
            authorization.permission_state(&PermissionExpr::key(permission)),
            None
        );
    }

    #[test]
    fn unrestricted_authorization_allows_console_permissions() {
        let authorization =
            CommandAuthorizationContext::unrestricted(Identifier::new("default", "overworld"));
        let permission = PermissionExpr::key(Identifier::vanilla_static("command.stop"));

        assert_eq!(
            authorization.permission_state(&permission),
            Some(PermissionState::Allow)
        );
        assert!(authorization.allows_execution_domain("default"));
        assert!(authorization.allows_execution_domain("survival"));
    }
}
