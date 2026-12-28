//! Tick-owned Minecraft command execution.

mod argument;
mod biome;
mod block;
mod compound_tag;
mod coordinates;
mod duration;
mod item;
mod item_predicate;
mod message;
mod nbt;
mod permission;
mod poi;
mod profile;
mod queue;
mod runtime;
mod score;
mod selector;
mod source;
mod structure;
mod suggestions;
mod swing_animation;
mod text;
mod world;

pub(crate) use argument::SteelArgumentType;
pub(crate) use argument::{SteelArgumentParser, SteelArgumentSuggestionContext};
pub(crate) use biome::BiomeOrTag;
pub(crate) use block::{BlockInput, BlockPredicate, placement_flags};
pub(crate) use coordinates::Coordinates;
pub(crate) use item_predicate::ItemPredicate;
pub(crate) use permission::{PermissionCollectionName, PermissionGroupName};
pub(crate) use poi::PoiOrTag;
pub(crate) use profile::GameProfileArgument;
pub use queue::CommandSuspensionOrder;
pub(crate) use queue::{
    ChainModifiers, CommandExecutionContext, CommandResultSuspension, CommandResultSuspensionPoll,
    ExecutionControl, ExecutionStop,
};
#[cfg_attr(
    not(test),
    expect(
        unused_imports,
        reason = "custom scheduler extension hooks are retained for keyed command runtimes"
    )
)]
pub(crate) use queue::{CommandSuspension, CommandSuspensionPoll, EntryAction, Frame};
pub(crate) use runtime::{CustomCommandExecutor, CustomModifierExecutor};
pub(crate) use runtime::{
    SteelCommandContext, SteelCommandRuntime, SteelContextChain, SteelExecutor, SteelModifier,
    SteelSuggestionContext, argument, literal,
};
pub(crate) use score::{IntRange, ScoreHolderArgument, ScoreHolderWildcard};
#[cfg(test)]
pub(crate) use selector::parse_entity_selector_text;
pub(crate) use source::{
    CommandArgumentSource, CommandPermissionSource, CommandResultCallback, CommandSource,
    ExecutionCommandSource,
};
pub(crate) use structure::StructureOrTagKey;
pub(crate) use suggestions::{FixedSuggestionProvider, suggest_list};
pub use text::NameResolutionActor;
pub(crate) use text::{CommandTextResolver, NameResolutionSource};
pub(crate) use world::WorldArgument;

#[cfg(test)]
mod argument_tests;
#[cfg(test)]
mod tests;
