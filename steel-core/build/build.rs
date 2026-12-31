#![expect(missing_docs, reason = "internal build script")]
#![expect(
    clippy::disallowed_types,
    reason = "build script lacks project type aliases"
)]

use std::{env, fs, path::Path, process::Command};

use heck::ToShoutySnakeCase;
use proc_macro2::Span;
use serde::Deserialize;
use syn::Ident;

use steel_utils as _;

mod blocks;
mod candle_cakes;
mod common;
mod compiler;
mod entities;
mod fire_flammables;
mod items;
mod loot_tables;
mod skull_type;
mod waxables;
mod weathering;
mod worldgen_spawns;

const DATAPACK_ROOT: &str = "../steel-utils/build_assets/builtin_datapacks/minecraft";

mod criterion;
mod permissions_group;

#[derive(Debug, Deserialize)]
struct Classes {
    blocks: Vec<blocks::BlockClass>,
    items: Vec<items::ItemClass>,
    #[serde(default)]
    entities: Vec<entities::EntityClass>,
}

pub fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let behavior_out_dir = format!("{manifest_dir}/src/behavior/generated");
    let entity_out_dir = format!("{manifest_dir}/src/entity/generated");
    let permission_out_dir = format!("{manifest_dir}/src/permission/generated");

    let loot_dir = format!("{manifest_dir}/src/loot/generated");
    fs::create_dir_all(&loot_dir).unwrap_or_else(|e| panic!("{loot_dir}: {e}"));
    write_if_changed(
        format!("{loot_dir}/tables.rs"),
        loot_tables::build().to_string(),
    );

    let classes_json = fs::read_to_string(format!("{manifest_dir}/build/classes.json"))
        .expect("Failed to read classes.json");
    let classes: Classes =
        serde_json::from_str(&classes_json).expect("Failed to parse classes.json");

    fs::create_dir_all(&behavior_out_dir).expect("Failed to create behavior output directory");
    fs::create_dir_all(&entity_out_dir).expect("Failed to create entity output directory");
    fs::create_dir_all(&permission_out_dir).expect("Failed to create permission output directory");

    write_if_changed(
        format!("{behavior_out_dir}/blocks.rs"),
        blocks::build(&classes.blocks),
    );
    write_if_changed(
        format!("{behavior_out_dir}/candle_cakes.rs"),
        candle_cakes::build(),
    );
    write_if_changed(
        format!("{behavior_out_dir}/fire_flammables.rs"),
        fire_flammables::build(),
    );
    write_if_changed(
        format!("{behavior_out_dir}/items.rs"),
        items::build(&classes.items),
    );
    write_if_changed(format!("{behavior_out_dir}/waxables.rs"), waxables::build());
    write_if_changed(
        format!("{behavior_out_dir}/weathering.rs"),
        weathering::build(),
    );
    write_if_changed(
        format!("{entity_out_dir}/entities.rs"),
        entities::build(&classes.entities),
    );
    write_if_changed(
        format!("{behavior_out_dir}/skull_types.rs"),
        skull_type::build(),
    );
    write_if_changed(
        format!("{permission_out_dir}/collections.rs"),
        permissions_group::build(),
    );

    println!("cargo:rerun-if-changed={manifest_dir}/build/classes.json");
    println!("cargo:rerun-if-changed={manifest_dir}/src/behavior/blocks");
    println!("cargo:rerun-if-changed={manifest_dir}/src/behavior/items");
    println!("cargo:rerun-if-changed={manifest_dir}/src/entity/entities");

    let git_hash = git_output(["rev-parse", "HEAD"]);
    let git_hash_short = git_output(["rev-parse", "--short=7", "HEAD"]);
    println!("cargo:rustc-env=GIT_HASH={git_hash}");
    println!("cargo:rustc-env=GIT_HASH_SHORT={git_hash_short}");
    watch_git_head();
}

fn watch_git_head() {
    // Git resolves metadata correctly for normal checkouts, submodules, and worktrees.
    if let Some(head_path) = git_path("HEAD")
        && Path::new(&head_path).exists()
    {
        println!("cargo:rerun-if-changed={head_path}");
    }

    let Some(head_ref) = git_try_output(["symbolic-ref", "-q", "HEAD"]) else {
        // Detached HEAD stores the commit hash directly in HEAD.
        return;
    };

    if let Some(ref_path) = git_path(&head_ref) {
        let ref_path = Path::new(&ref_path);
        if ref_path.exists() {
            // A loose ref overrides packed-refs; watching it also catches deletion if packed later.
            println!("cargo:rerun-if-changed={}", ref_path.display());
            return;
        }

        // Branch is packed or unborn: watch the nearest existing directory under refs/
        // to catch loose ref creation, plus packed-refs for in-place updates.
        if let Some(refs_dir) = git_path("refs") {
            let refs_dir = Path::new(&refs_dir);
            let watch_dir = ref_path
                .ancestors()
                .skip(1)
                .take_while(|dir| dir.starts_with(refs_dir))
                .find(|dir| dir.exists());
            if let Some(dir) = watch_dir {
                println!("cargo:rerun-if-changed={}", dir.display());
            }
        }
    }

    if let Some(packed_refs) = git_path("packed-refs")
        && Path::new(&packed_refs).exists()
    {
        println!("cargo:rerun-if-changed={packed_refs}");
    }
}

fn git_path(path: &str) -> Option<String> {
    git_try_output(["rev-parse", "--path-format=absolute", "--git-path", path])
}

fn git_try_output<const N: usize>(args: [&str; N]) -> Option<String> {
    Command::new("git")
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|stdout| stdout.trim().to_owned())
        .filter(|stdout| !stdout.is_empty())
}

fn git_output<const N: usize>(args: [&str; N]) -> String {
    Command::new("git")
        .args(args)
        .output()
        .map_err(|e| e.to_string())
        .and_then(|output| {
            if output.status.success() {
                String::from_utf8(output.stdout).map_err(|e| e.to_string())
            } else {
                Err(format!("exited with {}", output.status))
            }
        })
        .map_or_else(
            |e| {
                println!(
                    "cargo:warning=git {} failed, using \"unknown\": {e}",
                    args.join(" ")
                );
                "unknown".to_owned()
            },
            |stdout| stdout.trim().to_owned(),
        )
}

/// Items use `SCREAMING_SNAKE_CASE` statics (`vanilla_items::STONE`)
#[must_use]
fn to_item_ident(name: &str) -> Ident {
    Ident::new(&name.to_shouty_snake_case(), Span::call_site())
}

/// Blocks use `SCREAMING_SNAKE_CASE` constants (`vanilla_blocks::STONE`)
#[must_use]
pub fn to_block_ident(name: &str) -> Ident {
    Ident::new(&name.to_shouty_snake_case(), Span::call_site())
}

fn write_if_changed(path: impl AsRef<Path>, content: String) {
    let path = path.as_ref();
    if let Ok(existing) = fs::read_to_string(path)
        && existing == content
    {
        return;
    }

    if let Err(error) = fs::write(path, content) {
        panic!("Failed to write {}: {error}", path.display());
    }
}
