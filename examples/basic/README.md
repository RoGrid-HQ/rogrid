# RoGrid Basic Example

A minimal Roblox project demonstrating RoGrid's typed networking, runtime payload validation, and automatic server/client bootstrap.

## What's Inside

- `src/shared/Types.luau` — Shared strict Luau types (`Loadout`, `Rarity`, `Content`, `read`-only fields)
- `src/server/Lobby.luau` — Server endpoints (`RoGrid.event`, `RoGrid.unreliable`, `RoGrid.request` with `{ timeout = 5 }`, `buffer`, `Content`, `Enum.KeyCode`) plus a private server-only helper (`Lobby.resetAll`)
- `src/server/world/Coin.luau` — Studio world tag behavior (`RoGrid.tag("Coin", function(coin: BasePart) ... end)`) auto-loaded by `RoGridBoot` with automatic cleanup
- `src/server/main.luau` — Server entrypoint calling `@net/client/ui/Notifications` (`.fire`, `.fireAll`, `.fireExcept`, `.fireList`)
- `src/client/ui/Notifications.luau` — Client endpoints (`Notifications.show`, `Notifications.toast`)
- `src/client/main.luau` — Client entrypoint calling `@net/server/Lobby`

## Commands

From the repository root:

```sh
cargo run -p rogrid -- check examples/basic
cargo run -p rogrid -- build examples/basic
cargo run -p rogrid -- dev examples/basic
```

Or from inside `examples/basic/` once `rogrid` is installed:

```sh
rogrid check
rogrid dev
rogrid build
```
