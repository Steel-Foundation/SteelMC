//! Embeds the commit this build was made from.
//!
//! This belongs to the top-level crate because the git metadata watched here changes with every
//! commit and branch, which would otherwise rebuild `steel-core` and keep worktrees from sharing
//! its cached build.

use std::{path::Path, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build/");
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
