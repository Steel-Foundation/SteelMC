use serde::Deserialize;

use crate::loot_tables::{
    Compiler, TokenStream,
    model::{CompileModifier, Condition, Holder, LootPoolEntry, Modifier},
    quote,
};

#[derive(Deserialize)]
enum ContainerComponent {
    #[serde(rename = "minecraft:container", alias = "container")]
    Container,
    #[serde(rename = "minecraft:bundle_contents", alias = "bundle_contents")]
    BundleContents,
    #[serde(
        rename = "minecraft:charged_projectiles",
        alias = "charged_projectiles"
    )]
    ChargedProjectiles,
}

impl ContainerComponent {
    fn compile(&self) -> TokenStream {
        let variant = match self {
            Self::Container => quote! { Container },
            Self::BundleContents => quote! { BundleContents },
            Self::ChargedProjectiles => quote! { ChargedProjectiles },
        };
        quote! { crate::loot::contents::ContainerComponent::#variant }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetContents {
    component: ContainerComponent,
    pub entries: Vec<LootPoolEntry>,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetContents {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let component = self.component.compile();
        let generate = compiler.contents(&self.entries);
        let output = if compiler.resumable {
            quote! { let output: &mut dyn LootOutput = &mut contents; }
        } else {
            quote! {
                let output: &mut LootOutput<'_> = &mut |_, stack| {
                    contents.push(stack);
                    Ok(())
                };
            }
        };
        quote! {
            if !item.is_empty() {
                let mut contents = crate::loot::output::StackSplitter::default();
                {
                    #output
                    let _ = &output;
                    #generate
                }
                #component.set_contents(item, contents.items)?;
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModifyContents {
    component: ContainerComponent,
    pub modifier: Modifier,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for ModifyContents {
    fn compile(&self, compiler: &mut Compiler) -> TokenStream {
        let component = self.component.compile();
        let modifier = compiler.modifier(Some(&self.modifier));
        let apply = compiler.call(quote! { #modifier(ctx, stack) });
        quote! {
            if !item.is_empty() && let Some(mut contents) = #component.item_copies(item) {
                for stack in &mut contents {
                    if !stack.is_empty() {
                        #apply?;
                        stack.set_count(stack.count().min(stack.max_stack_size()));
                    }
                }
                #component.set_contents(item, contents)?;
            }
        }
    }
}
