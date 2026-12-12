# RoGrid

**The modern strict-Luau framework for Roblox games.**

Build Roblox games in VS Code, Cursor, or any editor with zero `default.project.json` surgery, zero `RemoteEvent` boilerplate, automatic runtime payload validation generated directly from your Luau types, synced state, world tags, and a built-in Live Network & State Inspector.

Docs: **[rogrid.dev/docs](https://rogrid.dev/docs/)** | Agent index: **[rogrid.dev/llms.txt](https://rogrid.dev/llms.txt)**

---

## Why RoGrid?

- **Zero forced layout:** Organize modules freely under `src/server/`, `src/client/`, and `src/shared/` with clean `@` aliases and `luau-lsp` autocomplete.
- **Secure by default:** Compiles your Luau types into strict server-side runtime validators, paired with composable server `checks`.
- **Bundled UI & DataStore adapters (`@rogrid/*`):** Import `@rogrid/react`, `@rogrid/fusion`, `@rogrid/vide`, `@rogrid/profilestore`, `@rogrid/lapis`, or `@rogrid/lyra` directly with zero unused bytes emitted.
- **Live Network & State Inspector (dev-only):** Watch live traffic, check pipelines, and state diffs in your browser or `rogrid inspect` CLI during Play Solo, stripped completely from `rogrid build` and `rogrid eject`.
- **Works with your stack, zero lock-in:** Supports Rojo, Argon, and Roblox Studio Script Sync alongside Pesde, Wally, or no package manager - plus `rogrid eject` for a standalone Rojo exit ramp at any time.

---

## Installation

### Rokit (Recommended)

```sh
rokit add RoGrid-HQ/rogrid
```

### Cargo

```sh
cargo install rogrid
```

---

## Quickstart

```sh
rogrid init my-game
cd my-game
rogrid dev
```

### CLI Commands

| Command | Description |
| :--- | :--- |
| `rogrid init [dir]` | Scaffold a new project (`rogrid.toml`, `.gitignore`, `.vscode/settings.json`, starter modules) and emit initial stubs/sourcemap. Supports `--name`, `--sync rojo\|argon\|studio`, `--pm none\|pesde\|wally`, and `--yes`. |
| `rogrid dev [path]` | Watch `src/` and `rogrid.toml`, rebuild live, push Studio error overlays on compile failure, run the localhost Studio companion & Live Inspector server, and run your configured sync backend (`--no-sync`, `--once`, `--debounce-ms`, `--sync-port`, `--plugin-port`, `--no-plugin`, `--read-only`). |
| `rogrid inspect <cmd>` | Query or interact with live or ended Studio sessions from your terminal (`events`, `state`, `endpoints`, `summary`, `logs`, `url`, `set-state`, `call`, `replay`) with `--json` / `--ndjson` output and filters. |
| `rogrid plugin <cmd>` | Manage the optional Roblox Studio live companion plugin (`install`, `uninstall`, `status`, `export`). |
| `rogrid check [path]` | Validate RoGrid endpoints, state schemas, realm boundaries, tags, and filename casing; print the public endpoint audit table; and update `.rogrid/`. Use `luau-lsp analyze` for general Luau type errors. |
| `rogrid build [path]` | Compile and build a release `.rbxl` place file (with no inspector module, metadata, or network traffic) via your configured sync backend (`-o <path>` to override output). |
| `rogrid eject [path]` | Materialize a standalone release Rojo project (`ejected/` + `default.project.json`) with zero RoGrid dependency (`--force`, `--wire`). |

---

## Example

### Server Module (`src/server/Lobby.luau`)

```luau
--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Lobby = {}

Lobby.setReady = RoGrid.event(function(player: Player, ready: boolean)
	-- `ready` is validated at runtime before this runs
end)

Lobby.aim = RoGrid.unreliable(function(player: Player, dir: Vector3) end)

Lobby.getLoadout = RoGrid.request(function(player: Player, slot: number): Types.Loadout
	return loadouts[player][slot]
end)

-- Plain functions stay private to the server and are never exposed on `@net/server/Lobby`
function Lobby.resetAll() end

return Lobby
```

### Client Module (`src/client/ui/Notifications.luau`)

```luau
--!strict
local RoGrid = require("@rogrid")

local Notifications = {}

Notifications.show = RoGrid.event(function(message: string)
	print(`[Notification] {message}`)
end)

return Notifications
```

### Calling Across the Network

```luau
-- Client (src/client/main.luau)
local Lobby = require("@net/server/Lobby")
Lobby.setReady.fire(true)
local ok, loadout = pcall(Lobby.getLoadout.invoke, 1)

-- Server (src/server/main.luau)
local Notifications = require("@net/client/ui/Notifications")
Notifications.show.fire(player, "Welcome!")
Notifications.show.fireAll("Round starting")
Notifications.show.fireExcept(player, "Someone joined")
```

Importing `@server/*` from client code (or `@client/*` from server code) fails at compile time with `error[import/cross-realm]` and suggests the matching `@net/*` module. RoGrid automatically boots networking before `src/server/main.luau` and `src/client/main.luau` run.

### Replicated State (`RoGrid.state`, `RoGrid.playerState`, `RoGrid.savedState`, `RoGrid.mirrorState`, `RoGrid.publicMap`, `RoGrid.privateMap`)

Choose the state primitive by what you are storing:

| | **Public (whole server)** | **Private (limited players)** |
| :--- | :--- | :--- |
| **One value** | **`RoGrid.state`** (round timer, match phase, weather) | **`RoGrid.playerState`** (session HUD, buffs, settings) or **`RoGrid.savedState` / `RoGrid.mirrorState`** (DataStore-backed profiles via `@rogrid/profilestore`, `@rogrid/lapis`, or `@rogrid/lyra`) |
| **Multiple entries** *(by Player, Team, or ID)* | **`RoGrid.publicMap`** (leaderboards, team scores, plots, bosses) | **`RoGrid.privateMap`** (Mafia roles, dungeon parties, team callouts) |

All primitives support zero-type literal inference, automatic delta batching, late-joiner hydration, and causal ordering ahead of reliable events and request replies:

```luau
-- src/server/Match.luau
local RoGrid = require("@rogrid")
local Match = {}
Match.info = RoGrid.state({ phase = "lobby", timeLeft = 30 })
return Match

-- src/server/Profile.luau
local RoGrid = require("@rogrid")
local Profile = {}
Profile.data = RoGrid.playerState({ coins = 0, inventory = {} :: { string } })
return Profile

-- src/server/Combat.luau
local RoGrid = require("@rogrid")
local Combat = {}
Combat.stats = RoGrid.publicMap("Player", { kills = 0, team = "Lobby" })
return Combat

-- src/server/Teams.luau
local RoGrid = require("@rogrid")
local Teams = {}
Teams.plans = RoGrid.privateMap("string", { target = "" })
return Teams

-- src/client/Leaderboard.luau (read-only view, hydrated before client/main.luau runs)
local CombatNet = require("@net/server/Combat")
local conn = CombatNet.stats.watchAll(function(player, stats, prev)
	if stats == nil then removeRow(player) return end
	updateRow(player, stats.kills, stats.team)
end)
conn:Disconnect()
```

> **Note:** `RoGrid.publicMap` is sent to every client, and `RoGrid.playerState` is sent to its owning player's client. Never store server-only secrets (such as anti-cheat flags or internal moderation notes) in replicated state.

### Which Primitive When?

| Primitive | Direction / Scope | Use When |
| :--- | :--- | :--- |
| `RoGrid.event` | Reliable client↔server | Something happened (button clicked, round started, toast shown) |
| `RoGrid.unreliable` | Unreliable client↔server | Frequent or transient updates (aim direction, movement ticks) |
| `RoGrid.request` | Client → server RPC | Asking the server for an answer (purchase item, fetch loadout) |
| `RoGrid.state` | Server → all clients | One shared global value (match phase, round timer, current map) |
| `RoGrid.playerState` | Server → owning client | Strictly private session truth (temp buffs, match inventory, settings) |
| `RoGrid.savedState` / `RoGrid.mirrorState` | Server → owning client | DataStore-backed player data wired to `@rogrid/profilestore`, `@rogrid/lapis`, `@rogrid/lyra`, or manual adapters (ProfileService, DocumentService, DataKeep, raw `DataStoreService`) |
| `@rogrid/react`, `@rogrid/fusion`, `@rogrid/vide` | Client UI bindings | Tree-shaken, non-yielding reactive hooks/binders for React-Lua, Fusion 0.3, and Vide |
| `RoGrid.publicMap` | Server → all clients | Keyed public collections (player kills/teams, team scores, plots, bosses) |
| `RoGrid.privateMap` | Server → chosen viewers | Keyed private collections (team plans, match secrets, spectator views) |
| `RoGrid.tag` | Server or client world | Attaching lifecycle behavior to `CollectionService`-tagged Studio objects |
| `RoGrid.onPlayer` / `RoGrid.onLeave` | Server or client players | Running per-player setup (including players already in game) and auto-cleaning connections, instances, or save hooks on leave |

### World Tag Behaviors & Studio Place Sync (`RoGrid.tag`)

Attach typed Luau behaviors directly to `CollectionService`-tagged objects in Studio without placing scripts inside `Workspace`:

```luau
--!strict
-- src/server/world/Door.luau (auto-loaded before main.luau; no return needed)
local RoGrid = require("@rogrid")

RoGrid.tag("Door", function(door: Model)
	local prompt = door:WaitForChild("ProximityPrompt") :: ProximityPrompt
	-- Return a connection, Instance, thread, or cleanup function
	return prompt.Triggered:Connect(function(player: Player)
		-- open door
	end)
end)
```

Point `[world] file` in `rogrid.toml` at your Studio `.rbxl`, `.rbxlx`, or `.rbx` (Roblox Archive) file to sync `Workspace`, `StarterGui`, `ServerStorage`, and Studio `CollectionService` tags straight into `.rogrid/sourcemap.json` and typed `WorldTag` autocomplete, with zero Studio plugins:

```toml
[project]
name = "my-game"

[world]
file = "maps/main.rbxl"         # Optional: .rbxl, .rbxlx, or .rbx saved from Roblox Studio
extra_tags = ["RuntimeSpawned"] # Optional: tags created purely at runtime
```

### Live Studio Companion Plugin (Optional)

For zero-save live `Workspace` autocomplete, live `WorldTag` updates, and clickable Roblox Studio Output logs straight in your terminal, install the lightweight companion plugin:

```sh
rogrid plugin install   # Installs RoGrid.rbxm into Roblox Studio's Plugins folder
rogrid plugin status    # Checks installed version against your CLI
rogrid plugin uninstall # Removes RoGrid.rbxm
```

When `rogrid dev` is running, the companion plugin connects over localhost (`127.0.0.1:34873` by default; configurable with `--plugin-port` or disabled with `--no-plugin`), streams DataModel and `CollectionService` tag edits into `.rogrid/sourcemap.json` and `WorldTag`, rewrites Studio stack traces back to clickable `src/...luau:line` paths, and streams Play Solo telemetry to the Live Inspector.

### Live Network & State Inspector (Dev-Only)

When `rogrid dev` runs with the Studio plugin installed, it prints a local tokenized Inspector URL (`http://127.0.0.1:34873/inspector#t=...`) and accepts authenticated `rogrid inspect` CLI queries:

```sh
rogrid inspect events --endpoint Shop.buyItem --outcome rejected
rogrid inspect state profile --json
rogrid inspect endpoints --unused
rogrid inspect summary
rogrid inspect logs --level error
rogrid inspect url
```

- **Browser UI:** Inspect live `C->S` and `S->C` traffic, per-check pipelines (`Types -> isAlive -> hasGold`), bounded Roblox payload previews, 850B+ unreliable payload warnings (near Roblox's 1,024B limit), rate-based burst aggregation, live `state`, `playerState`, `savedState`, `mirrorState`, `publicMap`, and `privateMap` snapshots and diffs, interactive state editing and call replay, and unused declared endpoints.
- **Strictly dev-only:** `rogrid build` and `rogrid eject` emit to `.rogrid/release-out/` with zero inspector files or metadata, so nothing ships to published games.

See the complete runnable reference project in [examples/basic](examples/basic/README.md).

---

## Benchmarks

RoGrid's default `wire = "auto"` and `batch = "auto"` settings pick native Roblox arguments for tiny unbatched payloads (such as unreliable `Vector3`), switch to compile-time generated binary `buffer` codecs for structs, arrays, `CFrame`s, and multi-argument calls, and coalesce reliable traffic into one `Heartbeat` packet with RLE headers and O(1) `FireAllClients` broadcasts.

The chart and table below run actual unmodified generated Luau code from RoGrid, Blink, and Zap through the same mock `RemoteEvent` bridge under Lune (`--!optimize 2`), using interleaved rounds and reporting the median to neutralize background jitter.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="website/src/content/docs/reference/benchmarks-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="website/src/content/docs/reference/benchmarks-light.svg" />
  <img alt="RoGrid vs Blink vs Zap Benchmarks" src="website/src/content/docs/reference/benchmarks-dark.svg" width="100%" />
</picture>

<!-- BENCHMARKS:START -->
| Scenario | `auto` mode | Raw (B) | RoGrid (B) | Blink (B) | Zap (B) | RoGrid CPU | Blink CPU | Zap CPU |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `S1` setReady(boolean) | `standard` | **2 B** | 4 B | 6 B | 6 B | **0.71 us** | 0.90 us | 0.90 us |
| `S2` aim(Vector3) | `standard` | **13 B** | **13 B** | 17 B | 16 B | **0.68 us** | 1.72 us | 1.62 us |
| `S3` moveTick(5 args) | `buffer` | 39 B | **31 B** | 35 B | 33 B | **2.13 us** | 2.91 us | 2.96 us |
| `S4` syncCFrames(20 CFrames) | `buffer` | 1182 B | **485 B** | 488 B | 487 B | **12.43 us** | 48.63 us | 73.53 us |
| `S5` snapshot(20 entities) | `buffer` | 1342 B | **384 B** | 388 B | 387 B | **24.10 us** | 30.30 us | 36.58 us |
| `S6` getLoadout(req + reply) | `buffer` | 161 B | **68 B** | 81 B | 79 B | **7.83 us** | 8.13 us | 8.06 us |
| `S7` hitBurst(20x reliable) | `buffer` | 400 B | **104 B** | 124 B | 124 B | 12.99 us | **11.04 us** | 13.14 us |
| `S8` damageBroadcast(20x all, 20p) | `buffer` | 400 B | **104 B** | 124 B | 124 B | **13.21 us** | 147.88 us | 167.60 us |

*Measured 2026-12-12 on 12th Gen Intel(R) Core(TM) i9-12900HK (linux/x86_64) with Lune 0.10.5 (`--!optimize 2`), RoGrid v0.11.0, Blink 0.18.9, and Zap 0.6.29. CPU timings are the median of 9 interleaved rounds (lower is better; bold marks the lowest value per row).*
<!-- BENCHMARKS:END -->

See the [Benchmarks docs](https://rogrid.dev/docs/reference/benchmarks/) for full methodology, CPU breakdowns, and [benchmarks/README.md](benchmarks/README.md) to reproduce or refresh these numbers locally with `lune run benchmarks/update_docs.luau`.

---

## Sync Backends & Package Managers

Configure both in `rogrid.toml`:

```toml
[project]
name = "my-game"
sync = "rojo"           # "rojo" | "argon" | "studio"
package_manager = "none" # "none" | "pesde" | "wally"
```

- **Sync backends:**
  - **Rojo** (`sync = "rojo"`): Runs `rojo serve` / `rojo build` against `.rogrid/default.project.json` (Rojo 7.7.1+ recommended when using Roblox `Content` types).
  - **Argon** (`sync = "argon"`): Runs `argon serve` / `argon build` in one-way sync mode against `.rogrid/default.project.json`.
  - **Roblox Studio Script Sync** (`sync = "studio"`): Zero-plugin mode that syncs `.rogrid/out/{ReplicatedStorage,ServerScriptService,StarterPlayer/StarterPlayerScripts}/RoGrid` directly with Studio's built-in Script Sync.
- **Package managers:**
  - **Pesde** (`package_manager = "pesde"`): Automatically wires `roblox_packages` (`@packages/*`) and `roblox_server_packages` (`@serverpackages/*`).
  - **Wally** (`package_manager = "wally"`): Automatically wires `Packages` (`@packages/*`), `ServerPackages` (`@serverpackages/*`), and invokes `wally-package-types` when installed.
  - **None** (`package_manager = "none"`): Zero-setup default.

---

## Editor Support

RoGrid works in **any editor** that supports `luau-lsp` (including VS Code, Cursor, Windsurf, Zed, Neovim, and Helix) because it emits standard root `.luaurc` aliases and a Rojo-compatible `.rogrid/sourcemap.json`.

- **VS Code & forks (Cursor, Windsurf, etc.):** `rogrid init` writes `.vscode/settings.json` automatically to point `luau-lsp` at `.rogrid/sourcemap.json`, hide `.rogrid/out/` from search/indexing, and ignore third-party package internals (`roblox_packages/**` for Pesde, `Packages/**` for Wally) while keeping package type resolution active.
- **Neovim, Zed, Helix & other LSP clients:** Point your `luau-lsp` configuration at `.rogrid/sourcemap.json` (and disable Rojo sourcemap autogeneration):

```json
{
  "luau-lsp.sourcemap.sourcemapFile": ".rogrid/sourcemap.json",
  "luau-lsp.sourcemap.autogenerate": false,
  "luau-lsp.ignoreGlobs": [".rogrid/out/**", "Packages/**", "ServerPackages/**"]
}
```

---

## License

[MIT](LICENSE)
