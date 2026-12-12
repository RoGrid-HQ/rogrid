use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Command;
use std::sync::{Arc, Mutex};

use rogrid::companion::{
    CompanionServer, CompanionSharedState, default_log_emitter, map_studio_log_message,
};
use rogrid::config::RoGridConfig;
use rogrid::dev::should_trigger_rebuild_for_place;
use rogrid::diagnostics::codes;
use rogrid::eject::{EjectOptions, eject_project};
use rogrid::rbx_archive::{extract_place_from_rbx, pack_place_to_rbx_bytes};
use rogrid::{build_places, build_project, check_project, check_project_for_place};
use serde_json::{Value, json};
use tempfile::TempDir;

mod common;
use common::write_file;

fn send_http(port: u16, method: &str, path: &str, body: Option<&[u8]>) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect companion");
    let head = match body {
        Some(b) => format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            b.len()
        ),
        None => format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    };
    stream.write_all(head.as_bytes()).unwrap();
    if let Some(b) = body {
        stream.write_all(b).unwrap();
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (h, b) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let code = h
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (code, b.to_string())
}

#[test]
fn single_place_uses_rogrid_folders_unknown_guards_place_ids_and_place_submodule() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "solo-safe"
sync = "rojo"
place_id = 111222333
serve_place_ids = [999888777]
"#,
    );
    write_file(
        root,
        "src/shared/Info.luau",
        r#"--!strict
local Place = require("@rogrid/place")
return { current = Place.id, all = Place.ids }
"#,
    );
    write_file(
        root,
        "src/first/main.luau",
        r#"--!strict
local Place = require("@rogrid/place")
print(Place.id)
"#,
    );
    write_file(root, "src/server/main.luau", "--!strict\nprint('srv')\n");
    write_file(root, "src/client/main.luau", "--!strict\nprint('cli')\n");

    let res = check_project(root).expect("single-place with @rogrid/place should compile");
    let proj: Value =
        serde_json::from_str(&fs::read_to_string(&res.emitted.project_json).unwrap()).unwrap();

    // 1. Dedicated RoGrid folders and $ignoreUnknownInstances: true everywhere, NEVER service-root $path
    assert_eq!(proj["tree"]["$ignoreUnknownInstances"], true);
    for svc in [
        "ReplicatedStorage",
        "ServerScriptService",
        "ReplicatedFirst",
        "StarterPlayer",
    ] {
        assert_eq!(proj["tree"][svc]["$ignoreUnknownInstances"], true);
        assert!(
            proj["tree"][svc].get("$path").is_none(),
            "{svc} must never set $path directly"
        );
    }
    assert_eq!(
        proj["tree"]["StarterPlayer"]["StarterPlayerScripts"]["$ignoreUnknownInstances"],
        true
    );
    assert!(
        proj["tree"]["StarterPlayer"]["StarterPlayerScripts"]
            .get("$path")
            .is_none()
    );
    assert_eq!(
        proj["tree"]["ServerScriptService"]["RoGrid"]["$path"],
        "out/ServerScriptService/RoGrid"
    );

    // 2. serve_place_ids is additive on top of place_id
    assert_eq!(proj["servePlaceIds"], json!([111222333, 999888777]));
    assert!(proj.get("placeId").is_none());
    assert!(proj.get("gameId").is_none());

    // 3. @rogrid/place emitted in both ReplicatedStorage/RoGrid/Modules and ReplicatedFirst/RoGrid
    let rep_place = fs::read_to_string(
        res.emitted
            .out_dir
            .join("ReplicatedStorage/RoGrid/Modules/place.luau"),
    )
    .unwrap();
    let rf_place = fs::read_to_string(
        res.emitted
            .out_dir
            .join("ReplicatedFirst/RoGrid/place.luau"),
    )
    .unwrap();
    assert!(rep_place.contains("id = \"solo-safe\""));
    assert!(rep_place.contains("[\"solo-safe\"] = 111222333"));
    assert_eq!(rep_place, rf_place);

    // 4. Argon backend uses $keepUnknowns and placeIds instead of Rojo keys
    let argon_tmp = TempDir::new().unwrap();
    write_file(
        argon_tmp.path(),
        "rogrid.toml",
        "[project]\nname = \"argon-safe\"\nsync = \"argon\"\nplace_id = 444555666\n",
    );
    write_file(argon_tmp.path(), "src/server/main.luau", "--!strict\n");
    let ares = check_project(argon_tmp.path()).expect("argon check should pass");
    let aproj: Value =
        serde_json::from_str(&fs::read_to_string(&ares.emitted.project_json).unwrap()).unwrap();
    assert_eq!(aproj["placeIds"], json!([444555666]));
    assert!(aproj.get("servePlaceIds").is_none());
    assert_eq!(aproj["tree"]["$keepUnknowns"], true);
    assert_eq!(aproj["tree"]["ServerScriptService"]["$keepUnknowns"], true);
}

#[test]
fn multi_place_scopes_groups_boot_order_place_api_and_cross_place_isolation() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "fishy-friends"
sync = "rojo"
default_place = "trench"

[world]
extra_tags = ["GlobalTag"]

[groups.seas]
extra_tags = ["SeasTag"]

[places.lobby]
place_id = 111111
extra_tags = ["LobbyTag"]

[places.trench]
place_id = 222222
groups = ["seas"]
extra_tags = ["TrenchTag"]
sync_port = 34882
plugin_port = 34883
"#,
    );

    // Global modules
    write_file(
        root,
        "src/shared/Core.luau",
        r#"--!strict
local Place = require("@rogrid/place")
export type Fish = { name: string, weight: number }
return { currentPlace = Place.id, lobbyId = Place.ids.lobby }
"#,
    );
    write_file(
        root,
        "src/server/main.luau",
        "--!strict\nprint('global server')\n",
    );
    write_file(
        root,
        "src/client/Hud.luau",
        "--!strict\nreturn { show = function() end }\n",
    );
    write_file(
        root,
        "src/first/main.luau",
        "--!strict\nprint('global first')\n",
    );

    // Group `seas` modules
    write_file(
        root,
        "src/groups/seas/server/Fishing.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Core = require("@shared/Core")
local Fishing = {}
Fishing.cast = RoGrid.event(function(_p: Player, fish: Core.Fish)
	local _ = fish
end)
return Fishing
"#,
    );
    write_file(
        root,
        "src/groups/seas/server/main.luau",
        "--!strict\nprint('seas server')\n",
    );
    write_file(
        root,
        "src/groups/seas/client/Rod.luau",
        r#"--!strict
local Hud = require("@client/Hud")
local Fishing = require("@net/groups/seas/server/Fishing")
local _ = Hud
local _ = Fishing
return {}
"#,
    );

    // Place `lobby` modules
    write_file(
        root,
        "src/places/lobby/server/Queue.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Queue = {}
Queue.join = RoGrid.event(function(_p: Player) end)
return Queue
"#,
    );
    write_file(
        root,
        "src/places/lobby/client/main.luau",
        r#"--!strict
local Queue = require("@net/places/lobby/server/Queue")
local Hud = require("@client/Hud")
local _ = Queue
local _ = Hud
"#,
    );

    // Place `trench` modules
    write_file(
        root,
        "src/places/trench/server/Boss.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Boss = {}
Boss.damage = RoGrid.event(function(_p: Player, amount: number)
	local _ = amount
end)
return Boss
"#,
    );
    write_file(
        root,
        "src/places/trench/server/main.luau",
        "--!strict\nprint('trench server')\n",
    );
    write_file(
        root,
        "src/places/trench/client/main.luau",
        r#"--!strict
local Hud = require("@client/Hud")
local Rod = require("@groups/seas/client/Rod")
local Boss = require("@net/places/trench/server/Boss")
local _ = Hud
local _ = Rod
local _ = Boss
"#,
    );
    write_file(
        root,
        "src/places/trench/first/main.luau",
        "--!strict\nprint('trench first')\n",
    );

    let check = check_project(root).expect("multi-place project should compile cleanly");
    assert_eq!(check.config.places.len(), 2);

    // 1. Root `.luaurc` includes `places` and `groups` aliases
    let luaurc: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".luaurc")).unwrap()).unwrap();
    assert_eq!(luaurc["aliases"]["places"], "src/places");
    assert_eq!(luaurc["aliases"]["groups"], "src/groups");

    // 2. Union stubs exist for ALL places + groups, and WorldTag is the union across all places
    assert!(
        root.join(".rogrid/stubs/net/groups/seas/server/Fishing.luau")
            .is_file()
    );
    assert!(
        root.join(".rogrid/stubs/net/places/lobby/server/Queue.luau")
            .is_file()
    );
    assert!(
        root.join(".rogrid/stubs/net/places/trench/server/Boss.luau")
            .is_file()
    );
    let rogrid_stub = fs::read_to_string(root.join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    for tag in ["GlobalTag", "SeasTag", "LobbyTag", "TrenchTag"] {
        assert!(rogrid_stub.contains(tag), "union WorldTag missing {tag}");
    }
    let place_stub = fs::read_to_string(root.join(".rogrid/stubs/rogrid/place.luau")).unwrap();
    assert!(place_stub.contains("export type PlaceId = \"lobby\" | \"trench\""));
    assert!(place_stub.contains("lobby: number,"));
    assert!(place_stub.contains("trench: number,"));

    // 3. Per-place isolation in `.rogrid/out/<id>/`
    let lobby_out = root.join(".rogrid/out/lobby");
    let trench_out = root.join(".rogrid/out/trench");
    assert!(
        lobby_out
            .join("ServerScriptService/RoGrid/Places/lobby/Server/Queue.luau")
            .is_file()
    );
    assert!(
        !lobby_out
            .join("ServerScriptService/RoGrid/Groups/seas")
            .exists()
    );
    assert!(
        !lobby_out
            .join("ServerScriptService/RoGrid/Places/trench")
            .exists()
    );

    assert!(
        trench_out
            .join("ServerScriptService/RoGrid/Groups/seas/Server/Fishing.luau")
            .is_file()
    );
    assert!(
        trench_out
            .join("ServerScriptService/RoGrid/Places/trench/Server/Boss.luau")
            .is_file()
    );
    assert!(
        !trench_out
            .join("ServerScriptService/RoGrid/Places/lobby")
            .exists()
    );

    // 4. Baked `@rogrid/place` values differ per place
    let lobby_place_mod =
        fs::read_to_string(lobby_out.join("ReplicatedStorage/RoGrid/Modules/place.luau")).unwrap();
    let trench_place_mod =
        fs::read_to_string(trench_out.join("ReplicatedStorage/RoGrid/Modules/place.luau")).unwrap();
    assert!(lobby_place_mod.contains("id = \"lobby\" :: PlaceId"));
    assert!(trench_place_mod.contains("id = \"trench\" :: PlaceId"));

    // 5. Client cross-scope relative path rewrites from `Places/trench/Client/main` -> `Client/Hud` and `Groups/seas/Client/Rod`
    let trench_client_main = fs::read_to_string(
        trench_out.join("StarterPlayer/StarterPlayerScripts/RoGrid/Places/trench/Client/main.luau"),
    )
    .unwrap();
    assert!(
        trench_client_main.contains("require(\"../../../Client/Hud\")"),
        "unexpected client relative path:\n{trench_client_main}"
    );
    assert!(
        trench_client_main.contains("require(\"../../../Groups/seas/Client/Rod\")"),
        "unexpected group client relative path:\n{trench_client_main}"
    );
    assert!(
        trench_client_main
            .contains("require(\"@game/ReplicatedStorage/RoGrid/Net/Places/trench/Server/Boss\")")
    );

    // 6. Ordered server main boot (Global -> Group -> Place) & dual first/main `task.spawn`
    let trench_srv_boot =
        fs::read_to_string(trench_out.join("ServerScriptService/RoGrid/RoGridBoot.server.luau"))
            .unwrap();
    let g_pos = trench_srv_boot
        .find("require(\"@game/ServerScriptService/RoGrid/Server/main\")")
        .unwrap();
    let grp_pos = trench_srv_boot
        .find("require(\"@game/ServerScriptService/RoGrid/Groups/seas/Server/main\")")
        .unwrap();
    let p_pos = trench_srv_boot
        .find("require(\"@game/ServerScriptService/RoGrid/Places/trench/Server/main\")")
        .unwrap();
    assert!(g_pos < grp_pos && grp_pos < p_pos);

    assert!(
        trench_srv_boot.contains("\tplace = \"trench\","),
        "SERVER_INSPECTOR_META must emit `place = ...`:\n{trench_srv_boot}"
    );
    let trench_init_meta: Value = serde_json::from_str(
        &fs::read_to_string(trench_out.join("ServerScriptService/RoGrid/init.meta.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(trench_init_meta["attributes"]["RoGridPlace"], "trench");

    let trench_first_boot =
        fs::read_to_string(trench_out.join("ReplicatedFirst/RoGrid/RoGridFirst.client.luau"))
            .unwrap();
    assert!(
        trench_first_boot.contains("task.spawn(function()\n\trequire(\"./First/main\")\nend)"),
        "earlier first/main must use task.spawn closure:\n{trench_first_boot}"
    );
    assert!(trench_first_boot.contains("require(\"./Places/trench/First/main\")"));

    // 7. Automatic sibling `blockedPlaceIds` + dynamic `../../../` rebasing in per-place `dev.project.json`
    let trench_proj: Value = serde_json::from_str(
        &fs::read_to_string(root.join(".rogrid/places/trench/dev.project.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(trench_proj["name"], "fishy-friends [trench]");
    assert_eq!(trench_proj["servePlaceIds"], json!([222222]));
    assert_eq!(trench_proj["blockedPlaceIds"], json!([111111]));
    assert_eq!(
        trench_proj["tree"]["ServerScriptService"]["RoGrid"]["$path"],
        "../../out/trench/ServerScriptService/RoGrid"
    );

    // 8. Scoped stack-trace remapping
    let remapped = map_studio_log_message(
        "ServerScriptService.RoGrid.Places.trench.Server.Boss:42: boom\nPlayers.Sam.PlayerScripts.RoGrid.Groups.seas.Client.Rod:12: snap",
        &check.config,
        None,
        Some(root),
    );
    assert!(remapped.contains("src/places/trench/server/Boss.luau:42"));
    assert!(remapped.contains("src/groups/seas/client/Rod.luau:12"));

    // 9. Watcher ignores sibling place files when watching `trench`
    let trench_cfg = check.config.resolve_place(Some("trench"), root).unwrap();
    assert!(should_trigger_rebuild_for_place(
        root,
        &root.join("src/places/trench/server/Boss.luau"),
        Some(&check.config),
        Some(&trench_cfg)
    ));
    assert!(should_trigger_rebuild_for_place(
        root,
        &root.join("src/groups/seas/server/Fishing.luau"),
        Some(&check.config),
        Some(&trench_cfg)
    ));
    assert!(!should_trigger_rebuild_for_place(
        root,
        &root.join("src/places/lobby/server/Queue.luau"),
        Some(&check.config),
        Some(&trench_cfg)
    ));

    // 10. Single-place check preserves sibling stubs!
    check_project_for_place(root, Some("trench")).expect("single-place check passes");
    assert!(
        root.join(".rogrid/stubs/net/places/lobby/server/Queue.luau")
            .is_file(),
        "checking one place must never delete sibling place stubs"
    );
}

#[test]
fn rejects_cross_place_imports_orphan_folders_root_init_and_tree_leaks() {
    // 1. Cross-place & unattached-group imports fail with `import/cross-place`
    let tmp = TempDir::new().unwrap();
    write_file(
        tmp.path(),
        "rogrid.toml",
        r#"
[project]
name = "cross-err"

[groups.seas]

[places.lobby]

[places.trench]
groups = ["seas"]
"#,
    );
    write_file(tmp.path(), "src/groups/seas/shared/Sea.luau", "return {}\n");
    write_file(
        tmp.path(),
        "src/places/trench/shared/Deep.luau",
        "return {}\n",
    );
    write_file(
        tmp.path(),
        "src/places/lobby/server/Bad.luau",
        r#"--!strict
local _A = require("@places/trench/shared/Deep")
local _B = require("@groups/seas/shared/Sea")
return {}
"#,
    );
    write_file(
        tmp.path(),
        "src/server/BadGlobal.luau",
        r#"--!strict
local _C = require("@places/trench/shared/Deep")
return {}
"#,
    );
    let diags = check_project(tmp.path())
        .err()
        .expect("cross-place must fail");
    let cp_count = diags
        .iter()
        .filter(|d| d.code == codes::IMPORT_CROSS_PLACE)
        .count();
    assert_eq!(
        cp_count, 3,
        "expected 3 import/cross-place errors: {diags:#?}"
    );

    // 2. Orphan `src/places/typo/` folder fails with `config/invalid`
    let orphan = TempDir::new().unwrap();
    write_file(
        orphan.path(),
        "rogrid.toml",
        "[project]\nname = \"orphan\"\n[places.lobby]\n",
    );
    write_file(
        orphan.path(),
        "src/places/loby/server/A.luau",
        "return {}\n",
    );
    let err = RoGridConfig::load_from_dir(orphan.path()).expect_err("orphan place dir must fail");
    assert_eq!(err.code, codes::CONFIG_INVALID);
    assert!(err.message.contains("loby"));

    // 3. Realm-root `init.luau` rejected
    let init_err_dir = TempDir::new().unwrap();
    write_file(
        init_err_dir.path(),
        "rogrid.toml",
        "[project]\nname = \"bad-init\"\n",
    );
    write_file(init_err_dir.path(), "src/server/init.luau", "return {}\n");
    let diags = check_project(init_err_dir.path())
        .err()
        .expect("realm-root init.luau must fail");
    assert!(diags.iter().any(|d| d.code == codes::CONFIG_INVALID));

    // 4. [tree] leaks into src/places, src/groups, dist, ejected, or disabling $ignoreUnknownInstances
    for extra in [
        "[tree.ReplicatedStorage.Bad]\n\"$path\" = \"src/places\"\n",
        "[tree.ReplicatedStorage.Bad]\n\"$path\" = \"src/groups\"\n",
        "[tree.ReplicatedStorage.Bad]\n\"$path\" = \"dist\"\n",
        "[tree.ServerScriptService]\n\"$ignoreUnknownInstances\" = false\n",
        "[tree]\n\"$path\" = \"src/server\"\n",
        "[tree.Workspace]\n\"$path\" = \"assets/ws\"\n\"$ignoreUnknownInstances\" = true\n[places.lobby]\n[places.lobby.tree.Workspace]\n\"$ignoreUnknownInstances\" = false\n",
    ] {
        let d = TempDir::new().unwrap();
        write_file(
            d.path(),
            "rogrid.toml",
            &format!("[project]\nname = \"leak\"\n{extra}"),
        );
        let e = RoGridConfig::load_from_dir(d.path()).expect_err(&format!("must reject: {extra}"));
        assert_eq!(e.code, codes::CONFIG_INVALID);
    }

    // 5. Output colliding with world file rejected
    let collide = TempDir::new().unwrap();
    write_file(
        collide.path(),
        "rogrid.toml",
        "[project]\nname = \"col\"\nout = \"maps/Main.rbxl\"\n[world]\nfile = \"maps/main.rbxl\"\n",
    );
    let e = RoGridConfig::load_from_dir(collide.path())
        .expect_err("case-folded world/out collision must fail");
    assert_eq!(e.code, codes::CONFIG_INVALID);
}

#[test]
fn build_provenance_overwrite_guard_and_rbx_archive_round_trip() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "rbx-demo"
sync = "rojo"

[places.lobby]
out = "dist/lobby.rbxl"

[places.trench]
out = "dist/trench.rbx"
"#,
    );
    write_file(
        root,
        "src/places/lobby/server/main.luau",
        "--!strict\nprint('lobby')\n",
    );
    write_file(
        root,
        "src/places/trench/server/main.luau",
        "--!strict\nprint('trench')\n",
    );

    // 1. `-o` rejected when building 2+ places
    let o_err = build_places(root, None, Some(root.join("dist/one.rbxl")), false)
        .err()
        .expect("-o with multiple places must fail");
    assert!(o_err.iter().any(|d| d.code == codes::CONFIG_INVALID));

    // 2. Build both places (one .rbxl, one .rbx!)
    let multi = build_places(root, None, None, false).expect("multi-place build should succeed");
    assert_eq!(multi.built.len(), 2);
    let lobby_rbxl = root.join("dist/lobby.rbxl");
    let trench_rbx = root.join("dist/trench.rbx");
    assert!(lobby_rbxl.is_file());
    assert!(trench_rbx.is_file());
    assert!(root.join(".rogrid/build-manifest.json").is_file());

    // 3. Verify built `.rbx` archive extracts cleanly back into valid `.rbxl` bytes!
    let extracted = extract_place_from_rbx(fs::File::open(&trench_rbx).unwrap(), &trench_rbx)
        .expect("extract built .rbx");
    assert!(extracted.logical_path.ends_with(".rbxl"));
    assert!(extracted.bytes.len() > 100);

    // 4. Rebuilding untouched output succeeds (hash matches manifest), including normalized relative `-o`
    build_places(root, Some("lobby"), None, false).expect("untouched rebuild should succeed");
    let rel_build = build_places(
        root,
        Some("lobby"),
        Some(std::path::PathBuf::from("./dist/lobby.rbxl")),
        false,
    )
    .expect("relative ./dist/lobby.rbxl must resolve inside project_root and match manifest");
    assert_eq!(rel_build.built[0].output_path, lobby_rbxl);

    // 5. Mutating dist/lobby.rbxl triggers SHA-256 overwrite refusal unless `--force` is passed!
    fs::write(&lobby_rbxl, b"edited-in-studio").unwrap();
    let refuse = build_places(root, Some("lobby"), None, false)
        .err()
        .expect("modified artifact must refuse overwrite without --force");
    assert!(
        refuse
            .iter()
            .any(|d| d.message.contains("refusing to overwrite"))
    );

    build_places(root, Some("lobby"), None, true)
        .expect("--force must overwrite modified artifact");

    // 6. Feed a `.rbx` archive containing tagged world objects as `[world] file = "maps/world.rbx"`!
    let world_dir = TempDir::new().unwrap();
    let mut dom = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
    let ws = dom.insert(
        dom.root_ref(),
        rbx_dom_weak::InstanceBuilder::new("Workspace"),
    );
    dom.insert(
        ws,
        rbx_dom_weak::InstanceBuilder::new("Chest")
            .with_class("Model")
            .with_property(
                "Tags",
                rbx_dom_weak::types::Tags::from(vec!["LootChest".to_string()]),
            ),
    );
    let mut rbxl_buf = Vec::new();
    rbx_binary::to_writer(&mut rbxl_buf, &dom, dom.root().children()).unwrap();
    let rbx_bytes = pack_place_to_rbx_bytes(&rbxl_buf, "World.rbxl").unwrap();
    fs::create_dir_all(world_dir.path().join("maps")).unwrap();
    fs::write(world_dir.path().join("maps/world.rbx"), rbx_bytes).unwrap();
    write_file(
        world_dir.path(),
        "rogrid.toml",
        "[project]\nname = \"rbx-world\"\n[world]\nfile = \"maps/world.rbx\"\n",
    );
    write_file(world_dir.path(), "src/server/main.luau", "--!strict\n");

    let wres = check_project(world_dir.path()).expect(".rbx world snapshot should parse cleanly");
    assert!(wres.ir.world.tags.contains(&"LootChest".to_string()));
}

#[test]
fn multi_place_eject_partial_and_marker_guard_plus_zero_shared_client_boot() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Lobby + Game with ZERO global src/client/ modules!
    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "split-exp"
sync = "rojo"

[places.lobby]
place_id = 101

[places.game]
place_id = 202
"#,
    );
    write_file(
        root,
        "src/places/lobby/server/main.luau",
        "--!strict\nprint('lobby')\n",
    );
    write_file(
        root,
        "src/places/lobby/client/main.luau",
        "--!strict\nprint('lobby cli')\n",
    );
    write_file(
        root,
        "src/places/game/server/main.luau",
        "--!strict\nprint('game')\n",
    );

    let ejected = eject_project(
        root,
        EjectOptions {
            force: false,
            wire: None,
            place: None,
        },
    )
    .expect("multi-place eject should succeed");
    assert_eq!(ejected.places.len(), 2);
    assert!(root.join("lobby.project.json").is_file());
    assert!(root.join("game.project.json").is_file());
    assert!(root.join("ejected/lobby/.rogrid-eject.json").is_file());
    assert!(root.join("ejected/game/.rogrid-eject.json").is_file());
    assert!(
        !root
            .join("ejected/lobby/ServerScriptService/RoGrid/RoGridInspector.luau")
            .exists()
    );

    // Lobby client boot must NOT WaitForChild("Client") since global src/client/ is empty
    let lobby_cli_boot = fs::read_to_string(
        root.join("ejected/lobby/StarterPlayer/StarterPlayerScripts/RoGrid/RoGridBoot.client.luau"),
    )
    .unwrap();
    assert!(!lobby_cli_boot.contains("WaitForChild(\"Client\")"));
    assert!(lobby_cli_boot.contains("WaitForChild(\"Places\")"));

    // Real Rojo builds both ejected standalone project files after deleting `.rogrid/`
    fs::remove_dir_all(root.join(".rogrid")).unwrap();
    for proj_name in ["lobby.project.json", "game.project.json"] {
        let out_file = root.join(format!("standalone-{proj_name}.rbxl"));
        let st = Command::new("rojo")
            .args([
                "build",
                root.join(proj_name).to_str().unwrap(),
                "-o",
                out_file.to_str().unwrap(),
            ])
            .status()
            .expect("run rojo build");
        assert!(st.success(), "rojo build failed for {proj_name}");
        assert!(out_file.is_file());
    }

    // Partial `--place lobby --force` preserves `ejected/game/` sentinel
    write_file(root, "ejected/game/sentinel.txt", "keep");
    eject_project(
        root,
        EjectOptions {
            force: true,
            wire: None,
            place: Some("lobby".to_string()),
        },
    )
    .expect("partial --place eject --force should succeed");
    assert!(root.join("ejected/game/sentinel.txt").is_file());

    // Marker guard refuses deleting non-RoGrid directory even with `--force`
    let victim = TempDir::new().unwrap();
    write_file(
        victim.path(),
        "rogrid.toml",
        "[project]\nname = \"guard\"\n",
    );
    write_file(victim.path(), "src/server/main.luau", "--!strict\n");
    write_file(
        victim.path(),
        "ejected/my-precious-file.txt",
        "do not delete",
    );
    let guard_err = eject_project(
        victim.path(),
        EjectOptions {
            force: true,
            wire: None,
            place: None,
        },
    )
    .err()
    .expect("must refuse deleting non-RoGrid ejected/ dir");
    assert!(
        guard_err
            .iter()
            .any(|d| d.message.contains(".rogrid-eject.json"))
    );
    assert!(victim.path().join("ejected/my-precious-file.txt").is_file());
}

#[test]
fn companion_enforces_server_side_place_guard_and_exposes_place_ping_metadata() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "guarded-exp"

[places.lobby]
place_id = 111

[places.trench]
place_id = 222
"#,
    );
    write_file(
        root,
        "src/places/lobby/server/LobbyOnly.luau",
        "return {}\n",
    );
    write_file(root, "src/places/trench/server/main.luau", "--!strict\n");

    let dev_meta = rogrid::emitter::bootstrap::DevBootMeta {
        build_id: 1,
        place_name: Some("trench"),
        companion_port: Some(34879),
        keys: None,
    };
    let check = rogrid::check_place_with_packages(
        root,
        Some("trench"),
        None,
        rogrid::emitter::EmitMode::Dev,
        &dev_meta,
        None,
        false,
        None,
    )
    .expect("trench check passes");
    let init_meta: Value = serde_json::from_str(
        &fs::read_to_string(
            check
                .emitted
                .out_dir
                .join("ServerScriptService/RoGrid/init.meta.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(init_meta["attributes"]["RoGridCompanionPort"], 34879);

    let mut shared_state = CompanionSharedState::new_for_place(
        root.to_path_buf(),
        check.config.clone(),
        check.place.clone(),
        false,
        Some(check.ir.clone()),
    );
    shared_state.full_ir = check.full_ir.clone().map(Arc::new);
    let shared = Arc::new(Mutex::new(shared_state));
    let emit_lock = Arc::new(Mutex::new(()));
    let mut server =
        CompanionServer::start(0, Arc::clone(&shared), emit_lock, default_log_emitter())
            .expect("companion binds");
    let port = server.port();

    // 1. GET /v1/ping returns place, multiPlace, allowedPlaceIds, blockedPlaceIds, knownPlaces
    let (st, body) = send_http(port, "GET", "/v1/ping", None);
    assert_eq!(st, 200);
    let ping: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(ping["place"], "trench");
    assert_eq!(ping["multiPlace"], true);
    assert_eq!(ping["allowedPlaceIds"], json!([222]));
    assert_eq!(ping["blockedPlaceIds"], json!([111]));
    assert_eq!(ping["knownPlaces"]["111"], "lobby");
    assert_eq!(ping["knownPlaces"]["222"], "trench");

    // 2. Mismatched `place`, missing `place`, and `placeId == 0` (without --allow-local) return 409
    for payload in [
        json!({ "place": "lobby", "placeId": 111, "services": [], "tags": ["WrongTag"] }),
        json!({ "place": "trench", "placeId": 0, "services": [], "tags": [] }),
        json!({ "placeId": 222, "services": [], "tags": [] }),
    ] {
        let bytes = serde_json::to_vec(&payload).unwrap();
        let (status, _) = send_http(port, "POST", "/v1/world", Some(&bytes));
        assert_eq!(status, 409, "must reject invalid /v1/world: {payload}");
    }

    // 3. Blocked `placeId` on /v1/logs returns 409 Conflict
    let bad_logs = serde_json::to_vec(&json!({
        "placeId": 111,
        "entries": [{ "message": "wrong window", "level": "output" }]
    }))
    .unwrap();
    let (st_logs, _) = send_http(port, "POST", "/v1/logs", Some(&bad_logs));
    assert_eq!(st_logs, 409);

    // 4. Matching `place` + `placeId` succeeds with 200 OK and preserves sibling places in root sourcemap
    let good_world = serde_json::to_vec(&json!({
        "place": "trench",
        "placeId": 222,
        "services": [{ "name": "Workspace", "className": "Workspace", "children": [{ "name": "Reef", "className": "Model" }] }],
        "tags": ["LiveTrenchTag"]
    }))
    .unwrap();
    let (st_ok, _) = send_http(port, "POST", "/v1/world", Some(&good_world));
    assert_eq!(st_ok, 200);
    let root_sm = fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap();
    assert!(root_sm.contains("LobbyOnly.luau"));
    assert!(root_sm.contains("Reef"));

    server.shutdown();

    // 5. Verify single-place `build_project` default output lives in `dist/<name>.rbxl`
    let single = TempDir::new().unwrap();
    write_file(
        single.path(),
        "rogrid.toml",
        "[project]\nname = \"dist-default\"\n",
    );
    write_file(single.path(), "src/server/main.luau", "--!strict\n");
    let built = build_project(single.path(), None).expect("single-place build succeeds");
    assert_eq!(
        built.output_path,
        single.path().join("dist/dist-default.rbxl")
    );
    assert!(built.output_path.is_file());
}
