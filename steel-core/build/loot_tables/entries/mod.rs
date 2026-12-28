use enum_dispatch::enum_dispatch;

use super::{
    Compiler, Ident, TokenStream,
    model::{Condition, Holder, LootPool, Modifier},
    quote,
    tagged::deserialize_tagged_enum,
};

mod composite;
mod single;

pub use composite::{AlternativesEntry, GroupEntry, SequenceEntry};
pub use single::{DynamicEntry, EmptyEntry, ItemEntry, LootTableEntry, TagEntry};

/// Inline expansion code. Statements succeed unconditionally; expressions report
/// success for alternatives and sequences without discarding their side effects.
pub(super) enum EntryExpansion {
    Statements(TokenStream),
    Expression(TokenStream),
}

#[derive(Clone, Copy)]
pub(super) enum EntryDestination<'a> {
    Pool,
    Contents(&'a [Ident]),
}

impl EntryExpansion {
    fn into_expression(self) -> TokenStream {
        match self {
            Self::Statements(statements) => quote! {{ #statements true }},
            Self::Expression(expression) => expression,
        }
    }

    fn into_statements(self) -> TokenStream {
        match self {
            Self::Statements(statements) => statements,
            Self::Expression(expression) => quote! { let _ = #expression; },
        }
    }

    fn with_modifier(self, modifier: &Ident) -> Self {
        let decorate = quote! {
            for candidate in &mut candidates[start..] { candidate.add_modifier(#modifier); }
        };
        match self {
            Self::Statements(statements) => Self::Statements(quote! {{
                let start = candidates.len();
                #statements
                #decorate
            }}),
            Self::Expression(expression) => Self::Expression(quote! {{
                let start = candidates.len();
                let expanded = #expression;
                #decorate
                expanded
            }}),
        }
    }
}

impl Compiler {
    pub(super) fn pool(&mut self, pool: &LootPool) -> Ident {
        let guard = pool.condition.as_ref().map(|condition| {
            let condition = self.condition(Some(condition));
            quote! { let passes = #condition; if !passes { return Ok(()); } }
        });
        let rolls = self.int_provider(&pool.rolls);
        let bonus = pool
            .bonus_rolls
            .as_ref()
            .map_or(quote! { 0.0_f32 }, |value| self.float_provider(value));
        let entries = pool
            .entries
            .iter()
            .map(|entry| self.entry(entry, EntryDestination::Pool).into_statements())
            .collect::<Vec<_>>();
        let modifier = self.modifier(pool.modifier.as_ref());
        let name = self.name("pool");
        let select = self.call(quote! { LootCandidate::select(&candidates, ctx, output) });
        let body = self.decorated_output(
            &modifier,
            quote! {
                        let rolls = #rolls;
                        let bonus = #bonus;
                        let rolls = rolls.wrapping_add((bonus * ctx.luck).floor() as i32);
                        for _ in 0..rolls {
                            let mut candidates = Vec::new();
                            #(#entries)*
                            #select?;
                        }
                        Ok(())
            },
        );
        self.output_function(&name, quote! { #guard #body });
        name
    }

    pub(super) fn contents(&mut self, entries: &[LootPoolEntry]) -> TokenStream {
        let entries = entries.iter().map(|entry| {
            self.entry(entry, EntryDestination::Contents(&[]))
                .into_statements()
        });
        quote! { #(#entries)* }
    }

    fn entry(
        &mut self,
        entry: &LootPoolEntry,
        destination: EntryDestination<'_>,
    ) -> EntryExpansion {
        let (condition_input, modifier_input) = entry.decorations();
        let mut expansion = match (modifier_input, destination) {
            (None, _) => entry.compile_expansion(self, destination),
            (Some(modifier), EntryDestination::Pool) => {
                let expansion = entry.compile_expansion(self, destination);
                expansion.with_modifier(&self.modifier(Some(modifier)))
            }
            (Some(modifier), EntryDestination::Contents(outer)) => {
                let modifiers = self.modifier(Some(modifier));
                let modifiers = [std::slice::from_ref(&modifiers), outer].concat();
                entry.compile_expansion(self, EntryDestination::Contents(&modifiers))
            }
        };
        if let Some(condition) = condition_input {
            let condition = self.condition(Some(condition));
            let expression = expansion.into_expression();
            expansion = EntryExpansion::Expression(quote! {{
                let passes = #condition;
                passes && { #expression }
            }});
        }
        expansion
    }

    fn push_candidate(
        &self,
        weight: i32,
        quality: i32,
        create: TokenStream,
        destination: EntryDestination<'_>,
    ) -> TokenStream {
        let create = if self.resumable {
            quote! { Box::new(#create) }
        } else {
            create
        };
        match destination {
            EntryDestination::Pool => {
                quote! { candidates.push(LootCandidate::new(#weight, #quality, ctx.luck, #create)); }
            }
            EntryDestination::Contents(modifiers) => {
                let decorate = modifiers
                    .iter()
                    .map(|modifier| quote! { candidate.add_modifier(#modifier); });
                let mutability = (!modifiers.is_empty()).then_some(quote! { mut });
                let emit = self.call(quote! { candidate.create_items(ctx, output) });
                quote! {{
                    let #mutability candidate = LootCandidate::new(#weight, #quality, ctx.luck, #create);
                    #(#decorate)*
                    #emit?;
                }}
            }
        }
    }
}

#[enum_dispatch]
pub(super) trait CompileEntry {
    fn compile_expansion(
        &self,
        compiler: &mut Compiler,
        destination: EntryDestination<'_>,
    ) -> EntryExpansion;
}

#[enum_dispatch]
pub(super) trait Decorated {
    fn decorations(&self) -> (Option<&Holder<Condition>>, Option<&Modifier>);
}

macro_rules! decorated {
    ($($entry:ty),* $(,)?) => {$(
        impl Decorated for $entry {
            fn decorations(&self) -> (Option<&Holder<Condition>>, Option<&Modifier>) {
                (self.condition.as_ref(), self.modifier.as_ref())
            }
        }
    )*};
}

decorated!(
    AlternativesEntry,
    DynamicEntry,
    EmptyEntry,
    GroupEntry,
    ItemEntry,
    LootTableEntry,
    SequenceEntry,
    TagEntry,
);

// TODO: Add the vanilla slots entry codec and context item-slot access.
#[enum_dispatch(CompileEntry, Decorated)]
pub enum LootPoolEntry {
    Item(ItemEntry),
    Dynamic(DynamicEntry),
    LootTable(LootTableEntry),
    Tag(TagEntry),
    Empty(EmptyEntry),
    Alternatives(AlternativesEntry),
    Group(GroupEntry),
    Sequence(SequenceEntry),
}

deserialize_tagged_enum!(LootPoolEntry {
    "minecraft:item" => ItemEntry,
    "minecraft:dynamic" => DynamicEntry,
    "minecraft:loot_table" => LootTableEntry,
    "minecraft:tag" => TagEntry,
    "minecraft:empty" => EmptyEntry,
    "minecraft:alternatives" => AlternativesEntry,
    "minecraft:group" => GroupEntry,
    "minecraft:sequence" => SequenceEntry,
});
