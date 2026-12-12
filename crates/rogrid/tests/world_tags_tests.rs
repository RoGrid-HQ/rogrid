use std::fs::{self, File};

use rbx_dom_weak::types::{Tags, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use rogrid::check_project;
use rogrid::dev::should_trigger_rebuild;
use rogrid::diagnostics::codes;
use rogrid::summary::format_endpoint_summary;
use serde_json::Value;
use tempfile::TempDir;

mod common;
use common::write_file;

fn build_sample_world_dom() -> WeakDom {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();

    // Workspace -> Lobby -> ShopDoor (Model, tag "Door") -> ProximityPrompt
    //           -> Lobby -> GoldCoin (Part, tag "Coin")
    let workspace = dom.insert(
        root,
        InstanceBuilder::new("Workspace").with_name("Workspace"),
    );
    let lobby = dom.insert(workspace, InstanceBuilder::new("Folder").with_name("Lobby"));

    let mut door_tags = Tags::new();
    door_tags.push("Door");
    let shop_door = dom.insert(
        lobby,
        InstanceBuilder::new("Model")
            .with_name("ShopDoor")
            .with_property("Tags", Variant::Tags(door_tags)),
    );
    dom.insert(
        shop_door,
        InstanceBuilder::new("ProximityPrompt").with_name("ProximityPrompt"),
    );

    let mut coin_tags = Tags::new();
    coin_tags.push("Coin");
    dom.insert(
        lobby,
        InstanceBuilder::new("Part")
            .with_name("GoldCoin")
            .with_property("Tags", Variant::Tags(coin_tags)),
    );

    // StarterGui -> HudGui -> ScoreLabel
    let starter_gui = dom.insert(
        root,
        InstanceBuilder::new("StarterGui").with_name("StarterGui"),
    );
    let hud = dom.insert(
        starter_gui,
        InstanceBuilder::new("ScreenGui").with_name("HudGui"),
    );
    dom.insert(
        hud,
        InstanceBuilder::new("TextLabel").with_name("ScoreLabel"),
    );

    // ReplicatedStorage -> Assets -> Sword (must merge alongside RoGrid's own RoGrid/Shared/Net)
    let rep = dom.insert(
        root,
        InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"),
    );
    let assets = dom.insert(rep, InstanceBuilder::new("Folder").with_name("Assets"));
    dom.insert(assets, InstanceBuilder::new("Tool").with_name("Sword"));

    dom
}

fn find_child<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    node.get("children")?
        .as_array()?
        .iter()
        .find(|c| c.get("name").and_then(Value::as_str) == Some(name))
}

#[test]
fn binary_place_merges_world_sourcemap_emits_typed_tags_and_autoboot() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    // Write real binary `.rbxl` place file (services directly under root, matching Roblox Studio)
    let dom = build_sample_world_dom();
    let place_file = File::create(root.join("map.rbxl")).unwrap();
    rbx_binary::to_writer(place_file, &dom, dom.root().children()).unwrap();

    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "world-game"
sync = "rojo"
package_manager = "none"
out = "dist/world-game.rbxl"

[world]
file = "map.rbxl"
extra_tags = ["RuntimeSpawned"]
"#,
    );

    // Tag-only server module with NO explicit `return`
    write_file(
        root,
        "src/server/world/Door.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

RoGrid.tag("Door", function(door: Model)
	local prompt = door:WaitForChild("ProximityPrompt") :: ProximityPrompt
	local conn = prompt.Triggered:Connect(function(_player: Player) end)
	return function()
		conn:Disconnect()
	end
end)
"#,
    );

    // Client tag module with NO explicit `return`
    write_file(
        root,
        "src/client/effects/CoinSpin.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

RoGrid.tag("Coin", function(coin: BasePart)
	local _ = coin
end)
"#,
    );

    write_file(root, "src/server/main.luau", "--!strict\nprint('server')\n");
    write_file(root, "src/client/main.luau", "--!strict\nprint('client')\n");

    let res = check_project(root).expect("project with place + tags should compile cleanly");
    assert_eq!(res.ir.total_tags(), 2);
    assert_eq!(res.ir.world.tags, vec!["Coin", "Door", "RuntimeSpawned"]);

    // 1. Verify `.rogrid/sourcemap.json` merges Workspace, StarterGui, and ReplicatedStorage/Assets
    //    WITHOUT overwriting RoGrid's `src/` script nodes!
    let sourcemap: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap())
            .unwrap();

    let ws = find_child(&sourcemap, "Workspace").expect("Workspace in sourcemap");
    let lobby = find_child(ws, "Lobby").expect("Workspace.Lobby in sourcemap");
    let shop_door = find_child(lobby, "ShopDoor").expect("Workspace.Lobby.ShopDoor in sourcemap");
    assert_eq!(shop_door["className"], "Model");
    let prompt = find_child(shop_door, "ProximityPrompt").expect("ProximityPrompt in sourcemap");
    assert_eq!(prompt["className"], "ProximityPrompt");

    let sgui = find_child(&sourcemap, "StarterGui").expect("StarterGui in sourcemap");
    let hud = find_child(sgui, "HudGui").expect("HudGui in sourcemap");
    assert!(find_child(hud, "ScoreLabel").is_some());

    let rep = find_child(&sourcemap, "ReplicatedStorage").expect("ReplicatedStorage");
    let rogrid_node = find_child(rep, "RoGrid").expect("RoGrid container node preserved");
    assert!(
        find_child(rogrid_node, "Runtime").is_some(),
        "Runtime stub node preserved"
    );
    assert!(
        find_child(rogrid_node, "Shared").is_some(),
        "Shared folder preserved"
    );
    assert!(
        find_child(rogrid_node, "Net").is_some(),
        "Net folder preserved"
    );
    let assets = find_child(rep, "Assets").expect("user ReplicatedStorage.Assets merged");
    assert!(find_child(assets, "Sword").is_some());

    // 2. Verify `.rogrid/stubs/rogrid/init.luau` emits union `WorldTag` type
    let rogrid_stub = fs::read_to_string(root.join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    assert!(
        rogrid_stub.contains("export type WorldTag = \"Coin\" | \"Door\" | \"RuntimeSpawned\""),
        "unexpected WorldTag stub:\n{rogrid_stub}"
    );
    assert!(
        rogrid_stub
            .contains("tag: <T>(tag: WorldTag, handler: (instance: T) -> ...Cleanable?) -> (),")
    );

    // 3. Verify `RoGridBoot.server.luau` and `RoGridBoot.client.luau` auto-require tag modules BEFORE `main`
    let server_boot = fs::read_to_string(
        root.join(".rogrid/out/ServerScriptService/RoGrid/RoGridBoot.server.luau"),
    )
    .unwrap();
    let door_pos = server_boot
        .find("require(\"@game/ServerScriptService/RoGrid/Server/world/Door\")")
        .expect("server boot must auto-require world/Door");
    let main_pos = server_boot
        .find("require(\"@game/ServerScriptService/RoGrid/Server/main\")")
        .expect("server boot must require main");
    assert!(
        door_pos < main_pos,
        "tag modules must load before main.luau"
    );

    let client_boot = fs::read_to_string(
        root.join(".rogrid/out/StarterPlayer/StarterPlayerScripts/RoGrid/RoGridBoot.client.luau"),
    )
    .unwrap();
    let coin_pos = client_boot
        .find("require(\"./Client/effects/CoinSpin\")")
        .expect("client boot must auto-require effects/CoinSpin");
    let client_main_pos = client_boot
        .find("require(\"./Client/main\")")
        .expect("client boot must require main");
    assert!(coin_pos < client_main_pos);

    // 4. Verify tag-only module got trailing `return nil` while preserving lines 1..N 1:1
    let src_door = fs::read_to_string(root.join("src/server/world/Door.luau")).unwrap();
    let out_door = fs::read_to_string(
        root.join(".rogrid/out/ServerScriptService/RoGrid/Server/world/Door.luau"),
    )
    .unwrap();
    assert!(out_door.trim_end().ends_with("return nil"));
    for (i, src_line) in src_door.lines().enumerate() {
        let out_line = out_door.lines().nth(i).unwrap();
        if !src_line.contains("require(") {
            assert_eq!(src_line, out_line, "line {} drifted", i + 1);
        }
    }

    // 5. Verify serverTags stay server-only in RoGridBoot.server.luau, while clientTags live in Schema.luau
    let schema =
        fs::read_to_string(root.join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"))
            .unwrap();
    assert!(server_boot.contains("[\"Door\"] = \"Model\""));
    assert!(!schema.contains("serverTags"));
    assert!(schema.contains("[\"Coin\"] = \"BasePart\""));

    // 6. Verify `dev::should_trigger_rebuild` watches `map.rbxl` but ignores `world-game.rbxl`
    assert!(
        should_trigger_rebuild(root, &root.join("map.rbxl")),
        "saving configured [world] file must trigger rebuild"
    );
    assert!(
        !should_trigger_rebuild(root, &root.join("dist/world-game.rbxl")),
        "RoGrid's own output .rbxl must NOT trigger rebuild"
    );

    // 7. Verify summary prints World Tags table
    let summary = format_endpoint_summary(&res.ir);
    assert!(summary.contains("World Tags (2)"));
    assert!(summary.contains("Door"));
    assert!(summary.contains("Model"));
    assert!(summary.contains("world/Door"));
}

#[test]
fn xml_place_file_syncs_sourcemap_and_tags() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    let dom = build_sample_world_dom();
    let place_file = File::create(root.join("world.rbxlx")).unwrap();
    rbx_xml::to_writer_default(place_file, &dom, dom.root().children()).unwrap();

    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "xml-world"

[world]
file = "world.rbxlx"
"#,
    );
    write_file(root, "src/server/main.luau", "--!strict\n");

    let res = check_project(root).expect("XML .rbxlx place should parse cleanly");
    assert_eq!(res.ir.world.tags, vec!["Coin", "Door"]);

    let stub = fs::read_to_string(root.join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    assert!(stub.contains("export type WorldTag = \"Coin\" | \"Door\""));
}

#[test]
fn rejects_invalid_rogrid_tag_usages() {
    // 1. Disallowed in src/shared/ (api/disallowed-realm)
    let d1 = TempDir::new().unwrap();
    write_file(d1.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d1.path(),
        "src/shared/BadTag.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
RoGrid.tag("Door", function(m: Model) end)
return {}
"#,
    );
    let err1 = check_project(d1.path()).err().unwrap();
    assert!(
        err1.iter().any(|d| d.code == codes::API_DISALLOWED_REALM),
        "{err1:#?}"
    );

    // 2. Non-Instance parameter annotation (type/unsupported)
    let d2 = TempDir::new().unwrap();
    write_file(d2.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d2.path(),
        "src/server/BadParam.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
RoGrid.tag("Door", function(notAnInstance: number) end)
"#,
    );
    let err2 = check_project(d2.path()).err().unwrap();
    assert!(
        err2.iter().any(|d| d.code == codes::TYPE_UNSUPPORTED),
        "{err2:#?}"
    );

    // 3. Dynamic tag name rejected (api/malformed-call)
    let d3 = TempDir::new().unwrap();
    write_file(d3.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d3.path(),
        "src/server/DynTag.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local tag = "Door"
RoGrid.tag(tag, function(m: Model) end)
"#,
    );
    let err3 = check_project(d3.path()).err().unwrap();
    assert!(
        err3.iter().any(|d| d.code == codes::API_MALFORMED_CALL),
        "{err3:#?}"
    );
}

#[test]
fn unannotated_tag_handler_relaxes_class_guard_to_instance() {
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"tag-relax\"\n[world]\nextra_tags = [\"Door\"]\n",
    );
    write_file(
        dir.path(),
        "src/server/DoorA.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
RoGrid.tag("Door", function(door: Model)
    local _ = door
end)
"#,
    );
    write_file(
        dir.path(),
        "src/server/DoorB.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
RoGrid.tag("Door", function(anyDoor)
    local _ = anyDoor
end)
"#,
    );

    check_project(dir.path()).expect("mixed annotated + unannotated tag handlers should compile");
    let boot = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ServerScriptService/RoGrid/RoGridBoot.server.luau"),
    )
    .unwrap();
    assert!(
        boot.contains("[\"Door\"] = \"Instance\","),
        "unannotated handler must relax Door guard to Instance, boot was:\n{boot}"
    );
}

#[test]
fn on_player_and_on_leave_compile_auto_boot_and_emit_stubs() {
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"player-hooks\"\n",
    );
    write_file(
        dir.path(),
        "src/server/Profile.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Profile = {}
Profile.plans = RoGrid.privateMap("string", { target = "" })
Profile.equip = RoGrid.event(function(player: Player, item: string)
    local unregister = RoGrid.onLeave(player, function()
        local _ = item
    end)
    unregister()
end)
return Profile
"#,
    );
    write_file(
        dir.path(),
        "src/server/Setup.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
RoGrid.onPlayer(function(player: Player)
    RoGrid.onLeave(player, function() end)
end)
"#,
    );
    write_file(
        dir.path(),
        "src/client/Nametags.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
RoGrid.onPlayer(function(player: Player)
    RoGrid.onLeave(player, function() end)
end)
"#,
    );

    check_project(dir.path()).expect("onPlayer/onLeave project should compile cleanly");

    // 1. Server and client boot scripts auto-require onPlayer-only modules
    let server_boot = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ServerScriptService/RoGrid/RoGridBoot.server.luau"),
    )
    .unwrap();
    assert!(
        server_boot.contains("@game/ServerScriptService/RoGrid/Server/Setup"),
        "server boot must auto-require onPlayer-only module:\n{server_boot}"
    );
    let client_boot = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/StarterPlayer/StarterPlayerScripts/RoGrid/RoGridBoot.client.luau"),
    )
    .unwrap();
    assert!(
        client_boot.contains("./Client/Nametags"),
        "client boot must auto-require onPlayer-only module:\n{client_boot}"
    );

    // 2. Auto-booted onPlayer-only modules get `return nil` appended so ModuleScript require succeeds
    let emitted_setup = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ServerScriptService/RoGrid/Server/Setup.luau"),
    )
    .unwrap();
    assert!(
        emitted_setup.trim_end().ends_with("return nil"),
        "onPlayer-only server module must end with return nil:\n{emitted_setup}"
    );

    // 3. `@rogrid` stub exports Cleanable, onPlayer, onLeave, tag returning Cleanable?, and setViewers
    let stub = fs::read_to_string(dir.path().join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    assert!(stub.contains("export type Cleanable ="), "stub:\n{stub}");
    assert!(
        stub.contains("onPlayer: (handler: (player: Player) -> ...Cleanable?) -> (),"),
        "stub:\n{stub}"
    );
    assert!(
        stub.contains("onLeave: (player: Player, resource: Cleanable) -> () -> (),"),
        "stub:\n{stub}"
    );
    assert!(
        stub.contains("{ Destroy: (self: any) -> () }"),
        "stub:\n{stub}"
    );
    assert!(
        stub.contains("tag: <T>(tag: WorldTag, handler: (instance: T) -> ...Cleanable?) -> (),"),
        "stub:\n{stub}"
    );
    assert!(stub.contains("setViewers:"), "stub:\n{stub}");
    assert!(!stub.contains("\tviewers:"), "stub:\n{stub}");

    // 4. Reject RoGrid.onPlayer in src/shared/
    let d_shared = TempDir::new().unwrap();
    write_file(d_shared.path(), "rogrid.toml", "[project]\nname = \"s\"\n");
    write_file(
        d_shared.path(),
        "src/shared/Bad.luau",
        "local RoGrid = require(\"@rogrid\")\nRoGrid.onPlayer(function(p: Player) end)\nreturn {}\n",
    );
    let err_shared = check_project(d_shared.path()).err().unwrap();
    assert!(
        err_shared
            .iter()
            .any(|d| d.code == codes::API_DISALLOWED_REALM),
        "{err_shared:#?}"
    );

    // 5. Reject non-top-level RoGrid.onPlayer
    let d_nested = TempDir::new().unwrap();
    write_file(d_nested.path(), "rogrid.toml", "[project]\nname = \"n\"\n");
    write_file(
        d_nested.path(),
        "src/server/Nested.luau",
        "local RoGrid = require(\"@rogrid\")\nlocal function f() RoGrid.onPlayer(function(p: Player) end) end\nreturn { f = f }\n",
    );
    let err_nested = check_project(d_nested.path()).err().unwrap();
    assert!(
        err_nested
            .iter()
            .any(|d| d.code == codes::API_MALFORMED_CALL),
        "{err_nested:#?}"
    );
}
