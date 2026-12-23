use std::borrow::Cow;
use std::io::{Result, Write};

use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::{config, play};
use steel_registry::{
    vanilla_command_argument_types as argument_types,
    vanilla_command_suggestion_types as suggestion_types,
};
use steel_utils::{
    codec::VarInt,
    serial::{PrefixedWrite, WriteTo},
};

#[derive(ClientPacket, WriteTo)]
#[packet_id(Config = config::C_COMMANDS, Play = play::C_COMMANDS)]
pub struct CCommands {
    pub nodes: Vec<CommandNode>,
    #[write(as = VarInt)]
    pub root_index: i32,
}

pub enum CommandNode {
    Root {
        children: Vec<i32>,
    },
    Literal {
        children: Vec<i32>,
        redirects_to: Option<i32>,
        name: Cow<'static, str>,
        is_executable: bool,
        is_restricted: bool,
    },
    Argument {
        children: Vec<i32>,
        redirects_to: Option<i32>,
        name: Cow<'static, str>,
        is_executable: bool,
        is_restricted: bool,
        parser: ArgumentType,
        suggestions_type: Option<SuggestionType>,
    },
}

impl CommandNode {
    const FLAG_IS_EXECUTABLE: u8 = 4;
    const FLAG_HAS_REDIRECT: u8 = 8;
    const FLAG_HAS_SUGGESTION_TYPE: u8 = 16;
    const FLAG_IS_RESTRICTED: u8 = 32;

    #[must_use]
    pub const fn new_root() -> Self {
        Self::Root {
            children: Vec::new(),
        }
    }

    pub fn new_literal(info: CommandNodeInfo, name: impl Into<Cow<'static, str>>) -> Self {
        Self::Literal {
            children: info.children,
            name: name.into(),
            is_executable: info.is_executable,
            is_restricted: info.is_restricted,
            redirects_to: info.redirects_to,
        }
    }

    pub fn new_argument(
        info: CommandNodeInfo,
        name: impl Into<Cow<'static, str>>,
        argument: (ArgumentType, Option<SuggestionType>),
    ) -> Self {
        Self::Argument {
            children: info.children,
            name: name.into(),
            is_executable: info.is_executable,
            is_restricted: info.is_restricted,
            redirects_to: info.redirects_to,
            parser: argument.0,
            suggestions_type: argument.1,
        }
    }

    const fn flags(&self) -> u8 {
        let (mut flags, is_executable, has_redirect, has_suggestions_type, is_restricted) =
            match self {
                CommandNode::Root { .. } => (0, false, false, false, false),
                CommandNode::Literal {
                    is_executable,
                    redirects_to,
                    is_restricted,
                    ..
                } => (
                    1,
                    *is_executable,
                    redirects_to.is_some(),
                    false,
                    *is_restricted,
                ),
                CommandNode::Argument {
                    is_executable,
                    redirects_to: r,
                    suggestions_type,
                    is_restricted,
                    ..
                } => (
                    2,
                    *is_executable,
                    r.is_some(),
                    suggestions_type.is_some(),
                    *is_restricted,
                ),
            };

        if is_executable {
            flags |= Self::FLAG_IS_EXECUTABLE;
        }
        if has_redirect {
            flags |= Self::FLAG_HAS_REDIRECT;
        }
        if has_suggestions_type {
            flags |= Self::FLAG_HAS_SUGGESTION_TYPE;
        }
        if is_restricted {
            flags |= Self::FLAG_IS_RESTRICTED;
        }
        flags
    }

    pub fn set_children(&mut self, children: Vec<i32>) {
        match self {
            CommandNode::Root { children: c } => *c = children,
            CommandNode::Literal { children: c, .. } => *c = children,
            CommandNode::Argument { children: c, .. } => *c = children,
        }
    }

    fn children(&self) -> &[i32] {
        match self {
            CommandNode::Root { children } => children,
            CommandNode::Literal { children, .. } => children,
            CommandNode::Argument { children, .. } => children,
        }
    }

    const fn redirects_to(&self) -> &Option<i32> {
        match self {
            CommandNode::Root { .. } => &None,
            CommandNode::Literal { redirects_to, .. } => redirects_to,
            CommandNode::Argument { redirects_to, .. } => redirects_to,
        }
    }

    fn name(&self) -> Option<&str> {
        match self {
            CommandNode::Root { .. } => None,
            CommandNode::Literal { name, .. } => Some(name),
            CommandNode::Argument { name, .. } => Some(name),
        }
    }
}

impl WriteTo for CommandNode {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        writer.write_all(&self.flags().to_be_bytes())?;
        let children = self.children();
        VarInt(children.len() as i32).write(writer)?;
        for child in children {
            VarInt(*child).write(writer)?;
        }

        if let Some(redirects_to) = self.redirects_to() {
            VarInt(*redirects_to).write(writer)?;
        }

        if let Some(name) = self.name() {
            name.write_prefixed::<VarInt>(writer)?;
        }

        if let CommandNode::Argument {
            parser,
            suggestions_type,
            ..
        } = self
        {
            parser.write(writer)?;

            if let Some(suggestions_type) = suggestions_type {
                VarInt(suggestions_type.id()).write(writer)?;
            }
        }

        Ok(())
    }
}

pub struct CommandNodeInfo {
    children: Vec<i32>,
    is_executable: bool,
    is_restricted: bool,
    redirects_to: Option<i32>,
}

impl CommandNodeInfo {
    #[must_use]
    pub const fn new(children: Vec<i32>) -> Self {
        Self {
            children,
            is_executable: false,
            is_restricted: false,
            redirects_to: None,
        }
    }

    #[must_use]
    pub const fn new_executable() -> Self {
        Self {
            children: Vec::new(),
            is_executable: true,
            is_restricted: false,
            redirects_to: None,
        }
    }

    #[must_use]
    pub const fn new_redirect(redirects_to: i32) -> Self {
        Self {
            children: Vec::new(),
            is_executable: false,
            is_restricted: false,
            redirects_to: Some(redirects_to),
        }
    }

    /// Marks this node as executable.
    #[must_use]
    pub const fn executable(mut self) -> Self {
        self.is_executable = true;
        self
    }

    /// Marks this node as requiring authorization on the server.
    #[must_use]
    pub const fn restricted(mut self) -> Self {
        self.is_restricted = true;
        self
    }

    /// Adds a redirect to another serialized command node.
    #[must_use]
    pub const fn redirect(mut self, redirects_to: i32) -> Self {
        self.redirects_to = Some(redirects_to);
        self
    }

    #[must_use]
    pub fn chain(mut self, mut other: Self) -> Self {
        self.children.append(&mut other.children);
        self.is_executable |= other.is_executable;
        self.is_restricted |= other.is_restricted;
        self
    }
}

pub enum ArgumentType {
    Bool,
    Float {
        min: Option<f32>,
        max: Option<f32>,
    },
    Double {
        min: Option<f64>,
        max: Option<f64>,
    },
    Integer {
        min: Option<i32>,
        max: Option<i32>,
    },
    Long {
        min: Option<i64>,
        max: Option<i64>,
    },
    String {
        behavior: ArgumentStringTypeBehavior,
    },
    Entity {
        flags: u8,
    },
    GameProfile,
    BlockPos,
    ColumnPos,
    Vec3 {
        center_correct: bool,
    },
    Vec2 {
        center_correct: bool,
    },
    BlockState,
    BlockPredicate,
    ItemStack,
    ItemPredicate,
    Color,
    HexColor,
    Component,
    Style,
    Message,
    Nbt,
    NbtTag,
    NbtPath,
    Objective,
    ObjectiveCriteria,
    Operation,
    Particle,
    Angle,
    Rotation,
    ScoreboardSlot,
    ScoreHolder {
        multiple: bool,
    },
    Swizzle,
    Team,
    ItemSlot,
    ItemSlots,
    ResourceLocation,
    Function,
    EntityAnchor,
    IntRange,
    FloatRange,
    Dimension,
    Gamemode,
    Time {
        min: Option<i32>,
        max: Option<i32>,
    },
    ResourceOrTag {
        identifier: &'static str,
    },
    Resource {
        identifier: &'static str,
    },
    ResourceSelector {
        identifier: &'static str,
    },
    TemplateMirror,
    TemplateRotation,
    Heightmap,
    LootTable,
    LootPredicate,
    LootModifier,
    Dialog,
    SwingAnimation,
    Uuid,
}

#[derive(Debug, Clone, Copy)]
pub enum ArgumentStringTypeBehavior {
    SingleWord,
    QuotablePhrase,
    GreedyPhrase,
}

impl ArgumentType {
    const fn discriminant(&self) -> i32 {
        match self {
            Self::Angle => argument_types::ANGLE,
            Self::BlockPos => argument_types::BLOCK_POS,
            Self::BlockPredicate => argument_types::BLOCK_PREDICATE,
            Self::BlockState => argument_types::BLOCK_STATE,
            Self::Bool => argument_types::BOOL,
            Self::ColumnPos => argument_types::COLUMN_POS,
            Self::Component => argument_types::COMPONENT,
            Self::Dialog => argument_types::DIALOG,
            Self::Dimension => argument_types::DIMENSION,
            Self::Double { .. } => argument_types::DOUBLE,
            Self::Entity { .. } => argument_types::ENTITY,
            Self::EntityAnchor => argument_types::ENTITY_ANCHOR,
            Self::Float { .. } => argument_types::FLOAT,
            Self::FloatRange => argument_types::FLOAT_RANGE,
            Self::Function => argument_types::FUNCTION,
            Self::GameProfile => argument_types::GAME_PROFILE,
            Self::Gamemode => argument_types::GAMEMODE,
            Self::String {
                behavior: ArgumentStringTypeBehavior::GreedyPhrase,
            } => argument_types::GREEDY_STRING,
            Self::Heightmap => argument_types::HEIGHTMAP,
            Self::HexColor => argument_types::HEX_COLOR,
            Self::IntRange => argument_types::INT_RANGE,
            Self::Integer { .. } => argument_types::INTEGER,
            Self::ItemPredicate => argument_types::ITEM_PREDICATE,
            Self::ItemSlot => argument_types::ITEM_SLOT,
            Self::ItemSlots => argument_types::ITEM_SLOTS,
            Self::ItemStack => argument_types::ITEM_STACK,
            Self::Long { .. } => argument_types::LONG,
            Self::LootModifier => argument_types::LOOT_MODIFIER,
            Self::LootPredicate => argument_types::LOOT_PREDICATE,
            Self::LootTable => argument_types::LOOT_TABLE,
            Self::Message => argument_types::MESSAGE,
            Self::Nbt => argument_types::NBT_COMPOUND_TAG,
            Self::NbtPath => argument_types::NBT_PATH,
            Self::NbtTag => argument_types::NBT_TAG,
            Self::Objective => argument_types::OBJECTIVE,
            Self::ObjectiveCriteria => argument_types::OBJECTIVE_CRITERIA,
            Self::Operation => argument_types::OPERATION,
            Self::Particle => argument_types::PARTICLE,
            Self::String {
                behavior: ArgumentStringTypeBehavior::QuotablePhrase,
            } => argument_types::QUOTED_STRING,
            Self::Resource { .. } => argument_types::RESOURCE,
            Self::ResourceLocation => argument_types::RESOURCE_LOCATION,
            Self::ResourceOrTag { .. } => argument_types::RESOURCE_OR_TAG,
            Self::ResourceSelector { .. } => argument_types::RESOURCE_SELECTOR,
            Self::Rotation => argument_types::ROTATION,
            Self::ScoreHolder { .. } => argument_types::SCORE_HOLDER,
            Self::ScoreboardSlot => argument_types::SCOREBOARD_SLOT,
            Self::Style => argument_types::STYLE,
            Self::SwingAnimation => argument_types::SWING_ANIMATION,
            Self::Swizzle => argument_types::SWIZZLE,
            Self::Team => argument_types::TEAM,
            Self::Color => argument_types::TEAM_COLOR,
            Self::TemplateMirror => argument_types::TEMPLATE_MIRROR,
            Self::TemplateRotation => argument_types::TEMPLATE_ROTATION,
            Self::Time { .. } => argument_types::TIME,
            Self::Uuid => argument_types::UUID,
            Self::Vec2 { .. } => argument_types::VEC2,
            Self::Vec3 { .. } => argument_types::VEC3,
            Self::String {
                behavior: ArgumentStringTypeBehavior::SingleWord,
            } => argument_types::WORD,
        }
    }
}

impl WriteTo for ArgumentType {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        VarInt(self.discriminant()).write(writer)?;

        match self {
            Self::Float { min, max } => Self::write_min_max(*min, *max, writer),
            Self::Double { min, max } => Self::write_min_max(*min, *max, writer),
            Self::Integer { min, max } => Self::write_min_max(*min, *max, writer),
            Self::Long { min, max } => Self::write_min_max(*min, *max, writer),
            Self::Entity { flags } => flags.write(writer),
            Self::Vec3 { center_correct } | Self::Vec2 { center_correct } => {
                center_correct.write(writer)
            }
            Self::ScoreHolder { multiple } => multiple.write(writer),
            Self::Time { min, max } => Self::write_min_max(*min, *max, writer),
            Self::ResourceOrTag { identifier } => identifier.write_prefixed::<VarInt>(writer),
            Self::Resource { identifier } => identifier.write_prefixed::<VarInt>(writer),
            Self::ResourceSelector { identifier } => identifier.write_prefixed::<VarInt>(writer),
            _ => Ok(()),
        }
    }
}

impl ArgumentType {
    fn write_min_max<T: WriteTo>(
        min: Option<T>,
        max: Option<T>,
        writer: &mut impl Write,
    ) -> Result<()> {
        // none = 0
        // min = 1
        // max = 2
        // min & max = 3
        (u8::from(min.is_some()) + u8::from(max.is_some()) + u8::from(max.is_some()))
            .write(writer)?;

        if let Some(min) = min {
            min.write(writer)?;
        }
        if let Some(max) = max {
            max.write(writer)?;
        }

        Ok(())
    }
}

pub enum SuggestionType {
    AskServer,
    AvailableSounds,
    SummonableEntities,
}

impl SuggestionType {
    const fn id(&self) -> i32 {
        match self {
            Self::AskServer => suggestion_types::ASK_SERVER,
            Self::AvailableSounds => suggestion_types::AVAILABLE_SOUNDS,
            Self::SummonableEntities => suggestion_types::SUMMONABLE_ENTITIES,
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_utils::serial::WriteTo;

    use super::{ArgumentStringTypeBehavior, ArgumentType, CommandNode, CommandNodeInfo};

    #[test]
    fn restricted_nodes_set_the_protocol_flag() {
        let node = CommandNode::new_literal(CommandNodeInfo::new(Vec::new()).restricted(), "op");
        let mut encoded = Vec::new();

        assert!(node.write(&mut encoded).is_ok());
        assert_eq!(encoded.first().copied(), Some(1 | 32));
    }

    #[test]
    fn command_node_flags_can_be_combined() {
        let info = CommandNodeInfo::new(Vec::new())
            .executable()
            .restricted()
            .redirect(0);
        let node = CommandNode::new_literal(info, "alias");
        let mut encoded = Vec::new();

        assert!(node.write(&mut encoded).is_ok());
        assert_eq!(encoded.first().copied(), Some(1 | 4 | 8 | 32));
    }

    #[test]
    fn arguments_write_their_registry_id_and_properties() {
        for (argument, expected) in [
            (ArgumentType::Uuid, vec![59]),
            (
                ArgumentType::String {
                    behavior: ArgumentStringTypeBehavior::GreedyPhrase,
                },
                vec![20],
            ),
            (
                ArgumentType::Vec3 {
                    center_correct: true,
                },
                vec![61, 1],
            ),
            (
                ArgumentType::Time {
                    min: Some(5),
                    max: None,
                },
                vec![58, 1, 0, 0, 0, 5],
            ),
            (
                ArgumentType::Integer {
                    min: None,
                    max: Some(7),
                },
                vec![24, 2, 0, 0, 0, 7],
            ),
        ] {
            let mut encoded = Vec::new();
            assert!(argument.write(&mut encoded).is_ok());
            assert_eq!(encoded, expected);
        }
    }

    #[test]
    fn resource_selector_writes_its_registry_key() {
        let mut encoded = Vec::new();
        let argument = ArgumentType::ResourceSelector {
            identifier: "minecraft:test_instance",
        };

        assert!(argument.write(&mut encoded).is_ok());
        assert_eq!(&encoded[..2], [46, 23]);
        assert_eq!(&encoded[2..], b"minecraft:test_instance");
    }
}
