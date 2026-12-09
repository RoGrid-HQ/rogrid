use std::fs;
use std::path::Path;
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

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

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
