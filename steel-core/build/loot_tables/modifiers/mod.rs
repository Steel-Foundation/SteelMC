use std::fmt;

use enum_dispatch::enum_dispatch;
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, SeqAccess, Visitor},
};

use super::{
    Compiler, Ident, TokenStream,
    model::{Condition, EntityTarget, Holder},
    quote,
    tagged::deserialize_tagged_enum,
};

mod attributes;
mod bonus;
mod books;
mod components;
mod contents;
mod control;
mod count;
mod custom_data;
mod custom_model_data;
mod enchanting;
mod entity_data;
mod exploration_map;
mod fireworks;
mod list_operation;
mod lore;
mod set_components;
mod set_name;
mod simple_components;
mod stew;
pub use attributes::SetAttributes;
pub use bonus::ApplyBonus;
pub use books::{SetBookCover, SetWritableBookPages, SetWrittenBookPages};
pub use components::{
    CopyComponents, CopyState, SetDamage, SetEnchantments, SetInstrument, SetPotion,
};
pub use contents::{ModifyContents, SetContents};
pub use control::{Discard, ExplosionDecay, Filtered, FurnaceSmelt, Sequence};
pub use count::{EnchantedCountIncrease, LimitCount, SetCount, SetOminousBottleAmplifier};
pub use custom_data::{CopyCustomData, SetCustomData};
pub use custom_model_data::SetCustomModelData;
pub use enchanting::{EnchantRandomly, EnchantWithLevels};
pub use entity_data::{CopyName, FillPlayerHead};
pub use exploration_map::ExplorationMap;
pub use fireworks::{SetFireworkExplosion, SetFireworks};
pub use lore::SetLore;
pub use set_components::SetComponents;
pub use set_name::SetName;
pub use simple_components::{
    SetBannerPattern, SetItem, SetLootTable, SetRandomDyes, SetRandomPotion, ToggleTooltips,
};
pub use stew::SetStewEffect;

#[derive(Deserialize)]
#[serde(untagged)]
enum ContextSource {
    Entity(EntityTarget),
    BlockEntity(BlockEntitySource),
}

#[derive(Deserialize)]
enum BlockEntitySource {
    #[serde(rename = "block_entity")]
    BlockEntity,
}

impl Compiler {
    pub(super) fn modifier(&mut self, modifier: Option<&Modifier>) -> Ident {
        let Some(modifier) = modifier else {
            return Ident::new("identity", proc_macro2::Span::call_site());
        };
        let name = self.name("modifier");
        let body = self.modifier_body(modifier);
        let definition = if self.resumable {
            quote! {
                fn #name<'a>(ctx: &'a mut LootContext<'_>, item: &'a mut ItemStack) -> LootFuture<'a> {
                    Box::pin(async move {
                        let _ = (&ctx, &item);
                        #body
                        Ok(())
                    })
                }
            }
        } else {
            quote! {
                fn #name(ctx: &mut LootContext<'_>, item: &mut ItemStack) -> OperationResult<()> {
                    let _ = (&ctx, &item);
                    #body
                    Ok(())
                }
            }
        };
        self.define(definition);
        name
    }

    fn modifier_body(&mut self, modifier: &Modifier) -> TokenStream {
        match modifier {
            Modifier::Sequence(modifiers) => {
                let functions = modifiers
                    .iter()
                    .map(|modifier| {
                        let function = self.modifier(Some(modifier));
                        self.call(quote! { #function(ctx, item) })
                    })
                    .collect::<Vec<_>>();
                quote! { #(#functions?;)* }
            }
            Modifier::Reference(key) => {
                self.with_reference("item_modifier", key, Self::modifier_body)
            }
            Modifier::Inline(function) => self.modifier_function(function),
        }
    }

    fn modifier_function(&mut self, function: &ModifierFunction) -> TokenStream {
        let body = function.compile(self);
        if let Some(condition) = function.condition() {
            let condition = self.condition(Some(condition));
            quote! { let passes = #condition; if passes { #body } }
        } else {
            body
        }
    }

    fn unsupported_modifier(operation: &str) -> TokenStream {
        quote! { ctx.unsupported::<()>(#operation)?; }
    }
}

#[enum_dispatch]
pub(super) trait CompileModifier {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream;
}

#[enum_dispatch]
pub(super) trait Conditioned {
    fn condition(&self) -> Option<&Holder<Condition>>;
}

macro_rules! conditioned {
    ($($modifier:ty),* $(,)?) => {$(
        impl Conditioned for $modifier {
            fn condition(&self) -> Option<&Holder<Condition>> { self.condition.as_ref() }
        }
    )*};
}

conditioned!(
    ApplyBonus,
    CopyComponents,
    CopyCustomData,
    CopyName,
    CopyState,
    Discard,
    EnchantRandomly,
    EnchantWithLevels,
    EnchantedCountIncrease,
    ExplorationMap,
    ExplosionDecay,
    Filtered,
    FillPlayerHead,
    FurnaceSmelt,
    LimitCount,
    ModifyContents,
    Sequence,
    SetComponents,
    SetAttributes,
    SetBannerPattern,
    SetBookCover,
    SetCount,
    SetContents,
    SetCustomData,
    SetCustomModelData,
    SetDamage,
    SetEnchantments,
    SetFireworkExplosion,
    SetFireworks,
    SetInstrument,
    SetItem,
    SetLootTable,
    SetLore,
    SetName,
    SetOminousBottleAmplifier,
    SetPotion,
    SetRandomDyes,
    SetRandomPotion,
    SetStewEffect,
    SetWritableBookPages,
    SetWrittenBookPages,
    ToggleTooltips,
);

pub enum Modifier {
    Reference(String),
    Inline(Box<ModifierFunction>),
    Sequence(Vec<Modifier>),
}

impl<'de> Deserialize<'de> for Modifier {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ModifierVisitor;
        impl<'de> Visitor<'de> for ModifierVisitor {
            type Value = Modifier;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an item modifier, reference, or modifier list")
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(Modifier::Reference(value.to_owned()))
            }
            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                ModifierFunction::deserialize(de::value::MapAccessDeserializer::new(map))
                    .map(|function| Modifier::Inline(Box::new(function)))
            }
            fn visit_seq<S: SeqAccess<'de>>(self, sequence: S) -> Result<Self::Value, S::Error> {
                Vec::deserialize(de::value::SeqAccessDeserializer::new(sequence))
                    .map(Modifier::Sequence)
            }
        }
        deserializer.deserialize_any(ModifierVisitor)
    }
}

#[enum_dispatch(CompileModifier, Conditioned)]
pub enum ModifierFunction {
    SetCount(SetCount),
    ExplosionDecay(ExplosionDecay),
    Discard(Discard),
    ApplyBonus(ApplyBonus),
    EnchantedCountIncrease(EnchantedCountIncrease),
    LimitCount(LimitCount),
    FurnaceSmelt(FurnaceSmelt),
    SetOminousBottleAmplifier(SetOminousBottleAmplifier),
    SetInstrument(SetInstrument),
    SetPotion(SetPotion),
    SetRandomPotion(SetRandomPotion),
    SetRandomDyes(SetRandomDyes),
    SetItem(SetItem),
    SetLootTable(SetLootTable),
    SetContents(SetContents),
    ModifyContents(ModifyContents),
    ToggleTooltips(ToggleTooltips),
    SetBannerPattern(SetBannerPattern),
    SetBookCover(SetBookCover),
    SetWritableBookPages(SetWritableBookPages),
    SetWrittenBookPages(SetWrittenBookPages),
    SetFireworkExplosion(SetFireworkExplosion),
    SetFireworks(SetFireworks),
    SetLore(SetLore),
    SetCustomModelData(SetCustomModelData),
    SetAttributes(SetAttributes),
    SetDamage(SetDamage),
    SetEnchantments(SetEnchantments),
    Filtered(Filtered),
    Sequence(Sequence),
    CopyComponents(CopyComponents),
    CopyName(CopyName),
    FillPlayerHead(FillPlayerHead),
    EnchantRandomly(EnchantRandomly),
    EnchantWithLevels(EnchantWithLevels),
    CopyState(CopyState),
    SetComponents(SetComponents),
    SetCustomData(SetCustomData),
    CopyCustomData(CopyCustomData),
    ExplorationMap(ExplorationMap),
    SetName(SetName),
    SetStewEffect(SetStewEffect),
}

deserialize_tagged_enum!(ModifierFunction {
    "minecraft:set_count" => SetCount,
    "minecraft:explosion_decay" => ExplosionDecay,
    "minecraft:discard" => Discard,
    "minecraft:apply_bonus" => ApplyBonus,
    "minecraft:enchanted_count_increase" => EnchantedCountIncrease,
    "minecraft:limit_count" => LimitCount,
    "minecraft:furnace_smelt" => FurnaceSmelt,
    "minecraft:set_ominous_bottle_amplifier" => SetOminousBottleAmplifier,
    "minecraft:set_instrument" => SetInstrument,
    "minecraft:set_potion" => SetPotion,
    "minecraft:set_random_potion" => SetRandomPotion,
    "minecraft:set_random_dyes" => SetRandomDyes,
    "minecraft:set_item" => SetItem,
    "minecraft:set_loot_table" => SetLootTable,
    "minecraft:set_contents" => SetContents,
    "minecraft:modify_contents" => ModifyContents,
    "minecraft:toggle_tooltips" => ToggleTooltips,
    "minecraft:set_banner_pattern" => SetBannerPattern,
    "minecraft:set_book_cover" => SetBookCover,
    "minecraft:set_writable_book_pages" => SetWritableBookPages,
    "minecraft:set_written_book_pages" => SetWrittenBookPages,
    "minecraft:set_firework_explosion" => SetFireworkExplosion,
    "minecraft:set_fireworks" => SetFireworks,
    "minecraft:set_lore" => SetLore,
    "minecraft:set_custom_model_data" => SetCustomModelData,
    "minecraft:set_attributes" => SetAttributes,
    "minecraft:set_damage" => SetDamage,
    "minecraft:set_enchantments" => SetEnchantments,
    "minecraft:filtered" => Filtered,
    "minecraft:sequence" => Sequence,
    "minecraft:copy_components" => CopyComponents,
    "minecraft:copy_name" => CopyName,
    "minecraft:fill_player_head" => FillPlayerHead,
    "minecraft:enchant_randomly" => EnchantRandomly,
    "minecraft:enchant_with_levels" => EnchantWithLevels,
    "minecraft:copy_state" => CopyState,
    "minecraft:set_components" => SetComponents,
    "minecraft:set_custom_data" => SetCustomData,
    "minecraft:copy_custom_data" => CopyCustomData,
    "minecraft:exploration_map" => ExplorationMap,
    "minecraft:set_name" => SetName,
    "minecraft:set_stew_effect" => SetStewEffect,
});
