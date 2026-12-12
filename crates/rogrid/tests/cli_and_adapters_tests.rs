use std::fs;
use std::process::Command;

use rogrid::adapters::{create_sync_backend, parse_semver_triple};
use rogrid::config::{PackageManagerKind, RoGridConfig, SyncBackendKind};
use rogrid::dev::{
    BuildCycleOutcome, CLIENT_ERROR_OVERLAY_REL, DevOptions, SERVER_ERROR_OVERLAY_REL,
    run_build_cycle, run_dev, should_trigger_rebuild,
};
use rogrid::diagnostics::codes;
use rogrid::eject::{EjectOptions, eject_project};
use rogrid::init::{InitOptions, init_project};
use rogrid::{build_project, check_project};
use tempfile::TempDir;

mod common;
use common::write_file;

#[test]
fn init_scaffolds_project_vscode_settings_stubs_and_builds_rbxl() {
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("my-awesome-game");

    let res = init_project(InitOptions {
        target_dir: target.clone(),
        name: Some("my-awesome-game".to_string()),
        sync: Some(SyncBackendKind::Rojo),
        pm: Some(PackageManagerKind::None),
        yes: true,
    })
    .expect("init_project should succeed");

    assert_eq!(res.project_name, "my-awesome-game");
    assert!(target.join("rogrid.toml").exists());
    assert!(target.join(".gitignore").exists());
    assert!(target.join(".luaurc").exists());
    assert!(target.join(".rogrid/default.project.json").exists());
    assert!(target.join(".rogrid/sourcemap.json").exists());
    assert!(target.join(".rogrid/stubs/rogrid/init.luau").exists());
    assert!(target.join(".rogrid/stubs/net/server/Hello.luau").exists());
    assert!(target.join(".rogrid/stubs/net/client/Banner.luau").exists());

    // Verify `.vscode/settings.json` hides `.rogrid/out/` and wires Luau-LSP sourcemap
    let vscode: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(target.join(".vscode/settings.json")).unwrap())
            .unwrap();
    assert_eq!(
        vscode["luau-lsp.sourcemap.sourcemapFile"],
        ".rogrid/sourcemap.json"
    );
    assert_eq!(vscode["luau-lsp.sourcemap.autogenerate"], false);
    assert_eq!(
        vscode["luau-lsp.ignoreGlobs"],
        serde_json::json!([
            ".rogrid/out/**",
            ".rogrid/.staging-*/**",
            "Packages/**",
            "ServerPackages/**"
        ])
    );
    assert_eq!(vscode["search.exclude"]["**/.rogrid/out"], true);
    assert_eq!(vscode["files.watcherExclude"]["**/.rogrid/out/**"], true);

    // Refuses to overwrite existing rogrid.toml
    let second = init_project(InitOptions {
        target_dir: target.clone(),
        name: None,
        sync: None,
        pm: None,
        yes: true,
    });
    assert!(
        second.is_err(),
        "re-initializing existing project must fail"
    );

    // End-to-end `rogrid check` and `rogrid build` via real Rojo
    check_project(&target).expect("initialized project should pass check");
    let built = build_project(&target, None).expect("initialized project should build .rbxl");
    assert!(built.output_path.exists());
    assert!(fs::metadata(&built.output_path).unwrap().len() > 1000);
}

#[test]
fn init_writes_package_manager_luau_lsp_ignore_globs_without_clobbering_existing() {
    // 1. Pesde project merges package ignoreGlobs with existing user entries
    let pesde_tmp = TempDir::new().unwrap();
    let pesde_target = pesde_tmp.path().join("pesde-app");
    write_file(
        &pesde_target,
        ".vscode/settings.json",
        r#"{
  "editor.tabSize": 2,
  "luau-lsp.ignoreGlobs": ["custom_vendor/**", "roblox_packages/**"]
}
"#,
    );

    init_project(InitOptions {
        target_dir: pesde_target.clone(),
        name: Some("pesde-app".to_string()),
        sync: Some(SyncBackendKind::Rojo),
        pm: Some(PackageManagerKind::Pesde),
        yes: true,
    })
    .expect("pesde init should succeed");

    let pesde_vscode: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(pesde_target.join(".vscode/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(pesde_vscode["editor.tabSize"], 2);
    assert_eq!(
        pesde_vscode["luau-lsp.ignoreGlobs"],
        serde_json::json!([
            "custom_vendor/**",
            "roblox_packages/**",
            ".rogrid/out/**",
            ".rogrid/.staging-*/**",
            "roblox_server_packages/**",
            "luau_packages/**"
        ])
    );

    // 2. Wally project adds Packages/** and ServerPackages/**
    let wally_tmp = TempDir::new().unwrap();
    let wally_target = wally_tmp.path().join("wally-app");
    init_project(InitOptions {
        target_dir: wally_target.clone(),
        name: Some("wally-app".to_string()),
        sync: Some(SyncBackendKind::Rojo),
        pm: Some(PackageManagerKind::Wally),
        yes: true,
    })
    .expect("wally init should succeed");

    let wally_vscode: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(wally_target.join(".vscode/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        wally_vscode["luau-lsp.ignoreGlobs"],
        serde_json::json!([
            ".rogrid/out/**",
            ".rogrid/.staging-*/**",
            "Packages/**",
            "ServerPackages/**"
        ])
    );
}

#[test]
fn eject_materializes_standalone_rojo_project_that_builds_without_rogrid_dir() {
    let tmp = TempDir::new().unwrap();
    let target = tmp.path().join("eject-test");

    init_project(InitOptions {
        target_dir: target.clone(),
        name: Some("eject-test".to_string()),
        sync: Some(SyncBackendKind::Rojo),
        pm: Some(PackageManagerKind::None),
        yes: true,
    })
    .unwrap();

    let ejected = eject_project(
        &target,
        EjectOptions {
            force: false,
            wire: None,
        },
    )
    .expect("eject should succeed");
    assert!(ejected.files_copied >= 10);
    assert!(target.join("default.project.json").exists());
    assert!(
        target
            .join("ejected/ReplicatedStorage/RoGrid/init.luau")
            .exists()
    );
    assert!(
        target
            .join("ejected/ServerScriptService/RoGridBoot.server.luau")
            .exists()
    );

    // Without --force, second eject refuses to overwrite
    assert!(
        eject_project(
            &target,
            EjectOptions {
                force: false,
                wire: None
            }
        )
        .is_err()
    );
    // With --force, overwrites cleanly
    assert!(
        eject_project(
            &target,
            EjectOptions {
                force: true,
                wire: None
            }
        )
        .is_ok()
    );

    // Delete `.rogrid/` completely and verify standalone `rojo build` STILL succeeds!
    fs::remove_dir_all(target.join(".rogrid")).unwrap();
    assert!(!target.join(".rogrid").exists());

    let out_rbxl = target.join("standalone.rbxl");
    let status = Command::new("rojo")
        .arg("build")
        .arg(target.join("default.project.json"))
        .arg("-o")
        .arg(&out_rbxl)
        .status()
        .expect("rojo must be installed");
    assert!(
        status.success(),
        "standalone ejected project must build via rojo"
    );
    assert!(out_rbxl.exists());
}

#[test]
fn dev_build_cycle_writes_studio_error_overlay_and_clears_on_recovery() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("dev-overlay-test");

    init_project(InitOptions {
        target_dir: root.clone(),
        name: Some("dev-overlay-test".to_string()),
        sync: Some(SyncBackendKind::Studio),
        pm: Some(PackageManagerKind::None),
        yes: true,
    })
    .unwrap();

    // 1. Healthy build -> no error overlay, real boot script active
    match run_build_cycle(&root) {
        BuildCycleOutcome::Ok { .. } => {}
        BuildCycleOutcome::Err { diagnostics, .. } => {
            panic!("expected healthy build, got: {diagnostics:#?}");
        }
    }
    assert!(!root.join(SERVER_ERROR_OVERLAY_REL).exists());
    assert!(!root.join(CLIENT_ERROR_OVERLAY_REL).exists());
    let good_boot =
        fs::read_to_string(root.join(".rogrid/out/ServerScriptService/RoGridBoot.server.luau"))
            .unwrap();
    assert!(good_boot.contains("RoGrid._internal.initServer(Schema)"));

    // 2. Introduce a compile error (import/cross-realm: client importing @server/Hello)
    let original_client_main = fs::read_to_string(root.join("src/client/main.luau")).unwrap();
    write_file(
        &root,
        "src/client/main.luau",
        r#"--!strict
local Hello = require("@server/Hello")
local _ = Hello
"#,
    );

    let dev_ok = run_dev(
        &root,
        DevOptions {
            no_sync: true,
            once: true,
            debounce_ms: 50,
            ..Default::default()
        },
    )
    .expect("run_dev --once should not panic");
    assert!(
        !dev_ok,
        "run_dev --once should return false on compile error"
    );

    // Verify Studio Error Overlay scripts exist with formatted import/cross-realm diagnostic;
    // client overlay is redacted to relative paths without server snippets.
    let server_overlay = fs::read_to_string(root.join(SERVER_ERROR_OVERLAY_REL)).unwrap();
    let client_overlay = fs::read_to_string(root.join(CLIENT_ERROR_OVERLAY_REL)).unwrap();
    assert!(server_overlay.contains("error("));
    assert!(server_overlay.contains(codes::IMPORT_CROSS_REALM));
    assert!(
        server_overlay
            .contains("https://rogrid.dev/docs/reference/error-codes/#import-cross-realm")
    );
    assert!(server_overlay.contains("@net/server/Hello"));
    assert!(client_overlay.contains("error("));
    assert!(client_overlay.contains(codes::IMPORT_CROSS_REALM));
    assert!(
        client_overlay
            .contains("https://rogrid.dev/docs/reference/error-codes/#import-cross-realm")
    );
    assert!(client_overlay.contains("@net/server/Hello"));
    assert!(client_overlay.contains("src/client/main.luau"));

    // Verify RoGridBoot is paused so stale code does NOT execute
    let paused_boot =
        fs::read_to_string(root.join(".rogrid/out/ServerScriptService/RoGridBoot.server.luau"))
            .unwrap();
    assert!(paused_boot.contains("boot paused"));
    assert!(!paused_boot.contains("initServer"));

    // 3. Fix the source file -> overlay is automatically cleared and boot restored!
    write_file(&root, "src/client/main.luau", &original_client_main);
    let recovered = run_dev(
        &root,
        DevOptions {
            no_sync: true,
            once: true,
            debounce_ms: 50,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(recovered, "run_dev --once should succeed after fix");
    assert!(!root.join(SERVER_ERROR_OVERLAY_REL).exists());
    assert!(!root.join(CLIENT_ERROR_OVERLAY_REL).exists());
    let restored_boot =
        fs::read_to_string(root.join(".rogrid/out/ServerScriptService/RoGridBoot.server.luau"))
            .unwrap();
    assert!(restored_boot.contains("RoGrid._internal.initServer(Schema)"));
}

#[test]
fn watcher_filter_ignores_generated_and_vcs_paths() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Must trigger rebuild
    assert!(should_trigger_rebuild(
        root,
        &root.join("src/server/Lobby.luau")
    ));
    assert!(should_trigger_rebuild(root, &root.join("rogrid.toml")));
    assert!(should_trigger_rebuild(
        root,
        &root.join("Packages/Signal/init.luau")
    ));
    assert!(should_trigger_rebuild(
        root,
        &root.join("roblox_packages/Promise.luau")
    ));

    // Must NOT trigger rebuild (prevents infinite rebuild loops!)
    assert!(!should_trigger_rebuild(
        root,
        &root.join(".rogrid/out/ServerScriptService/RoGridBoot.server.luau")
    ));
    assert!(!should_trigger_rebuild(
        root,
        &root.join(".rogrid/sourcemap.json")
    ));
    assert!(!should_trigger_rebuild(root, &root.join(".luaurc")));
    assert!(!should_trigger_rebuild(root, &root.join(".git/index")));
    assert!(!should_trigger_rebuild(
        root,
        &root.join("target/debug/rogrid.exe")
    ));
    assert!(!should_trigger_rebuild(
        root,
        &root.join(".vscode/settings.json")
    ));
    assert!(!should_trigger_rebuild(root, &root.join("my-game.rbxl")));
    assert!(!should_trigger_rebuild(
        root,
        &root.join("ejected/default.project.json")
    ));
}

#[test]
fn pesde_and_wally_package_adapters_wire_aliases_rewriter_and_project_json() {
    // 1. Pesde adapter
    let pesde_dir = TempDir::new().unwrap();
    write_file(
        pesde_dir.path(),
        "rogrid.toml",
        r#"
sync = "studio"
package_manager = "pesde"

[project]
name = "pesde-game"
"#,
    );
    write_file(
        pesde_dir.path(),
        "roblox_packages/Signal.luau",
        "return {}\n",
    );
    write_file(
        pesde_dir.path(),
        "roblox_server_packages/DataStore.luau",
        "return {}\n",
    );
    write_file(
        pesde_dir.path(),
        "src/server/main.luau",
        r#"--!strict
local Signal = require("@packages/Signal")
local DataStore = require("@serverpackages/DataStore")
local _ = Signal
local _ = DataStore
"#,
    );

    let cfg = RoGridConfig::load_from_dir(pesde_dir.path()).unwrap();
    assert_eq!(cfg.sync, SyncBackendKind::Studio);
    assert_eq!(cfg.package_manager, PackageManagerKind::Pesde);

    let res = check_project(pesde_dir.path()).expect("pesde project should compile");
    let luaurc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(pesde_dir.path().join(".luaurc")).unwrap())
            .unwrap();
    assert_eq!(luaurc["aliases"]["packages"], "roblox_packages");
    assert_eq!(
        luaurc["aliases"]["serverpackages"],
        "roblox_server_packages"
    );

    let proj: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(res.emitted.project_json).unwrap()).unwrap();
    assert_eq!(
        proj["tree"]["ReplicatedStorage"]["Packages"]["$path"],
        "../roblox_packages"
    );
    assert_eq!(
        proj["tree"]["ServerStorage"]["ServerPackages"]["$path"],
        "../roblox_server_packages"
    );

    let out_main = fs::read_to_string(
        pesde_dir
            .path()
            .join(".rogrid/out/ServerScriptService/Server/main.luau"),
    )
    .unwrap();
    assert!(out_main.contains("require(\"@game/ReplicatedStorage/Packages/Signal\")"));
    assert!(out_main.contains("require(\"@game/ServerStorage/ServerPackages/DataStore\")"));

    // 2. Wally adapter
    let wally_dir = TempDir::new().unwrap();
    write_file(
        wally_dir.path(),
        "rogrid.toml",
        r#"
sync = "rojo"
package_manager = "wally"

[project]
name = "wally-game"
"#,
    );
    write_file(wally_dir.path(), "Packages/Promise.luau", "return {}\n");
    write_file(
        wally_dir.path(),
        "ServerPackages/ProfileStore.luau",
        "return {}\n",
    );
    write_file(
        wally_dir.path(),
        "src/server/main.luau",
        r#"--!strict
local Promise = require("@packages/Promise")
local ProfileStore = require("@serverpackages/ProfileStore")
local _ = Promise
local _ = ProfileStore
"#,
    );

    check_project(wally_dir.path()).expect("wally project should compile");
    let wally_luaurc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(wally_dir.path().join(".luaurc")).unwrap())
            .unwrap();
    assert_eq!(wally_luaurc["aliases"]["packages"], "Packages");
    assert_eq!(wally_luaurc["aliases"]["serverpackages"], "ServerPackages");
}

#[test]
fn studio_sync_adapter_and_semver_parsing() {
    let tmp = TempDir::new().unwrap();
    let out_dir = tmp.path().join(".rogrid/out");
    let proj_json = tmp.path().join(".rogrid/default.project.json");

    let studio = create_sync_backend(SyncBackendKind::Studio);
    let (mut proc_handle, _banner) = studio
        .start_dev(&proj_json, &out_dir, None)
        .expect("studio start_dev should succeed");
    assert!(!proc_handle.is_running());
    assert!(out_dir.join("ReplicatedStorage").exists());
    assert!(out_dir.join("ServerScriptService").exists());
    assert!(out_dir.join("StarterPlayer/StarterPlayerScripts").exists());

    assert_eq!(parse_semver_triple("Rojo 7.7.0"), Some((7, 7, 0)));
    assert_eq!(parse_semver_triple("Rojo 7.7.1"), Some((7, 7, 1)));
    assert_eq!(parse_semver_triple("v7.8.2-rc.1"), Some((7, 8, 2)));
    assert_eq!(parse_semver_triple("unknown"), None);
}

#[test]
fn incremental_emit_preserves_realm_dirs_skips_unchanged_and_removes_stale() {
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"inc-emit\"\n",
    );
    write_file(
        dir.path(),
        "src/server/Alpha.luau",
        "--!strict\nlocal RoGrid = require(\"@rogrid\")\nlocal Alpha = {}\nAlpha.ping = RoGrid.event(function(_p: Player) end)\nreturn Alpha\n",
    );
    write_file(
        dir.path(),
        "src/server/Beta.luau",
        "--!strict\nlocal Beta = {}\nreturn Beta\n",
    );
    write_file(
        dir.path(),
        "src/shared/Const.luau",
        "--!strict\nreturn { X = 1 }\n",
    );

    let first = check_project(dir.path()).expect("first check ok");
    assert!(
        first
            .emitted
            .out_dir
            .join("ServerScriptService/Server/Alpha.luau")
            .is_file()
    );
    assert!(
        first
            .emitted
            .out_dir
            .join("ServerScriptService/Server/Beta.luau")
            .is_file()
    );
    let unchanged_shared = first
        .emitted
        .out_dir
        .join("ReplicatedStorage/Shared/Const.luau");
    let mtime_before = fs::metadata(&unchanged_shared).unwrap().modified().unwrap();

    // Sleep briefly so a rewrite would visibly advance the mtime, then delete Beta and rebuild.
    std::thread::sleep(std::time::Duration::from_millis(50));
    fs::remove_file(dir.path().join("src/server/Beta.luau")).unwrap();
    write_file(
        dir.path(),
        "src/server/Alpha.luau",
        "--!strict\nlocal RoGrid = require(\"@rogrid\")\nlocal Alpha = {}\nAlpha.ping = RoGrid.event(function(_p: Player, n: number) local _ = n end)\nreturn Alpha\n",
    );

    let second = check_project(dir.path()).expect("second incremental check ok");
    assert!(
        !second
            .emitted
            .out_dir
            .join("ServerScriptService/Server/Beta.luau")
            .exists(),
        "stale deleted module must be removed on incremental emit"
    );
    assert!(
        second
            .emitted
            .out_dir
            .join("ServerScriptService/Server/Alpha.luau")
            .is_file(),
        "updated module must exist"
    );
    let mtime_after = fs::metadata(&unchanged_shared).unwrap().modified().unwrap();
    assert_eq!(
        mtime_before, mtime_after,
        "unchanged emitted file must not be rewritten unnecessarily"
    );
    // Preserved realm dirs remain present even when empty (e.g. StarterPlayerScripts/Client).
    assert!(
        second
            .emitted
            .out_dir
            .join("StarterPlayer/StarterPlayerScripts/Client")
            .is_dir(),
        "Rojo-mapped Client dir must remain intact across incremental emits"
    );
    // Case-only rename (`Const.luau` -> `const.luau`) must leave the new-cased output intact
    // on both case-sensitive (Linux) and case-insensitive (Windows/macOS) filesystems.
    fs::remove_file(dir.path().join("src/shared/Const.luau")).unwrap();
    write_file(
        dir.path(),
        "src/shared/const.luau",
        "--!strict\nreturn { X = 1 }\n",
    );
    let third = check_project(dir.path()).expect("case-only rename incremental check ok");
    let shared_dir = third.emitted.out_dir.join("ReplicatedStorage/Shared");
    let shared_names: Vec<String> = fs::read_dir(&shared_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(
        shared_names,
        vec!["const.luau".to_string()],
        "case-only rename must produce exact new casing without deleting the module"
    );

    // Staging directories must be cleaned up.
    for entry in fs::read_dir(dir.path().join(".rogrid")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().to_string();
        assert!(
            !name.starts_with(".staging-"),
            "leftover staging dir found: {name}"
        );
    }
}

#[test]
fn inspect_cli_positional_state_level_validation_init_and_wire_legend() {
    let bin = env!("CARGO_BIN_EXE_rogrid");
    let tmp = TempDir::new().unwrap();

    // 1. `rogrid inspect logs --level all` is rejected with valid enum values
    let bad_level = Command::new(bin)
        .args(["inspect", "logs", "--level", "all"])
        .output()
        .expect("failed to execute rogrid binary");
    assert!(
        !bad_level.status.success(),
        "`--level all` must exit non-zero"
    );
    let bad_level_stderr = String::from_utf8_lossy(&bad_level.stderr);
    assert!(
        bad_level_stderr.contains("error")
            && bad_level_stderr.contains("warning")
            && bad_level_stderr.contains("info")
            && bad_level_stderr.contains("output"),
        "expected valid levels in stderr:\n{bad_level_stderr}"
    );

    // 2. `rogrid inspect state Profile.data --path <dir>` accepts positional store
    //    and reports `inspect/error` (not `build/failed`) with the exact missing path
    let missing_companion = Command::new(bin)
        .args([
            "inspect",
            "state",
            "Profile.data",
            "--path",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("failed to execute rogrid binary");
    assert!(!missing_companion.status.success());
    let missing_stderr = String::from_utf8_lossy(&missing_companion.stderr);
    assert!(
        missing_stderr.contains("inspect/error"),
        "expected inspect/error diagnostic code:\n{missing_stderr}"
    );
    assert!(
        !missing_stderr.contains("build/failed"),
        "must not misclassify inspect errors as build/failed:\n{missing_stderr}"
    );
    assert!(
        missing_stderr.contains("companion.json"),
        "missing companion error must include path to companion.json:\n{missing_stderr}"
    );

    // 3. `rogrid init` uses `RoGrid.onPlayer`, has no `read ` in starter Types.luau,
    //    and `rogrid check` prints the WIRE legend with docs URL
    let proj = tmp.path().join("demo");
    let init_out = Command::new(bin)
        .args(["init", proj.to_str().unwrap(), "--yes"])
        .output()
        .expect("failed to execute rogrid init");
    assert!(
        init_out.status.success(),
        "rogrid init failed:\n{}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    let server_main = fs::read_to_string(proj.join("src/server/main.luau")).unwrap();
    assert!(
        server_main.contains("RoGrid.onPlayer"),
        "starter main.luau should use RoGrid.onPlayer:\n{server_main}"
    );
    assert!(
        !server_main.contains("PlayerAdded"),
        "starter main.luau should not use raw PlayerAdded:\n{server_main}"
    );
    let starter_types = fs::read_to_string(proj.join("src/shared/Types.luau")).unwrap();
    assert!(
        !starter_types.contains("read "),
        "starter Types.luau should not emit `read ` modifiers:\n{starter_types}"
    );

    let check_out = Command::new(bin)
        .args(["check", proj.to_str().unwrap()])
        .output()
        .expect("failed to execute rogrid check");
    assert!(check_out.status.success());
    let check_stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(
        check_stdout.contains("https://rogrid.dev/docs/reference/config/#network"),
        "rogrid check summary should include WIRE legend docs link:\n{check_stdout}"
    );
}

#[test]
fn tree_workspace_path_builds_rbxl_and_ejects_root_relative() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "tree-world-build"

[tree.Workspace]
"$className" = "Workspace"

[tree.Workspace.World]
"$path" = "assets/world"
"#,
    );
    write_file(
        root,
        "assets/world/TestPart.model.json",
        r#"{ "ClassName": "Part", "Properties": { "Anchored": true } }"#,
    );
    write_file(
        root,
        "src/server/main.luau",
        "--!strict\nprint(\"hello\")\n",
    );

    // 1. `rogrid build` builds cleanly with rebased `../assets/world` in `.rogrid/release.project.json`
    let build_res = build_project(root, Some(root.join("out.rbxl"))).expect("build must succeed");
    assert!(build_res.output_path.is_file());
    let release_json: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(root.join(".rogrid/release.project.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        release_json["tree"]["Workspace"]["World"]["$path"],
        "../assets/world"
    );

    // 2. `rogrid eject` keeps `$path` root-relative (`assets/world`) for root `default.project.json`
    let ejected = eject_project(
        root,
        EjectOptions {
            force: false,
            wire: None,
        },
    )
    .expect("eject must succeed");
    let ejected_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&ejected.project_json).unwrap()).unwrap();
    assert_eq!(
        ejected_json["tree"]["Workspace"]["World"]["$path"],
        "assets/world"
    );
    let rojo_status = Command::new("rojo")
        .arg("build")
        .arg(&ejected.project_json)
        .arg("-o")
        .arg(root.join("ejected.rbxl"))
        .status()
        .expect("run rojo build on ejected project");
    assert!(
        rojo_status.success(),
        "rojo build on ejected project with [tree] must succeed"
    );

    // 3. Removing a non-optional `[tree]` `$path` leaves `RoGridConfig::load_from_dir` working
    //    so `rogrid dev` watches for the directory (or its ancestor) to be recreated and recovers.
    fs::remove_dir_all(root.join("assets")).unwrap();
    assert!(
        RoGridConfig::load_from_dir(root).is_ok(),
        "missing [tree] target must not fail config load"
    );
    assert!(
        check_project(root).is_err(),
        "missing [tree] target must fail check_project"
    );
    assert!(should_trigger_rebuild(root, &root.join("assets")));
    assert!(should_trigger_rebuild(root, &root.join("assets/world")));
    assert!(!should_trigger_rebuild(
        root,
        &root.join("assets/world/TestPart.model.json")
    ));
}

fn find_sourcemap_path<'a>(
    node: &'a serde_json::Value,
    path: &[&str],
) -> Option<&'a serde_json::Value> {
    let mut current = node;
    for seg in path {
        let children = current.get("children")?.as_array()?;
        current = children
            .iter()
            .find(|c| c.get("name").and_then(|v| v.as_str()) == Some(*seg))?;
    }
    Some(current)
}

#[test]
fn client_boot_guards_loaded_and_client_folder() {
    // 1. Project with client modules waits for game.Loaded and PlayerScripts.Client before requires
    let with_client = TempDir::new().unwrap();
    write_file(
        with_client.path(),
        "rogrid.toml",
        "[project]\nname = \"boot-guard\"\n",
    );
    write_file(
        with_client.path(),
        "src/client/Banner.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Banner = {}
Banner.show = RoGrid.event(function(msg: string)
    local _ = msg
end)
return Banner
"#,
    );
    check_project(with_client.path()).expect("project with client module should compile");

    let boot = fs::read_to_string(
        with_client
            .path()
            .join(".rogrid/out/StarterPlayer/StarterPlayerScripts/RoGridBoot.client.luau"),
    )
    .unwrap();
    assert!(
        full_moon::parse(&boot).is_ok(),
        "generated RoGridBoot.client.luau must parse cleanly:\n{boot}"
    );
    let idx_loaded = boot
        .find("game.Loaded:Wait()")
        .expect("must wait for game.Loaded");
    let idx_wait_client = boot
        .find(":WaitForChild(\"Client\")")
        .expect("must wait for Client folder");
    let idx_req_rogrid = boot
        .find("require(\"@game/ReplicatedStorage/RoGrid\")")
        .expect("must require RoGrid");
    let idx_init = boot
        .find("RoGrid._internal.initClient(Schema)")
        .expect("must call initClient");
    let idx_req_banner = boot
        .find("require(\"./Client/Banner\")")
        .expect("must require Banner");
    assert!(idx_loaded < idx_wait_client);
    assert!(idx_wait_client < idx_req_rogrid);
    assert!(idx_req_rogrid < idx_init);
    assert!(idx_init < idx_req_banner);

    // 2. Server-only project (no client modules) waits for game.Loaded but does NOT WaitForChild("Client")
    let server_only = TempDir::new().unwrap();
    write_file(
        server_only.path(),
        "rogrid.toml",
        "[project]\nname = \"server-only-boot\"\n",
    );
    write_file(
        server_only.path(),
        "src/server/Ping.luau",
        "--!strict\nlocal RoGrid = require(\"@rogrid\")\nreturn { ping = RoGrid.event(function(_p: Player) end) }\n",
    );
    check_project(server_only.path()).expect("server-only project should compile");
    let server_only_boot = fs::read_to_string(
        server_only
            .path()
            .join(".rogrid/out/StarterPlayer/StarterPlayerScripts/RoGridBoot.client.luau"),
    )
    .unwrap();
    assert!(server_only_boot.contains("game.Loaded:Wait()"));
    assert!(!server_only_boot.contains("WaitForChild(\"Client\")"));
}

#[test]
fn sourcemap_includes_pesde_and_wally_package_trees_with_nested_projects() {
    // 1. Pesde layout with `.pesde/` dot-folder, nested `default.project.json` (`$path: "src"` and `$path: "."`),
    //    and `roblox_server_packages/`.
    let pesde_dir = TempDir::new().unwrap();
    write_file(
        pesde_dir.path(),
        "rogrid.toml",
        r#"package_manager = "pesde"
[project]
name = "pesde-sourcemap"
"#,
    );
    write_file(
        pesde_dir.path(),
        "roblox_packages/vide.luau",
        "return require(script.Parent[\".pesde\"][\"centau+vide@0.3.1\"][\"vide\"])\n",
    );
    write_file(
        pesde_dir.path(),
        "roblox_packages/.pesde/centau+vide@0.3.1/vide/default.project.json",
        r#"{"name":"vide","tree":{"$path":"src"}}"#,
    );
    write_file(
        pesde_dir.path(),
        "roblox_packages/.pesde/centau+vide@0.3.1/vide/src/init.luau",
        "return {}\n",
    );
    write_file(
        pesde_dir.path(),
        "roblox_packages/.pesde/centau+vide@0.3.1/vide/src/source.luau",
        "return {}\n",
    );
    write_file(
        pesde_dir.path(),
        "roblox_packages/.pesde/selfpkg@1.0.0/selfpkg/default.project.json",
        r#"{"name":"selfpkg","tree":{"$path":"."}}"#,
    );
    write_file(
        pesde_dir.path(),
        "roblox_packages/.pesde/selfpkg@1.0.0/selfpkg/init.luau",
        "return {}\n",
    );
    write_file(
        pesde_dir.path(),
        "roblox_packages/.pesde/selfpkg@1.0.0/selfpkg/helper.luau",
        "return {}\n",
    );
    write_file(
        pesde_dir.path(),
        "roblox_server_packages/lapis.luau",
        "return {}\n",
    );
    write_file(
        pesde_dir.path(),
        "roblox_server_packages/.pesde/lapis@0.3.0/lapis/init.luau",
        "return {}\n",
    );
    write_file(
        pesde_dir.path(),
        "src/client/main.luau",
        "--!strict\nlocal _Vide = require(\"@packages/vide\")\n",
    );

    let res = check_project(pesde_dir.path()).expect("pesde project should compile");
    let sm: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(pesde_dir.path().join(".rogrid/sourcemap.json")).unwrap(),
    )
    .unwrap();

    let vide_entry = find_sourcemap_path(&sm, &["ReplicatedStorage", "Packages", "vide"])
        .expect("ReplicatedStorage.Packages.vide in sourcemap");
    assert_eq!(vide_entry["className"], "ModuleScript");
    assert_eq!(vide_entry["filePaths"][0], "roblox_packages/vide.luau");

    let vide_impl = find_sourcemap_path(
        &sm,
        &[
            "ReplicatedStorage",
            "Packages",
            ".pesde",
            "centau+vide@0.3.1",
            "vide",
        ],
    )
    .expect("nested default.project.json vide node in sourcemap");
    assert_eq!(vide_impl["className"], "ModuleScript");
    assert_eq!(
        vide_impl["filePaths"][0],
        "roblox_packages/.pesde/centau+vide@0.3.1/vide/src/init.luau"
    );
    let vide_source = find_sourcemap_path(
        &sm,
        &[
            "ReplicatedStorage",
            "Packages",
            ".pesde",
            "centau+vide@0.3.1",
            "vide",
            "source",
        ],
    )
    .expect("vide/src/source child promoted under vide");
    assert_eq!(
        vide_source["filePaths"][0],
        "roblox_packages/.pesde/centau+vide@0.3.1/vide/src/source.luau"
    );

    let self_pkg = find_sourcemap_path(
        &sm,
        &[
            "ReplicatedStorage",
            "Packages",
            ".pesde",
            "selfpkg@1.0.0",
            "selfpkg",
        ],
    )
    .expect("self-referential $path '.' package node");
    assert_eq!(self_pkg["className"], "ModuleScript");
    assert_eq!(
        self_pkg["filePaths"][0],
        "roblox_packages/.pesde/selfpkg@1.0.0/selfpkg/init.luau"
    );
    assert!(
        find_sourcemap_path(
            &sm,
            &[
                "ReplicatedStorage",
                "Packages",
                ".pesde",
                "selfpkg@1.0.0",
                "selfpkg",
                "helper",
            ],
        )
        .is_some(),
        "helper child under $path '.' package"
    );

    let lapis_impl = find_sourcemap_path(
        &sm,
        &[
            "ServerStorage",
            "ServerPackages",
            ".pesde",
            "lapis@0.3.0",
            "lapis",
        ],
    )
    .expect("ServerStorage.ServerPackages nested package in sourcemap");
    assert_eq!(lapis_impl["className"], "ModuleScript");
    assert_eq!(
        lapis_impl["filePaths"][0],
        "roblox_server_packages/.pesde/lapis@0.3.0/lapis/init.luau"
    );

    // World merge must preserve filesystem-backed Packages/ServerPackages while still adding user ServerStorage assets
    let mut ir_with_world = res.ir.clone();
    ir_with_world.world.services = vec![
        rogrid::world::WorldNode {
            name: "ReplicatedStorage".to_string(),
            class_name: "ReplicatedStorage".to_string(),
            children: vec![rogrid::world::WorldNode {
                name: "Packages".to_string(),
                class_name: "Folder".to_string(),
                children: vec![rogrid::world::WorldNode {
                    name: "StaleStudioOnly".to_string(),
                    class_name: "ModuleScript".to_string(),
                    children: vec![],
                }],
            }],
        },
        rogrid::world::WorldNode {
            name: "ServerStorage".to_string(),
            class_name: "ServerStorage".to_string(),
            children: vec![
                rogrid::world::WorldNode {
                    name: "ServerPackages".to_string(),
                    class_name: "Folder".to_string(),
                    children: vec![rogrid::world::WorldNode {
                        name: "StaleServerPkg".to_string(),
                        class_name: "ModuleScript".to_string(),
                        children: vec![],
                    }],
                },
                rogrid::world::WorldNode {
                    name: "Maps".to_string(),
                    class_name: "Folder".to_string(),
                    children: vec![],
                },
            ],
        },
    ];
    rogrid::emitter::project::emit_sourcemap_json(
        &ir_with_world,
        &res.config,
        &pesde_dir.path().join(".rogrid"),
    )
    .unwrap();
    let sm_merged: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(pesde_dir.path().join(".rogrid/sourcemap.json")).unwrap(),
    )
    .unwrap();
    assert!(
        find_sourcemap_path(
            &sm_merged,
            &["ReplicatedStorage", "Packages", "StaleStudioOnly"]
        )
        .is_none(),
        "Studio snapshot must not overwrite or pollute filesystem Packages tree"
    );
    assert!(
        find_sourcemap_path(&sm_merged, &["ReplicatedStorage", "Packages", "vide"]).is_some(),
        "filesystem Packages entries must remain intact after world merge"
    );
    assert!(
        find_sourcemap_path(
            &sm_merged,
            &["ServerStorage", "ServerPackages", "StaleServerPkg"]
        )
        .is_none(),
        "Studio snapshot must not pollute filesystem ServerPackages tree"
    );
    assert!(
        find_sourcemap_path(&sm_merged, &["ServerStorage", "Maps"]).is_some(),
        "user ServerStorage.Maps must merge alongside ServerPackages"
    );

    // 2. Wally layout with `_Index/` and `.lua` files
    let wally_dir = TempDir::new().unwrap();
    write_file(
        wally_dir.path(),
        "rogrid.toml",
        r#"package_manager = "wally"
[project]
name = "wally-sourcemap"
"#,
    );
    write_file(wally_dir.path(), "Packages/Promise.lua", "return {}\n");
    write_file(
        wally_dir.path(),
        "Packages/_Index/evaera_promise@4.0.0/promise/default.project.json",
        r#"{"name":"promise","tree":{"$path":"lib"}}"#,
    );
    write_file(
        wally_dir.path(),
        "Packages/_Index/evaera_promise@4.0.0/promise/lib/init.lua",
        "return {}\n",
    );
    write_file(
        wally_dir.path(),
        "ServerPackages/ProfileStore.luau",
        "return {}\n",
    );
    write_file(
        wally_dir.path(),
        "src/server/main.luau",
        "--!strict\nlocal _P = require(\"@packages/Promise\")\n",
    );
    check_project(wally_dir.path()).expect("wally project should compile");
    let wally_sm: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(wally_dir.path().join(".rogrid/sourcemap.json")).unwrap(),
    )
    .unwrap();
    let promise_impl = find_sourcemap_path(
        &wally_sm,
        &[
            "ReplicatedStorage",
            "Packages",
            "_Index",
            "evaera_promise@4.0.0",
            "promise",
        ],
    )
    .expect("Wally _Index nested package in sourcemap");
    assert_eq!(promise_impl["className"], "ModuleScript");
    assert_eq!(
        promise_impl["filePaths"][0],
        "Packages/_Index/evaera_promise@4.0.0/promise/lib/init.lua"
    );
    let ps_entry = find_sourcemap_path(
        &wally_sm,
        &["ServerStorage", "ServerPackages", "ProfileStore"],
    )
    .expect("Wally ServerPackages entry in sourcemap");
    assert_eq!(ps_entry["filePaths"][0], "ServerPackages/ProfileStore.luau");
}

#[test]
fn sourcemap_package_scanner_handles_names_jsonc_symlinks_escape_and_rojo_parity() {
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        r#"package_manager = "wally"
[project]
name = "scanner-hardening"
"#,
    );
    write_file(
        dir.path(),
        "src/server/Secret.luau",
        "--!strict\nreturn { secret = true }\n",
    );
    // M1: Nested default.project.json `name` overrides folder name when traversed
    write_file(
        dir.path(),
        "Packages/_Index/roblox_roact@1.4.4/roact/default.project.json",
        r#"{
            // JSONC comment + trailing comma (M2)
            "name": "Roact",
            /* block comment */
            "tree": {
                "$path": "src",
                "OptionalMissing": { "$path": { "optional": "does_not_exist" } },
            },
        }"#,
    );
    write_file(
        dir.path(),
        "Packages/_Index/roblox_roact@1.4.4/roact/src/init.lua",
        "return {}\n",
    );
    write_file(
        dir.path(),
        "Packages/_Index/roblox_roact@1.4.4/roact/src/Config.toml",
        "enabled = true\n",
    );
    write_file(
        dir.path(),
        "Packages/_Index/roblox_roact@1.4.4/roact/src/Tool.plugin.luau",
        "return nil\n",
    );
    // M2: default.project.jsonc + init.meta.jsonc
    write_file(
        dir.path(),
        "Packages/_Index/acme_ui@1.0.0/ui/default.project.jsonc",
        r#"{ "name": "AcmeUI", "tree": { "$path": "lib", }, }"#,
    );
    write_file(
        dir.path(),
        "Packages/_Index/acme_ui@1.0.0/ui/lib/init.meta.jsonc",
        r#"{ "className": "Configuration", }"#,
    );
    // L5: Package `$path` escaping packages dir into `src/server` must be blocked
    write_file(
        dir.path(),
        "Packages/_Index/evil_pkg@1.0.0/evil/default.project.json",
        r#"{"name":"Evil","tree":{"$path":"../../../../src/server"}}"#,
    );
    write_file(
        dir.path(),
        "Packages/Roact.lua",
        "local REQUIRED_MODULE = require(script.Parent._Index[\"roblox_roact@1.4.4\"][\"Roact\"])\nreturn REQUIRED_MODULE\n",
    );

    // M4: Diamond symlink graph (Unix) must not blow up
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym_root = dir.path().join("Packages/_Index/diamond");
        for i in 0..=10 {
            fs::create_dir_all(sym_root.join(format!("l{i}"))).unwrap();
        }
        write_file(
            dir.path(),
            "Packages/_Index/diamond/l10/leaf.luau",
            "return {}\n",
        );
        for i in 0..10 {
            let src = sym_root.join(format!("l{}", i + 1));
            symlink(&src, sym_root.join(format!("l{i}/a"))).unwrap();
            symlink(&src, sym_root.join(format!("l{i}/b"))).unwrap();
        }
    }

    check_project(dir.path()).expect("hardened package fixture should compile");
    let sm: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(dir.path().join(".rogrid/sourcemap.json")).unwrap(),
    )
    .unwrap();

    // M1 + M2 + L2 + L3 assertions
    let roact = find_sourcemap_path(
        &sm,
        &[
            "ReplicatedStorage",
            "Packages",
            "_Index",
            "roblox_roact@1.4.4",
            "Roact",
        ],
    )
    .expect("nested project name 'Roact' must be used");
    assert_eq!(roact["className"], "ModuleScript");
    assert_eq!(
        roact["filePaths"][0],
        "Packages/_Index/roblox_roact@1.4.4/roact/src/init.lua"
    );
    assert!(
        find_sourcemap_path(roact, &["OptionalMissing"]).is_none(),
        "missing optional $path must be omitted"
    );
    let cfg_mod =
        find_sourcemap_path(roact, &["Config"]).expect(".toml file mapped as ModuleScript");
    assert_eq!(cfg_mod["className"], "ModuleScript");
    let plugin_mod =
        find_sourcemap_path(roact, &["Tool"]).expect(".plugin.luau mapped as Script named Tool");
    assert_eq!(plugin_mod["className"], "Script");

    let acme = find_sourcemap_path(
        &sm,
        &[
            "ReplicatedStorage",
            "Packages",
            "_Index",
            "acme_ui@1.0.0",
            "AcmeUI",
        ],
    )
    .expect("default.project.jsonc + init.meta.jsonc supported");
    assert_eq!(acme["className"], "Configuration");

    // L5 assertion: Secret.luau must NOT appear under ReplicatedStorage.Packages
    let evil = find_sourcemap_path(
        &sm,
        &[
            "ReplicatedStorage",
            "Packages",
            "_Index",
            "evil_pkg@1.0.0",
            "Evil",
        ],
    )
    .expect("Evil placeholder node exists");
    assert!(
        find_sourcemap_path(evil, &["Secret"]).is_none(),
        "package $path escaping packages dir must not leak src/server"
    );

    // L8: Parity check against real `rojo sourcemap` on a clean Pesde fixture
    if let Ok(rojo_check) = std::process::Command::new("rojo").arg("--version").output()
        && rojo_check.status.success()
    {
        let parity_dir = TempDir::new().unwrap();
        write_file(
            parity_dir.path(),
            "rogrid.toml",
            "package_manager = \"pesde\"\n[project]\nname = \"parity\"\n",
        );
        write_file(
            parity_dir.path(),
            "roblox_packages/vide.luau",
            "return {}\n",
        );
        write_file(
            parity_dir.path(),
            "roblox_packages/.pesde/centau+vide@0.3.1/vide/default.project.json",
            r#"{"name":"Vide","tree":{"$path":"src"}}"#,
        );
        write_file(
            parity_dir.path(),
            "roblox_packages/.pesde/centau+vide@0.3.1/vide/src/init.luau",
            "return {}\n",
        );
        write_file(
            parity_dir.path(),
            "roblox_packages/.pesde/centau+vide@0.3.1/vide/src/source.luau",
            "return {}\n",
        );
        write_file(
            parity_dir.path(),
            "src/client/main.luau",
            "--!strict\nlocal _V = require(\"@packages/vide\")\n",
        );
        let res = check_project(parity_dir.path()).expect("parity fixture compiles");
        let rogrid_sm: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(parity_dir.path().join(".rogrid/sourcemap.json")).unwrap(),
        )
        .unwrap();
        let rojo_out = std::process::Command::new("rojo")
            .arg("sourcemap")
            .arg(&res.emitted.project_json)
            .output()
            .expect("run rojo sourcemap");
        assert!(
            rojo_out.status.success(),
            "rojo sourcemap failed: {}",
            String::from_utf8_lossy(&rojo_out.stderr)
        );
        let rojo_sm: serde_json::Value = serde_json::from_slice(&rojo_out.stdout).unwrap();

        let rogrid_vide = find_sourcemap_path(
            &rogrid_sm,
            &[
                "ReplicatedStorage",
                "Packages",
                ".pesde",
                "centau+vide@0.3.1",
                "Vide",
            ],
        )
        .expect("RoGrid sourcemap has Vide");
        let rojo_vide = find_sourcemap_path(
            &rojo_sm,
            &[
                "ReplicatedStorage",
                "Packages",
                ".pesde",
                "centau+vide@0.3.1",
                "Vide",
            ],
        )
        .expect("Rojo sourcemap has Vide");
        assert_eq!(rogrid_vide["name"], rojo_vide["name"]);
        assert_eq!(rogrid_vide["className"], rojo_vide["className"]);
        assert_eq!(
            find_sourcemap_path(rogrid_vide, &["source"]).unwrap()["className"],
            find_sourcemap_path(rojo_vide, &["source"]).unwrap()["className"]
        );
    }
}

#[test]
fn sourcemap_includes_tree_paths_services_models_guards_and_rojo_parity() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "tree-sourcemap"

[tree.ReplicatedFirst]
"$path" = "assets/first"

[tree.StarterPlayer.StarterCharacterScripts]
"$path" = "src/character"

[tree.ReplicatedStorage.Assets]
"$path" = "assets/shared"

[tree.ReplicatedStorage.RoGrid]
"$path" = "assets/override_attempt"

[tree.Workspace.World]
"$path" = "assets/world"

[tree.ServerStorage.OptionalMaps]
"$path" = { optional = "assets/missing_maps" }

[tree.Lighting]
"$className" = "Lighting"
"$properties" = { ClockTime = 14 }
"#,
    );
    write_file(
        root,
        "src/server/main.luau",
        "--!strict\nlocal RoGrid = require(\"@rogrid\")\nRoGrid.onPlayer(function(player: Player)\n\tprint(player.Name)\nend)\n",
    );
    write_file(
        root,
        "assets/first/Loading.client.luau",
        "--!strict\nlocal Bridge = require(script.Parent.LoadingBridge)\nlocal _ = Bridge\n",
    );
    write_file(
        root,
        "assets/first/LoadingBridge.luau",
        "--!strict\nreturn {}\n",
    );
    write_file(
        root,
        "src/character/Animate.client.luau",
        "--!strict\nprint(\"char\")\n",
    );
    write_file(
        root,
        "assets/shared/Config.luau",
        "--!strict\nreturn { version = 1 }\n",
    );
    write_file(
        root,
        "assets/override_attempt/Fake.luau",
        "--!strict\nreturn {}\n",
    );
    write_file(
        root,
        "assets/world/Door.model.json",
        r#"{
            "ClassName": "Model",
            "Children": [
                { "Name": "Frame", "ClassName": "Part" },
                { "Name": "Prompt", "ClassName": "ProximityPrompt" }
            ]
        }"#,
    );

    let res = check_project(root).expect("project with [tree.*] should compile");
    let sm: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap())
            .unwrap();

    // 1. Top-level [tree.ReplicatedFirst] infers className = ReplicatedFirst and maps child scripts
    let rf = find_sourcemap_path(&sm, &["ReplicatedFirst"])
        .expect("ReplicatedFirst from [tree] must appear in sourcemap");
    assert_eq!(rf["className"], "ReplicatedFirst");
    let loading = find_sourcemap_path(rf, &["Loading"]).expect("Loading.client.luau in sourcemap");
    assert_eq!(loading["className"], "LocalScript");
    assert_eq!(loading["filePaths"][0], "assets/first/Loading.client.luau");
    let bridge =
        find_sourcemap_path(rf, &["LoadingBridge"]).expect("LoadingBridge.luau in sourcemap");
    assert_eq!(bridge["className"], "ModuleScript");
    assert_eq!(bridge["filePaths"][0], "assets/first/LoadingBridge.luau");

    // 2. Nested [tree.StarterPlayer.StarterCharacterScripts] merges alongside StarterPlayerScripts
    let char_scripts = find_sourcemap_path(&sm, &["StarterPlayer", "StarterCharacterScripts"])
        .expect("StarterCharacterScripts merged into StarterPlayer");
    assert_eq!(char_scripts["className"], "StarterCharacterScripts");
    assert_eq!(
        find_sourcemap_path(char_scripts, &["Animate"]).unwrap()["className"],
        "LocalScript"
    );
    assert!(
        find_sourcemap_path(&sm, &["StarterPlayer", "StarterPlayerScripts", "Client"]).is_some(),
        "RoGrid Client container must remain intact"
    );

    // 3. [tree.ReplicatedStorage.Assets] merges cleanly while [tree.ReplicatedStorage.RoGrid] is ignored
    let assets_cfg = find_sourcemap_path(&sm, &["ReplicatedStorage", "Assets", "Config"])
        .expect("ReplicatedStorage.Assets.Config in sourcemap");
    assert_eq!(assets_cfg["filePaths"][0], "assets/shared/Config.luau");
    let rogrid_node = find_sourcemap_path(&sm, &["ReplicatedStorage", "RoGrid"])
        .expect("RoGrid stub node must remain intact");
    assert_eq!(
        rogrid_node["filePaths"][0],
        ".rogrid/stubs/rogrid/init.luau"
    );
    assert!(
        find_sourcemap_path(rogrid_node, &["Fake"]).is_none(),
        "[tree] must not overwrite RoGrid-managed containers"
    );

    // 4. [tree.Workspace.World] maps .model.json with nested Children, and missing optional $path is omitted
    let door = find_sourcemap_path(&sm, &["Workspace", "World", "Door"])
        .expect("Door.model.json in Workspace.World");
    assert_eq!(door["className"], "Model");
    assert_eq!(door["filePaths"][0], "assets/world/Door.model.json");
    assert_eq!(
        find_sourcemap_path(door, &["Frame"]).unwrap()["className"],
        "Part"
    );
    assert_eq!(
        find_sourcemap_path(door, &["Prompt"]).unwrap()["className"],
        "ProximityPrompt"
    );
    assert!(
        find_sourcemap_path(&sm, &["ServerStorage", "OptionalMaps"]).is_none(),
        "missing optional [tree] path must be omitted"
    );
    assert_eq!(
        find_sourcemap_path(&sm, &["Lighting"]).unwrap()["className"],
        "Lighting"
    );

    // 5. World merge preserves [tree.*] script filePaths while merging Studio-authored siblings
    let mut ir_with_world = res.ir.clone();
    ir_with_world.world.services = vec![rogrid::world::WorldNode {
        name: "ReplicatedFirst".to_string(),
        class_name: "ReplicatedFirst".to_string(),
        children: vec![
            rogrid::world::WorldNode {
                name: "Loading".to_string(),
                class_name: "LocalScript".to_string(),
                children: vec![],
            },
            rogrid::world::WorldNode {
                name: "LoadingGui".to_string(),
                class_name: "ScreenGui".to_string(),
                children: vec![],
            },
        ],
    }];
    rogrid::emitter::project::emit_sourcemap_json(
        &ir_with_world,
        &res.config,
        &root.join(".rogrid"),
    )
    .unwrap();
    let sm_merged: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap())
            .unwrap();
    assert_eq!(
        find_sourcemap_path(&sm_merged, &["ReplicatedFirst", "Loading"]).unwrap()["filePaths"][0],
        "assets/first/Loading.client.luau"
    );
    assert_eq!(
        find_sourcemap_path(&sm_merged, &["ReplicatedFirst", "LoadingGui"]).unwrap()["className"],
        "ScreenGui"
    );

    // 6. Dev watcher detects [tree.*] file edits for sourcemap refresh while ignoring temp files
    assert!(rogrid::dev::event_touches_tree(
        root,
        &root.join("assets/world/Door.model.json"),
        Some(&res.config)
    ));
    assert!(rogrid::dev::event_touches_tree(
        root,
        &root.join("assets/first/Loading.client.luau"),
        Some(&res.config)
    ));
    assert!(!rogrid::dev::event_touches_tree(
        root,
        &root.join("assets/world/Door.model.json.tmp"),
        Some(&res.config)
    ));
    assert!(!rogrid::dev::event_touches_tree(
        root,
        &root.join("src/server/main.luau"),
        Some(&res.config)
    ));

    // 7. Parity check against real `rojo sourcemap --include-non-scripts` on a clean [tree.*] fixture
    if let Ok(rojo_check) = Command::new("rojo").arg("--version").output()
        && rojo_check.status.success()
    {
        let parity = TempDir::new().unwrap();
        let proot = parity.path();
        write_file(
            proot,
            "rogrid.toml",
            r#"
[project]
name = "tree-parity"

[tree.ReplicatedFirst]
"$path" = "assets/first"

[tree.Workspace.World]
"$path" = "assets/world"
"#,
        );
        write_file(proot, "assets/first/Loading.client.luau", "print(1)\n");
        write_file(proot, "assets/first/LoadingBridge.luau", "return {}\n");
        write_file(
            proot,
            "assets/world/Door.model.json",
            r#"{"ClassName":"Model","Children":[{"Name":"Frame","ClassName":"Part"}]}"#,
        );
        write_file(proot, "src/server/main.luau", "print(1)\n");

        let pres = check_project(proot).expect("parity fixture compiles");
        let rogrid_sm: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(proot.join(".rogrid/sourcemap.json")).unwrap(),
        )
        .unwrap();
        let rojo_out = Command::new("rojo")
            .arg("sourcemap")
            .arg("--include-non-scripts")
            .arg(&pres.emitted.project_json)
            .output()
            .expect("run rojo sourcemap");
        assert!(
            rojo_out.status.success(),
            "rojo sourcemap failed: {}",
            String::from_utf8_lossy(&rojo_out.stderr)
        );
        let rojo_sm: serde_json::Value = serde_json::from_slice(&rojo_out.stdout).unwrap();

        for path in [
            &["ReplicatedFirst"][..],
            &["ReplicatedFirst", "Loading"][..],
            &["ReplicatedFirst", "LoadingBridge"][..],
            &["Workspace", "World", "Door"][..],
            &["Workspace", "World", "Door", "Frame"][..],
        ] {
            let rg_node = find_sourcemap_path(&rogrid_sm, path)
                .unwrap_or_else(|| panic!("RoGrid sourcemap missing {path:?}"));
            let rj_node = find_sourcemap_path(&rojo_sm, path)
                .unwrap_or_else(|| panic!("Rojo sourcemap missing {path:?}"));
            assert_eq!(rg_node["className"], rj_node["className"], "path {path:?}");
        }
    }
}

#[test]
fn init_cli_prints_package_manager_next_steps_when_manifest_missing() {
    let bin = env!("CARGO_BIN_EXE_rogrid");

    let pesde_dir = TempDir::new().unwrap();
    let out = Command::new(bin)
        .args([
            "init",
            pesde_dir.path().to_str().unwrap(),
            "--name",
            "pesde-starter",
            "--sync",
            "rojo",
            "--pm",
            "pesde",
            "--yes",
        ])
        .output()
        .expect("run rogrid init --pm pesde");
    assert!(
        out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("pesde init") && stdout.contains("pesde/scripts_rojo"),
        "expected pesde init guidance in Next steps:\n{stdout}"
    );
    assert!(
        stdout.contains("pesde install"),
        "expected pesde install in Next steps:\n{stdout}"
    );

    // Existing pesde.toml should not prompt for `pesde init`
    let pesde_existing = TempDir::new().unwrap();
    write_file(pesde_existing.path(), "pesde.toml", "name = \"me/game\"\n");
    let pesde_existing_out = Command::new(bin)
        .args([
            "init",
            pesde_existing.path().to_str().unwrap(),
            "--name",
            "pesde-existing",
            "--sync",
            "rojo",
            "--pm",
            "pesde",
            "--yes",
        ])
        .output()
        .expect("run rogrid init --pm pesde with existing manifest");
    assert!(pesde_existing_out.status.success());
    let pesde_existing_stdout = String::from_utf8_lossy(&pesde_existing_out.stdout);
    assert!(!pesde_existing_stdout.contains("pesde init"));

    let wally_dir = TempDir::new().unwrap();
    let wally_out = Command::new(bin)
        .args([
            "init",
            wally_dir.path().to_str().unwrap(),
            "--name",
            "wally-starter",
            "--sync",
            "rojo",
            "--pm",
            "wally",
            "--yes",
        ])
        .output()
        .expect("run rogrid init --pm wally");
    assert!(wally_out.status.success());
    let wally_stdout = String::from_utf8_lossy(&wally_out.stdout);
    assert!(
        wally_stdout.contains("wally init") && wally_stdout.contains("wally install"),
        "expected wally init/install in Next steps:\n{wally_stdout}"
    );

    let none_dir = TempDir::new().unwrap();
    let none_out = Command::new(bin)
        .args([
            "init",
            none_dir.path().to_str().unwrap(),
            "--name",
            "none-starter",
            "--sync",
            "rojo",
            "--pm",
            "none",
            "--yes",
        ])
        .output()
        .expect("run rogrid init --pm none");
    assert!(none_out.status.success());
    let none_stdout = String::from_utf8_lossy(&none_out.stdout);
    assert!(!none_stdout.contains("pesde init"));
    assert!(!none_stdout.contains("wally init"));
}

#[test]
fn sourcemap_tree_edge_cases_duplicates_symlinks_guards_services_and_dev_cache() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    write_file(
        root,
        "rogrid.toml",
        r#"
package_manager = "pesde"

[project]
name = "tree-edge-cases"

[tree.ReplicatedStorage.A]
"$path" = "assets/dupe"

[tree.ReplicatedStorage.B]
"$path" = "assets/dupe"

[tree.ReplicatedStorage.SingleFile]
"$path" = "assets/single/Util.luau"

[tree.ReplicatedStorage.SingleModel]
"$path" = "assets/single/Prop.model.jsonc"

[tree.ReplicatedStorage.OptionalPresent]
"$path" = { optional = "assets/opt_present" }

[tree.ReplicatedStorage.Packages]
"$path" = "assets/override_attempt"

[tree.ServerStorage.ServerPackages]
"$path" = "assets/override_attempt"

[tree.ServerScriptService.Server]
"$path" = "assets/override_attempt"

[tree.StarterPlayer.StarterPlayerScripts.Client]
"$path" = "assets/override_attempt"

[tree.Workspace.Terrain]
"$path" = "assets/terrain"

[tree.TextService]
"$path" = "assets/text_svc"
"#,
    );
    write_file(root, "src/server/main.luau", "--!strict\nprint(1)\n");
    write_file(root, "src/client/main.luau", "--!strict\nprint(2)\n");
    write_file(root, "roblox_packages/Vide.luau", "return {}\n");
    write_file(root, "roblox_server_packages/Lapis.luau", "return {}\n");
    write_file(root, "assets/dupe/D.luau", "return {}\n");
    write_file(root, "assets/single/Util.luau", "return {}\n");
    write_file(
        root,
        "assets/single/Prop.model.jsonc",
        r#"{
            // JSONC comment + nameless child defaults to ClassName
            "ClassName": "Model",
            "Children": [
                { "ClassName": "Part", },
            ],
        }"#,
    );
    write_file(root, "assets/opt_present/Live.luau", "return {}\n");
    write_file(root, "assets/override_attempt/Fake.luau", "return {}\n");
    write_file(root, "assets/terrain/Marker.luau", "return {}\n");
    write_file(root, "assets/text_svc/Helper.luau", "return {}\n");

    // Unix symlink escape checks: symlinked file and symlinked default.project.json outside root
    #[cfg(unix)]
    let outside = TempDir::new().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        write_file(outside.path(), "Secret.luau", "return {}\n");
        write_file(
            outside.path(),
            "outside.project.json",
            r#"{"name":"Leaked","tree":{"LeakedKey":{}}}"#,
        );
        symlink(
            outside.path().join("Secret.luau"),
            root.join("assets/dupe/Escaped.luau"),
        )
        .unwrap();
        fs::create_dir_all(root.join("assets/dupe/NestedProj")).unwrap();
        symlink(
            outside.path().join("outside.project.json"),
            root.join("assets/dupe/NestedProj/default.project.json"),
        )
        .unwrap();
    }

    let res = check_project(root).expect("edge-case tree project should compile");
    let sm: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap())
            .unwrap();

    // 1. Duplicate `$path` entries under the same service both emit children
    assert_eq!(
        find_sourcemap_path(&sm, &["ReplicatedStorage", "A", "D"]).unwrap()["filePaths"][0],
        "assets/dupe/D.luau"
    );
    assert_eq!(
        find_sourcemap_path(&sm, &["ReplicatedStorage", "B", "D"]).unwrap()["filePaths"][0],
        "assets/dupe/D.luau"
    );

    // 2. `$path` pointing directly at a single .luau or .model.jsonc file (+ nameless child -> ClassName)
    let single_file = find_sourcemap_path(&sm, &["ReplicatedStorage", "SingleFile"])
        .expect("single .luau file $path");
    assert_eq!(single_file["className"], "ModuleScript");
    assert_eq!(single_file["filePaths"][0], "assets/single/Util.luau");

    let single_model = find_sourcemap_path(&sm, &["ReplicatedStorage", "SingleModel"])
        .expect("single .model.jsonc file $path");
    assert_eq!(single_model["className"], "Model");
    assert_eq!(
        single_model["filePaths"][0],
        "assets/single/Prop.model.jsonc"
    );
    assert_eq!(
        find_sourcemap_path(single_model, &["Part"]).unwrap()["className"],
        "Part"
    );

    // 3. Existing optional `$path` is emitted
    assert_eq!(
        find_sourcemap_path(&sm, &["ReplicatedStorage", "OptionalPresent", "Live"]).unwrap()["filePaths"]
            [0],
        "assets/opt_present/Live.luau"
    );

    // 4. Managed containers (Packages, ServerPackages, Server, Client) cannot be overwritten by [tree]
    assert!(
        find_sourcemap_path(&sm, &["ReplicatedStorage", "Packages", "Fake"]).is_none(),
        "Packages must be protected from [tree] override"
    );
    assert!(find_sourcemap_path(&sm, &["ReplicatedStorage", "Packages", "Vide"]).is_some());
    assert!(
        find_sourcemap_path(&sm, &["ServerStorage", "ServerPackages", "Fake"]).is_none(),
        "ServerPackages must be protected from [tree] override"
    );
    assert!(find_sourcemap_path(&sm, &["ServerStorage", "ServerPackages", "Lapis"]).is_some());
    assert!(
        find_sourcemap_path(&sm, &["ServerScriptService", "Server", "Fake"]).is_none(),
        "Server must be protected from [tree] override"
    );
    assert!(
        find_sourcemap_path(
            &sm,
            &["StarterPlayer", "StarterPlayerScripts", "Client", "Fake"]
        )
        .is_none(),
        "Client must be protected from [tree] override"
    );

    // 5. Built-in className inference for Workspace.Terrain and Roblox *Service classes
    assert_eq!(
        find_sourcemap_path(&sm, &["Workspace", "Terrain"]).unwrap()["className"],
        "Terrain"
    );
    assert_eq!(
        find_sourcemap_path(&sm, &["TextService"]).unwrap()["className"],
        "TextService"
    );

    // 6. Symlinked file and symlinked default.project.json escaping project root are excluded
    #[cfg(unix)]
    {
        assert!(
            find_sourcemap_path(&sm, &["ReplicatedStorage", "A", "Escaped"]).is_none(),
            "symlinked file outside root must not appear in sourcemap"
        );
        assert!(
            find_sourcemap_path(&sm, &["ReplicatedStorage", "A", "Leaked"]).is_none(),
            "symlinked default.project.json outside root must not leak tree keys"
        );
        assert!(
            find_sourcemap_path(&sm, &["ReplicatedStorage", "A", "NestedProj", "LeakedKey"])
                .is_none(),
            "symlinked default.project.json outside root must not leak tree keys"
        );
    }

    // 7. Dev cache refresh helper:
    //    (a) when latest_ir == None (failed initial build), tree change invalidates stale seeded cache
    let failed_shared = std::sync::Mutex::new({
        let mut s = rogrid::companion::CompanionSharedState::new(
            root.to_path_buf(),
            res.config.clone(),
            None,
        );
        s.cached_packages = Some(std::sync::Arc::new(
            rogrid::emitter::project::scan_package_sourcemap_nodes(root, &res.config),
        ));
        s
    });
    rogrid::dev::refresh_tree_sourcemap_cache(root, &failed_shared).unwrap();
    assert!(
        failed_shared.lock().unwrap().cached_packages.is_none(),
        "tree edit while latest_ir is None must invalidate stale cached_packages"
    );

    //    (b) when latest_ir == Some, adding a file under [tree] refreshes sourcemap.json in-place
    let live_shared = std::sync::Mutex::new({
        let mut s = rogrid::companion::CompanionSharedState::new(
            root.to_path_buf(),
            res.config.clone(),
            Some(res.ir.clone()),
        );
        s.cached_packages = Some(std::sync::Arc::new(
            rogrid::emitter::project::scan_package_sourcemap_nodes(root, &res.config),
        ));
        s
    });
    write_file(root, "assets/dupe/AddedLive.luau", "return {}\n");
    rogrid::dev::refresh_tree_sourcemap_cache(root, &live_shared).unwrap();
    let refreshed_sm: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap())
            .unwrap();
    assert_eq!(
        find_sourcemap_path(&refreshed_sm, &["ReplicatedStorage", "A", "AddedLive"]).unwrap()["filePaths"]
            [0],
        "assets/dupe/AddedLive.luau"
    );
    assert_eq!(
        find_sourcemap_path(&refreshed_sm, &["ReplicatedStorage", "B", "AddedLive"]).unwrap()["filePaths"]
            [0],
        "assets/dupe/AddedLive.luau"
    );
}
