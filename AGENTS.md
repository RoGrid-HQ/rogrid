# RoGrid

RoGrid is a compiler-first Roblox framework written in Rust. Developers write normal Luau modules in `src/server/`, `src/client/`, and `src/shared/`, declare endpoints (`RoGrid.event`, `RoGrid.unreliable`, `RoGrid.request`), replicated state (`RoGrid.state`, `RoGrid.playerState`), and `RoGrid.tag` world bindings, and RoGrid compiles the networking layer, runtime argument validators, typed `@net/*` proxies, and Rojo/Argon project files automatically.

## What makes RoGrid special

1. **Zero boilerplate, strict types:** One declaration in `src/` generates the wire protocol, strict Luau stubs, and runtime validators. No hand-written RemoteEvent plumbing or duplicate schemas.
2. **Security and validation by default:** Client-to-server inputs are validated against the compiled Luau types before user handlers or `checks` ever run.
3. **Zero lock-in (`rogrid eject`):** Any project can eject to a clean, standalone Rojo project with zero RoGrid CLI dependency.
4. **Dev tooling with zero prod cost:** `rogrid dev` ships a Roblox Studio companion plugin and Live Network & State Inspector (browser UI + `rogrid inspect` CLI) that stay strictly out of release builds (`rogrid build` and `rogrid eject`).

Treat the rest of this file as good defaults, not hard rules. The developer's instructions always override anything here. Favor simple solutions, avoid unnecessary machinery, and let existing code and tests speak for themselves.

## Where things live

- `crates/rogrid/src/` - Rust CLI, Luau parser, compiler, emitter, and localhost Studio companion / inspector server.
- `crates/rogrid/luau/runtime/` - Embedded Luau runtime (single source of truth).
- `crates/rogrid/luau/plugin/init.server.luau` - Embedded Roblox Studio companion plugin (`RoGrid.rbxm`).
- `crates/rogrid/web/inspector/` - Embedded Live Inspector web UI (`index.html`, `app.css`, `app.js`).
- `tests/luau/` and `tests/web/` - Lune runtime/E2E tests and Node Inspector UI tests.
- `website/` - Astro Starlight docs site (`rogrid.dev`, pages in `website/src/content/docs/`).
- `NON_GOALS.md` - Features intentionally left out of RoGrid and why (check before proposing new framework features).
- `examples/basic/` - Minimal example project verified in CI (keep it clean after local testing).

## Verifying changes

See `CONTRIBUTING.md` for full setup and `cargo dev` workflow.

- `cargo ci` - Runs fmt, clippy, Rust tests, Lune runtime/E2E tests, and Node Inspector UI tests (when `node` is on `PATH`).
- `node --test tests/web/inspector.spec.mjs` - Run when touching `crates/rogrid/web/inspector/`.
- `pnpm --dir website build` - Run when touching `website/` (also validates internal links).

## A few easy things to trip over

- **Dev vs. release isolation:** Dev tooling (`RoGridInspector.luau`, server check metadata) belongs only in dev emits under `ServerScriptService/` and never in `ReplicatedStorage/`, `rogrid build`, or `rogrid eject`.
- **Inspector web UI CSP:** `crates/rogrid/web/inspector/app.js` runs under Trusted Types / strict CSP; use DOM APIs (`createElement` / `textContent`), not `innerHTML`.
- **Docs:** Avoid em dashes and en dashes in `README.md` and `website/`. When adding a doc page, wire it into `website/astro.config.mjs` (the `llms.txt` endpoints discover pages automatically via `getCollection('docs')`).
- **Commits:** Use Conventional Commits (`feat:`, `fix:`, `perf:`, `refactor:`, `docs:`, `chore:`, and `feat!:` / `fix!:` for breaking changes) with concise, user-facing summaries; GitHub Release notes are auto-generated from them via `git-cliff` (`.github/cliff.toml`).
- **PRs and releases:** Do not open PRs, bump versions, or tag releases unless asked. Follow `.github/pull_request_template.md`, use Conventional Commits for PR titles, and keep PR descriptions strictly public-facing.
