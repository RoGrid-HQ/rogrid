use std::fs;

use rogrid::check_project;
use rogrid::diagnostics::codes;
use rogrid::ir::{EndpointKind, Realm};
use tempfile::TempDir;

mod common;
use common::{expect_error_code, write_file};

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
end)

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
            .join(".rogrid/out/ServerScriptService/RoGrid/Server/Lobby.luau"),
    )
    .unwrap();
    assert_eq!(src_lobby.lines().count(), out_lobby.lines().count());
    assert!(out_lobby.contains("require(\"@game/ReplicatedStorage/RoGrid/Runtime\")"));
    assert!(out_lobby.contains("require(\"@game/ReplicatedStorage/RoGrid/Shared/Types\")"));

    // Client-to-client `@client/*` rewritten to relative path inside PlayerScripts/Client
    let out_client_main = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/StarterPlayer/StarterPlayerScripts/RoGrid/Client/main.luau"),
    )
    .unwrap();
    assert!(
        out_client_main.contains("require(\"@game/ReplicatedStorage/RoGrid/Net/Server/Lobby\")")
    );
    assert!(out_client_main.contains("require(\"./ui/Notifications\")"));
    // Entry main without top-level return gets trailing `return nil` without shifting earlier lines
    assert!(out_client_main.trim_end().ends_with("return nil"));

    // 2. Typed `@net/server/Lobby` stub (and private `resetAll` NOT exposed)
    let lobby_stub =
        fs::read_to_string(dir.path().join(".rogrid/stubs/net/server/Lobby.luau")).unwrap();
    assert!(lobby_stub.contains("local Types = require(\"@shared/Types\")"));
    assert!(lobby_stub.contains("setReady: {"));
    assert!(lobby_stub.contains("fire: (ready: boolean) -> (),"));
    assert!(lobby_stub.contains("invoke: (slot: number) -> Types.Loadout,"));
    assert!(
        lobby_stub.contains("invokeWithTimeout: (timeout: number, slot: number) -> Types.Loadout,")
    );
    assert!(!lobby_stub.contains("resetAll"));
    assert!(!lobby_stub.contains("read "));

    // 3. Typed `@net/client/ui/Notifications` stub
    let notif_stub = fs::read_to_string(
        dir.path()
            .join(".rogrid/stubs/net/client/ui/Notifications.luau"),
    )
    .unwrap();
    assert!(notif_stub.contains("fire: (player: Player, message: string) -> (),"));
    assert!(notif_stub.contains("fireAll: (message: string) -> (),"));
    assert!(notif_stub.contains("fireExcept: (excluded: Player, message: string) -> (),"));
    assert!(notif_stub.contains("fireList: (players: { Player }, message: string) -> (),"));
    assert!(!notif_stub.contains("read "));

    // 4. Schema.luau emits standard validators for simple endpoints and buffer codecs for complex/request endpoints
    let schema = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(schema.contains(&res.ir.revision));
    assert!(schema.contains("Validators.boolean"));
    assert!(schema.contains("Validators.string"));
    assert!(schema.contains("_vec3New"));
    assert!(schema.contains("Codec.writeEnum"));
    assert!(schema.contains("Codec.writeBuffer"));
    assert!(schema.contains("Validators.datatype(\"Content\")"));
    assert!(!schema.contains("maxInFlight"));
    assert!(!schema.contains("defaultTimeout"));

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
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/init.luau")
            .exists()
    );
    assert!(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Validators.luau")
            .exists()
    );

    // 8. Check Server & Client auto-boot scripts
    let server_boot = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ServerScriptService/RoGrid/RoGridBoot.server.luau"),
    )
    .unwrap();
    assert!(server_boot.contains("RoGrid._internal.initServer(Schema)"));
    assert!(server_boot.contains("registerServerModule(\"Lobby\""));
    assert!(server_boot.contains("require(\"@game/ServerScriptService/RoGrid/Server/main\")"));

    // Without a place file or extra_tags, WorldTag defaults to `string`
    let rogrid_stub =
        fs::read_to_string(dir.path().join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    assert!(rogrid_stub.contains("export type WorldTag = string"));

    // Verify IR fields
    let lobby_ir = res
        .ir
        .modules
        .iter()
        .find(|m| m.realm == Realm::Server && m.module_path == "Lobby")
        .unwrap();
    assert_eq!(lobby_ir.endpoints.len(), 3);
    assert_eq!(lobby_ir.endpoints[2].kind, EndpointKind::Request);
}

#[test]
fn rejects_cross_boundary_imports() {
    // Client importing @server/*
    let client_dir = create_minimal_project();
    write_file(
        client_dir.path(),
        "src/client/main.luau",
        r#"--!strict
local Lobby = require("@server/Lobby")
local _ = Lobby
"#,
    );
    let diags = check_project(client_dir.path())
        .err()
        .expect("client importing @server should fail import/cross-realm");
    let d = expect_error_code(&diags, codes::IMPORT_CROSS_REALM);
    assert!(
        d.help
            .as_deref()
            .is_some_and(|h| h.contains("@net/server/Lobby")),
        "expected help suggesting @net/server/Lobby, got: {:?}",
        d.help
    );

    // Server importing @client/*
    let server_dir = create_minimal_project();
    write_file(
        server_dir.path(),
        "src/server/main.luau",
        r#"--!strict
local Notifications = require("@client/ui/Notifications")
local _ = Notifications
"#,
    );
    let diags = check_project(server_dir.path())
        .err()
        .expect("server importing @client should fail import/cross-realm");
    let d = expect_error_code(&diags, codes::IMPORT_CROSS_REALM);
    assert!(
        d.help
            .as_deref()
            .is_some_and(|h| h.contains("@net/client/ui/Notifications"))
    );
}

#[test]
fn rejects_case_sensitivity_mismatch_on_windows() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "src/client/main.luau",
        r#"--!strict
local Types = require("@shared/types")
local _ = Types
"#,
    );

    let diags = check_project(dir.path())
        .err()
        .expect("should fail import/case-mismatch");
    // On case-insensitive FS (Windows/macOS) this triggers import/case-mismatch; on case-sensitive Linux it triggers import/not-found.
    assert!(
        diags
            .iter()
            .any(|d| d.code == codes::IMPORT_CASE_MISMATCH || d.code == codes::IMPORT_NOT_FOUND),
        "expected import/case-mismatch (or import/not-found on case-sensitive FS), got: {diags:#?}"
    );
    #[cfg(windows)]
    expect_error_code(&diags, codes::IMPORT_CASE_MISMATCH);
}

#[test]
fn rejects_disallowed_realm_endpoints() {
    // 1. Client RoGrid.request -> api/disallowed-realm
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
    let diags = check_project(dir.path())
        .err()
        .expect("should fail api/disallowed-realm");
    expect_error_code(&diags, codes::API_DISALLOWED_REALM);

    // 2. Shared RoGrid.event -> api/disallowed-realm
    let dir2 = create_minimal_project();
    write_file(
        dir2.path(),
        "src/shared/Bad.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Bad = {}
Bad.ping = RoGrid.event(function(x: number) end)
return Bad
"#,
    );
    let diags2 = check_project(dir2.path())
        .err()
        .expect("should fail api/disallowed-realm");
    expect_error_code(&diags2, codes::API_DISALLOWED_REALM);
}

#[test]
fn rejects_dynamic_and_nested_rogrid_calls() {
    // Non-inline function reference
    let dir1 = create_minimal_project();
    write_file(
        dir1.path(),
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
    let diags1 = check_project(dir1.path())
        .err()
        .expect("should fail api/malformed-call");
    expect_error_code(&diags1, codes::API_MALFORMED_CALL);

    // Conditional/nested declaration inside `if`
    let dir2 = create_minimal_project();
    write_file(
        dir2.path(),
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
    let diags2 = check_project(dir2.path())
        .err()
        .expect("should fail api/malformed-call");
    expect_error_code(&diags2, codes::API_MALFORMED_CALL);
}

#[test]
fn rejects_missing_player_param_on_server() {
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

    let diags = check_project(dir.path())
        .err()
        .expect("should fail api/missing-player");
    expect_error_code(&diags, codes::API_MISSING_PLAYER);
}

#[test]
fn rejects_missing_annotation_any_and_generic_packs() {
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
    expect_error_code(&d1, codes::TYPE_UNSUPPORTED);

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
    expect_error_code(&d2, codes::TYPE_UNSUPPORTED);

    // Generic pack (`T...`) remains unsupported
    let dir3 = create_minimal_project();
    write_file(
        dir3.path(),
        "src/server/Lobby.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
type Packed<T...> = { value: number }
local Lobby = {}
Lobby.send = RoGrid.event(function(player: Player, b: Packed<number>) end)
return Lobby
"#,
    );
    let d3 = check_project(dir3.path()).err().unwrap();
    expect_error_code(&d3, codes::TYPE_UNSUPPORTED);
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
fn rebases_tree_paths_for_rogrid_dir_validates_existence_and_preserves_optional() {
    let dir = create_minimal_project();
    write_file(
        dir.path(),
        "assets/world/TestPart.model.json",
        r#"{ "ClassName": "Part", "Properties": { "Anchored": true } }"#,
    );
    write_file(
        dir.path(),
        "rogrid.toml",
        r#"
[project]
name = "tree-paths-game"

[tree.Workspace]
"$className" = "Workspace"

[tree.Workspace.World]
"$path" = "./assets/world"

[tree.ServerStorage.OptionalData]
"$path" = { optional = "assets/optional" }
"#,
    );

    check_project(dir.path()).expect("existing non-optional + missing optional should compile");
    let proj_json: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join(".rogrid/default.project.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        proj_json["tree"]["Workspace"]["World"]["$path"],
        "../assets/world"
    );
    assert_eq!(
        proj_json["tree"]["ServerStorage"]["OptionalData"]["$path"]["optional"],
        "../assets/optional"
    );

    // Missing non-optional `$path` must fail early in `rogrid check` with `config/invalid`
    write_file(
        dir.path(),
        "rogrid.toml",
        r#"
[project]
name = "tree-paths-game"

[tree.Workspace.Missing]
"$path" = "assets/does-not-exist"
"#,
    );
    let diags = check_project(dir.path())
        .err()
        .expect("missing non-optional $path must fail rogrid check");
    let d = expect_error_code(&diags, codes::CONFIG_INVALID);
    assert!(
        d.message.contains("does not exist on disk"),
        "unexpected message: {}",
        d.message
    );
    assert!(
        d.help.as_deref().unwrap_or("").contains("optional"),
        "help should mention optional syntax: {:?}",
        d.help
    );

    // Backslash traversal (`x\..\..\outside`) must be rejected on Unix as well as Windows
    // in both string and `{ optional = ... }` forms so validation and emission agree.
    fs::create_dir_all(dir.path().join("x")).unwrap();
    for tree_entry in [
        r#""$path" = 'x\..\..\outside'"#,
        r#""$path" = { optional = 'x\..\..\outside' }"#,
    ] {
        write_file(
            dir.path(),
            "rogrid.toml",
            &format!(
                "[project]\nname = \"tree-paths-game\"\n\n[tree.Workspace.Escape]\n{tree_entry}\n"
            ),
        );
        let diags = check_project(dir.path())
            .err()
            .unwrap_or_else(|| panic!("backslash traversal must be rejected: {tree_entry}"));
        expect_error_code(&diags, codes::CONFIG_INVALID);
    }
}

#[test]
fn rejects_net_import_targeting_module_with_zero_endpoints() {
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

    let diags = check_project(dir.path())
        .err()
        .expect("should fail import/invalid-net-target");
    let d = expect_error_code(&diags, codes::IMPORT_INVALID_NET_TARGET);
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
end)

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
fn init_module_relative_requires_resolve_from_parent_and_datatypes_align() {
    // M1: Inside `foo/init.luau`, `./Sibling` resolves `src/server/Sibling.luau` (not `foo/Sibling`)
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"init-rel\"\n",
    );
    write_file(dir.path(), "src/server/Sibling.luau", "return {}\n");
    write_file(dir.path(), "src/server/foo/Helper.luau", "return {}\n");
    write_file(
        dir.path(),
        "src/server/foo/init.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Sibling = require("./Sibling")
local _ = Sibling
local Foo = {}
Foo.kp = RoGrid.event(function(
    player: Player,
    a: NumberSequenceKeypoint,
    b: ColorSequenceKeypoint,
    c: Vector2int16
)
    local _ = player
    local _ = a
    local _ = b
    local _ = c
end)
return Foo
"#,
    );
    check_project(dir.path()).expect(
        "init.luau sibling relative require and keypoint/Vector2int16 datatypes should pass",
    );

    // `./Helper` inside `foo/init.luau` must fail with `import/not-found` and hint `@self/Helper`
    write_file(
        dir.path(),
        "src/server/foo/init.luau",
        "local H = require(\"./Helper\")\nreturn H\n",
    );
    let err = check_project(dir.path()).err().unwrap();
    let d = expect_error_code(&err, codes::IMPORT_NOT_FOUND);
    assert!(
        d.help
            .as_deref()
            .is_some_and(|h| h.contains("@self/Helper")),
        "expected @self/Helper hint, got: {d:#?}"
    );

    // L4: unreplicable datatypes return `type/unsupported`, non-datatypes return `type/unresolved`
    for unrep in ["PathWaypoint", "Random", "PluginDrag", "RaycastResult"] {
        let d_unrep = TempDir::new().unwrap();
        write_file(d_unrep.path(), "rogrid.toml", "[project]\nname = \"dt\"\n");
        write_file(
            d_unrep.path(),
            "src/server/Bad.luau",
            &format!(
                "--!strict\nlocal RoGrid = require(\"@rogrid\")\nlocal B = {{}}\nB.f = RoGrid.event(function(player: Player, x: {unrep}) local _ = player local _ = x end)\nreturn B\n"
            ),
        );
        let err = check_project(d_unrep.path()).err().unwrap();
        expect_error_code(&err, codes::TYPE_UNSUPPORTED);
    }
    for pseudo in ["User", "ContentId", "QDir", "Instances"] {
        let d_pseudo = TempDir::new().unwrap();
        write_file(d_pseudo.path(), "rogrid.toml", "[project]\nname = \"dt\"\n");
        write_file(
            d_pseudo.path(),
            "src/server/Bad.luau",
            &format!(
                "--!strict\nlocal RoGrid = require(\"@rogrid\")\nlocal B = {{}}\nB.f = RoGrid.event(function(player: Player, x: {pseudo}) local _ = player local _ = x end)\nreturn B\n"
            ),
        );
        let err = check_project(d_pseudo.path()).err().unwrap();
        expect_error_code(&err, codes::TYPE_UNRESOLVED);
    }
}

#[test]
fn rejects_cyclic_type_aliases_malformed_config_and_supports_custom_paths() {
    // 1. Recursive / cyclic type alias fails cleanly with a diagnostic (no stack overflow)
    let cyc = create_minimal_project();
    write_file(
        cyc.path(),
        "src/server/Cyc.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
type Node = { next: Node? }
local Cyc = {}
Cyc.send = RoGrid.event(function(player: Player, n: Node)
    local _ = player
    local _ = n
end)
return Cyc
"#,
    );
    let cyc_err = check_project(cyc.path())
        .err()
        .expect("cyclic type alias must fail cleanly");
    expect_error_code(&cyc_err, codes::TYPE_UNSUPPORTED);

    // 2. Malformed TOML and invalid enum values fail cleanly with config/invalid
    for bad_toml in [
        "[project\nname = \"broken\"\n",
        "sync = \"invalid_backend\"\n[project]\nname = \"bad\"\n",
        "package_manager = \"npm\"\n[project]\nname = \"bad\"\n",
    ] {
        let d = TempDir::new().unwrap();
        write_file(d.path(), "rogrid.toml", bad_toml);
        let err = rogrid::config::RoGridConfig::load_from_dir(d.path())
            .expect_err("invalid rogrid.toml must fail");
        assert_eq!(err.code, codes::CONFIG_INVALID);
    }

    // 3. Custom [paths] work end-to-end through compile + Studio log mapping
    let custom = TempDir::new().unwrap();
    write_file(
        custom.path(),
        "rogrid.toml",
        r#"[project]
name = "custom-paths"

[paths]
server = "app/srv"
client = "app/cli"
shared = "app/sh"
"#,
    );
    write_file(
        custom.path(),
        "app/sh/Defs.luau",
        "--!strict\nexport type Id = string\nreturn {}\n",
    );
    write_file(
        custom.path(),
        "app/srv/Shop.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Defs = require("@shared/Defs")
local Shop = {}
Shop.buy = RoGrid.event(function(player: Player, id: Defs.Id)
    local _ = player
    local _ = id
end)
return Shop
"#,
    );
    write_file(
        custom.path(),
        "app/cli/main.luau",
        "--!strict\nlocal _Shop = require(\"@net/server/Shop\")\n",
    );

    let res = check_project(custom.path()).expect("custom [paths] project should compile");
    let mapped = rogrid::companion::map_studio_log_message(
        "ServerScriptService.RoGrid.Server.Shop:5 error",
        &res.config,
        Some(&res.ir),
        Some(custom.path()),
    );
    assert_eq!(mapped, "app/srv/Shop.luau:5 error");
}

#[test]
fn supports_record_intersections_and_generic_aliases() {
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        r#"[project]
name = "intersections-generics"
"#,
    );
    write_file(
        dir.path(),
        "src/shared/Base.luau",
        r#"--!strict
export type Result<T, E = string> = { ok: true, data: T } | { ok: false, reason: E }
export type Page<T> = { items: { T }, nextCursor: string? }
export type WithMeta<T> = T & { serverTime: number }
return {}
"#,
    );
    write_file(
        dir.path(),
        "src/shared/Types.luau",
        r#"--!strict
local Base = require("@shared/Base")

export type BaseItem = {
    id: number,
    name: string,
    stats: { hp: number },
}

export type Weapon = BaseItem & {
    damage: number,
    stats: { mp: number },
}

export type ShopResult<T> = Base.Result<T>
export type Box<T = number> = { value: T }
return {}
"#,
    );
    write_file(
        dir.path(),
        "src/server/Shop.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Base = require("@shared/Base")
local Types = require("@shared/Types")

type LocalTag = { label: string }
type LocalPair<K, V> = { key: K, val: V }
type LocalNested = Types.Box<Types.Box<string>>
type DefaultProfile = Types.BaseItem & { coins: number }

local Shop = {}

Shop.profile = RoGrid.savedState({
    id = 1,
    name = "Starter",
    stats = { hp = 100 },
    coins = 0,
} :: DefaultProfile)

Shop.buy = RoGrid.request(function(
    player: Player,
    weapon: Types.Weapon,
    inlineItem: Types.BaseItem & { bonus: number }
): Types.ShopResult<Base.Page<Base.WithMeta<Types.Weapon>>>
    local _ = player
    local _2 = inlineItem
    return {
        ok = true,
        data = {
            items = {
                {
                    id = weapon.id,
                    name = weapon.name,
                    stats = { hp = weapon.stats.hp, mp = weapon.stats.mp },
                    damage = weapon.damage,
                    serverTime = 1,
                },
            },
            nextCursor = nil,
        },
    }
end)

Shop.withLocal = RoGrid.request(function(
    player: Player,
    pair: LocalPair<string, number>,
    nested: LocalNested,
    defaultBox: Types.Box,
    customErr: Base.Result<LocalTag, number>,
    localInter: LocalTag & { weight: number }
): Base.Result<LocalTag>
    local _ = { player, pair, nested, defaultBox, customErr, localInter }
    return { ok = true, data = { label = "ok" } }
end)

return Shop
"#,
    );
    write_file(
        dir.path(),
        "src/client/main.luau",
        r#"--!strict
local _Shop = require("@net/server/Shop")
"#,
    );

    let res = check_project(dir.path()).expect("intersections and generics should compile");
    let shop = res
        .ir
        .modules
        .iter()
        .find(|m| m.module_path == "Shop")
        .expect("Shop module");

    // Verify merged Weapon record (including recursive nested stats merge)
    let buy = shop
        .endpoints
        .iter()
        .find(|e| e.name == "buy")
        .expect("buy endpoint");
    assert_eq!(
        buy.params[0].ty.to_luau_type(),
        "{ id: number, name: string, stats: { hp: number, mp: number }, damage: number }"
    );
    assert_eq!(
        buy.params[1].ty.to_luau_type(),
        "{ id: number, name: string, stats: { hp: number }, bonus: number }"
    );
    let ret_luau = buy.return_type.as_ref().unwrap().to_luau_type();
    assert!(
        ret_luau.contains("serverTime: number") && ret_luau.contains("nextCursor: string?"),
        "expected instantiated ShopResult<Page<WithMeta<Weapon>>>, got:\n{ret_luau}"
    );

    // Verify local generics, nested Box<Box<string>>, default type arg Types.Box, and custom E
    let with_local = shop
        .endpoints
        .iter()
        .find(|e| e.name == "withLocal")
        .expect("withLocal endpoint");
    assert_eq!(
        with_local.params[0].ty.to_luau_type(),
        "{ key: string, val: number }"
    );
    assert_eq!(
        with_local.params[1].ty.to_luau_type(),
        "{ value: { value: string } }"
    );
    assert_eq!(with_local.params[2].ty.to_luau_type(), "{ value: number }");
    assert_eq!(
        with_local.params[3].ty.to_luau_type(),
        "{ ok: true, data: { label: string } } | { ok: false, reason: number }"
    );
    assert_eq!(
        with_local.params[4].ty.to_luau_type(),
        "{ label: string, weight: number }"
    );

    // Verify generated @net/server/Shop.luau stub preserves shared generic/intersection spellings
    // and expands local aliases so no dangling local type names leak into stubs.
    let stub = fs::read_to_string(dir.path().join(".rogrid/stubs/net/server/Shop.luau")).unwrap();
    assert!(
        stub.contains("local Base = require(\"@shared/Base\")")
            && stub.contains("local Types = require(\"@shared/Types\")"),
        "stub must import shared type modules:\n{stub}"
    );
    assert!(
        stub.contains("weapon: Types.Weapon, inlineItem: Types.BaseItem & { bonus: number }"),
        "stub must preserve shared intersection spelling:\n{stub}"
    );
    assert!(
        stub.contains("-> Types.ShopResult<Base.Page<Base.WithMeta<Types.Weapon>>>"),
        "stub must preserve shared generic spelling:\n{stub}"
    );
    assert!(
        !stub.contains("LocalTag") && !stub.contains("LocalPair") && !stub.contains("LocalNested"),
        "stub must expand local aliases instead of leaking them:\n{stub}"
    );
    assert!(
        full_moon::parse(&stub).is_ok(),
        "generated Shop stub must parse as valid Luau:\n{stub}"
    );

    // Verify generated Schema.luau parses cleanly
    let schema = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(
        full_moon::parse(&schema).is_ok(),
        "generated Schema.luau must parse as valid Luau"
    );

    // Verify savedState resolved the intersected record cleanly
    let profile_state = shop
        .states
        .iter()
        .find(|s| s.name == "profile")
        .expect("profile state");
    assert_eq!(
        profile_state.value_type.to_luau_type(),
        "{ id: number, name: string, stats: { hp: number }, coins: number }"
    );
}

#[test]
fn rejects_invalid_intersections_and_generics() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "non-record primitive intersection",
            r#"--!strict
local RoGrid = require("@rogrid")
local M = {}
M.f = RoGrid.event(function(player: Player, x: number & string) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "non-record map intersection",
            r#"--!strict
local RoGrid = require("@rogrid")
local M = {}
M.f = RoGrid.event(function(player: Player, x: { [string]: number } & { a: number }) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "conflicting field type in intersection",
            r#"--!strict
local RoGrid = require("@rogrid")
type A = { id: number }
type B = { id: string }
local M = {}
M.f = RoGrid.event(function(player: Player, x: A & B) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "conflicting nested record field in intersection",
            r#"--!strict
local RoGrid = require("@rogrid")
type A = { stats: { hp: number } }
type B = { stats: { hp: string } }
local M = {}
M.f = RoGrid.event(function(player: Player, x: A & B) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "recursive generic alias",
            r#"--!strict
local RoGrid = require("@rogrid")
type Node<T> = { value: T, next: Node<T>? }
local M = {}
M.f = RoGrid.event(function(player: Player, n: Node<number>) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "polymorphic recursive generic alias",
            r#"--!strict
local RoGrid = require("@rogrid")
type Bad<T> = Bad<{ T }>
local M = {}
M.f = RoGrid.event(function(player: Player, n: Bad<number>) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "generic missing required type argument",
            r#"--!strict
local RoGrid = require("@rogrid")
type Box<T> = { value: T }
local M = {}
M.f = RoGrid.event(function(player: Player, b: Box) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "generic too many type arguments",
            r#"--!strict
local RoGrid = require("@rogrid")
type Box<T> = { value: T }
local M = {}
M.f = RoGrid.event(function(player: Player, b: Box<number, string>) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "type arguments on non-generic alias",
            r#"--!strict
local RoGrid = require("@rogrid")
type Plain = { id: number }
local M = {}
M.f = RoGrid.event(function(player: Player, b: Plain<number>) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "type arguments on primitive",
            r#"--!strict
local RoGrid = require("@rogrid")
local M = {}
M.f = RoGrid.event(function(player: Player, b: number<string>) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "disallowed any passed as generic argument",
            r#"--!strict
local RoGrid = require("@rogrid")
type Box<T> = { value: T }
local M = {}
M.f = RoGrid.event(function(player: Player, b: Box<any>) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "generic intersection with non-record arg",
            r#"--!strict
local RoGrid = require("@rogrid")
type WithTs<T> = T & { ts: number }
local M = {}
M.f = RoGrid.event(function(player: Player, b: WithTs<number>) end)
return M
"#,
            codes::TYPE_UNSUPPORTED,
        ),
        (
            "unknown generic alias",
            r#"--!strict
local RoGrid = require("@rogrid")
local M = {}
M.f = RoGrid.event(function(player: Player, b: Missing<number>) end)
return M
"#,
            codes::TYPE_UNRESOLVED,
        ),
    ];

    for (label, server_src, expected_code) in cases {
        let dir = create_minimal_project();
        write_file(dir.path(), "src/server/M.luau", server_src);
        let diags = check_project(dir.path())
            .err()
            .unwrap_or_else(|| panic!("case `{label}` must fail"));
        expect_error_code(&diags, expected_code);
    }
}

#[test]
fn mythos_intersections_and_generics_regressions() {
    // M1: comments inside endpoint param/return types fall back to expanded TypeIR so stubs parse
    {
        let dir = create_minimal_project();
        write_file(
            dir.path(),
            "src/shared/Parts.luau",
            r#"--!strict
export type Base = { id: number }
export type Extra = { name: string }
return {}
"#,
        );
        write_file(
            dir.path(),
            "src/server/Comments.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local Parts = require("@shared/Parts")

local Comments = {}
Comments.echo = RoGrid.request(function(
    player: Player,
    item: Parts.Base -- base fields
        & Parts.Extra
): Parts.Base -- return base
    & Parts.Extra
    local _ = player
    return item
end)
return Comments
"#,
        );
        write_file(
            dir.path(),
            "src/client/main.luau",
            r#"--!strict
local _Comments = require("@net/server/Comments")
"#,
        );
        check_project(dir.path()).expect("commented endpoint types should compile");
        let stub =
            fs::read_to_string(dir.path().join(".rogrid/stubs/net/server/Comments.luau")).unwrap();
        assert!(
            full_moon::parse(&stub).is_ok(),
            "stub with commented endpoint types must parse as valid Luau:\n{stub}"
        );
        assert!(
            !stub.contains("-- base fields") && !stub.contains("-- return base"),
            "stub must not embed inline type comments:\n{stub}"
        );
        assert!(
            !stub.contains("local Parts = require"),
            "stub must not emit unused shared import when falling back:\n{stub}"
        );
    }

    // M2: order-insensitive union comparison in intersections + compact numeric conflict diagnostics
    {
        let dir = create_minimal_project();
        write_file(
            dir.path(),
            "src/server/UnionMerge.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
type A = { id: number | string, extra: boolean }
type B = { id: string | number, label: string }
local M = {}
M.send = RoGrid.event(function(player: Player, x: A & B)
    local _ = { player, x }
end)
return M
"#,
        );
        let res = check_project(dir.path())
            .expect("intersection with reordered identical union fields should merge");
        let m = res
            .ir
            .modules
            .iter()
            .find(|m| m.module_path == "UnionMerge")
            .unwrap();
        assert_eq!(
            m.endpoints[0].params[0].ty.to_luau_type(),
            "{ id: number | string, extra: boolean, label: string }"
        );
    }
    {
        let dir = create_minimal_project();
        write_file(
            dir.path(),
            "src/server/CompactConflict.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
type A = { id: RoGrid.u8 }
type B = { id: number }
local M = {}
M.send = RoGrid.event(function(player: Player, x: A & B)
    local _ = { player, x }
end)
return M
"#,
        );
        let diags = check_project(dir.path())
            .err()
            .expect("RoGrid.u8 vs number must conflict");
        expect_error_code(&diags, codes::TYPE_UNSUPPORTED);
        assert!(
            diags[0].message.contains("`RoGrid.u8` vs `number`"),
            "expected compact numeric type in conflict diagnostic, got: {}",
            diags[0].message
        );
    }
    {
        let dir = create_minimal_project();
        write_file(
            dir.path(),
            "src/server/CompactConflict2.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
type A = { id: RoGrid.u8 }
type B = { id: RoGrid.u16 }
local M = {}
M.send = RoGrid.event(function(player: Player, x: A & B)
    local _ = { player, x }
end)
return M
"#,
        );
        let diags = check_project(dir.path())
            .err()
            .expect("RoGrid.u8 vs RoGrid.u16 must conflict");
        expect_error_code(&diags, codes::TYPE_UNSUPPORTED);
        assert!(
            diags[0].message.contains("`RoGrid.u8` vs `RoGrid.u16`"),
            "expected compact numeric types in conflict diagnostic, got: {}",
            diags[0].message
        );
    }

    // L1: generic type parameter named after a builtin shadows the builtin inside the alias
    {
        let dir = create_minimal_project();
        write_file(
            dir.path(),
            "src/server/ShadowBuiltin.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
type Wrap<string> = { v: string }
local M = {}
M.send = RoGrid.event(function(player: Player, x: Wrap<number>)
    local _ = { player, x }
end)
return M
"#,
        );
        let res = check_project(dir.path()).expect("generic param shadowing builtin should work");
        let m = res
            .ir
            .modules
            .iter()
            .find(|m| m.module_path == "ShadowBuiltin")
            .unwrap();
        assert_eq!(m.endpoints[0].params[0].ty.to_luau_type(), "{ v: number }");
    }

    // L2: substitution errors include instantiation site note; duplicate param points at declaration file
    {
        let dir = create_minimal_project();
        write_file(
            dir.path(),
            "src/shared/GenErr.luau",
            r#"--!strict
export type WithTs<T> = T & { ts: number }
export type BadDefault<T, E = any> = { ok: T, err: E }
export type Dup<T, T> = { a: T }
return {}
"#,
        );
        write_file(
            dir.path(),
            "src/server/UseBodyErr.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local GenErr = require("@shared/GenErr")
local M = {}
M.f = RoGrid.event(function(player: Player, x: GenErr.WithTs<number>) end)
return M
"#,
        );
        let diags = check_project(dir.path())
            .err()
            .expect("body error must fail");
        expect_error_code(&diags, codes::TYPE_UNSUPPORTED);
        let note = diags[0]
            .note
            .as_deref()
            .expect("body error should include instantiation note");
        assert!(
            note.contains("while instantiating `GenErr.WithTs`")
                && note.contains("UseBodyErr.luau:5"),
            "unexpected note: {note}"
        );

        fs::remove_file(dir.path().join("src/server/UseBodyErr.luau")).unwrap();
        write_file(
            dir.path(),
            "src/server/UseDefaultErr.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local GenErr = require("@shared/GenErr")
local M = {}
M.f = RoGrid.event(function(player: Player, x: GenErr.BadDefault<number>) end)
return M
"#,
        );
        let diags = check_project(dir.path())
            .err()
            .expect("default type error must fail");
        expect_error_code(&diags, codes::TYPE_UNSUPPORTED);
        let note = diags[0]
            .note
            .as_deref()
            .expect("default error should include instantiation note");
        assert!(
            note.contains("while instantiating `GenErr.BadDefault`")
                && note.contains("UseDefaultErr.luau:5"),
            "unexpected note: {note}"
        );

        fs::remove_file(dir.path().join("src/server/UseDefaultErr.luau")).unwrap();
        write_file(
            dir.path(),
            "src/server/UseDup.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local GenErr = require("@shared/GenErr")
local M = {}
M.f = RoGrid.event(function(player: Player, x: GenErr.Dup<number, string>) end)
return M
"#,
        );
        let diags = check_project(dir.path())
            .err()
            .expect("duplicate type param must fail");
        expect_error_code(&diags, codes::TYPE_UNSUPPORTED);
        let file = diags[0]
            .file
            .as_deref()
            .expect("duplicate param error must have file");
        assert!(
            file.ends_with("GenErr.luau"),
            "duplicate param error must point at declaration file, got: {}",
            file.display()
        );
        let note = diags[0]
            .note
            .as_deref()
            .expect("duplicate param error should include instantiation note");
        assert!(
            note.contains("while instantiating `GenErr.Dup`") && note.contains("UseDup.luau:5"),
            "unexpected note: {note}"
        );
    }

    // L3: exponential diamond generic expansion fails fast with TYPE_UNSUPPORTED
    {
        let dir = create_minimal_project();
        write_file(
            dir.path(),
            "src/server/Diamond.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
type D0<T> = { a: T, b: T }
type D1<T> = D0<D0<T>>
type D2<T> = D1<D1<T>>
type D3<T> = D2<D2<T>>
type D4<T> = D3<D3<T>>
local M = {}
M.f = RoGrid.event(function(player: Player, x: D4<number>) end)
return M
"#,
        );
        let diags = check_project(dir.path())
            .err()
            .expect("diamond generic blowup must fail fast");
        expect_error_code(&diags, codes::TYPE_UNSUPPORTED);
        assert!(
            diags[0].message.contains("complexity limit"),
            "expected complexity limit diagnostic, got: {}",
            diags[0].message
        );
    }

    // L4: leading `&` on a single type resolves to that sole member
    {
        let dir = create_minimal_project();
        write_file(
            dir.path(),
            "src/server/LeadingAmp.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
type Single =
    & number
local M = {}
M.f = RoGrid.event(function(player: Player, a: Single, b: & string)
    local _ = { player, a, b }
end)
return M
"#,
        );
        let res = check_project(dir.path()).expect("leading & on a single type should compile");
        let m = res
            .ir
            .modules
            .iter()
            .find(|m| m.module_path == "LeadingAmp")
            .unwrap();
        assert_eq!(m.endpoints[0].params[0].ty.to_luau_type(), "number");
        assert_eq!(m.endpoints[0].params[1].ty.to_luau_type(), "string");
    }
}
