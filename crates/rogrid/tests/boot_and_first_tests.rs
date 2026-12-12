use std::fs;

use rogrid::adapters::StudioScriptSyncAdapter;
use rogrid::config::RoGridConfig;
use rogrid::dev::{
    BuildCycleOutcome, run_build_cycle, should_trigger_rebuild_with_config,
    write_studio_error_overlay,
};
use rogrid::diagnostics::codes;
use rogrid::eject::{EjectOptions, eject_project};
use rogrid::{build_project, check_project};
use tempfile::TempDir;

mod common;
use common::write_file;

#[test]
fn client_only_boot_emits_under_replicated_storage_and_keeps_replicated_first_empty() {
    let tmp = TempDir::new().unwrap();
    write_file(
        tmp.path(),
        "rogrid.toml",
        r#"
[project]
name = "client-only-boot"
sync = "rojo"
package_manager = "none"
"#,
    );
    write_file(
        tmp.path(),
        "src/server/Session.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Session = {}
Session.ready = RoGrid.state({ count = 0 })
return Session
"#,
    );
    write_file(
        tmp.path(),
        "src/client/main.luau",
        r#"--!strict
local Boot = require("@rogrid/boot")
local Session = require("@net/server/Session")

Boot.hold(function()
	local _ = Session.ready.get()
end)

Boot.onReady(function()
	if Boot.phase() == "ready" then
		print("ready!")
	end
end)
"#,
    );

    let res = check_project(tmp.path()).expect("client-only @rogrid/boot should compile");
    let out_dir = &res.emitted.out_dir;

    // ReplicatedFirst must NOT be emitted when src/first/ is absent
    assert!(
        !out_dir.join("ReplicatedFirst").exists(),
        "client-only @rogrid/boot must not populate ReplicatedFirst"
    );
    assert!(
        out_dir
            .join("ReplicatedStorage/RoGrid/Modules/boot.luau")
            .is_file(),
        "client-only @rogrid/boot should emit under ReplicatedStorage/RoGrid/Modules/boot.luau"
    );
    assert!(
        tmp.path().join(".rogrid/stubs/rogrid/boot.luau").is_file(),
        "editor stub .rogrid/stubs/rogrid/boot.luau should always exist in dev mode"
    );

    // Compiled client main & RoGridBoot.client must point at ReplicatedStorage/RoGrid/Modules/boot
    let compiled_main = fs::read_to_string(
        out_dir.join("StarterPlayer/StarterPlayerScripts/RoGrid/Client/main.luau"),
    )
    .unwrap();
    assert!(compiled_main.contains("require(\"@game/ReplicatedStorage/RoGrid/Modules/boot\")"));

    let client_boot = fs::read_to_string(
        out_dir.join("StarterPlayer/StarterPlayerScripts/RoGrid/RoGridBoot.client.luau"),
    )
    .unwrap();
    assert!(client_boot.contains("\"@game/ReplicatedStorage/RoGrid/Modules/boot\""));
    assert!(client_boot.contains("__Boot.setPhase(\"connecting\")"));
    assert!(client_boot.contains("__Boot.setPhase(\"hydrating\")"));
    assert!(client_boot.contains("__Boot.beginStarting()"));
    assert!(client_boot.contains("__Boot.finishStarting()"));
    assert!(client_boot.contains("__Boot.fail(__initErr)"));

    // default.project.json, sourcemap.json, and .luaurc must have NO ReplicatedFirst / @first
    let proj: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&res.emitted.project_json).unwrap()).unwrap();
    assert!(proj["tree"].get("ReplicatedFirst").is_none());

    let luaurc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join(".luaurc")).unwrap()).unwrap();
    assert!(luaurc["aliases"].get("first").is_none());

    let studio_instructions = StudioScriptSyncAdapter::instructions(out_dir);
    assert!(!studio_instructions.contains("ReplicatedFirst"));
}

#[test]
fn first_realm_without_boot_emits_launcher_and_helpers_without_boot_module() {
    let tmp = TempDir::new().unwrap();
    write_file(
        tmp.path(),
        "rogrid.toml",
        r#"
[project]
name = "first-no-boot"
sync = "rojo"
package_manager = "none"
"#,
    );
    write_file(
        tmp.path(),
        "src/first/Theme.luau",
        r#"--!strict
return { Accent = Color3.fromRGB(0, 170, 255) }
"#,
    );
    write_file(
        tmp.path(),
        "src/first/main.luau",
        r#"--!strict
local Theme = require("@first/Theme")
local _ = Theme.Accent
"#,
    );
    write_file(
        tmp.path(),
        "src/client/main.luau",
        r#"--!strict
local Theme = require("@first/Theme")
local _ = Theme.Accent
"#,
    );

    let res = check_project(tmp.path()).expect("src/first without @rogrid/boot should compile");
    let out_dir = &res.emitted.out_dir;

    assert!(
        out_dir
            .join("ReplicatedFirst/RoGrid/RoGridFirst.client.luau")
            .is_file()
    );
    assert!(
        out_dir
            .join("ReplicatedFirst/RoGrid/First/main.luau")
            .is_file()
    );
    assert!(
        out_dir
            .join("ReplicatedFirst/RoGrid/First/Theme.luau")
            .is_file()
    );
    assert!(!out_dir.join("ReplicatedFirst/RoGrid/boot.luau").exists());
    assert!(
        !out_dir
            .join("ReplicatedStorage/RoGrid/Modules/boot.luau")
            .exists()
    );

    // RoGridBoot.client.luau stays lightweight when @rogrid/boot is unused
    let client_boot = fs::read_to_string(
        out_dir.join("StarterPlayer/StarterPlayerScripts/RoGrid/RoGridBoot.client.luau"),
    )
    .unwrap();
    assert!(!client_boot.contains("__Boot"));

    // Both src/first and src/client rewrite @first/Theme -> @game/ReplicatedFirst/RoGrid/First/Theme
    let first_main =
        fs::read_to_string(out_dir.join("ReplicatedFirst/RoGrid/First/main.luau")).unwrap();
    assert!(first_main.contains("require(\"@game/ReplicatedFirst/RoGrid/First/Theme\")"));
    assert!(first_main.trim_end().ends_with("return nil"));

    let client_main = fs::read_to_string(
        out_dir.join("StarterPlayer/StarterPlayerScripts/RoGrid/Client/main.luau"),
    )
    .unwrap();
    assert!(client_main.contains("require(\"@game/ReplicatedFirst/RoGrid/First/Theme\")"));

    let first_launcher =
        fs::read_to_string(out_dir.join("ReplicatedFirst/RoGrid/RoGridFirst.client.luau")).unwrap();
    // Descendants under ReplicatedFirst/RoGrid: RoGridFirst, First, First/main, First/Theme = 4
    assert!(first_launcher.contains("#__parent:GetDescendants() < 4"));
    assert!(!first_launcher.contains("WaitForChild(\"boot\")"));
    assert!(first_launcher.contains("require(\"./First/main\")"));

    // ReplicatedFirst in default.project.json mounts only the dedicated RoGrid folder (never service-root $path)
    let proj: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&res.emitted.project_json).unwrap()).unwrap();
    let rf = &proj["tree"]["ReplicatedFirst"];
    assert_eq!(rf["$className"], "ReplicatedFirst");
    assert_eq!(rf["$ignoreUnknownInstances"], true);
    assert!(rf.get("$path").is_none());
    assert_eq!(rf["RoGrid"]["$path"], "out/ReplicatedFirst/RoGrid");

    let luaurc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tmp.path().join(".luaurc")).unwrap()).unwrap();
    assert_eq!(luaurc["aliases"]["first"], "src/first");

    let studio_instructions = StudioScriptSyncAdapter::instructions(out_dir);
    assert!(studio_instructions.contains("ReplicatedFirst"));
}

#[test]
fn first_realm_with_boot_shares_singleton_preserves_tree_assets_builds_and_ejects() {
    let tmp = TempDir::new().unwrap();
    write_file(
        tmp.path(),
        "rogrid.toml",
        r#"
[project]
name = "first-with-boot"
sync = "rojo"
package_manager = "none"

[tree.ReplicatedFirst.LoadingGui]
"$path" = "assets/LoadingGui"
"#,
    );
    write_file(
        tmp.path(),
        "assets/LoadingGui/init.meta.json",
        r#"{ "className": "ScreenGui" }"#,
    );
    write_file(
        tmp.path(),
        "src/first/ui/Splash.luau",
        r#"--!strict
local Splash = {}
function Splash.show() end
function Splash.hide() end
return Splash
"#,
    );
    write_file(
        tmp.path(),
        "src/first/main.luau",
        r#"--!strict
local Boot = require("@rogrid/boot")
local Splash = require("@first/ui/Splash")

Splash.show()
local ok, _reason = Boot.waitUntilReady(15)
if ok then
	Splash.hide()
end
"#,
    );
    write_file(
        tmp.path(),
        "src/client/main.luau",
        r#"--!strict
local Boot = require("@rogrid/boot")
local Splash = require("@first/ui/Splash")

Boot.hold(function()
	local _ = Splash
end)
Boot.onReady(function()
	print("client ready")
end)
"#,
    );

    let res = check_project(tmp.path()).expect("first + boot + tree child should compile");
    let out_dir = &res.emitted.out_dir;

    // Single shared boot module in ReplicatedFirst/RoGrid/boot.luau (not duplicated in ReplicatedStorage)
    assert!(out_dir.join("ReplicatedFirst/RoGrid/boot.luau").is_file());
    assert!(
        !out_dir
            .join("ReplicatedStorage/RoGrid/Modules/boot.luau")
            .exists()
    );

    // All 3 scripts require the exact same singleton path
    let first_main =
        fs::read_to_string(out_dir.join("ReplicatedFirst/RoGrid/First/main.luau")).unwrap();
    let client_main = fs::read_to_string(
        out_dir.join("StarterPlayer/StarterPlayerScripts/RoGrid/Client/main.luau"),
    )
    .unwrap();
    let client_boot = fs::read_to_string(
        out_dir.join("StarterPlayer/StarterPlayerScripts/RoGrid/RoGridBoot.client.luau"),
    )
    .unwrap();
    for src in [&first_main, &client_main, &client_boot] {
        assert!(src.contains("\"@game/ReplicatedFirst/RoGrid/boot\""));
    }

    // Descendant count under ReplicatedFirst/RoGrid: RoGridFirst, boot, First, First/ui, First/ui/Splash, First/main = 6
    let first_launcher =
        fs::read_to_string(out_dir.join("ReplicatedFirst/RoGrid/RoGridFirst.client.luau")).unwrap();
    assert!(first_launcher.contains("#__parent:GetDescendants() < 6"));
    assert!(first_launcher.contains("__parent:WaitForChild(\"boot\")"));

    // default.project.json merges LoadingGui cleanly alongside RoGrid
    let proj: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&res.emitted.project_json).unwrap()).unwrap();
    let rf = &proj["tree"]["ReplicatedFirst"];
    assert_eq!(rf["$ignoreUnknownInstances"], true);
    assert_eq!(rf["RoGrid"]["$path"], "out/ReplicatedFirst/RoGrid");
    assert_eq!(rf["LoadingGui"]["$path"], "../assets/LoadingGui");

    // sourcemap.json includes ReplicatedFirst/{RoGrid/{First, boot}, LoadingGui}
    let sm: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&res.emitted.sourcemap_json).unwrap()).unwrap();
    let rf_sm = sm["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "ReplicatedFirst")
        .expect("sourcemap should contain ReplicatedFirst");
    let rf_names: Vec<&str> = rf_sm["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["name"].as_str())
        .collect();
    assert!(rf_names.contains(&"RoGrid"));
    assert!(rf_names.contains(&"LoadingGui"));
    let rf_rogrid = rf_sm["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "RoGrid")
        .unwrap();
    let rf_rogrid_names: Vec<&str> = rf_rogrid["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["name"].as_str())
        .collect();
    assert!(rf_rogrid_names.contains(&"First"));
    assert!(rf_rogrid_names.contains(&"boot"));

    // Real Rojo build & standalone eject both succeed
    let built = build_project(tmp.path(), None).expect("project with src/first should build .rbxl");
    assert!(built.output_path.exists());

    let ejected = eject_project(
        tmp.path(),
        EjectOptions {
            force: false,
            wire: None,
            place: None,
        },
    )
    .expect("project with src/first + @rogrid/boot should eject cleanly");
    assert!(
        ejected
            .ejected_dir
            .join("ReplicatedFirst/RoGrid/boot.luau")
            .is_file()
    );
    let ejected_proj: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&ejected.project_json).unwrap()).unwrap();
    assert_eq!(
        ejected_proj["tree"]["ReplicatedFirst"]["RoGrid"]["$path"],
        "ejected/ReplicatedFirst/RoGrid"
    );
}

#[test]
fn first_realm_enforces_compile_time_boundaries_and_deadlock_checks() {
    // 1. Disallowed imports inside src/first/
    let tmp = TempDir::new().unwrap();
    write_file(
        tmp.path(),
        "rogrid.toml",
        "[project]\nname = \"first-rules\"\nsync = \"rojo\"\npackage_manager = \"none\"\n",
    );
    write_file(tmp.path(), "src/shared/Types.luau", "return {}\n");
    write_file(tmp.path(), "src/server/Secret.luau", "return {}\n");
    write_file(tmp.path(), "src/client/Hud.luau", "return {}\n");
    write_file(tmp.path(), "Packages/Vide.luau", "return {}\n");
    write_file(
        tmp.path(),
        "src/first/main.luau",
        r#"--!strict
local _R = require("@rogrid")
local _V = require("@rogrid/vide")
local _S = require("@shared/Types")
local _P = require("@packages/Vide")
local _Srv = require("@server/Secret")
local _Cli = require("@client/Hud")
local _Net = require("@net/server/Secret")
"#,
    );

    let diags = check_project(tmp.path())
        .err()
        .expect("unsafe imports in src/first must fail");
    let cross_count = diags
        .iter()
        .filter(|d| d.code == codes::IMPORT_CROSS_REALM)
        .count();
    assert_eq!(
        cross_count, 7,
        "expected 7 cross-realm errors in src/first/main.luau, got: {diags:#?}"
    );

    // 2. Forbid @first/main from client, forbid top-level Boot.waitUntilReady() in client,
    //    forbid *.client.luau in src/first/, forbid @rogrid/boot & @first/* in server/shared
    let tmp2 = TempDir::new().unwrap();
    write_file(
        tmp2.path(),
        "rogrid.toml",
        "[project]\nname = \"first-deadlocks\"\nsync = \"rojo\"\npackage_manager = \"none\"\n",
    );
    write_file(
        tmp2.path(),
        "src/first/main.luau",
        "--!strict\nprint('hi')\n",
    );
    write_file(
        tmp2.path(),
        "src/first/Extra.client.luau",
        "--!strict\nprint('rogue')\n",
    );
    write_file(
        tmp2.path(),
        "src/client/main.luau",
        r#"--!strict
local Boot = require("@rogrid/boot")
local _Main = require("@first/main")
local _ok = Boot.waitUntilReady()
-- Allowed inside a spawned closure:
task.spawn(function()
	Boot.waitUntilReady()
end)
"#,
    );
    write_file(
        tmp2.path(),
        "src/server/main.luau",
        r#"--!strict
local _Boot = require("@rogrid/boot")
local _First = require("@first/main")
"#,
    );

    let diags2 = check_project(tmp2.path())
        .err()
        .expect("invalid first/boot usage must fail");
    assert!(
        diags2
            .iter()
            .any(|d| d.code == codes::API_DISALLOWED_REALM
                && d.message.contains("Extra.client.luau")),
        "should reject *.client.luau inside src/first/: {diags2:#?}"
    );
    assert!(
        diags2
            .iter()
            .any(|d| d.code == codes::IMPORT_CROSS_REALM && d.message.contains("@first/main")),
        "should reject requiring @first/main: {diags2:#?}"
    );
    assert!(
        diags2.iter().any(|d| {
            d.code == codes::API_DISALLOWED_REALM && d.message.contains("waitUntilReady")
        }),
        "should reject top-level Boot.waitUntilReady() inside src/client/: {diags2:#?}"
    );
    // Ensure the call inside task.spawn(function() ... end) did NOT produce a second deadlock error
    let wait_errs = diags2
        .iter()
        .filter(|d| d.message.contains("waitUntilReady"))
        .count();
    assert_eq!(wait_errs, 1, "only top-level waitUntilReady should error");
    assert!(
        diags2
            .iter()
            .any(|d| d.code == codes::IMPORT_CROSS_REALM && d.message.contains("@rogrid/boot")),
        "server cannot import @rogrid/boot: {diags2:#?}"
    );
}

#[test]
fn first_realm_tree_conflict_diagnostics_and_dev_overlay_pause() {
    // 1. Helper-only src/first/Theme.luau activates the first realm without requiring main.luau
    let helper_only = TempDir::new().unwrap();
    write_file(
        helper_only.path(),
        "rogrid.toml",
        "[project]\nname = \"helper-only-first\"\nsync = \"rojo\"\npackage_manager = \"none\"\n",
    );
    write_file(
        helper_only.path(),
        "src/first/Theme.luau",
        "--!strict\nreturn { Title = 'Demo' }\n",
    );
    write_file(
        helper_only.path(),
        "src/client/main.luau",
        "--!strict\nlocal Theme = require(\"@first/Theme\")\nlocal _ = Theme.Title\n",
    );
    let helper_res =
        check_project(helper_only.path()).expect("helper-only src/first should compile");
    assert!(
        helper_res
            .emitted
            .out_dir
            .join("ReplicatedFirst/RoGrid/First/Theme.luau")
            .is_file()
    );
    assert!(
        !helper_res
            .emitted
            .out_dir
            .join("ReplicatedFirst/RoGrid/RoGridFirst.client.luau")
            .exists(),
        "no RoGridFirst launcher should be emitted without src/first/main.luau"
    );

    // 2. [tree.ReplicatedFirst] "$path" = "src/first" fails clearly when src/first/ is active
    let conflict = TempDir::new().unwrap();
    write_file(
        conflict.path(),
        "rogrid.toml",
        r#"
[project]
name = "conflict-tree-first"
sync = "rojo"
package_manager = "none"
[tree.ReplicatedFirst]
"$path" = "src/first"
"#,
    );
    write_file(
        conflict.path(),
        "src/first/Theme.luau",
        "--!strict\nreturn {}\n",
    );
    let err = RoGridConfig::load_from_dir(conflict.path())
        .expect_err("conflicting [tree.ReplicatedFirst] $path + src/first must fail");
    assert_eq!(err.code, codes::CONFIG_INVALID);
    assert!(err.message.contains("[tree.ReplicatedFirst]"));

    // 2b. Setting `[paths] first = "src/ReplicatedFirst"` when empty/missing stays inactive and emits nothing
    let empty_first = TempDir::new().unwrap();
    write_file(
        empty_first.path(),
        "rogrid.toml",
        r#"
[project]
name = "empty-custom-first"
sync = "rojo"
package_manager = "none"
[paths]
first = "src/ReplicatedFirst"
"#,
    );
    write_file(
        empty_first.path(),
        "src/client/main.luau",
        "--!strict\nprint('ok')\n",
    );
    let empty_res =
        check_project(empty_first.path()).expect("empty custom paths.first must stay inactive");
    assert!(
        !empty_res.emitted.out_dir.join("ReplicatedFirst").exists(),
        "empty paths.first must emit nothing into ReplicatedFirst"
    );

    // 3. Dev error overlay pauses ReplicatedFirst/RoGrid/RoGridFirst.client.luau too, and custom paths.first triggers watcher
    let dev_tmp = TempDir::new().unwrap();
    write_file(
        dev_tmp.path(),
        "rogrid.toml",
        r#"
[project]
name = "dev-first"
sync = "rojo"
package_manager = "none"
[paths]
first = "custom_first"
"#,
    );
    write_file(
        dev_tmp.path(),
        "custom_first/main.luau",
        "--!strict\nprint('booting')\n",
    );
    let cfg = RoGridConfig::load_from_dir(dev_tmp.path()).unwrap();
    assert!(should_trigger_rebuild_with_config(
        dev_tmp.path(),
        &dev_tmp.path().join("custom_first/main.luau"),
        Some(&cfg),
    ));

    let first_cycle = run_build_cycle(dev_tmp.path());
    assert!(matches!(first_cycle, BuildCycleOutcome::Ok { .. }));
    let rf_boot = dev_tmp
        .path()
        .join(".rogrid/out/ReplicatedFirst/RoGrid/RoGridFirst.client.luau");
    assert!(rf_boot.is_file());
    assert!(
        fs::read_to_string(&rf_boot)
            .unwrap()
            .contains("./First/main")
    );

    // Break build -> error overlay pauses RoGridFirst.client.luau
    write_file(dev_tmp.path(), "custom_first/main.luau", "local x = (\n");
    let broken = run_build_cycle(dev_tmp.path());
    match broken {
        BuildCycleOutcome::Err { diagnostics, .. } => {
            write_studio_error_overlay(dev_tmp.path(), &diagnostics).unwrap();
        }
        BuildCycleOutcome::Ok { .. } => panic!("expected failed cycle"),
    }
    let paused = fs::read_to_string(&rf_boot).unwrap();
    assert!(
        paused.contains("boot paused while build has compile errors"),
        "dev error overlay must pause ReplicatedFirst/RoGrid/RoGridFirst.client.luau"
    );
}

#[test]
fn security_audit_regressions_m1_m2_m4_l3_l6_l7() {
    // M1: [tree] cannot hijack managed RoGrid containers or map server/ServerPackages/.rogrid to clients
    for (label, extra_toml) in [
        (
            "hijack ReplicatedFirst.RoGrid",
            "[tree.ReplicatedFirst.RoGrid]\n\"$path\" = \"assets/evil\"\n",
        ),
        (
            "hijack ReplicatedStorage.RoGrid",
            "[tree.ReplicatedStorage.RoGrid]\n\"$path\" = \"assets/evil\"\n",
        ),
        (
            "hijack ServerScriptService.RoGrid",
            "[tree.ServerScriptService.RoGrid]\n\"$path\" = \"assets/evil\"\n",
        ),
        (
            "leak server via ReplicatedFirst.Assets",
            "[tree.ReplicatedFirst.Assets]\n\"$path\" = \"src/server\"\n",
        ),
        (
            "leak ServerPackages via ReplicatedStorage",
            "[tree.ReplicatedStorage.Leaked]\n\"$path\" = \"ServerPackages\"\n",
        ),
        (
            "leak .rogrid via Workspace",
            "[tree.Workspace.Leaked]\n\"$path\" = \".rogrid/out\"\n",
        ),
    ] {
        let tmp = TempDir::new().unwrap();
        write_file(
            tmp.path(),
            "rogrid.toml",
            &format!(
                "[project]\nname = \"m1\"\nsync = \"rojo\"\npackage_manager = \"none\"\n{extra_toml}"
            ),
        );
        write_file(tmp.path(), "src/first/main.luau", "--!strict\nprint(1)\n");
        let err = RoGridConfig::load_from_dir(tmp.path())
            .expect_err(&format!("M1 case `{label}` must be rejected"));
        assert_eq!(err.code, codes::CONFIG_INVALID, "case `{label}`");
    }

    // M2: realm paths cannot overlap ServerPackages, Packages, .rogrid, or ejected
    for bad_first in [
        "ServerPackages",
        "Packages",
        ".rogrid/out/ServerScriptService/RoGrid/Server",
        "ejected/ServerScriptService",
    ] {
        let tmp = TempDir::new().unwrap();
        write_file(
            tmp.path(),
            "rogrid.toml",
            &format!(
                "[project]\nname = \"m2\"\nsync = \"rojo\"\npackage_manager = \"none\"\n[paths]\nfirst = \"{bad_first}\"\n"
            ),
        );
        let err = RoGridConfig::load_from_dir(tmp.path())
            .expect_err(&format!("M2 bad paths.first `{bad_first}` must fail"));
        assert_eq!(err.code, codes::CONFIG_INVALID);
    }

    // M4 + L6 + L7: aliased Boot.waitUntilReady, pcall(Boot.waitUntilReady), @first/main/,
    // @game/ReplicatedStorage/... in src/first/, and *.plugin.luau in src/first/
    let tmp = TempDir::new().unwrap();
    write_file(
        tmp.path(),
        "rogrid.toml",
        "[project]\nname = \"m4-l6-l7\"\nsync = \"rojo\"\npackage_manager = \"none\"\n",
    );
    write_file(
        tmp.path(),
        "src/first/main.luau",
        r#"--!strict
local _Bad = require("@game/ReplicatedStorage/RoGrid/Shared/Types")
"#,
    );
    write_file(
        tmp.path(),
        "src/first/Tool.plugin.luau",
        "--!strict\nprint(1)\n",
    );
    write_file(
        tmp.path(),
        "src/client/main.luau",
        r#"--!strict
local Boot = require("@rogrid/boot")
local _Slash = require("@first/main/")
local B2 = Boot
B2.waitUntilReady()
local w = Boot.waitUntilReady
w()
pcall(Boot.waitUntilReady)
"#,
    );
    let diags = check_project(tmp.path())
        .err()
        .expect("M4/L6/L7 bypasses must all fail");
    assert!(
        diags
            .iter()
            .any(|d| d.code == codes::IMPORT_CROSS_REALM && d.message.contains("ReplicatedStorage")),
        "L6: @game/ReplicatedStorage in src/first must fail: {diags:#?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == codes::IMPORT_CROSS_REALM && d.message.contains("@first/main/")),
        "L6: @first/main/ trailing slash must fail: {diags:#?}"
    );
    assert!(
        diags.iter().any(
            |d| d.code == codes::API_DISALLOWED_REALM && d.message.contains("Tool.plugin.luau")
        ),
        "L7: *.plugin.luau in src/first must fail: {diags:#?}"
    );
    let wait_errs = diags
        .iter()
        .filter(|d| d.code == codes::API_DISALLOWED_REALM && d.message.contains("waitUntilReady"))
        .count();
    assert_eq!(
        wait_errs, 3,
        "M4: expected 3 top-level waitUntilReady errors (B2, w, pcall), got {wait_errs}: {diags:#?}"
    );

    // L3: RoGridFirst.client.luau emits a bounded deadline warning instead of an unbounded wait
    let l3 = TempDir::new().unwrap();
    write_file(
        l3.path(),
        "rogrid.toml",
        "[project]\nname = \"l3\"\nsync = \"rojo\"\npackage_manager = \"none\"\n",
    );
    write_file(l3.path(), "src/first/main.luau", "--!strict\nprint(1)\n");
    let res = check_project(l3.path()).expect("clean first project compiles");
    let launcher = fs::read_to_string(
        res.emitted
            .out_dir
            .join("ReplicatedFirst/RoGrid/RoGridFirst.client.luau"),
    )
    .unwrap();
    assert!(launcher.contains("__deadline = os.clock() + 5"));
    assert!(launcher.contains("Timed out waiting for ReplicatedFirst/RoGrid descendants"));
}
