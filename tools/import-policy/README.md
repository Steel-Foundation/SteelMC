# Steel import policy

`import-policy` checks Rust `use` and `pub use` declarations. Run it from the repository root with the repository's [nightly toolchain](../../rust-toolchain.toml) and rustfmt installed.

## Usage

```sh
# Check all tracked Rust files.
cargo run --locked --quiet --manifest-path tools/import-policy/Cargo.toml

# Fix all tracked Rust files.
cargo run --locked --quiet --manifest-path tools/import-policy/Cargo.toml -- --fix

# Fix a single file.
cargo run --locked --quiet --manifest-path tools/import-policy/Cargo.toml -- --fix steel-core/src/lib.rs
```

Pass one or more Rust file paths after `--` to limit the check. Put `--fix` before any paths to write fixes. The default mode only reads files. Diagnostics include the file and line number, and the command exits with a nonzero status when violations remain.

## Rules

Consecutive imports use this order, with exactly one blank line between groups and no blank lines within a group.

1. Standard library (`std`, `core`, `alloc`)
2. Third-party crates
3. Steel crates (`steel`, `steel_*`)
4. Local imports (`crate`, `self`, `super`, and unqualified local modules)

```rust
use std::sync::Arc;

use glam::DVec3;

use steel_utils::BlockPos;

use crate::world::World;
```

- Continuation lines can be indented at most two levels from the line containing `use`.
- Each import path can contain at most one `super`, including paths inside braces. Use an equivalent `crate::` path when an import needs to reach a higher ancestor.

Rustfmt sorts within each group. The [repository configuration](../../rustfmt.toml) preserves the group separators, and CI checks both rustfmt and the import policy.

## Automatic fixes

`--fix` reorders groups, adjusts their separators, splits over-indented imports, and resolves repeated `super` paths using Cargo targets and module declarations. It checks each proposed result before writing the file. If an import needs manual review because its module path is ambiguous or splitting it would change the placement of comments or attributes, the tool reports the issue and leaves that file unchanged.
