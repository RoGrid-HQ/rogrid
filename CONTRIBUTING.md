# Contributing to RoGrid

## Prerequisites

- [Rust](https://rustup.rs/) (stable)
- [Rokit](https://github.com/rojo-rbx/rokit) — run `rokit install` once to install the pinned Rojo and Lune toolchains

## Developing RoGrid

```sh
cargo dev                      # live dev loop against examples/basic
cargo dev /path/to/your-game   # dogfood local RoGrid directly against any real game
cargo ci                       # run every check CI runs (fmt, clippy, Rust + Lune tests)
cargo rg <args>                # run any CLI subcommand using your local source
```

### How `cargo dev` works

- **Always runs local source** (ignores any older `rogrid` installed globally on `PATH`).
- **Rust changes** (`crates/rogrid/src/`): rebuilds in the background and restarts the server while keeping Rojo connected in Studio; the RoGrid Studio plugin auto-reconnects within 2 seconds.
- **Runtime Luau changes** (`crates/rogrid/luau/runtime/`): re-emits straight to `.rogrid/out/` with no Rust recompile.
- **Studio plugin changes** (`crates/rogrid/luau/plugin/init.server.luau`): syntax-checks and reinstalls `RoGrid.rbxm` automatically with no Rust recompile.
- **No Studio restarts needed:** enable **File → Studio Settings → Studio → Reload plugins on file changed** in Roblox Studio once.

## Repository Layout

- `crates/rogrid/src/` — Rust CLI, Luau parser, compiler, codegen, and companion HTTP server
- `crates/rogrid/luau/runtime/` — Bundled Luau runtime (single source of truth)
- `crates/rogrid/luau/plugin/` — Roblox Studio Companion plugin (single source of truth)
- `tests/luau/` — Lune runtime and end-to-end tests
- `examples/basic/` — Minimal example project verified in CI
- `website/` — Astro Starlight documentation site (pages live in `website/src/content/docs/`)
- `xtask/` — Workspace commands (`cargo dev`, `cargo ci`, `update-roblox-api`)

## Editing Documentation

Documentation pages live under `website/src/content/docs/`. To preview edits locally (requires Node.js 24+ and pnpm):

```sh
pnpm --dir website install
pnpm --dir website dev     # http://localhost:4321/docs/
pnpm --dir website build   # builds site and checks internal links
```

Screenshots placed alongside docs must be `<= 250 KB` (prefer `.webp`); avoid committing GIFs or videos.
