# RoGrid Basic Example

A minimal Roblox project demonstrating RoGrid's typed networking, runtime payload validation, and automatic server/client bootstrap.

## What's Inside

- `src/shared/Types.luau` — Shared strict Luau types (`Loadout`, `Rarity`, `MatchState`, `PlayerData`, `Content`, `read`-only fields)
- `src/server/Lobby.luau` — Server endpoints (`RoGrid.event`, `RoGrid.unreliable`, `RoGrid.request` with `{ timeout = 5 }`, `buffer`, `Content`, `Enum.KeyCode`) plus a private server-only helper (`Lobby.resetAll`)
- `src/server/Match.luau` — Global replicated state (`RoGrid.state`) replicated to all players
- `src/server/Profile.luau` — Private per-player replicated state (`RoGrid.playerState`) replicated only to its owner, showing the `if not data.loaded then return end` save guard pattern
- `src/server/world/Coin.luau` — Studio world tag behavior (`RoGrid.tag("Coin", function(coin: BasePart) ... end)`) auto-loaded by `RoGridBoot` with automatic cleanup
- `src/server/main.luau` — Server entrypoint updating replicated state, saving profiles on `PlayerRemoving`, and calling `@net/client/ui/Notifications` (`.fire`, `.fireAll`, `.fireExcept`, `.fireList`)
- `src/client/ui/Notifications.luau` — Client endpoints (`Notifications.show`, `Notifications.toast`)
- `src/client/main.luau` — Client entrypoint reading/watching `@net/server/Match` and `@net/server/Profile` and calling `@net/server/Lobby`

## Commands

From the repository root (uses your local workspace source):

```sh
cargo dev                        # live dev loop against examples/basic
cargo rg check examples/basic
cargo rg build examples/basic
```

Or from inside `examples/basic/` once `rogrid` is installed:

```sh
rogrid check
rogrid dev
rogrid build
```
