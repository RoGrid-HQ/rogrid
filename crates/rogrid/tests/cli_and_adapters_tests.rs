use std::fs;
use std::path::Path;
use std::process::Command;

use rogrid::adapters::{
    StudioScriptSyncAdapter, create_package_manager, create_sync_backend, parse_semver_triple,
};
use rogrid::config::{PackageManagerKind, RoGridConfig, SyncBackendKind};
use rogrid::dev::{
    BuildCycleOutcome, CLIENT_ERROR_OVERLAY_REL, DevOptions, SERVER_ERROR_OVERLAY_REL,
    run_build_cycle, run_dev, should_trigger_rebuild,
};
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

    let ejected =
        eject_project(&target, EjectOptions { force: false }).expect("eject should succeed");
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
    assert!(eject_project(&target, EjectOptions { force: false }).is_err());
    // With --force, overwrites cleanly
    assert!(eject_project(&target, EjectOptions { force: true }).is_ok());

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

    // 2. Introduce a compile error (RG012: client importing @server/Hello)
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
        },
    )
    .expect("run_dev --once should not panic");
    assert!(
        !dev_ok,
        "run_dev --once should return false on compile error"
    );

    // Verify Studio Error Overlay scripts exist with formatted RG012 diagnostic;
    // client overlay is redacted to relative paths without server snippets.
    let server_overlay = fs::read_to_string(root.join(SERVER_ERROR_OVERLAY_REL)).unwrap();
    let client_overlay = fs::read_to_string(root.join(CLIENT_ERROR_OVERLAY_REL)).unwrap();
    assert!(server_overlay.contains("error("));
    assert!(server_overlay.contains("RG012"));
    assert!(server_overlay.contains("@net/server/Hello"));
    assert!(client_overlay.contains("error("));
    assert!(client_overlay.contains("RG012"));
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
    assert_eq!(cfg.effective_sync_backend(), SyncBackendKind::Studio);
    assert_eq!(cfg.effective_package_manager(), PackageManagerKind::Pesde);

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

    let wally_res = check_project(wally_dir.path()).expect("wally project should compile");
    let wally_luaurc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(wally_dir.path().join(".luaurc")).unwrap())
            .unwrap();
    assert_eq!(wally_luaurc["aliases"]["packages"], "Packages");
    assert_eq!(wally_luaurc["aliases"]["serverpackages"], "ServerPackages");

    let pm = create_package_manager(PackageManagerKind::Wally);
    assert_eq!(pm.name(), "wally");
    assert!(
        pm.packages_dir(wally_dir.path(), &wally_res.config)
            .is_some()
    );
    assert!(
        pm.server_packages_dir(wally_dir.path(), &wally_res.config)
            .is_some()
    );
}

#[test]
fn studio_sync_adapter_and_semver_parsing() {
    let tmp = TempDir::new().unwrap();
    let out_dir = tmp.path().join(".rogrid/out");
    let proj_json = tmp.path().join(".rogrid/default.project.json");

    let studio = create_sync_backend(SyncBackendKind::Studio);
    assert_eq!(studio.name(), "studio");
    let (mut proc_handle, banner) = studio
        .start_dev(&proj_json, &out_dir)
        .expect("studio start_dev should succeed");
    assert!(!proc_handle.is_running());
    assert!(banner.contains("Script Sync"));
    assert!(banner.contains("ReplicatedStorage"));
    assert!(banner.contains("ServerScriptService"));
    assert!(banner.contains("StarterPlayerScripts"));
    assert!(out_dir.join("ReplicatedStorage").exists());
    assert!(out_dir.join("ServerScriptService").exists());
    assert!(out_dir.join("StarterPlayer/StarterPlayerScripts").exists());

    let instr = StudioScriptSyncAdapter::instructions(&out_dir);
    assert!(instr.contains("Sync with Directory"));

    assert_eq!(parse_semver_triple("Rojo 7.7.0"), Some((7, 7, 0)));
    assert_eq!(parse_semver_triple("Rojo 7.7.1"), Some((7, 7, 1)));
    assert_eq!(parse_semver_triple("v7.8.2-rc.1"), Some((7, 8, 2)));
    assert_eq!(parse_semver_triple("unknown"), None);
}
