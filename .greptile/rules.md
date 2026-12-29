# SteelMC Review Rules

## 1:1 Vanilla Parity

SteelMC targets 1:1 vanilla Minecraft parity for gameplay, protocol, registries, worldgen, entities, block/item behaviors, and other vanilla-observable mechanics. The authoritative Minecraft target version is the `+mc...` suffix of `[workspace.package].version` in `Cargo.toml`.

- **Check `minecraft-src` before flagging gameplay or protocol bugs.** Always verify against the matching vanilla Java source in the `minecraft-src` cross-repo context before claiming a gameplay, physics, interaction, or protocol issue is a bug.
- **Do not flag vanilla-accurate quirks as bugs.** If Steel mirrors vanilla's behavior—including vanilla omissions, edge-case ordering, or known vanilla bugs—do not report it as a defect unless the PR explicitly claims to fix/diverge from vanilla.
- **Do flag unintentional divergences from vanilla.** Report missing vanilla checks, altered call ordering, float/flooring precision mismatches, wrong packet/game-event emissions, or other unintended differences from `minecraft-src`, citing the relevant vanilla class and method.
- **Intentional non-gameplay improvements are fine.** Server foundations that do not change vanilla-observable gameplay outcomes (permissions, command UX, admin tooling, configuration, Rust architecture) do not need to copy vanilla's limitations.

## Accuracy Checks

- **Verify call sites are active code.** Before flagging a compile error or stale caller (such as a signature mismatch in tests), confirm the lines are not inside a commented-out block (`/* ... */` or `//`).
