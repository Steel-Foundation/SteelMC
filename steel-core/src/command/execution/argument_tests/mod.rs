use std::io::Cursor;

use glam::DVec3;
use simdnbt::owned::NbtCompound;
use text_components::{TextComponent, content::Content};

use steel_protocol::packets::game::{
    ArgumentType as ProtocolArgumentType, SuggestionType as ProtocolSuggestionType,
};
use steel_registry::{
    AxolotlVariant, DyeColor, FoxVariant, HorseVariant, ItemStackTemplate, LlamaVariant,
    MooshroomVariant, ParrotVariant, RabbitVariant, RegistryEntry as _, SalmonVariant,
    TropicalFishPattern,
    data_components::{ComponentPatchEntry, vanilla_components},
    init_vanilla_registry,
    item_stack::ItemStack,
    vanilla_attributes, vanilla_biomes, vanilla_blocks, vanilla_damage_types, vanilla_enchantments,
    vanilla_entities, vanilla_items, vanilla_poi_types, vanilla_world_clocks,
    world_clock::WorldClockRef,
};
use steel_utils::codec::VarInt;
use steel_utils::serial::{ReadFrom as _, WriteTo as _};
use steel_utils::{DowncastType, DowncastTypeKey, Identifier, types::GameType};

use super::argument::SteelArgumentParser;
use crate::bootstrap::init_globals;
use crate::chunk::heightmap::HeightmapType;
use crate::command::{
    brigadier::{
        CommandDispatcher, CommandSyntaxError, CommandSyntaxErrorKind, StringReader, Suggestion,
    },
    execution::{
        BiomeOrTag, BlockPredicate, CommandArgumentSource, CommandPermissionSource,
        CommandResultCallback, Coordinates, ExecutionCommandSource, GameProfileArgument, PoiOrTag,
        ScoreHolderArgument, SteelArgumentType, SteelCommandRuntime, StructureOrTagKey,
        WorldArgument, argument,
        coordinates::{LocalCoordinates, WorldCoordinate, WorldCoordinates},
        literal,
    },
};
use crate::entity::EntityAnchor;
use crate::permission::{
    PermissionCollectionMember, PermissionExpr, PermissionGroupRule, PermissionKey, PermissionState,
};

struct TestSource {
    callback: CommandResultCallback,
    allow_all_permissions: bool,
    collection_members: Vec<String>,
}

impl TestSource {
    const fn new() -> Self {
        Self {
            callback: CommandResultCallback::empty(),
            allow_all_permissions: true,
            collection_members: Vec::new(),
        }
    }

    const fn restricted() -> Self {
        Self {
            callback: CommandResultCallback::empty(),
            allow_all_permissions: false,
            collection_members: Vec::new(),
        }
    }

    fn with_collection_members(collection_members: Vec<String>) -> Self {
        Self {
            collection_members,
            ..Self::new()
        }
    }
}

impl ExecutionCommandSource for TestSource {
    fn with_callback(&self, callback: CommandResultCallback) -> Self {
        Self {
            callback,
            allow_all_permissions: self.allow_all_permissions,
            collection_members: self.collection_members.clone(),
        }
    }

    fn callback(&self) -> CommandResultCallback {
        self.callback.clone()
    }

    fn handle_error(&self, _error: &CommandSyntaxError, _forked: bool) {}
}

impl CommandArgumentSource for TestSource {
    fn default_world_clock(&self) -> Option<WorldClockRef> {
        Some(&vanilla_world_clocks::OVERWORLD)
    }

    fn domain_exists(&self, domain: &str) -> bool {
        matches!(domain, "alpha" | "beta")
    }

    fn domain_names(&self) -> Vec<&str> {
        vec!["alpha", "beta"]
    }

    fn command_world_names(&self) -> Vec<String> {
        [
            "alpha:overworld",
            "overworld",
            "alpha:arena",
            "arena",
            "beta:lobby",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    fn permission_context_world_names(&self) -> Vec<String> {
        vec!["alpha:arena".to_owned(), "alpha:overworld".to_owned()]
    }

    fn command_storage_keys(&self) -> Vec<String> {
        vec!["minecraft:global".to_owned(), "steel:data".to_owned()]
    }

    fn permission_rule_suggestions(&self) -> Vec<String> {
        vec![
            "minecraft.command.gamemode".to_owned(),
            "steel.build{plugin:region=spawn}".to_owned(),
        ]
    }

    fn permission_metadata_suggestions(&self) -> Vec<String> {
        vec!["plugin:max_homes{plugin:region=spawn}".to_owned()]
    }

    fn user_permission_rule_suggestions(&self, _targets: &GameProfileArgument) -> Vec<String> {
        vec!["steel.user_owned".to_owned()]
    }

    fn user_permission_metadata_suggestions(&self, _targets: &GameProfileArgument) -> Vec<String> {
        vec!["plugin:user_owned".to_owned()]
    }

    fn group_permission_rule_suggestions(&self, group: &str) -> Vec<String> {
        if group == "builder" {
            vec!["steel.group_owned".to_owned()]
        } else {
            Vec::new()
        }
    }

    fn group_permission_metadata_suggestions(&self, group: &str) -> Vec<String> {
        if group == "builder" {
            vec!["plugin:group_owned".to_owned()]
        } else {
            Vec::new()
        }
    }

    fn permission_group_names(&self) -> Vec<String> {
        vec!["builder".to_owned(), "default".to_owned()]
    }

    fn default_permission_group_suggestions(&self) -> Vec<String> {
        vec!["default".to_owned()]
    }

    fn command_block_permission_group_suggestions(&self) -> Vec<String> {
        vec!["builder".to_owned()]
    }

    fn permission_collection_namespaces(&self) -> Vec<Identifier> {
        vec![Identifier::vanilla_static("gamemasters")]
    }

    fn permission_collection_member_suggestions(&self, _collection: &Identifier) -> Vec<String> {
        self.collection_members.clone()
    }

    fn can_manage_permission_key(&self, _key: &PermissionKey) -> bool {
        self.allow_all_permissions
    }

    fn can_manage_permission_group(&self, _group: &str) -> bool {
        self.allow_all_permissions
    }

    fn selector_player_names(&self) -> Vec<String> {
        vec!["Steve".to_owned()]
    }

    fn scoreboard_objective_names(&self) -> Vec<String> {
        vec!["kills".to_owned(), "points".to_owned()]
    }

    fn allows_entity_selectors(&self) -> bool {
        true
    }

    fn allows_advanced_entity_selectors(&self) -> bool {
        true
    }
}

impl CommandPermissionSource for TestSource {
    fn permission_state(&self, _permission: &PermissionExpr) -> Option<PermissionState> {
        Some(PermissionState::Allow)
    }

    fn permission_pattern_state(&self, _key: &PermissionKey) -> Option<PermissionState> {
        Some(PermissionState::Allow)
    }
}

type TestDispatcher = CommandDispatcher<TestSource, SteelCommandRuntime>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ExtensionParser;

fn resource_dispatcher(argument_type: SteelArgumentType) -> TestDispatcher {
    let mut dispatcher = TestDispatcher::new();
    let command = literal("resource").then(argument("value", argument_type).executes(|_| Ok(1)));
    assert!(dispatcher.register(command).is_ok());
    dispatcher
}

mod coordinates;
mod core_permissions;
mod general;
mod item_predicate;
mod item_stack;
mod resources_world;
mod selector_time;
