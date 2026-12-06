use steel_utils::Identifier;

use crate::command::execution::{CommandArgumentSource, CommandPermissionSource};
use crate::command::{
    brigadier::{
        ArgumentType, CommandDispatcher, CommandRedirectTarget, CommandRequirement,
        CommandSyntaxError, NodeId,
    },
    execution::{
        CommandResultCallback, ExecutionCommandSource, SteelCommandRuntime, argument, literal,
    },
};
use crate::permission::{
    OWNERS_COLLECTION, PermissionCollectionMember, PermissionCollections, PermissionEntry,
    PermissionExpr, PermissionGroupRule, PermissionKey, PermissionSet, PermissionState,
};

use super::{CommandDispatcherBuilder, CommandRegistration, CommandRegistrationError};

struct TestSource {
    callback: CommandResultCallback,
    permission: Option<PermissionState>,
    permission_set: Option<PermissionSet>,
    expected_permission: Option<&'static str>,
    context_allowed: bool,
}

impl ExecutionCommandSource for TestSource {
    fn with_callback(&self, callback: CommandResultCallback) -> Self {
        Self {
            callback,
            permission: self.permission,
            permission_set: self.permission_set.clone(),
            expected_permission: self.expected_permission,
            context_allowed: self.context_allowed,
        }
    }

    fn callback(&self) -> CommandResultCallback {
        self.callback.clone()
    }

    fn handle_error(&self, _error: &CommandSyntaxError, _forked: bool) {}
}

impl CommandArgumentSource for TestSource {}

impl CommandPermissionSource for TestSource {
    fn permission_state(&self, permission: &PermissionExpr) -> Option<PermissionState> {
        if let Some(permission_set) = &self.permission_set {
            return permission_set.resolve(permission);
        }
        if let Some(expected) = self.expected_permission {
            let PermissionExpr::Key(permission) = permission else {
                panic!("test command should use one derived permission key");
            };
            assert_eq!(permission.to_string(), expected);
        }
        self.permission
    }

    fn permission_pattern_state(&self, key: &PermissionKey) -> Option<PermissionState> {
        if let Some(permission_set) = &self.permission_set {
            return permission_set.resolve_key(key);
        }
        self.permission
    }
}

type TestDispatcher = CommandDispatcher<TestSource, SteelCommandRuntime>;

fn command(id: Identifier, child: &'static str) -> CommandRegistration<TestSource> {
    let root = id.path.clone();
    CommandRegistration::new(id, move |_| {
        literal(root).then(literal(child).executes(|_| Ok(1)))
    })
}

fn self_redirecting_command(id: Identifier) -> CommandRegistration<TestSource> {
    let root = id.path.clone();
    CommandRegistration::new(id, move |_| {
        literal(root).then(literal("again").redirects(CommandRedirectTarget::CommandRoot))
    })
}

fn declared_collections() -> PermissionCollections {
    PermissionCollections::vanilla()
}

fn build(
    registrations: impl IntoIterator<Item = CommandRegistration<TestSource>>,
) -> TestDispatcher {
    let mut builder = CommandDispatcherBuilder::new();
    for registration in registrations {
        assert!(builder.register(registration).is_ok());
    }
    let collections = declared_collections();
    let Ok(dispatcher) = builder.build(&collections) else {
        panic!("valid command declarations should build");
    };
    dispatcher
}

fn child(dispatcher: &TestDispatcher, parent: NodeId, name: &str) -> NodeId {
    let Some(children) = dispatcher.children(parent) else {
        panic!("parent should belong to dispatcher");
    };
    let Some(child) = children.iter().copied().find(|node| {
        dispatcher
            .node(*node)
            .is_some_and(|node| node.name() == name)
    }) else {
        panic!("child '{name}' should exist");
    };
    child
}

fn root_names(dispatcher: &TestDispatcher) -> Vec<&str> {
    let Some(children) = dispatcher.children(dispatcher.root()) else {
        panic!("dispatcher root should exist");
    };
    children
        .iter()
        .map(|child| {
            let Some(node) = dispatcher.node(*child) else {
                panic!("root child should exist");
            };
            node.name()
        })
        .collect()
}

fn child_names<'a>(dispatcher: &'a TestDispatcher, root: &str) -> Vec<&'a str> {
    let root = child(dispatcher, dispatcher.root(), root);
    let Some(children) = dispatcher.children(root) else {
        panic!("command root should exist");
    };
    children
        .iter()
        .map(|child| {
            let Some(node) = dispatcher.node(*child) else {
                panic!("command child should exist");
            };
            node.name()
        })
        .collect()
}

fn source(permission: Option<PermissionState>, expected_permission: &'static str) -> TestSource {
    TestSource {
        callback: CommandResultCallback::empty(),
        permission,
        permission_set: None,
        expected_permission: Some(expected_permission),
        context_allowed: true,
    }
}

fn permission_source(entries: impl IntoIterator<Item = PermissionEntry>) -> TestSource {
    TestSource {
        callback: CommandResultCallback::empty(),
        permission: None,
        permission_set: Some(PermissionSet::from_entries(entries)),
        expected_permission: None,
        context_allowed: true,
    }
}

fn permission_entry(value: &str, state: PermissionState) -> PermissionEntry {
    let Ok(key) = PermissionKey::parse(value) else {
        panic!("test permission key should parse");
    };
    PermissionEntry::new(key, state)
}

#[test]
fn unique_commands_do_not_pollute_the_root_with_namespaced_variants() {
    let dispatcher = build([
        command(Identifier::new_static("minecraft", "seed"), "first"),
        command(Identifier::from_steel("fly"), "second"),
    ]);

    assert_eq!(root_names(&dispatcher), ["seed", "fly"]);
}

#[test]
fn collisions_keep_the_first_root_and_expose_both_namespaced_commands() {
    let dispatcher = build([
        command(Identifier::new_static("minecraft", "home"), "vanilla"),
        command(Identifier::new_static("example", "home"), "plugin"),
    ]);

    assert_eq!(
        root_names(&dispatcher),
        ["home", "minecraft:home", "example:home"]
    );
    assert_eq!(child_names(&dispatcher, "home"), ["vanilla"]);
    assert_eq!(child_names(&dispatcher, "minecraft:home"), ["vanilla"]);
    assert_eq!(child_names(&dispatcher, "example:home"), ["plugin"]);
}

#[test]
fn alias_collisions_use_the_same_owner_policy() {
    let dispatcher = build([
        command(Identifier::new_static("first", "warp"), "first").alias("home"),
        command(Identifier::new_static("second", "home"), "second"),
    ]);

    assert_eq!(
        root_names(&dispatcher),
        ["warp", "home", "first:warp", "second:home"]
    );
    assert_eq!(child_names(&dispatcher, "home"), ["first"]);
    assert_eq!(child_names(&dispatcher, "second:home"), ["second"]);
}

#[test]
fn symbolic_command_root_redirects_follow_each_registered_clone() {
    let dispatcher = build([
        self_redirecting_command(Identifier::new_static("minecraft", "execute")).alias("perform"),
        self_redirecting_command(Identifier::new_static("example", "execute")),
    ]);

    for root_name in ["execute", "perform", "minecraft:execute", "example:execute"] {
        let root = child(&dispatcher, dispatcher.root(), root_name);
        let again = child(&dispatcher, root, "again");
        let Some(again_node) = dispatcher.node(again) else {
            panic!("redirect node should exist");
        };
        assert_eq!(
            again_node.redirect(),
            Some(root),
            "{root_name} should redirect to its own registered root"
        );
    }
}

#[test]
fn duplicate_command_ids_are_rejected_without_replacing_the_first() {
    let mut builder = CommandDispatcherBuilder::new();
    assert!(
        builder
            .register(command(Identifier::new_static("example", "home"), "first"))
            .is_ok()
    );
    let error = builder.register(command(Identifier::new_static("example", "home"), "second"));

    assert!(matches!(
        error,
        Err(CommandRegistrationError::DuplicateCommandId(id))
            if id == Identifier::new_static("example", "home")
    ));
    let collections = declared_collections();
    let Ok(dispatcher) = builder.build(&collections) else {
        panic!("the first declaration should remain buildable");
    };
    assert_eq!(child_names(&dispatcher, "home"), ["first"]);
}

#[test]
fn aliases_cannot_duplicate_another_root_owned_by_the_same_command() {
    let mut builder = CommandDispatcherBuilder::new();
    let error =
        builder.register(command(Identifier::new_static("example", "home"), "child").alias("home"));

    assert!(matches!(
        error,
        Err(CommandRegistrationError::DuplicateOwnedRoot { id, root })
            if id == Identifier::new_static("example", "home") && root.as_ref() == "home"
    ));
}

#[test]
fn namespaced_aliases_are_reserved_for_collision_fallbacks() {
    let mut builder = CommandDispatcherBuilder::new();
    let error = builder
        .register(command(Identifier::new_static("example", "home"), "child").alias("other:home"));

    assert!(matches!(
        error,
        Err(CommandRegistrationError::NamespacedAlias(alias))
            if alias.as_ref() == "other:home"
    ));
}

#[test]
fn command_root_must_match_its_stable_id_path() {
    let mut builder = CommandDispatcherBuilder::<TestSource>::new();
    assert!(
        builder
            .register(CommandRegistration::new(
                Identifier::new_static("example", "home"),
                |_| literal("warp")
            ))
            .is_ok()
    );

    let collections = declared_collections();
    assert!(matches!(
        builder.build(&collections),
        Err(CommandRegistrationError::RootDoesNotMatchId { id, root })
            if id == Identifier::new_static("example", "home") && root.as_ref() == "warp"
    ));
}

#[test]
fn factories_receive_the_built_dispatcher_root_for_redirects() {
    let mut builder = CommandDispatcherBuilder::new();
    assert!(
        builder
            .register(CommandRegistration::new(
                Identifier::new_static("example", "forward"),
                |root| literal("forward").redirects(root)
            ))
            .is_ok()
    );
    let collections = declared_collections();
    let Ok(dispatcher) = builder.build(&collections) else {
        panic!("redirect to the built dispatcher's root should be valid");
    };
    let forward = child(&dispatcher, dispatcher.root(), "forward");

    let Some(forward_node) = dispatcher.node(forward) else {
        panic!("forward root should exist");
    };
    assert_eq!(forward_node.redirect(), Some(dispatcher.root()));
}

#[test]
fn required_root_permissions_are_derived_from_stable_command_ids() {
    let dispatcher = build([command(
        Identifier::new_static("minecraft", "seed"),
        "child",
    )]);
    let seed = child(&dispatcher, dispatcher.root(), "seed");
    let Some(seed) = dispatcher.node(seed) else {
        panic!("seed root should exist");
    };

    assert!(!seed.allows(&source(None, "minecraft:command.seed")));
    assert!(seed.allows(&source(
        Some(PermissionState::Allow),
        "minecraft:command.seed"
    )));
    assert!(!seed.allows(&source(
        Some(PermissionState::Deny),
        "minecraft:command.seed"
    )));
    assert!(seed.is_restricted());
}

#[test]
fn dispatcher_build_retains_derived_permission_keys() {
    let mut builder = CommandDispatcherBuilder::new();
    assert!(
        builder
            .register(
                command(Identifier::new_static("minecraft", "tick"), "freeze")
                    .subcommand_permission(["freeze"]),
            )
            .is_ok()
    );
    let collections = declared_collections();
    let Ok(registered) = builder.build_with_permissions(&collections) else {
        panic!("valid command declarations should build");
    };
    let permissions = registered
        .permissions
        .iter()
        .map(PermissionKey::as_str)
        .collect::<Vec<_>>();

    assert_eq!(
        permissions,
        ["minecraft:command.tick", "minecraft:command.tick.freeze"]
    );
}

#[test]
fn command_collection_permissions_resolve_default_and_explicit_collections() {
    let mut builder = CommandDispatcherBuilder::new();
    let granted = Identifier::new("example", "extra");
    let owner_only = Identifier::new("example", "owner_only");
    let custom = Identifier::new("example", "custom");
    assert!(
        builder
            .register(
                command(Identifier::new_static("example", "inspect"), "child")
                    .permission_collection(custom.clone())
                    .collection_permission(granted.clone())
                    .collection_permission_in(OWNERS_COLLECTION, owner_only.clone()),
            )
            .is_ok()
    );
    let mut declared = declared_collections();
    declared.create_or_get_mut(custom.clone());
    let Ok(registered) = builder.build_with_permissions(&declared) else {
        panic!("valid command declarations should build");
    };
    let collections = registered.collection_contributions();

    let Some(custom_members) = collections.get(&custom) else {
        panic!("command collection should be declared");
    };
    assert!(
        custom_members
            .members()
            .contains(&PermissionGroupRule::permission(granted.clone()))
    );
    let Some(owners) = collections.get(&OWNERS_COLLECTION) else {
        panic!("explicit member collection should be declared");
    };
    assert!(
        owners
            .members()
            .contains(&PermissionGroupRule::permission(owner_only))
    );
    assert!(
        registered
            .permissions
            .contains(&PermissionKey::from_identifier(&granted))
    );
}

#[test]
fn command_permissions_grant_their_management_authorities() {
    let mut builder = CommandDispatcherBuilder::new();
    let custom = Identifier::new("example", "custom");
    let granted = Identifier::new("example", "extra");
    let owner_only = Identifier::new("example", "owner_only");
    assert!(
        builder
            .register(
                command(Identifier::new_static("example", "inspect"), "child")
                    .permission_collection(custom.clone())
                    .collection_permission(granted.clone())
                    .collection_permission_in(OWNERS_COLLECTION, owner_only.clone()),
            )
            .is_ok()
    );
    let mut declared = declared_collections();
    declared.create_or_get_mut(custom.clone());
    let Ok(registered) = builder.build_with_permissions(&declared) else {
        panic!("valid command declarations should build");
    };
    let collections = registered.collection_contributions();

    let assert_managed = |members: &[PermissionCollectionMember], permission: &Identifier| {
        let authority = Identifier::new(
            "steel",
            format!(
                "permission.manage.{}.{}",
                permission.namespace, permission.path
            ),
        );
        for member in [permission.clone(), authority] {
            assert!(
                members.contains(&PermissionGroupRule::permission(member.clone())),
                "missing {member}"
            );
        }
    };
    let Some(custom_members) = collections.get(&custom) else {
        panic!("command collection should be declared");
    };
    assert_managed(
        custom_members.members(),
        &Identifier::new("example", "command.inspect"),
    );
    assert_managed(custom_members.members(), &granted);
    let Some(owners) = collections.get(&OWNERS_COLLECTION) else {
        panic!("explicit member collection should be declared");
    };
    assert_managed(owners.members(), &owner_only);
}

#[test]
fn explicit_permission_expressions_replace_id_derivation() {
    let dispatcher = build([
        command(Identifier::new_static("example", "inspect"), "child").permission(
            PermissionExpr::key(Identifier::new_static("steel", "command.inspect")),
        ),
    ]);
    let inspect = child(&dispatcher, dispatcher.root(), "inspect");
    let Some(inspect) = dispatcher.node(inspect) else {
        panic!("inspect root should exist");
    };

    assert!(inspect.allows(&source(
        Some(PermissionState::Allow),
        "steel:command.inspect"
    )));
}

#[test]
fn registration_composes_authorization_with_existing_context_requirements() {
    let mut builder = CommandDispatcherBuilder::new();
    let registration =
        CommandRegistration::new(Identifier::new_static("example", "inspect"), |_| {
            literal("inspect").requires(CommandRequirement::contextual(|source: &TestSource| {
                source.context_allowed
            }))
        });
    assert!(builder.register(registration).is_ok());
    let collections = declared_collections();
    let Ok(dispatcher) = builder.build(&collections) else {
        panic!("composed requirements should build");
    };
    let inspect = child(&dispatcher, dispatcher.root(), "inspect");
    let Some(inspect) = dispatcher.node(inspect) else {
        panic!("inspect root should exist");
    };
    let mut allowed = source(Some(PermissionState::Allow), "example:command.inspect");

    allowed.context_allowed = false;
    assert!(!inspect.allows(&allowed));
    allowed.context_allowed = true;
    assert!(inspect.allows(&allowed));
    assert!(inspect.is_restricted());
}

#[test]
fn derived_subcommand_permissions_only_allow_their_routes() {
    let registration =
        CommandRegistration::new(Identifier::new_static("minecraft", "tick"), |_| {
            literal("tick")
                .then(literal("query").executes(|_| Ok(1)))
                .then(literal("rate").executes(|_| Ok(1)))
                .then(literal("freeze").executes(|_| Ok(1)))
        })
        .subcommand_permission(["rate"])
        .subcommand_permission(["freeze"]);
    let dispatcher = build([registration]);
    let tick = child(&dispatcher, dispatcher.root(), "tick");
    let query = child(&dispatcher, tick, "query");
    let rate = child(&dispatcher, tick, "rate");
    let freeze = child(&dispatcher, tick, "freeze");

    let rate_only = permission_source([permission_entry(
        "minecraft:command.tick.rate",
        PermissionState::Allow,
    )]);
    assert!(
        dispatcher
            .node(tick)
            .is_some_and(|node| node.allows(&rate_only))
    );
    assert!(
        dispatcher
            .node(query)
            .is_some_and(|node| !node.allows(&rate_only) && !node.can_execute(&rate_only))
    );
    assert!(dispatcher.node(rate).is_some_and(|node| {
        node.allows(&rate_only) && node.can_execute(&rate_only) && node.is_restricted()
    }));
    assert!(
        dispatcher
            .node(freeze)
            .is_some_and(|node| !node.allows(&rate_only))
    );

    let query = dispatcher.parse(
        "tick query",
        permission_source([permission_entry(
            "minecraft:command.tick.rate",
            PermissionState::Allow,
        )]),
    );
    assert!(query.reader().can_read());
    assert!(!query.context().is_executable());

    let rate_command = dispatcher.parse(
        "tick rate",
        permission_source([permission_entry(
            "minecraft:command.tick.rate",
            PermissionState::Allow,
        )]),
    );
    assert!(!rate_command.reader().can_read());
    assert!(rate_command.context().is_executable());

    let root = permission_source([permission_entry(
        "minecraft:command.tick",
        PermissionState::Allow,
    )]);
    assert!(dispatcher.node(rate).is_some_and(|node| node.allows(&root)));
    assert!(
        dispatcher
            .node(freeze)
            .is_some_and(|node| node.allows(&root))
    );

    let root_with_freeze_deny = permission_source([
        permission_entry("minecraft:command.tick", PermissionState::Allow),
        permission_entry("minecraft:command.tick.freeze", PermissionState::Deny),
    ]);
    assert!(
        dispatcher
            .node(rate)
            .is_some_and(|node| node.allows(&root_with_freeze_deny))
    );
    assert!(
        dispatcher
            .node(freeze)
            .is_some_and(|node| !node.allows(&root_with_freeze_deny))
    );
}

#[test]
fn derived_subcommand_permissions_follow_literals_through_arguments() {
    let registration = CommandRegistration::new(Identifier::from_steel("perms"), |_| {
        literal("perms").then(
            literal("user").then(
                argument("targets", ArgumentType::string()).then(
                    literal("info")
                        .executes(|_| Ok(1))
                        .then(literal("verbose").executes(|_| Ok(1))),
                ),
            ),
        )
    })
    .subcommand_permission(["user", "info"])
    .subcommand_permission(["user", "info", "verbose"]);
    let dispatcher = build([registration]);
    let perms = child(&dispatcher, dispatcher.root(), "perms");
    let user = child(&dispatcher, perms, "user");
    let targets = child(&dispatcher, user, "targets");
    let info = child(&dispatcher, targets, "info");
    let verbose = child(&dispatcher, info, "verbose");
    let info_only = permission_source([permission_entry(
        "steel:command.perms.user.info",
        PermissionState::Allow,
    )]);

    assert!(
        dispatcher
            .node(info)
            .is_some_and(|node| node.allows(&info_only))
    );
    assert!(
        dispatcher
            .node(verbose)
            .is_some_and(|node| !node.allows(&info_only))
    );

    let verbose_only = permission_source([permission_entry(
        "steel:command.perms.user.info.verbose",
        PermissionState::Allow,
    )]);
    assert!(
        dispatcher
            .node(info)
            .is_some_and(|node| { node.allows(&verbose_only) && !node.can_execute(&verbose_only) })
    );
    assert!(
        dispatcher
            .node(verbose)
            .is_some_and(|node| { node.allows(&verbose_only) && node.can_execute(&verbose_only) })
    );

    let parent = dispatcher.parse(
        "perms user target info",
        permission_source([permission_entry(
            "steel:command.perms.user.info.verbose",
            PermissionState::Allow,
        )]),
    );
    assert!(!parent.reader().can_read());
    assert!(!parent.context().is_executable());

    let child = dispatcher.parse(
        "perms user target info verbose",
        permission_source([permission_entry(
            "steel:command.perms.user.info.verbose",
            PermissionState::Allow,
        )]),
    );
    assert!(!child.reader().can_read());
    assert!(child.context().is_executable());
}

#[test]
fn missing_subcommand_permission_paths_fail_the_build() {
    let mut builder = CommandDispatcherBuilder::new();
    let registration = command(Identifier::new_static("minecraft", "tick"), "query")
        .subcommand_permission(["freeze"]);
    assert!(builder.register(registration).is_ok());

    let collections = declared_collections();
    assert!(matches!(
        builder.build(&collections),
        Err(CommandRegistrationError::MissingSubcommandPermissionPath { id, path })
            if id == Identifier::new_static("minecraft", "tick") && path == "freeze"
    ));
}

#[test]
fn explicit_root_permissions_cannot_mix_with_derived_subcommands() {
    let registration = command(Identifier::new_static("minecraft", "tick"), "freeze")
        .permission(PermissionExpr::key(Identifier::new_static(
            "steel",
            "command.tick",
        )))
        .subcommand_permission(["freeze"]);
    let mut builder = CommandDispatcherBuilder::new();

    assert!(matches!(
        builder.register(registration),
        Err(CommandRegistrationError::SubcommandPermissionsRequireDerivedRoot { id })
            if id == Identifier::new_static("minecraft", "tick")
    ));
}
