use serde::Deserialize;

use super::{EntryDestination, EntryExpansion};
use crate::loot_tables::{
    Compiler, ident, identifier,
    model::{CompileEntry, Condition, Holder, LootTable, Modifier, one},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemEntry {
    pub name: String,
    #[serde(default = "one")]
    pub weight: i32,
    #[serde(default)]
    pub quality: i32,
    pub condition: Option<Holder<Condition>>,
    pub modifier: Option<Modifier>,
}

impl CompileEntry for ItemEntry {
    fn compile_expansion(
        &self,
        compiler: &mut Compiler,
        destination: EntryDestination<'_>,
    ) -> EntryExpansion {
        let Self {
            name,
            weight,
            quality,
            ..
        } = self;
        let item = ident(name);
        let emit = compiler.emit(quote! { ItemStack::new(&vanilla_items::#item) });
        let create = compiler.continuation(emit);
        EntryExpansion::Statements(compiler.push_candidate(
            *weight,
            *quality,
            quote! { |ctx, output| #create },
            destination,
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DynamicEntry {
    pub name: String,
    #[serde(default = "one")]
    pub weight: i32,
    #[serde(default)]
    pub quality: i32,
    pub condition: Option<Holder<Condition>>,
    pub modifier: Option<Modifier>,
}

impl CompileEntry for DynamicEntry {
    fn compile_expansion(
        &self,
        compiler: &mut Compiler,
        destination: EntryDestination<'_>,
    ) -> EntryExpansion {
        let Self {
            name,
            weight,
            quality,
            ..
        } = self;
        let name = identifier(name);
        let emit = compiler.emit(quote! { item });
        let create = compiler.continuation(quote! {
            for item in ctx.dynamic_items(&#name) {
                #emit?;
            }
            Ok(())
        });
        EntryExpansion::Statements(compiler.push_candidate(
            *weight,
            *quality,
            quote! { |ctx, output| #create },
            destination,
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LootTableEntry {
    pub value: Holder<LootTable>,
    #[serde(default = "one")]
    pub weight: i32,
    #[serde(default)]
    pub quality: i32,
    pub condition: Option<Holder<Condition>>,
    pub modifier: Option<Modifier>,
}

impl CompileEntry for LootTableEntry {
    fn compile_expansion(
        &self,
        compiler: &mut Compiler,
        destination: EntryDestination<'_>,
    ) -> EntryExpansion {
        let Self {
            value,
            weight,
            quality,
            ..
        } = self;
        let create = match value {
            Holder::Reference(key) => {
                let table = ident(key);
                if compiler.resumable {
                    quote! { vanilla_loot_tables::#table.emit_raw_async(ctx, output).await }
                } else {
                    quote! { vanilla_loot_tables::#table.emit_raw(ctx, output) }
                }
            }
            Holder::Inline(table) => {
                let function = compiler.table(table);
                compiler.call(quote! { #function(ctx, output) })
            }
        };
        let create = compiler.continuation(create);
        EntryExpansion::Statements(compiler.push_candidate(
            *weight,
            *quality,
            quote! { |ctx, output| #create },
            destination,
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyEntry {
    #[serde(default = "one")]
    pub weight: i32,
    #[serde(default)]
    pub quality: i32,
    pub condition: Option<Holder<Condition>>,
    pub modifier: Option<Modifier>,
}

impl CompileEntry for EmptyEntry {
    fn compile_expansion(
        &self,
        compiler: &mut Compiler,
        destination: EntryDestination<'_>,
    ) -> EntryExpansion {
        let create = compiler.continuation(quote! { Ok(()) });
        EntryExpansion::Statements(compiler.push_candidate(
            self.weight,
            self.quality,
            quote! { |_, _| #create },
            destination,
        ))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagEntry {
    // TODO: Support vanilla's direct item holder-set lists as well as named tags.
    pub items: String,
    #[serde(default)]
    pub expand: bool,
    #[serde(default = "one")]
    pub weight: i32,
    #[serde(default)]
    pub quality: i32,
    pub condition: Option<Holder<Condition>>,
    pub modifier: Option<Modifier>,
}

impl CompileEntry for TagEntry {
    fn compile_expansion(
        &self,
        compiler: &mut Compiler,
        destination: EntryDestination<'_>,
    ) -> EntryExpansion {
        let Self {
            items,
            expand,
            weight,
            quality,
            ..
        } = self;
        let Some(tag_name) = items.strip_prefix('#') else {
            panic!(
                "minecraft:tag entry has unsupported 'items' value {items:?}: expected a named item tag starting with '#'; direct item holder sets are not implemented"
            );
        };
        let tag = identifier(tag_name);
        let missing_tag = format!("minecraft:tag entry: item tag '{items}' is not registered");
        let emit = compiler.emit(quote! { ItemStack::new(item) });
        if *expand {
            let create = compiler.continuation(emit);
            let push = compiler.push_candidate(
                *weight,
                *quality,
                quote! { move |ctx, output| #create },
                destination,
            );
            EntryExpansion::Statements(quote! {{
                let Some(items) = REGISTRY.items.get_tag(&#tag) else { return ctx.unsupported(#missing_tag); };
                for item in items { #push }
            }})
        } else {
            let create = compiler.continuation(quote! {
                let Some(items) = REGISTRY.items.get_tag(&#tag) else { return ctx.unsupported(#missing_tag); };
                for item in items { #emit?; }
                Ok(())
            });
            EntryExpansion::Statements(compiler.push_candidate(
                *weight,
                *quality,
                quote! { |ctx, output| #create },
                destination,
            ))
        }
    }
}
