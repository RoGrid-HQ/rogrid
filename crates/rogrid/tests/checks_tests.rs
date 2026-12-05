use std::fs;
use std::path::Path;

use rogrid::check_project;
use rogrid::diagnostics::{Diagnostic, codes};
use rogrid::summary::format_endpoint_summary;
use tempfile::TempDir;

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn expect_error_code<'a>(diags: &'a [Diagnostic], code: &str) -> &'a Diagnostic {
    diags
        .iter()
        .find(|d| d.code == code)
        .unwrap_or_else(|| panic!("expected diagnostic `{code}`, got: {diags:#?}"))
}

#[test]
fn compiles_endpoint_and_module_checks_isolates_boot_metadata_and_keeps_revision_stable() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "checks-game"
"#,
    );

    write_file(
        root,
        "src/server/Checks.luau",
        r#"--!strict
local Checks = {}

function Checks.isAlive(player: Player): boolean
    return player.Character ~= nil
end

function Checks.isAdmin(player: Player): (boolean, string?)
    if player.UserId == 1 then
        return true
    end
    return false, "AdminOnly"
end

Checks.standard = { Checks.isAlive }

return Checks
"#,
    );

    write_file(
        root,
        "src/server/Combat.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Checks = require("@server/Checks")

local Combat = {}

Combat.swing = RoGrid.event(function(player: Player, target: Vector3)
    local _ = player
    local _ = target
end, { checks = { Checks.isAlive } })

Combat.aim = RoGrid.unreliable(function(player: Player, dir: Vector3)
    local _ = player
    local _ = dir
end, { checks = { Checks.isAlive } })

Combat.buy = RoGrid.request(function(player: Player, itemId: string): boolean
    local _ = player
    local _ = itemId
    return true
end, { checks = Checks.standard })

Combat.ping = RoGrid.event(function(player: Player)
    local _ = player
end)

return Combat
"#,
    );

    write_file(
        root,
        "src/server/Admin.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Checks = require("@server/Checks")

RoGrid.checks({ Checks.isAdmin })

local Admin = {}

Admin.kick = RoGrid.event(function(player: Player, targetName: string)
    local _ = player
    local _ = targetName
end)

Admin.ban = RoGrid.request(function(player: Player, targetName: string): boolean
    local _ = player
    local _ = targetName
    return true
end, { checks = { Checks.isAlive } })

return Admin
"#,
    );

    // Brace-call shorthand: RoGrid.checks { ... }
    write_file(
        root,
        "src/server/Mod.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Checks = require("@server/Checks")

RoGrid.checks { Checks.isAdmin, Checks.isAlive }

local Mod = {}

Mod.mute = RoGrid.event(function(player: Player, targetName: string)
    local _ = player
    local _ = targetName
end)

return Mod
"#,
    );

    let res = check_project(root).expect("project with checks should compile cleanly");
    let rev_with_checks = res.ir.revision.clone();

    // 1. Generated `@rogrid` stub exposes Endpoint, Check, EndpointOptions, checks
    let rogrid_stub = fs::read_to_string(root.join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    assert!(
        rogrid_stub.contains("export type EndpointKind = \"event\" | \"unreliable\" | \"request\"")
    );
    assert!(rogrid_stub.contains("export type Endpoint = {"));
    assert!(rogrid_stub.contains(
        "export type Check = (player: Player, endpoint: Endpoint, ...any) -> (boolean, ...string?)"
    ));
    assert!(rogrid_stub.contains("read Validators: ValidatorsApi,"));
    assert!(rogrid_stub.contains("export type EndpointOptions = {"));
    assert!(!rogrid_stub.contains("maxInFlight"));
    assert!(!rogrid_stub.contains("timeout"));
    assert!(rogrid_stub.contains("read checks: { read Check }?,"));
    assert!(rogrid_stub.contains("read checks: (list: { read Check }) -> (),"));

    // Generated request stub exposes both `.invoke(...)` and `.invokeWithTimeout(timeout: number, ...)`
    let combat_stub =
        fs::read_to_string(root.join(".rogrid/stubs/net/server/Combat.luau")).unwrap();
    assert!(combat_stub.contains("read invoke: (itemId: string) -> boolean,"));
    assert!(
        combat_stub
            .contains("read invokeWithTimeout: (timeout: number, itemId: string) -> boolean,")
    );

    // 2. Server bootstrapper emits SERVER_CHECKS with exact inline counts and passes it to initServer
    let server_boot =
        fs::read_to_string(root.join(".rogrid/out/ServerScriptService/RoGridBoot.server.luau"))
            .unwrap();
    assert!(server_boot.contains("local SERVER_CHECKS = table.freeze({"));
    assert!(server_boot.contains("[\"Combat\"] = table.freeze({"));
    assert!(server_boot.contains("[\"swing\"] = 1,"));
    assert!(server_boot.contains("[\"aim\"] = 1,"));
    assert!(server_boot.contains("[\"buy\"] = true,"));
    assert!(!server_boot.contains("[\"ping\"]"));
    assert!(server_boot.contains("[\"Admin\"] = table.freeze({"));
    assert!(server_boot.contains("hasModuleChecks = true,"));
    assert!(server_boot.contains("moduleCheckCount = 1,"));
    assert!(server_boot.contains("[\"ban\"] = 1,"));
    assert!(server_boot.contains("[\"Mod\"] = table.freeze({"));
    assert!(server_boot.contains("moduleCheckCount = 2,"));
    assert!(server_boot.contains("RoGrid._internal.initServer(Schema, nil, SERVER_CHECKS)"));

    // 3. Client-visible Schema.luau MUST NOT leak server check metadata
    let schema =
        fs::read_to_string(root.join(".rogrid/out/ReplicatedStorage/RoGrid/Schema.luau")).unwrap();
    assert!(!schema.contains("checks"));
    assert!(!schema.contains("SERVER_CHECKS"));
    assert!(!schema.contains("isAdmin"));
    assert!(!schema.contains("isAlive"));

    // 4. Summary marks checked endpoints (including module-level checks)
    let summary = format_endpoint_summary(&res.ir);
    assert!(summary.contains("Combat.swing"));
    assert!(summary.contains("[checks]"));
    assert!(!summary.contains("timeout="));
    let combat_buy_line = summary
        .lines()
        .find(|line| line.contains("Combat.buy"))
        .expect("summary should list Combat.buy");
    assert!(combat_buy_line.contains("-> boolean [checks]"));
    let admin_kick_line = summary
        .lines()
        .find(|line| line.contains("Admin.kick"))
        .expect("summary should list Admin.kick");
    assert!(
        admin_kick_line.contains("[checks]"),
        "module-checked endpoint should display [checks]: {admin_kick_line}"
    );
    let combat_ping_line = summary
        .lines()
        .find(|line| line.contains("Combat.ping"))
        .expect("summary should list Combat.ping");
    assert!(
        !combat_ping_line.contains("[checks]"),
        "unchecked endpoint must not display [checks]: {combat_ping_line}"
    );

    // 5. Removing all checks keeps schema revision identical (wire format unchanged)
    write_file(
        root,
        "src/server/Combat.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

local Combat = {}

Combat.swing = RoGrid.event(function(player: Player, target: Vector3)
    local _ = player
    local _ = target
end)

Combat.aim = RoGrid.unreliable(function(player: Player, dir: Vector3)
    local _ = player
    local _ = dir
end)

Combat.buy = RoGrid.request(function(player: Player, itemId: string): boolean
    local _ = player
    local _ = itemId
    return true
end)

Combat.ping = RoGrid.event(function(player: Player)
    local _ = player
end)

return Combat
"#,
    );
    write_file(
        root,
        "src/server/Admin.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

local Admin = {}

Admin.kick = RoGrid.event(function(player: Player, targetName: string)
    local _ = player
    local _ = targetName
end)

Admin.ban = RoGrid.request(function(player: Player, targetName: string): boolean
    local _ = player
    local _ = targetName
    return true
end)

return Admin
"#,
    );
    write_file(
        root,
        "src/server/Mod.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

local Mod = {}

Mod.mute = RoGrid.event(function(player: Player, targetName: string)
    local _ = player
    local _ = targetName
end)

return Mod
"#,
    );

    let res_without_checks = check_project(root).expect("project without checks should compile");
    assert_eq!(
        rev_with_checks, res_without_checks.ir.revision,
        "adding or removing server checks must not change wire schema revision"
    );
}

#[test]
fn rejects_invalid_endpoint_check_options_and_client_options() {
    let cases = [
        (
            "client event options",
            "src/client/Ui.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local function ok(): boolean return true end
local Ui = {}
Ui.ping = RoGrid.event(function(msg: string) local _ = msg end, { checks = { ok } })
return Ui
"#,
            codes::API_INVALID_OPTIONS,
        ),
        (
            "timeout on server request (moved to client invokeWithTimeout)",
            "src/server/Combat.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local Combat = {}
Combat.buy = RoGrid.request(function(player: Player): boolean local _ = player return true end, { timeout = 5 })
return Combat
"#,
            codes::API_INVALID_OPTIONS,
        ),
        (
            "maxInFlight on server request (removed)",
            "src/server/Combat.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local Combat = {}
Combat.buy = RoGrid.request(function(player: Player): boolean local _ = player return true end, { maxInFlight = 4 })
return Combat
"#,
            codes::API_INVALID_OPTIONS,
        ),
        (
            "timeout on server event",
            "src/server/Combat.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local Combat = {}
Combat.swing = RoGrid.event(function(player: Player) local _ = player end, { timeout = 5 })
return Combat
"#,
            codes::API_INVALID_OPTIONS,
        ),
        (
            "maxInFlight on server unreliable",
            "src/server/Combat.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local Combat = {}
Combat.aim = RoGrid.unreliable(function(player: Player) local _ = player end, { maxInFlight = 4 })
return Combat
"#,
            codes::API_INVALID_OPTIONS,
        ),
        (
            "unknown option key on server event",
            "src/server/Combat.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local Combat = {}
Combat.swing = RoGrid.event(function(player: Player) local _ = player end, { cooldown = 1 })
return Combat
"#,
            codes::API_INVALID_OPTIONS,
        ),
        (
            "empty checks list",
            "src/server/Combat.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local Combat = {}
Combat.swing = RoGrid.event(function(player: Player) local _ = player end, { checks = {} })
return Combat
"#,
            codes::API_INVALID_OPTIONS,
        ),
        (
            "named key inside checks list",
            "src/server/Combat.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local function isAlive(_p: Player): boolean return true end
local Combat = {}
Combat.swing = RoGrid.event(function(player: Player) local _ = player end, { checks = { alive = isAlive } })
return Combat
"#,
            codes::API_INVALID_OPTIONS,
        ),
        (
            "bare function literal for checks",
            "src/server/Combat.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local Combat = {}
Combat.swing = RoGrid.event(function(player: Player) local _ = player end, {
    checks = function(_p: Player): boolean return true end,
})
return Combat
"#,
            codes::API_INVALID_OPTIONS,
        ),
        (
            "primitive literal inside checks list",
            "src/server/Combat.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local Combat = {}
Combat.swing = RoGrid.event(function(player: Player) local _ = player end, { checks = { true } })
return Combat
"#,
            codes::API_INVALID_OPTIONS,
        ),
    ];

    for (label, rel_path, source, expected_code) in cases {
        let dir = TempDir::new().unwrap();
        write_file(
            dir.path(),
            "rogrid.toml",
            "[project]\nname = \"opt-test\"\n",
        );
        write_file(dir.path(), rel_path, source);

        let err = match check_project(dir.path()) {
            Err(diags) => diags,
            Ok(_) => panic!("case `{label}` should fail compilation"),
        };
        expect_error_code(&err, expected_code);
    }
}

#[test]
fn rejects_invalid_module_level_rogrid_checks_usage() {
    let cases = [
        (
            "RoGrid.checks in client realm",
            "src/client/Ui.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local function ok(): boolean return true end
RoGrid.checks({ ok })
local Ui = {}
Ui.ping = RoGrid.event(function() end)
return Ui
"#,
            codes::API_DISALLOWED_REALM,
        ),
        (
            "RoGrid.checks in shared realm",
            "src/shared/Common.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local function ok(): boolean return true end
RoGrid.checks({ ok })
return {}
"#,
            codes::API_DISALLOWED_REALM,
        ),
        (
            "duplicate RoGrid.checks in same server module",
            "src/server/Admin.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local function a(_p: Player): boolean return true end
local function b(_p: Player): boolean return true end
RoGrid.checks({ a })
RoGrid.checks({ b })
local Admin = {}
Admin.kick = RoGrid.event(function(player: Player) local _ = player end)
return Admin
"#,
            codes::API_MALFORMED_CALL,
        ),
        (
            "RoGrid.checks inside a function",
            "src/server/Admin.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local function a(_p: Player): boolean return true end
local function setup()
    RoGrid.checks({ a })
end
setup()
local Admin = {}
Admin.kick = RoGrid.event(function(player: Player) local _ = player end)
return Admin
"#,
            codes::API_MALFORMED_CALL,
        ),
        (
            "RoGrid.checks in module with zero endpoints (only state)",
            "src/server/Match.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local function a(_p: Player): boolean return true end
RoGrid.checks({ a })
local Match = {}
Match.round = RoGrid.state(function(): number return 1 end)
return Match
"#,
            codes::API_MALFORMED_CALL,
        ),
        (
            "RoGrid.checks with empty list",
            "src/server/Admin.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
RoGrid.checks({})
local Admin = {}
Admin.kick = RoGrid.event(function(player: Player) local _ = player end)
return Admin
"#,
            codes::API_INVALID_OPTIONS,
        ),
        (
            "indirect bracket-indexed RoGrid['checks']",
            "src/server/Admin.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local function a(_p: Player): boolean return true end
RoGrid["checks"]({ a })
local Admin = {}
Admin.kick = RoGrid.event(function(player: Player) local _ = player end)
return Admin
"#,
            codes::API_MALFORMED_CALL,
        ),
        (
            "detached RoGrid.checks reference",
            "src/server/Admin.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local c = RoGrid.checks
local _ = c
local Admin = {}
Admin.kick = RoGrid.event(function(player: Player) local _ = player end)
return Admin
"#,
            codes::API_MALFORMED_CALL,
        ),
        (
            "pcall(RoGrid.checks, ...)",
            "src/server/Admin.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local function a(_p: Player): boolean return true end
pcall(RoGrid.checks, { a })
local Admin = {}
Admin.kick = RoGrid.event(function(player: Player) local _ = player end)
return Admin
"#,
            codes::API_MALFORMED_CALL,
        ),
        (
            "re-aliasing RoGrid binding",
            "src/server/Admin.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local R = RoGrid
local _ = R
local Admin = {}
Admin.kick = RoGrid.event(function(player: Player) local _ = player end)
return Admin
"#,
            codes::API_MALFORMED_CALL,
        ),
        (
            "type-cast require(@rogrid) :: any",
            "src/server/Admin.luau",
            r#"--!strict
local RoGrid = require("@rogrid") :: any
local Admin = {}
Admin.kick = RoGrid.event(function(player: Player) local _ = player end)
return Admin
"#,
            codes::API_MALFORMED_CALL,
        ),
        (
            "duplicate require(@rogrid) bindings",
            "src/server/Admin.luau",
            r#"--!strict
local A = require("@rogrid")
local B = require("@rogrid")
local Admin = {}
Admin.a = A.event(function(player: Player) local _ = player end)
Admin.b = B.event(function(player: Player) local _ = player end)
return Admin
"#,
            codes::API_MALFORMED_CALL,
        ),
        (
            "inline require(@rogrid).event(...)",
            "src/server/Admin.luau",
            r#"--!strict
local Admin = {}
Admin.kick = require("@rogrid").event(function(player: Player) local _ = player end)
return Admin
"#,
            codes::API_MALFORMED_CALL,
        ),
    ];

    for (label, rel_path, source, expected_code) in cases {
        let dir = TempDir::new().unwrap();
        write_file(
            dir.path(),
            "rogrid.toml",
            "[project]\nname = \"mod-checks-test\"\n",
        );
        write_file(dir.path(), rel_path, source);

        let err = match check_project(dir.path()) {
            Err(diags) => diags,
            Ok(_) => panic!("case `{label}` should fail compilation"),
        };
        expect_error_code(&err, expected_code);
    }
}

#[test]
fn resolves_same_file_local_check_lists_handles_unpack_and_detects_dot_path_collisions() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    write_file(
        root,
        "rogrid.toml",
        "[project]\nname = \"hardening-test\"\n",
    );
    write_file(
        root,
        "src/server/Shop.v2.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

local function isAlive(_p: Player): boolean return true end
local function isAdmin(_p: Player): boolean return true end
local function cooldown(_sec: number): RoGrid.Check
    return function(_p: Player): boolean return true end
end
local function makeTwo(): (RoGrid.Check, RoGrid.Check)
    return isAlive, isAdmin
end
local function grow(list: { RoGrid.Check })
    table.insert(list, isAdmin)
end

local ADMIN = { isAlive, isAdmin }
local FROZEN = table.freeze({ cooldown(0.5), isAlive })
local MUTATED = { isAlive }
table.insert(MUTATED, isAdmin)
local ALIASED = { isAlive }
local ALIAS = ALIASED
table.insert(ALIAS, isAdmin)
local PAREN_MUTATED = { isAlive }
grow((PAREN_MUTATED))

RoGrid.checks(ADMIN)

local Shop = {}

Shop.buy = RoGrid.event(function(player: Player)
    local _ = player
end, { checks = FROZEN })

Shop.sell = RoGrid.event(function(player: Player)
    local _ = player
end, { checks = MUTATED })

Shop.aliased = RoGrid.event(function(player: Player)
    local _ = player
end, { checks = ALIASED })

Shop.parenMut = RoGrid.event(function(player: Player)
    local _ = player
end, { checks = PAREN_MUTATED })

Shop.trade = RoGrid.event(function(player: Player)
    local _ = player
end, { checks = { isAlive, table.unpack(ADMIN) } })

Shop.multiTail = RoGrid.event(function(player: Player)
    local _ = player
end, { checks = { isAlive, makeTwo() } })

Shop.swing = RoGrid.event(function(player: Player)
    local _ = player
end, { checks = { cooldown(0.25), isAlive } })

return Shop
"#,
    );

    let res = check_project(root)
        .expect("dotted non-colliding filename and local check lists should compile");
    assert_eq!(res.ir.modules.len(), 1);

    let boot =
        fs::read_to_string(root.join(".rogrid/out/ServerScriptService/RoGridBoot.server.luau"))
            .unwrap();
    // M2: immutable same-file local lists (plain and table.freeze with non-tail call) resolve count = 2
    assert!(boot.contains("moduleCheckCount = 2,"), "boot was:\n{boot}");
    assert!(boot.contains("[\"buy\"] = 2,"), "boot was:\n{boot}");
    // Mutated, aliased, and parenthesized-mutated local lists all fall back safely to `= true`
    assert!(boot.contains("[\"sell\"] = true,"), "boot was:\n{boot}");
    assert!(boot.contains("[\"aliased\"] = true,"), "boot was:\n{boot}");
    assert!(boot.contains("[\"parenMut\"] = true,"), "boot was:\n{boot}");
    // Any trailing function call falls back to `= true`, while non-tail call + trailing ref keeps count = 2
    assert!(boot.contains("[\"trade\"] = true,"), "boot was:\n{boot}");
    assert!(
        boot.contains("[\"multiTail\"] = true,"),
        "boot was:\n{boot}"
    );
    assert!(boot.contains("[\"swing\"] = 2,"), "boot was:\n{boot}");

    // L1: adding a colliding `src/server/Shop/v2.luau` fails with api/duplicate-name
    write_file(
        root,
        "src/server/Shop/v2.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local M = {}
M.ping = RoGrid.event(function(player: Player) local _ = player end)
return M
"#,
    );
    let err = match check_project(root) {
        Err(diags) => diags,
        Ok(_) => panic!("colliding Shop.v2.luau and Shop/v2.luau should fail compilation"),
    };
    expect_error_code(&err, codes::API_DUPLICATE_NAME);
}
