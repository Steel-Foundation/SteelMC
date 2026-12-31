//! Transpiles extracted vanilla loot tables into Rust control flow.
use std::{
    fs,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    path::{Path, PathBuf},
};

use crate::{DATAPACK_ROOT, compiler::Compiler};
use model::LootTable;

mod entries;
mod location_test_tables;
mod metadata;
mod model;
mod modifiers;
mod name_test_tables;
mod number_registries;
mod requirements;
mod test_tables;

pub(super) use crate::compiler::{Ident, TokenStream, ident, identifier, quote};

impl Compiler {
    fn table(&mut self, table: &LootTable) -> Ident {
        let pools = table
            .pools
            .iter()
            .map(|pool| self.pool(pool))
            .collect::<Vec<_>>();
        let modifier = self.modifier(table.modifier.as_ref());
        let name = self.name("table");
        let calls = pools
            .iter()
            .map(|pool| self.call(quote! { #pool(ctx, output) }))
            .collect::<Vec<_>>();
        let body = self.decorated_output(
            &modifier,
            quote! {
                let _ = (&ctx, &output);
                #(#calls?;)*
                Ok(())
            },
        );
        self.output_function(&name, body);
        name
    }
}

pub(crate) fn build() -> TokenStream {
    let root = Path::new(DATAPACK_ROOT).join("loot_table");
    // Watch registry directories that a later extraction may create as well.
    println!("cargo:rerun-if-changed={DATAPACK_ROOT}");
    let mut paths = Vec::new();
    collect(&root, &mut paths);
    paths.sort();
    let inputs = paths
        .iter()
        .map(|path| {
            let key = path
                .strip_prefix(&root)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
                .with_extension("")
                .to_string_lossy()
                .replace('\\', "/");
            (key, Compiler::read_input::<LootTable>(path))
        })
        .collect::<Vec<_>>();
    let mut direct = Compiler::default();
    let mut resumable = Compiler::resumable();
    let mut paired_registrations = Vec::new();
    let mut async_registrations = Vec::new();
    for ((key, table), path) in inputs.iter().zip(paths.iter()) {
        let identity = ident(key);
        catch_unwind(AssertUnwindSafe(|| {
            if requirements::requires_resumption(table, &inputs) {
                let function = resumable.table(table);
                async_registrations.push(quote! {
                    registry.register_async(&vanilla_loot_tables::#identity, #function);
                });
            } else {
                let direct_fn = direct.table(table);
                let async_fn = resumable.table(table);
                paired_registrations.push(quote! {
                    registry.register_pair(&vanilla_loot_tables::#identity, #direct_fn, super::resumable::#async_fn);
                });
            }
        }))
        .unwrap_or_else(|error| {
            eprintln!("While compiling loot table {}", path.display());
            resume_unwind(error)
        });
    }
    let metadata = metadata::build(&inputs);
    let number_registries = number_registries::build(&mut direct);
    let direct_definitions = direct.definitions;
    let async_definitions = resumable.definitions;
    let test_tables = test_tables::build(&inputs);
    quote! {
        use steel_registry::{REGISTRY, RegistryExt, TaggedRegistryExt, item_stack::ItemStack, vanilla_items};
        use steel_registry::blocks::block_state_ext::BlockStateExt;
        use super::{LootContext, LootContextEntity, LootTableBehaviorRegistry};
        /// Built-in loot-table identities and categorized access.
        pub mod vanilla_loot_tables { #metadata }
        #number_registries
        mod direct {
            use super::{LootContext, ItemStack, vanilla_items, RegistryExt, BlockStateExt, REGISTRY, TaggedRegistryExt, LootContextEntity, vanilla_loot_tables, LootTableBehaviorRegistry};
            use crate::loot::{LootCandidate, LootOutput, OperationResult, with_modifier};
            const fn identity(_: &mut LootContext<'_>, _: &mut ItemStack) -> OperationResult<()> { Ok(()) }
            #direct_definitions
            pub(super) fn register(registry: &mut LootTableBehaviorRegistry) { #(#paired_registrations)* }
        }
        mod resumable {
            use super::{LootContext, ItemStack, vanilla_items, RegistryExt, BlockStateExt, REGISTRY, TaggedRegistryExt, LootContextEntity, vanilla_loot_tables, LootTableBehaviorRegistry};
            use crate::loot::{AsyncLootCandidate as LootCandidate, LootAsyncModifier as LootModifier,
                LootAsyncOutput as LootOutput, ModifiedAsyncLootOutput as ModifiedLootOutput, LootFuture};
            fn identity<'a>(_: &'a mut LootContext<'_>, _: &'a mut ItemStack) -> LootFuture<'a> { Box::pin(async { Ok(()) }) }
            #async_definitions
            pub(super) fn register(registry: &mut LootTableBehaviorRegistry) { #(#async_registrations)* }
        }
        pub(super) fn register(registry: &mut LootTableBehaviorRegistry) {
            direct::register(registry);
            resumable::register(registry);
        }
        #test_tables
    }
}

fn collect(root: &Path, paths: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).unwrap_or_else(|e| panic!("{}: {e}", root.display())) {
        let path = entry
            .unwrap_or_else(|e| panic!("{}: {e}", root.display()))
            .path();
        if path.is_dir() {
            collect(&path, paths);
        } else if path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
}
