use serde::Deserialize;

use crate::loot_tables::{
    Compiler, TokenStream,
    model::{CompileModifier, Condition, Holder, ItemPredicate, Modifier, yes},
    quote,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExplosionDecay {
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for ExplosionDecay {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        quote! {
            if let Some(radius) = ctx.explosion_radius {
                let mut count = 0;
                for _ in 0..item.count() { if ctx.rng.next_f32() <= 1.0 / radius { count += 1; } }
                item.set_count(count);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Discard {
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for Discard {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        quote! { *item = ItemStack::empty(); }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FurnaceSmelt {
    #[serde(default = "yes")]
    pub use_input_count: bool,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for FurnaceSmelt {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let Self {
            use_input_count, ..
        } = self;
        quote! { crate::loot::modifiers::smelt(item, #use_input_count); }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filtered {
    pub item_filter: ItemPredicate,
    pub on_pass: Option<Modifier>,
    pub on_fail: Option<Modifier>,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for Filtered {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let Self {
            item_filter,
            on_pass,
            on_fail,
            ..
        } = self;
        let filter = Compiler::item_predicate(item_filter);
        let on_pass = compiler.modifier(on_pass.as_ref());
        let on_fail = compiler.modifier(on_fail.as_ref());
        let on_pass = compiler.call(quote! { #on_pass(ctx, item) });
        let on_fail = compiler.call(quote! { #on_fail(ctx, item) });
        quote! { if #filter { #on_pass?; } else { #on_fail?; } }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sequence {
    pub functions: Modifier,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for Sequence {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let Self { functions, .. } = self;
        let functions = compiler.modifier(Some(functions));
        let functions = compiler.call(quote! { #functions(ctx, item) });
        quote! { #functions?; }
    }
}
