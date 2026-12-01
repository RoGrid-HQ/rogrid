use std::fs;
use std::path::Path;

use rogrid::check_project;
use rogrid::diagnostics::Diagnostic;
use rogrid::ir::{EndpointKind, Realm};
use rogrid::roblox_api;
use tempfile::TempDir;

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn create_minimal_project() -> TempDir {
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        r#"
[project]
name = "test-game"
"#,
    );
    write_file(
        dir.path(),
        "src/shared/Types.luau",
        r#"--!strict
export type Loadout = {
    read id: number,
    write tag: string?,
    items: { string },
    scores: { [string]: number },
    icon: Content?,
}
return {}
"#,
    );
    write_file(
        dir.path(),
        "src/server/Lobby.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Lobby = {}

Lobby.setReady = RoGrid.event(function(player: Player, ready: boolean)
    local _ = player
    local _ = ready
end)

Lobby.aim = RoGrid.unreliable(function(player: Player, dir: Vector3, key: Enum.KeyCode, data: buffer)
    local _ = player
    local _ = dir
    local _ = key
    local _ = data
end)

Lobby.getLoadout = RoGrid.request(function(player: Player, slot: number): Types.Loadout
    local _ = player
    return { id = slot, tag = nil, items = {}, scores = {}, icon = nil }
end, { timeout = 5 })

-- Private helper: must NEVER appear on @net/server/Lobby
function Lobby.resetAll() end

return Lobby
"#,
    );
    write_file(
        dir.path(),
        "src/client/ui/Notifications.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

local Notifications = {}

Notifications.show = RoGrid.event(function(message: string)
    print(message)
end)

return Notifications
"#,
    );
    write_file(
        dir.path(),
        "src/server/main.luau",
        r#"--!strict
local Lobby = require("@server/Lobby")
local Notifications = require("@net/client/ui/Notifications")
Lobby.resetAll()
local _ = Notifications
"#,
    );
    write_file(
        dir.path(),
        "src/client/main.luau",
        r#"--!strict
local Lobby = require("@net/server/Lobby")
local Notifications = require("@client/ui/Notifications")
Lobby.setReady.fire(true)
local _ = Notifications
"#,
    );
    dir
}

fn expect_error_code<'a>(diags: &'a [Diagnostic], code: &str) -> &'a Diagnostic {
    diags
        .iter()
        .find(|d| d.code == code)
        .unwrap_or_else(|| panic!("expected diagnostic `{code}`, got: {diags:#?}"))
}

#[test]
fn roblox_api_tables_populated() {
    assert!(roblox_api::is_class("Player"));
    assert!(roblox_api::is_class("BasePart"));
    assert!(roblox_api::is_subclass_of("Part", "BasePart"));
    assert!(roblox_api::is_subclass_of("Player", "Instance"));
    assert!(roblox_api::is_datatype("Vector3"));
    assert!(roblox_api::is_datatype("CFrame"));
    assert!(roblox_api::is_datatype("Content"));
    assert!(roblox_api::is_enum("KeyCode"));
    assert!(roblox_api::is_enum_item("KeyCode", "Space"));
}

#[test]
fn end_to_end_check_emits_expected_artifacts_and_preserves_lines() {
    let dir = create_minimal_project();
    let res = check_project(dir.path()).expect("project should pass check");

    assert_eq!(res.ir.project_name, "test-game");
    assert_eq!(res.ir.total_endpoints(), 4);

    // 1. Line-preserving compilation (exact line count match with src/)
    let src_lobby = fs::read_to_string(dir.path().join("src/server/Lobby.luau")).unwrap();
    let out_lobby = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ServerScriptService/Server/Lobby.luau"),
    )
    .unwrap();
    assert_eq!(src_lobby.lines().count(), out_lobby.lines().count());
    assert!(out_lobby.contains("require(\"@game/ReplicatedStorage/RoGrid\")"));
    assert!(out_lobby.contains("require(\"@game/ReplicatedStorage/Shared/Types\")"));

    // Client-to-client `@client/*` rewritten to relative path inside PlayerScripts/Client
    let out_client_main = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/StarterPlayer/StarterPlayerScripts/Client/main.luau"),
    )
    .unwrap();
    assert!(out_client_main.contains("require(\"@game/ReplicatedStorage/Net/Server/Lobby\")"));
    assert!(out_client_main.contains("require(\"./ui/Notifications\")"));
    // Entry main without top-level return gets trailing `return nil` without shifting earlier lines
    assert!(out_client_main.trim_end().ends_with("return nil"));

    // 2. Read-only `@net/server/Lobby` stub (and private `resetAll` NOT exposed)
    let lobby_stub =
        fs::read_to_string(dir.path().join(".rogrid/stubs/net/server/Lobby.luau")).unwrap();
    assert!(lobby_stub.contains("local Types = require(\"@shared/Types\")"));
    assert!(lobby_stub.contains("read setReady: {"));
    assert!(lobby_stub.contains("read fire: (ready: boolean) -> (),"));
    assert!(lobby_stub.contains("read invoke: (slot: number) -> Types.Loadout,"));
    assert!(!lobby_stub.contains("resetAll"));

    // 3. Read-only `@net/client/ui/Notifications` stub
    let notif_stub = fs::read_to_string(
        dir.path()
            .join(".rogrid/stubs/net/client/ui/Notifications.luau"),
    )
    .unwrap();
    assert!(notif_stub.contains("read fire: (player: Player, message: string) -> (),"));
    assert!(notif_stub.contains("read fireAll: (message: string) -> (),"));
    assert!(notif_stub.contains("read fireExcept: (excluded: Player, message: string) -> (),"));
    assert!(notif_stub.contains("read fireList: (players: { Player }, message: string) -> (),"));

    // 4. Schema.luau validators include buffer, Content, Enum, record, array, map, timeout
    let schema = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Schema.luau"),
    )
    .unwrap();
    assert!(schema.contains(&res.ir.revision));
    assert!(schema.contains("Validators.datatype(\"Vector3\")"));
    assert!(schema.contains("Validators.enum(\"KeyCode\")"));
    assert!(schema.contains("Validators.buffer"));
    assert!(schema.contains("Validators.datatype(\"Content\")"));
    assert!(schema.contains("timeout = 5"));

    // 5. Single root `.luaurc` (and NO nested `.luaurc`)
    let luaurc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join(".luaurc")).unwrap()).unwrap();
    assert_eq!(luaurc["aliases"]["server"], "src/server");
    assert_eq!(luaurc["aliases"]["net"], ".rogrid/stubs/net");
    assert!(!dir.path().join("src/.luaurc").exists());
    assert!(!dir.path().join("src/server/.luaurc").exists());

    // 6. Sourcemap points to `src/` and NEVER to `.rogrid/out/`
    let sourcemap_raw = fs::read_to_string(dir.path().join(".rogrid/sourcemap.json")).unwrap();
    assert!(sourcemap_raw.contains("src/server/Lobby.luau"));
    assert!(sourcemap_raw.contains("src/client/ui/Notifications.luau"));
    assert!(sourcemap_raw.contains("src/shared/Types.luau"));
    assert!(!sourcemap_raw.contains(".rogrid/out"));

    // 7. Embedded runtime exists
    assert!(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/init.luau")
            .exists()
    );
    assert!(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Validators.luau")
            .exists()
    );

    // 8. Check Server & Client auto-boot scripts
    let server_boot = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ServerScriptService/RoGridBoot.server.luau"),
    )
    .unwrap();
    assert!(server_boot.contains("RoGrid._internal.initServer(Schema)"));
    assert!(server_boot.contains("registerServerModule(\"Lobby\""));
    assert!(server_boot.contains("require(\"@game/ServerScriptService/Server/main\")"));

    // Verify IR fields
    let lobby_ir = res
        .ir
        .modules
        .iter()
        .find(|m| m.realm == Realm::Server && m.module_path == "Lobby")
        .unwrap();
    assert_eq!(lobby_ir.endpoints.len(), 3);
    assert_eq!(lobby_ir.endpoints[2].kind, EndpointKind::Request);
    assert_eq!(lobby_ir.endpoints[2].options.timeout, Some(5.0));
}

#[test]
fn rejects_cross_boundary_server_import_from_client_with_rg012() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/client/main.luau",
        r#"--!strict
local Lobby = require("@server/Lobby")
local _ = Lobby
"#,
    );

    let diags = check_project(dir.path()).err().expect("should fail RG012");
    let d = expect_error_code(&diags, "RG012");
    assert!(
        d.help
            .as_deref()
            .is_some_and(|h| h.contains("@net/server/Lobby")),
        "expected help suggesting @net/server/Lobby, got: {:?}",
        d.help
    );
}

#[test]
fn rejects_cross_boundary_client_import_from_server_with_rg012() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/server/main.luau",
        r#"--!strict
local Notifications = require("@client/ui/Notifications")
local _ = Notifications
"#,
    );

    let diags = check_project(dir.path()).err().expect("should fail RG012");
    let d = expect_error_code(&diags, "RG012");
    assert!(
        d.help
            .as_deref()
            .is_some_and(|h| h.contains("@net/client/ui/Notifications"))
    );
}

#[test]
fn rejects_case_sensitivity_mismatch_on_windows_with_rg013() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/client/main.luau",
        r#"--!strict
local Types = require("@shared/types")
local _ = Types
"#,
    );

    let diags = check_project(dir.path()).err().expect("should fail RG013");
    // On case-insensitive FS (Windows/macOS) this triggers RG013; on case-sensitive Linux it triggers RG011.
    assert!(
        diags.iter().any(|d| d.code == "RG013" || d.code == "RG011"),
        "expected RG013 (or RG011 on case-sensitive FS), got: {diags:#?}"
    );
    #[cfg(windows)]
    expect_error_code(&diags, "RG013");
}

#[test]
fn rejects_client_request_with_rg014() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/client/ui/Notifications.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Notifications = {}
Notifications.ask = RoGrid.request(function(prompt: string): boolean
    return prompt ~= ""
end)
return Notifications
"#,
    );

    let diags = check_project(dir.path()).err().expect("should fail RG014");
    expect_error_code(&diags, "RG014");
}

#[test]
fn rejects_shared_endpoint_with_rg015() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/shared/Bad.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Bad = {}
Bad.ping = RoGrid.event(function(x: number) end)
return Bad
"#,
    );

    let diags = check_project(dir.path()).err().expect("should fail RG015");
    expect_error_code(&diags, "RG015");
}

#[test]
fn rejects_dynamic_or_unparseable_rogrid_calls_with_rg016() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/server/Dynamic.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Dynamic = {}

local function handler(player: Player, x: number)
    local _ = player
    local _ = x
end

Dynamic.bad = RoGrid.event(handler)

return Dynamic
"#,
    );

    let diags = check_project(dir.path()).err().expect("should fail RG016");
    expect_error_code(&diags, "RG016");
}

#[test]
fn rejects_nested_rogrid_call_inside_if_with_rg016() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/server/Nested.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Nested = {}

if true then
    Nested.sneaky = RoGrid.event(function(player: Player) end)
end

return Nested
"#,
    );

    let diags = check_project(dir.path()).err().expect("should fail RG016");
    expect_error_code(&diags, "RG016");
}

#[test]
fn rejects_missing_player_param_on_server_with_rg019() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/server/Lobby.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Lobby = {}
Lobby.setReady = RoGrid.event(function(ready: boolean) end)
return Lobby
"#,
    );

    let diags = check_project(dir.path()).err().expect("should fail RG019");
    expect_error_code(&diags, "RG019");
}

#[test]
fn rejects_missing_annotation_and_any_and_generics_with_rg020() {
    // Missing parameter annotation
    let dir1 = create_minimal_project();
    write_file(
        dir1.path(),
        "src/server/Lobby.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Lobby = {}
Lobby.setReady = RoGrid.event(function(player: Player, ready) end)
return Lobby
"#,
    );
    let d1 = check_project(dir1.path()).err().unwrap();
    expect_error_code(&d1, "RG020");

    // `any` type
    let dir2 = create_minimal_project();
    write_file(
        dir2.path(),
        "src/server/Lobby.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Lobby = {}
Lobby.setReady = RoGrid.event(function(player: Player, data: any) end)
return Lobby
"#,
    );
    let d2 = check_project(dir2.path()).err().unwrap();
    expect_error_code(&d2, "RG020");

    // Generic type
    let dir3 = create_minimal_project();
    write_file(
        dir3.path(),
        "src/server/Lobby.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
type Box<T> = { value: T }
local Lobby = {}
Lobby.send = RoGrid.event(function(player: Player, b: Box<number>) end)
return Lobby
"#,
    );
    let d3 = check_project(dir3.path()).err().unwrap();
    expect_error_code(&d3, "RG020");
}

#[test]
fn schema_revision_changes_when_endpoint_signature_changes() {
    let dir = create_minimal_project();
    let rev1 = check_project(dir.path()).unwrap().ir.revision;
    let rev1_again = check_project(dir.path()).unwrap().ir.revision;
    assert_eq!(rev1, rev1_again);

    write_file(
        dir.path(),
        "src/client/ui/Notifications.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Notifications = {}
Notifications.show = RoGrid.event(function(message: string, duration: number)
    print(message, duration)
end)
return Notifications
"#,
    );
    let rev2 = check_project(dir.path()).unwrap().ir.revision;
    assert_ne!(rev1, rev2);
}

#[test]
fn merges_optional_tree_override_from_rogrid_toml() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "rogrid.toml",
        r#"
[project]
name = "custom-tree-game"

[tree.ReplicatedFirst]
"$className" = "ReplicatedFirst"
"#,
    );

    check_project(dir.path()).expect("should compile");
    let proj_json: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join(".rogrid/default.project.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        proj_json["tree"]["ReplicatedFirst"]["$className"],
        "ReplicatedFirst"
    );
}

#[test]
fn rejects_net_import_targeting_module_with_zero_endpoints_with_rg014() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/server/PrivateHelper.luau",
        r#"--!strict
local PrivateHelper = {}
function PrivateHelper.secret()
    return 42
end
return PrivateHelper
"#,
    );
    write_file(
        dir.path(),
        "src/client/main.luau",
        r#"--!strict
local Helper = require("@net/server/PrivateHelper")
local _ = Helper
"#,
    );

    let diags = check_project(dir.path()).err().expect("should fail RG014");
    let d = expect_error_code(&diags, "RG014");
    assert!(
        d.message.contains("PrivateHelper") && d.message.contains("no RoGrid endpoints"),
        "unexpected diagnostic message: {}",
        d.message
    );
}

#[test]
fn inlines_module_local_types_cleanly_in_generated_net_stubs() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/server/Lobby.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

type LocalPayload = {
    read count: number,
    label: string?,
}

export type LocalStatus = {
    ok: boolean,
    mode: "fast" | "safe",
}

local Lobby = {}

Lobby.submit = RoGrid.event(function(player: Player, payload: LocalPayload)
    local _ = player
    local _ = payload
end)

Lobby.checkStatus = RoGrid.request(function(player: Player, loadout: Types.Loadout): LocalStatus
    local _ = player
    local _ = loadout
    return { ok = true, mode = "fast" }
end, { timeout = 3 })

return Lobby
"#,
    );
    write_file(
        dir.path(),
        "src/client/main.luau",
        r#"--!strict
local Lobby = require("@net/server/Lobby")
local _ = Lobby
"#,
    );

    check_project(dir.path()).expect("module-local types should compile cleanly");

    let stub = fs::read_to_string(dir.path().join(".rogrid/stubs/net/server/Lobby.luau")).unwrap();
    // Module-local types must be expanded inline so there are NO dangling type names in the stub
    assert!(
        !stub.contains("LocalPayload"),
        "dangling LocalPayload in stub:\n{stub}"
    );
    assert!(
        !stub.contains("LocalStatus"),
        "dangling LocalStatus in stub:\n{stub}"
    );
    assert!(
        stub.contains("read count: number"),
        "expected expanded record field in stub:\n{stub}"
    );
    assert!(
        stub.contains("label: string?"),
        "expected expanded optional field in stub:\n{stub}"
    );
    assert!(
        stub.contains("\"fast\" | \"safe\""),
        "expected expanded union in stub:\n{stub}"
    );
    // Meanwhile `@shared/Types` named reference stays ergonomic
    assert!(stub.contains("local Types = require(\"@shared/Types\")"));
    assert!(stub.contains("loadout: Types.Loadout"));
}

#[test]
fn removes_stale_legacy_project_json_on_emit() {
    let dir = create_minimal_project();
    write_file(dir.path(), ".rogrid/project.json", "{ \"stale\": true }");
    assert!(dir.path().join(".rogrid/project.json").exists());

    check_project(dir.path()).expect("should compile");
    assert!(!dir.path().join(".rogrid/project.json").exists());
    assert!(dir.path().join(".rogrid/default.project.json").exists());
}
