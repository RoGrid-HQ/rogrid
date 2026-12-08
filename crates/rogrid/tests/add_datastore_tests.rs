use std::fs;
use std::path::Path;

use tempfile::TempDir;

use rogrid::add_datastore::{
    AddDatastoreOptions, AddDatastoreOutcome, DatastoreLibrary, add_datastore, hash_template_body,
    parse_template_stamp,
};
use rogrid::check_project;
use rogrid::eject::{EjectOptions, eject_project};

fn write_file(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, content).unwrap();
}

fn new_project(name: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        &format!("[project]\nname = \"{name}\"\n"),
    );
    fs::create_dir_all(dir.path().join("src/server")).unwrap();
    fs::create_dir_all(dir.path().join("src/client")).unwrap();
    fs::create_dir_all(dir.path().join("src/shared")).unwrap();
    dir
}

#[test]
fn add_datastore_scaffolds_and_compiles_all_seven_libraries() {
    for lib in DatastoreLibrary::ALL {
        let dir = new_project(&format!("ds-{}", lib.slug()));
        let out = add_datastore(
            dir.path(),
            &AddDatastoreOptions {
                library: lib,
                module: None,
                state: None,
                out: "DataStore".to_string(),
                diff: false,
                update: false,
                force: false,
            },
        )
        .unwrap_or_else(|d| panic!("add datastore {} failed: {}", lib.slug(), d.render()));

        let (data_file, datastore_file) = match out {
            AddDatastoreOutcome::Created {
                data_file,
                datastore_file,
                ..
            } => (data_file.expect("Data.luau created"), datastore_file),
            other => panic!("expected Created for {}, got {other:?}", lib.slug()),
        };

        assert!(data_file.exists());
        assert!(datastore_file.exists());

        // Line 1 must be `--!strict`, line 2 must be `-- @rogrid-template ...`
        let ds_src = fs::read_to_string(&datastore_file).unwrap();
        let lines: Vec<&str> = ds_src.lines().collect();
        assert_eq!(
            lines[0],
            "--!strict",
            "{} line 1 must be --!strict",
            lib.slug()
        );
        assert!(
            lines[1].starts_with(&format!("-- @rogrid-template datastore/{} v1 ", lib.slug())),
            "{} line 2 must carry template stamp, got: {}",
            lib.slug(),
            lines[1]
        );
        let (stamp, body) = parse_template_stamp(&ds_src).expect("valid stamp");
        assert_eq!(stamp.library, lib);
        assert_eq!(stamp.version, 1);
        assert_eq!(stamp.module, "Data");
        assert_eq!(stamp.state, "profile");
        assert_eq!(stamp.hash, hash_template_body(&body));

        // Full `rogrid check` must pass with 0 errors and auto-boot DataStore!
        let checked = check_project(dir.path())
            .unwrap_or_else(|diags| panic!("rogrid check failed for {}: {diags:?}", lib.slug()));
        assert!(
            checked.template_notices.is_empty(),
            "fresh v1 template must emit 0 update notices"
        );

        let boot_src = fs::read_to_string(
            dir.path()
                .join(".rogrid/out/ServerScriptService/RoGridBoot.server.luau"),
        )
        .unwrap();
        assert!(
            boot_src.contains("DataStore"),
            "DataStore.luau must be auto-loaded in RoGridBoot.server.luau for {}",
            lib.slug()
        );

        // Client proxy is ALWAYS `@net/server/Data` across all 7 libraries (including Lyra!)
        let client_stub =
            fs::read_to_string(dir.path().join(".rogrid/stubs/net/server/Data.luau")).unwrap();
        assert!(
            client_stub.contains("read isReady: () -> boolean"),
            "client @net/server/Data stub must expose managed state proxy for {}",
            lib.slug()
        );
    }
}

#[test]
fn add_datastore_preflight_refusals_and_existing_data_preservation() {
    // 1. Existing Data.luau with `RoGrid.onPlayer` -> refused (prevents double-load)
    let d1 = new_project("double-load");
    write_file(
        d1.path(),
        "src/server/Data.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local DEFAULTS = { coins = 0 }
local Data = {}
Data.DEFAULTS = DEFAULTS
Data.profile = RoGrid.savedState(DEFAULTS)
RoGrid.onPlayer(function() end)
return Data
"#,
    );
    let err1 = add_datastore(
        d1.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap_err();
    assert!(err1.message.contains("load each player twice"));

    // 2. Existing Data.luau with wrong state kind (`savedState` for Lyra) -> refused
    let d2 = new_project("wrong-kind");
    write_file(
        d2.path(),
        "src/server/Data.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local DEFAULTS = { coins = 0 }
local Data = {}
Data.DEFAULTS = DEFAULTS
Data.profile = RoGrid.savedState(DEFAULTS)
return Data
"#,
    );
    let err2 = add_datastore(
        d2.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::Lyra,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap_err();
    assert!(err2.message.contains("mirrorState"));

    // 3. Existing Data.luau missing `Data.DEFAULTS` -> refused
    let d3 = new_project("no-defaults");
    write_file(
        d3.path(),
        "src/server/Data.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local DEFAULTS = { coins = 0 }
local Data = {}
Data.profile = RoGrid.savedState(DEFAULTS)
return Data
"#,
    );
    let err3 = add_datastore(
        d3.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap_err();
    assert!(err3.message.contains("DEFAULTS"));

    // 4. Existing valid Data.luau WITHOUT Data.CONFIG -> preserved untouched, DataStore.luau created & compiles!
    let d4 = new_project("preserve-data");
    let custom_data = r#"--!strict
local RoGrid = require("@rogrid")
local DEFAULTS = { coins = 100 }
local Data = {}
Data.DEFAULTS = DEFAULTS
Data.profile = RoGrid.savedState(DEFAULTS)
return Data
"#;
    write_file(d4.path(), "src/server/Data.luau", custom_data);
    let ok4 = add_datastore(
        d4.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    match ok4 {
        AddDatastoreOutcome::Created { data_file, .. } => assert!(data_file.is_none()),
        other => panic!("expected Created with data_file=None, got {other:?}"),
    }
    assert_eq!(
        fs::read_to_string(d4.path().join("src/server/Data.luau")).unwrap(),
        custom_data
    );
    assert!(check_project(d4.path()).is_ok());

    // 5. Path traversal identifier rejected
    let err5 = add_datastore(
        d4.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: Some("../Evil".to_string()),
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: true,
        },
    )
    .unwrap_err();
    assert!(err5.message.contains("invalid `module` identifier"));
}

#[test]
fn add_datastore_package_detection_update_diff_crlf_and_check_notices() {
    let dir = new_project("pkg-and-update");
    // Simulate Wally ServerPackages install with `.lua` file
    write_file(dir.path(), "ServerPackages/ProfileStore.lua", "return {}");

    let created = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: Some("Vault".to_string()),
            state: Some("save".to_string()),
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    let ds_path = match created {
        AddDatastoreOutcome::Created {
            datastore_file,
            install_hint,
            ..
        } => {
            assert!(
                install_hint.is_none(),
                "installed ServerPackages/ProfileStore.lua should emit no install hint"
            );
            datastore_file
        }
        other => panic!("expected Created, got {other:?}"),
    };
    let ds_src = fs::read_to_string(&ds_path).unwrap();
    assert!(ds_src.contains("ServerStorage.ServerPackages.ProfileStore"));
    assert!(ds_src.contains("require(\"@server/Vault\")"));
    assert!(ds_src.contains("Vault.save.attach("));

    // Convert line endings to CRLF -> must STILL be treated as unmodified & inherit module/state!
    fs::write(&ds_path, ds_src.replace('\n', "\r\n")).unwrap();
    let up_to_date = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None, // inherited from stamp!
            state: None,  // inherited from stamp!
            out: "DataStore".to_string(),
            diff: false,
            update: true,
            force: false,
        },
    )
    .unwrap();
    assert!(matches!(
        up_to_date,
        AddDatastoreOutcome::UpToDate { version: 1, .. }
    ));

    // Simulate older template v0 with valid body hash -> `rogrid check` prints notice, `--update` upgrades!
    let v0_src = ds_src.replace("datastore/profilestore v1 ", "datastore/profilestore v0 ");
    fs::write(&ds_path, &v0_src).unwrap();
    let checked = check_project(dir.path()).unwrap();
    assert_eq!(checked.template_notices.len(), 1);
    assert!(checked.template_notices[0].contains("v0 (v1 available)"));

    let updated = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: true,
            force: false,
        },
    )
    .unwrap();
    assert!(matches!(
        updated,
        AddDatastoreOutcome::Updated {
            from_version: 0,
            to_version: 1,
            switched_from: None,
            ..
        }
    ));

    // Simulate newer template v99 -> `rogrid check` stays silent and `--update` refuses downgrade!
    let v99_src = ds_src.replace("datastore/profilestore v1 ", "datastore/profilestore v99 ");
    fs::write(&ds_path, &v99_src).unwrap();
    let checked_newer = check_project(dir.path()).unwrap();
    assert!(checked_newer.template_notices.is_empty());
    let err_downgrade = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: true,
            force: false,
        },
    )
    .unwrap_err();
    assert!(err_downgrade.message.contains("refusing to downgrade"));

    // Restore v1, add a local edit -> `--update` refuses, `--diff` shows unified diff, `--update --force` replaces!
    let edited = format!("{ds_src}\n-- custom edit\n");
    fs::write(&ds_path, &edited).unwrap();
    let err_mod = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: true,
            force: false,
        },
    )
    .unwrap_err();
    assert!(err_mod.message.contains("local edits"));

    let diff_out = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: true,
            update: false,
            force: false,
        },
    )
    .unwrap();
    match diff_out {
        AddDatastoreOutcome::Diff {
            unified_diff,
            locally_modified,
            ..
        } => {
            assert!(locally_modified);
            assert!(unified_diff.contains("--- "));
            assert!(unified_diff.contains("@@ "));
            assert!(unified_diff.contains("-- custom edit"));
        }
        other => panic!("expected Diff, got {other:?}"),
    }

    // Switching library requires `--force` and flags `switched_from`
    let err_switch = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::Lapis,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: true,
            force: false,
        },
    )
    .unwrap_err();
    assert!(err_switch.message.contains("switch libraries"));

    let switched = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::Lapis,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: true,
            force: true,
        },
    )
    .unwrap();
    assert!(matches!(
        switched,
        AddDatastoreOutcome::Updated {
            switched_from: Some(DatastoreLibrary::ProfileStore),
            ..
        }
    ));

    // Verify `rogrid eject` works cleanly on scaffolded DataStore project
    let ejected = eject_project(
        dir.path(),
        EjectOptions {
            force: true,
            wire: None,
        },
    )
    .expect("rogrid eject must succeed with scaffolded DataStore");
    assert!(
        ejected
            .ejected_dir
            .join("ServerScriptService/Server/DataStore.luau")
            .exists()
    );
}

#[test]
fn add_datastore_edge_cases_manifest_detection_and_flag_guards() {
    let dir = new_project("add-edge-cases");

    // 1. `--diff` and `--update` cannot be combined
    let err_both = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: true,
            update: true,
            force: false,
        },
    )
    .unwrap_err();
    assert!(err_both.message.contains("cannot be combined"));

    // 2. `--out` colliding with `--module` must be refused
    let err_same = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: Some("Data".to_string()),
            state: None,
            out: "Data".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap_err();
    assert!(err_same.message.contains("cannot match"));

    // 3. `wally.toml` server-dependencies detection before `wally install`
    fs::write(
        dir.path().join("wally.toml"),
        "[server-dependencies]\nMyProfileStore = \"lm-loleris/profilestore@1.0.3\"\n",
    )
    .unwrap();
    // Commented-out `RoGrid.onPlayer` inside existing Data.luau must NOT falsely trigger double-load refusal
    fs::write(
        dir.path().join("src/server/Data.luau"),
        r#"--!strict
local RoGrid = require("@rogrid")
-- Previously used RoGrid.onPlayer here; moved to DataStore.luau.
local DEFAULTS = { coins = 0 }
local Data = {}
Data.DEFAULTS = DEFAULTS
Data.profile = RoGrid.savedState(DEFAULTS)
return Data
"#,
    )
    .unwrap();

    let created = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    match created {
        AddDatastoreOutcome::Created {
            data_file,
            datastore_file,
            install_hint,
            ..
        } => {
            assert!(data_file.is_none());
            let hint = install_hint.expect("should remind user to run package manager install");
            assert!(hint.contains("MyProfileStore"));
            let ds = fs::read_to_string(&datastore_file).unwrap();
            assert!(ds.contains("ServerStorage.ServerPackages.MyProfileStore"));
        }
        other => panic!("expected Created, got {other:?}"),
    }

    // 4. Switching from savedState (ProfileStore) to mirrorState (Lyra) with `--update --force`
    // must still validate `Data.luau` so the user gets a clear error instead of mismatched glue.
    let err_lyra_switch = add_datastore(
        dir.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::Lyra,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: true,
            force: true,
        },
    )
    .unwrap_err();
    assert!(err_lyra_switch.message.contains("mirrorState"));
}

#[test]
fn add_datastore_ast_preflight_styles_keywords_dir_modules_packages_and_custom_out() {
    // 1. M1: `local M = {}`, inline `return { ... }`, `--[[ RoGrid.onPlayer ]]` block comment,
    // and `M.profileCount = RoGrid.state(...)` must ALL pass cleanly!
    let d1 = new_project("ast-styles");
    write_file(
        d1.path(),
        "src/server/Data.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
--[[
RoGrid.onPlayer(function() end)
]]
local DEFAULTS = { coins = 0 }
local M = {}
M.DEFAULTS = DEFAULTS
M.profileCount = RoGrid.state({ total = 0 })
M.profile = RoGrid.savedState(DEFAULTS)
return M
"#,
    );
    let ok1 = add_datastore(
        d1.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    assert!(matches!(
        ok1,
        AddDatastoreOutcome::Created {
            data_file: None,
            ..
        }
    ));
    assert!(check_project(d1.path()).is_ok());

    // Inline `return { ... }` + unrelated `RoGrid.onPlayer` bypassed with `--force` produces a warning
    let d2 = new_project("inline-return-force");
    write_file(
        d2.path(),
        "src/server/Data.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local DEFAULTS = { coins = 0 }
RoGrid.onPlayer(function(_p: Player) end)
return {
	DEFAULTS = DEFAULTS,
	profile = RoGrid.savedState(DEFAULTS),
}
"#,
    );
    assert!(
        add_datastore(
            d2.path(),
            &AddDatastoreOptions {
                library: DatastoreLibrary::Raw,
                module: None,
                state: None,
                out: "DataStore".to_string(),
                diff: false,
                update: false,
                force: false,
            },
        )
        .is_err()
    );
    let ok2 = add_datastore(
        d2.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::Raw,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: true,
        },
    )
    .unwrap();
    match ok2 {
        AddDatastoreOutcome::Created { warnings, .. } => {
            assert!(!warnings.is_empty(), "expected onPlayer warning on --force");
        }
        other => panic!("expected Created, got {other:?}"),
    }

    // 2. M5: `--force` without `--update` preserves stamped `module=` and `state=`
    let d3 = new_project("force-preserves-stamp");
    add_datastore(
        d3.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: Some("Vault".to_string()),
            state: Some("save".to_string()),
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    let reforced = add_datastore(
        d3.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: true,
        },
    )
    .unwrap();
    match reforced {
        AddDatastoreOutcome::Created {
            data_file,
            datastore_file,
            ..
        } => {
            assert!(data_file.is_none(), "must NOT create a second Data.luau");
            let ds = fs::read_to_string(&datastore_file).unwrap();
            assert!(ds.contains("require(\"@server/Vault\")"));
            assert!(ds.contains("Vault.save.attach("));
        }
        other => panic!("expected Created, got {other:?}"),
    }
    assert!(!d3.path().join("src/server/Data.luau").exists());

    // 3. M6: Keywords, shadowed template locals, and `--out init` are rejected
    for (module, state, out) in [
        (None, Some("end"), "DataStore"),
        (Some("Store"), None, "DataStore"),
        (Some("Players"), None, "DataStore"),
        (None, None, "init"),
    ] {
        let err = add_datastore(
            d3.path(),
            &AddDatastoreOptions {
                library: DatastoreLibrary::ProfileStore,
                module: module.map(str::to_string),
                state: state.map(str::to_string),
                out: out.to_string(),
                diff: false,
                update: false,
                force: false,
            },
        )
        .unwrap_err();
        assert!(!err.message.is_empty());
    }

    // 4. M7: Directory-style `src/server/Data/init.luau` is detected and NOT duplicated
    let d4 = new_project("dir-module");
    write_file(
        d4.path(),
        "src/server/Data/init.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local DEFAULTS = { coins = 0 }
local Data = {}
Data.DEFAULTS = DEFAULTS
Data.profile = RoGrid.savedState(DEFAULTS)
return Data
"#,
    );
    let ok4 = add_datastore(
        d4.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::Raw,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    assert!(matches!(
        ok4,
        AddDatastoreOutcome::Created {
            data_file: None,
            ..
        }
    ));
    assert!(!d4.path().join("src/server/Data.luau").exists());
    assert!(check_project(d4.path()).is_ok());

    // 5. M8 + M9: Non-identifier package name (`Packages/profile-store`), `pesde.toml` + `luau_packages`,
    // and custom `--out PlayerStore` notice includes `--out PlayerStore`.
    let d5 = new_project("hyphen-pkg-and-custom-out");
    write_file(d5.path(), "Packages/profile-store/init.luau", "return {}");
    let ok5 = add_datastore(
        d5.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "PlayerStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    let ps_path = match ok5 {
        AddDatastoreOutcome::Created { datastore_file, .. } => datastore_file,
        other => panic!("expected Created, got {other:?}"),
    };
    let ps_src = fs::read_to_string(&ps_path).unwrap();
    assert!(ps_src.contains("ReplicatedStorage.Packages[\"profile-store\"]"));
    let v0_ps = ps_src.replace("datastore/profilestore v1 ", "datastore/profilestore v0 ");
    fs::write(&ps_path, v0_ps).unwrap();
    let checked5 = check_project(d5.path()).unwrap();
    assert_eq!(checked5.template_notices.len(), 1);
    assert!(
        checked5.template_notices[0]
            .contains("rogrid add datastore profilestore --out PlayerStore --diff")
    );

    // Newer stamp `--diff` returns a clear error instead of a downgrade diff
    let v99_ps = ps_src.replace("datastore/profilestore v1 ", "datastore/profilestore v99 ");
    fs::write(&ps_path, v99_ps).unwrap();
    let err_newer_diff = add_datastore(
        d5.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "PlayerStore".to_string(),
            diff: true,
            update: false,
            force: false,
        },
    )
    .unwrap_err();
    assert!(
        err_newer_diff
            .message
            .contains("newer than this RoGrid CLI")
    );

    // Pesde manifest strict spec matching (no false substring match)
    let d6 = new_project("pesde-manifest");
    write_file(
        d6.path(),
        "pesde.toml",
        r#"
[dependencies]
not_lyra = { name = "lyra-scope/unrelated-pkg", version = "^1.0.0" }
MyDoc = { name = "anthony0br/documentservice", version = "^1.2.2", target = "roblox_server" }
"#,
    );
    let ok6_doc = add_datastore(
        d6.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::DocumentService,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    match ok6_doc {
        AddDatastoreOutcome::Created { datastore_file, .. } => {
            let src = fs::read_to_string(&datastore_file).unwrap();
            assert!(src.contains("ServerStorage.ServerPackages.MyDoc"));
            assert!(src.contains("doc:Open()"));
            assert!(src.contains("doc:Close()"));
            assert!(src.contains("doc:Save()"));
            assert!(!src.contains("OpenAsync"));
            assert!(!src.contains("CloseAsync"));
            assert!(!src.contains("SaveAsync"));
        }
        other => panic!("expected Created, got {other:?}"),
    }
    // `not_lyra` must NOT match `lyra` via scope substring!
    let ok6_lyra = add_datastore(
        d6.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::Lyra,
            module: Some("LyraData".to_string()),
            state: None,
            out: "LyraStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    match ok6_lyra {
        AddDatastoreOutcome::Created { datastore_file, .. } => {
            let src = fs::read_to_string(&datastore_file).unwrap();
            assert!(!src.contains("not_lyra"));
            assert!(src.contains("ServerStorage.ServerPackages.Lyra"));
        }
        other => panic!("expected Created, got {other:?}"),
    }

    // M3: `--update` refreshes a stale require path on the same template version after installing into `Packages/`
    let d7 = new_project("update-stale-require");
    add_datastore(
        d7.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    let ds7 = d7.path().join("src/server/DataStore.luau");
    assert!(
        fs::read_to_string(&ds7)
            .unwrap()
            .contains("ServerStorage.ServerPackages.ProfileStore")
    );
    // Now user installs ProfileStore into `Packages/` and runs `--update` (NO `--force` needed!)
    write_file(d7.path(), "Packages/ProfileStore.lua", "return {}");
    let upd7 = add_datastore(
        d7.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: true,
            force: false,
        },
    )
    .unwrap();
    assert!(matches!(upd7, AddDatastoreOutcome::Updated { .. }));
    assert!(
        fs::read_to_string(&ds7)
            .unwrap()
            .contains("ReplicatedStorage.Packages.ProfileStore")
    );

    // L1: `luau_packages/` fallback ONLY applies for `package_manager = "pesde"` when `roblox_packages/` is absent
    let d8_wally = new_project("wally-ignores-luau-pkgs");
    write_file(
        d8_wally.path(),
        "luau_packages/ProfileStore.luau",
        "return {}",
    );
    let out8_wally = add_datastore(
        d8_wally.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    match out8_wally {
        AddDatastoreOutcome::Created {
            datastore_file,
            install_hint,
            ..
        } => {
            assert!(install_hint.is_some(), "Wally must ignore luau_packages/");
            assert!(
                fs::read_to_string(&datastore_file)
                    .unwrap()
                    .contains("ServerStorage.ServerPackages.ProfileStore")
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }
    let d8_pesde = new_project("pesde-uses-luau-pkgs");
    write_file(
        d8_pesde.path(),
        "rogrid.toml",
        r#"
package_manager = "pesde"

[project]
name = "pesde-uses-luau-pkgs"
"#,
    );
    write_file(
        d8_pesde.path(),
        "luau_packages/ProfileStore.luau",
        "return {}",
    );
    let out8_pesde = add_datastore(
        d8_pesde.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::ProfileStore,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap();
    match out8_pesde {
        AddDatastoreOutcome::Created {
            datastore_file,
            install_hint,
            ..
        } => {
            assert!(install_hint.is_none());
            assert!(
                fs::read_to_string(&datastore_file)
                    .unwrap()
                    .contains("ReplicatedStorage.Packages.ProfileStore")
            );
        }
        other => panic!("expected Created, got {other:?}"),
    }

    // L3: `--out` refuses if directory module `src/server/DataStore/init.luau` exists
    let d9 = new_project("out-dir-collision");
    write_file(d9.path(), "src/server/DataStore/init.luau", "return {}");
    let err9 = add_datastore(
        d9.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::Raw,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: false,
            force: false,
        },
    )
    .unwrap_err();
    assert!(err9.message.contains("directory module"));

    // L4: `--update --force` on an unstamped file with no Data.luau creates starter Data.luau too
    let d10 = new_project("update-force-unstamped");
    write_file(
        d10.path(),
        "src/server/DataStore.luau",
        "-- custom unstamped\nreturn {}\n",
    );
    let out10 = add_datastore(
        d10.path(),
        &AddDatastoreOptions {
            library: DatastoreLibrary::Raw,
            module: None,
            state: None,
            out: "DataStore".to_string(),
            diff: false,
            update: true,
            force: true,
        },
    )
    .unwrap();
    assert!(matches!(out10, AddDatastoreOutcome::Updated { .. }));
    assert!(d10.path().join("src/server/Data.luau").exists());
    assert!(check_project(d10.path()).is_ok());

    // L5: Global shadowing (`--module task`) and reserved data fields (`--state DEFAULTS`, `--state CONFIG`) rejected
    for (module, state) in [
        (Some("task"), None),
        (Some("STORE_NAME"), None),
        (None, Some("DEFAULTS")),
        (None, Some("CONFIG")),
    ] {
        assert!(
            add_datastore(
                d10.path(),
                &AddDatastoreOptions {
                    library: DatastoreLibrary::Raw,
                    module: module.map(str::to_string),
                    state: state.map(str::to_string),
                    out: "OtherStore".to_string(),
                    diff: false,
                    update: false,
                    force: false,
                },
            )
            .is_err()
        );
    }
}

#[test]
fn add_datastore_runtime_executes_generated_templates() {
    use std::process::Command;

    // Locate `lune` (required in CI; skip only if absent on non-CI developer machine).
    let lune_check = Command::new("lune").arg("--version").output();
    if lune_check.is_err() || !lune_check.unwrap().status.success() {
        if std::env::var_os("CI").is_some() {
            panic!("`lune` must be installed in CI to execute generated datastore templates");
        }
        return;
    }

    // Scaffold & compile `raw`, `documentservice`, `datakeep`, `lapis`, and `lyra` projects
    let scaffold_and_check = |name: &str, lib: DatastoreLibrary| -> TempDir {
        let dir = new_project(name);
        add_datastore(
            dir.path(),
            &AddDatastoreOptions {
                library: lib,
                module: None,
                state: None,
                out: "DataStore".to_string(),
                diff: false,
                update: false,
                force: false,
            },
        )
        .unwrap();
        check_project(dir.path()).unwrap();
        dir
    };

    let raw_dir = scaffold_and_check("lune-raw", DatastoreLibrary::Raw);
    let doc_dir = scaffold_and_check("lune-docservice", DatastoreLibrary::DocumentService);
    let dk_dir = scaffold_and_check("lune-datakeep", DatastoreLibrary::DataKeep);
    let lapis_dir = scaffold_and_check("lune-lapis", DatastoreLibrary::Lapis);
    let lyra_dir = scaffold_and_check("lune-lyra", DatastoreLibrary::Lyra);

    let harness_dir = TempDir::new().unwrap();
    let harness_path = harness_dir.path().join("verify_templates.luau");
    fs::write(
        &harness_path,
        r#"
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local process = require("@lune/process")
local task = require("@lune/task")

local rawOut = process.args[1]
local docOut = process.args[2]
local dkOut = process.args[3]
local lapisOut = process.args[4]
local lyraOut = process.args[5]

local function createSignal()
	local listeners = {}
	local sig = {}
	function sig:Connect(fn)
		table.insert(listeners, fn)
		local active = true
		return {
			Disconnect = function()
				if not active then return end
				active = false
				local idx = table.find(listeners, fn)
				if idx then table.remove(listeners, idx) end
			end,
		}
	end
	function sig:Fire(...)
		for _, fn in table.clone(listeners) do
			task.spawn(fn, ...)
		end
	end
	function sig:FireSync(...)
		for _, fn in table.clone(listeners) do
			fn(...)
		end
	end
	return sig
end

local function makeRemote(name, className)
	local onServer = createSignal()
	local attrs = {}
	local r = {
		Name = name,
		ClassName = className,
		OnServerEvent = onServer,
		FireClient = function() end,
		FireAllClients = function() end,
		SetAttribute = function(_, k, v) attrs[k] = v end,
		GetAttribute = function(_, k) return attrs[k] end,
		IsA = function(self, c) return self.ClassName == c end,
		Destroy = function() end,
	}
	return r
end

local function makeFolder(name)
	local children = {}
	local attrs = {}
	local folder = {
		Name = name,
		ClassName = "Folder",
		FindFirstChild = function(_, n) return children[n] end,
		GetChildren = function(_)
			local list = {}
			for _, v in children do table.insert(list, v) end
			return list
		end,
		SetAttribute = function(_, k, v) attrs[k] = v end,
		GetAttribute = function(_, k) return attrs[k] end,
		IsA = function(self, c) return self.ClassName == c end,
		Destroy = function() end,
		_children = children,
	}
	setmetatable(folder, {
		__index = function(self, k)
			return children[k]
		end,
	})
	return folder
end

local function createRuntimeEnv(outDir, extraServerPackages, dsHooks)
	local runtimeSrc = fs.readFile(outDir .. "/ReplicatedStorage/RoGrid/init.luau")
	local schemaSrc = fs.readFile(outDir .. "/ReplicatedStorage/RoGrid/Schema.luau")
	local dataSrc = fs.readFile(outDir .. "/ServerScriptService/Server/Data.luau")
	local dsSrc = fs.readFile(outDir .. "/ServerScriptService/Server/DataStore.luau")

	local playersList = {}
	local playerAdded = createSignal()
	local playerRemoving = createSignal()
	local bindToCloseFns = {}

	local Players = {
		PlayerAdded = playerAdded,
		PlayerRemoving = playerRemoving,
		GetPlayers = function() return table.clone(playersList) end,
		GetPlayerByUserId = function(_, uid)
			for _, p in playersList do
				if p.UserId == uid then return p end
			end
			return nil
		end,
	}

	local ReplicatedStorage = makeFolder("ReplicatedStorage")
	local ServerStorage = makeFolder("ServerStorage")
	local ServerPackages = makeFolder("ServerPackages")
	ServerStorage._children["ServerPackages"] = ServerPackages

	local moduleValues = {}
	for pkgName, pkgVal in extraServerPackages or {} do
		local sentinel = { Name = pkgName, ClassName = "ModuleScript" }
		ServerPackages._children[pkgName] = sentinel
		moduleValues[sentinel] = pkgVal
	end

	local rogridFolder = makeFolder("RoGrid")
	local schemaMod = { Name = "Schema", ClassName = "ModuleScript" }
	rogridFolder._children["Schema"] = schemaMod
	ReplicatedStorage._children["RoGrid"] = rogridFolder

	local serverFolder = makeFolder("Server")
	local dataMod = { Name = "Data", ClassName = "ModuleScript" }
	serverFolder._children["Data"] = dataMod

	local RunService = {
		IsServer = function() return true end,
		IsClient = function() return false end,
		IsStudio = function() return true end,
		Heartbeat = createSignal(),
	}
	local CollectionService = {
		GetTagged = function() return {} end,
		GetInstanceAddedSignal = function() return createSignal() end,
		GetInstanceRemovedSignal = function() return createSignal() end,
	}

	local dsData = {}
	local DataStoreService = {
		GetDataStore = function(_, _name)
			return {
				GetAsync = function(_, key)
					if dsHooks and dsHooks.onGet then
						return dsHooks.onGet(key, dsData)
					end
					return dsData[key]
				end,
				UpdateAsync = function(_, key, transform)
					if dsHooks and dsHooks.onUpdate then
						return dsHooks.onUpdate(key, transform, dsData)
					end
					local nextVal = transform(dsData[key])
					dsData[key] = nextVal
					return nextVal
				end,
			}
		end,
	}

	local services = {
		Players = Players,
		ReplicatedStorage = ReplicatedStorage,
		ServerStorage = ServerStorage,
		RunService = RunService,
		CollectionService = CollectionService,
		DataStoreService = DataStoreService,
		ServerScriptService = makeFolder("ServerScriptService"),
	}
	services.ServerScriptService._children["Server"] = serverFolder

	local game = {
		GetService = function(_, name)
			local s = services[name]
			if not s then error("unknown service: " .. tostring(name)) end
			return s
		end,
		BindToClose = function(_, fn)
			table.insert(bindToCloseFns, fn)
		end,
	}

	local InstanceMock = {
		new = function(className)
			local obj
			if className == "Folder" then
				obj = makeFolder("")
			else
				obj = makeRemote("", className)
			end
			local proxy = {}
			return setmetatable(proxy, {
				__index = obj,
				__newindex = function(_, k, v)
					if k == "Parent" and v and v._children then
						v._children[obj.Name] = obj
					end
					obj[k] = v
				end,
			})
		end,
	}

	local scaledTask = table.clone(task)
	scaledTask.wait = function(sec)
		return task.wait((sec or 0) / 1000)
	end

	local loadModule
	local rogridRelCache = {}
	local function customRequire(target)
		if type(target) == "string" then
			local relName = string.match(target, "^%./(.+)$") or string.match(target, "^@self/(.+)$")
			if relName then
				if rogridRelCache[relName] ~= nil then
					return rogridRelCache[relName]
				end
				local filePath = outDir .. "/ReplicatedStorage/RoGrid/" .. relName .. ".luau"
				local modSrc = fs.readFile(filePath)
				local val = loadModule(modSrc, relName, { Name = relName, Parent = rogridFolder })
				rogridRelCache[relName] = val
				return val
			end
		end
		local v = moduleValues[target]
		if v ~= nil then return v end
		error("unregistered require target: " .. tostring(target))
	end

	local function mockTypeof(v)
		if type(v) == "table" then
			local tag = rawget(v, "__mockType")
			if type(tag) == "string" then
				return tag
			end
		end
		return typeof(v)
	end

	loadModule = function(src, chunkName, scriptObj)
		local env = setmetatable({
			game = game,
			script = scriptObj,
			Instance = InstanceMock,
			task = scaledTask,
			typeof = mockTypeof,
			require = customRequire,
			warn = function() end,
		}, { __index = _G })
		local fn = luau.load(luau.compile(src), { debugName = chunkName, environment = env })
		return fn()
	end

	local Schema = loadModule(schemaSrc, "Schema", schemaMod)
	moduleValues[schemaMod] = Schema

	local RoGrid = loadModule(runtimeSrc, "RoGrid", rogridFolder)
	moduleValues[rogridFolder] = RoGrid
	moduleValues["@game/ReplicatedStorage/RoGrid"] = RoGrid

	RoGrid._internal.initServer(Schema)
	local Data = loadModule(dataSrc, "Data", dataMod)
	moduleValues[dataMod] = Data
	moduleValues["@game/ServerScriptService/Server/Data"] = Data
	moduleValues["./Data"] = Data
	RoGrid._internal.registerServerModule("Data", Data, Schema)
	RoGrid._internal.markServerReady()
	local DataStore = loadModule(dsSrc, "DataStore", { Name = "DataStore", Parent = serverFolder })

	local function makePlayer(name, userId)
		local p
		p = {
			__mockType = "Instance",
			Name = name,
			ClassName = "Player",
			UserId = userId,
			Parent = Players,
			kickedWith = nil,
			IsA = function(_, c)
				return c == "Player" or c == "Instance"
			end,
			Kick = function(self, msg)
				self.kickedWith = msg
				self.Parent = nil
			end,
		}
		return p
	end

	local function join(p)
		table.insert(playersList, p)
		playerAdded:Fire(p)
	end

	local function leave(p)
		local idx = table.find(playersList, p)
		if idx then table.remove(playersList, idx) end
		p.Parent = nil
		playerRemoving:FireSync(p)
	end

	local function shutdown()
		for _, fn in bindToCloseFns do
			fn()
		end
	end

	return {
		RoGrid = RoGrid,
		Data = Data,
		DataStore = DataStore,
		dsData = dsData,
		makePlayer = makePlayer,
		join = join,
		leave = leave,
		shutdown = shutdown,
	}
end

-- =========================================================================
-- TEST 1: Raw template (H1 first-write identity + H2 leave during autosave)
-- =========================================================================
do
	local updateCalls = 0
	local holdFirstAutosave = true
	local autosaveStarted = false
	local env = createRuntimeEnv(rawOut, {}, {
		onUpdate = function(key, transform, dsData)
			updateCalls += 1
			if holdFirstAutosave and updateCalls == 1 then
				autosaveStarted = true
				-- Simulate slow DataStore UpdateAsync during which the player leaves!
				task.wait(0.08)
			end
			local nextVal = transform(dsData[key])
			dsData[key] = nextVal
			return nextVal
		end,
	})

	local alice = env.makePlayer("Alice", 1001)
	env.join(alice)
	task.wait(0.01)

	-- H1 check: first write MUST succeed and NOT detach!
	assert(env.Data.profile.canWrite(alice), "raw H1: expected canWrite=true after join")
	env.Data.awardCoins(alice, 5)
	assert(env.Data.profile.canWrite(alice), "raw H1: store detached after first write!")
	assert(env.Data.profile.get(alice).coins == 5, "raw H1: expected coins=5")

	-- Wait until autosave starts (60s scaled -> 0.06s), then write +100 and leave MID-autosave!
	local deadline = os.clock() + 1.0
	while not autosaveStarted and os.clock() < deadline do
		task.wait(0.005)
	end
	assert(autosaveStarted, "raw H2: expected periodic autosave to start")
	env.Data.awardCoins(alice, 100)
	assert(env.Data.profile.get(alice).coins == 105, "raw H2: expected coins=105 before leave")

	-- Leave while autosave UpdateAsync is still in flight, AND rejoin 0ms later (M1 race check!)
	task.spawn(function()
		env.leave(alice)
	end)
	local alice2 = env.makePlayer("Alice", 1001)
	env.join(alice2)

	local joinDeadline = os.clock() + 1.0
	while not env.Data.profile.canWrite(alice2) and os.clock() < joinDeadline do
		task.wait(0.005)
	end
	assert(env.Data.profile.canWrite(alice2), "raw H2/M1: rejoin hung or failed after 0ms leave-during-autosave")
	assert(env.dsData["Player_1001"] ~= nil and env.dsData["Player_1001"].coins == 105, "raw M1: final snapshot rolled back! got " .. tostring(env.dsData["Player_1001"] and env.dsData["Player_1001"].coins))
	assert(env.Data.profile.get(alice2).coins == 105, "raw M1: 0ms rejoined player rolled back! got " .. tostring(env.Data.profile.get(alice2).coins))
	env.leave(alice2)
	env.shutdown()
end

-- =========================================================================
-- TEST 2: DocumentService 1.2.2 template (H3 Open/Close/Save + M2 close retry & rejoin guard)
-- =========================================================================
do
	local openCount = 0
	local closeAttempts = 0
	local closeSucceeded = false
	local saveCount = 0
	local docCache = {}
	local mockDocumentService = {
		DocumentStore = {
			new = function(cfg)
				local docsByKey = {}
				return {
					GetDocument = function(_, key)
						if docsByKey[key] then return docsByKey[key] end
						local isOpen = false
						local isClosing = false
						local cache = table.clone(cfg.default)
						local hooks = {}
						local doc = {}
						-- DocumentService 1.2.2 API ONLY (NO OpenAsync / CloseAsync / SaveAsync!)
						function doc:Open()
							assert(not isOpen and not isClosing, "DocumentService 1.2.2: cannot open while already open or closing")
							openCount += 1
							isOpen = true
							return { success = true, data = cache }
						end
						function doc:IsOpen()
							return isOpen
						end
						function doc:GetCache()
							return cache
						end
						function doc:SetCache(nextData)
							cache = nextData
							docCache[key] = nextData
						end
						function doc:Save()
							saveCount += 1
							return { success = true }
						end
						function doc:HookBefore(_ev, fn)
							table.insert(hooks, fn)
							return function() end
						end
						function doc:Close()
							isClosing = true
							for _, fn in hooks do fn() end
							task.wait(0.03)
							closeAttempts += 1
							-- Fail first attempt to verify M2 close retry!
							if closeAttempts == 1 then
								isClosing = false
								return { success = false, reason = "RobloxAPIError" }
							end
							closeSucceeded = true
							isOpen = false
							isClosing = false
							return { success = true }
						end
						docsByKey[key] = doc
						return doc
					end,
				}
			end,
		},
	}

	local env = createRuntimeEnv(docOut, { DocumentService = mockDocumentService })
	local bob = env.makePlayer("Bob", 2002)
	env.join(bob)
	task.wait(0.01)
	assert(openCount == 1, "doc H3: expected doc:Open() to be called")
	assert(env.Data.profile.canWrite(bob), "doc H3: expected canWrite=true")
	env.Data.awardCoins(bob, 42)
	env.DataStore.saveNow(bob)
	assert(saveCount == 1, "doc H3: expected doc:Save() to be called")

	-- Trigger leave (first Close fails, retry succeeds) and immediately rejoin while closing -> caught & kicked!
	task.spawn(function()
		env.leave(bob)
	end)
	task.wait(0.01)
	local bobRejoin = env.makePlayer("Bob", 2002)
	env.join(bobRejoin)

	local closeDeadline = os.clock() + 1.0
	while not closeSucceeded and os.clock() < closeDeadline do
		task.wait(0.005)
	end
	assert(bobRejoin.kickedWith ~= nil, "doc M2: rejoin during Close() assertion must kick cleanly instead of stranding pending")
	assert(closeAttempts == 2 and closeSucceeded, "doc M2: expected Close() retry to succeed after transient failure")
end

-- =========================================================================
-- TEST 3: DataKeep template (M4 zero activeKeeps leak + L7 caught Release rejection)
-- =========================================================================
do
	local releaseCount = 0
	local releaseCatchAttached = false
	local mockDataKeep = {
		GetStore = function(_name, defaults)
			local store = {
				LoadKeep = function(_, _key)
					local active = true
					local overwritten = createSignal()
					local released = createSignal()
					local keep = {
						Data = table.clone(defaults),
						Overwritten = overwritten,
						Released = released,
						AddUserId = function() end,
						Reconcile = function() end,
						IsActive = function() return active end,
						Save = function() end,
						Release = function()
							if not active then return end
							active = false
							releaseCount += 1
							released:FireSync()
							return {
								catch = function(_, fn)
									releaseCatchAttached = true
									fn("simulated release rejection")
								end,
							}
						end,
					}
					return {
						await = function() return true, keep end,
					}
				end,
			}
			return {
				await = function() return true, store end,
			}
		end,
	}

	local env = createRuntimeEnv(dkOut, { DataKeep = mockDataKeep })
	local carol = env.makePlayer("Carol", 3003)
	env.join(carol)
	task.wait(0.01)
	assert(env.Data.profile.canWrite(carol), "datakeep: expected canWrite=true")
	assert(env.DataStore.getSession(carol) ~= nil, "datakeep: expected active session")
	env.Data.awardCoins(carol, 10)
	env.leave(carol)
	task.wait(0.01)
	assert(releaseCount == 1, "datakeep: expected Release() once")
	assert(releaseCatchAttached, "datakeep L7: expected Release() promise rejection to be caught")
	assert(env.DataStore.getSession(carol) == nil, "datakeep M4: activeKeeps leaked player after normal leave!")
end

-- =========================================================================
-- TEST 4: Lapis template (L6 beforeClose clears activeDocs so saveNow never throws)
-- =========================================================================
do
	local triggerLibraryClose
	local mockLapis = {
		createCollection = function(_name, cfg)
			return {
				load = function(_, _key, _ids)
					local data = table.clone(cfg.defaultData)
					local closed = false
					local beforeCloseFn
					local doc = {}
					function doc:read() return data end
					function doc:write(nextData) data = nextData end
					function doc:beforeClose(fn) beforeCloseFn = fn end
					function doc:save()
						assert(not closed, "Cannot save a closed document")
						return { catch = function() end }
					end
					function doc:close()
						if beforeCloseFn then beforeCloseFn() end
						closed = true
						return { await = function() return true end, catch = function() end }
					end
					triggerLibraryClose = function()
						if beforeCloseFn then beforeCloseFn() end
						closed = true
					end
					return { await = function() return true, doc end }
				end,
			}
		end,
	}
	local env = createRuntimeEnv(lapisOut, { Lapis = mockLapis })
	local dave = env.makePlayer("Dave", 4004)
	env.join(dave)
	task.wait(0.01)
	assert(env.Data.profile.canWrite(dave), "lapis: expected canWrite=true")
	env.DataStore.saveNow(dave)
	triggerLibraryClose()
	-- L6: saveNow after library-initiated beforeClose MUST be a no-op, not throw!
	env.DataStore.saveNow(dave)
	assert(env.DataStore.getSession(dave) == nil, "lapis L6: activeDocs must be cleared in beforeClose")
end

-- =========================================================================
-- TEST 5: Lyra template (L0 2-return sync(player, data) without nil/arity bug)
-- =========================================================================
do
	local mockLyra = {
		createPlayerStore = function(cfg)
			local dataByUser = {}
			local store = {}
			function store:loadAsync(player)
				local uid = tostring(player.UserId)
				dataByUser[uid] = table.clone(cfg.template)
				for _, cb in cfg.changedCallbacks do
					cb(uid, dataByUser[uid])
				end
			end
			function store:updateAsync(player, mutator)
				local uid = tostring(player.UserId)
				local draft = table.clone(dataByUser[uid])
				if mutator(draft) then
					dataByUser[uid] = draft
					for _, cb in cfg.changedCallbacks do
						cb(uid, draft)
					end
				end
				return true
			end
			function store:saveAsync() end
			function store:unloadAsync() end
			function store:closeAsync() end
			return store
		end,
	}
	local env = createRuntimeEnv(lyraOut, { Lyra = mockLyra })
	local eve = env.makePlayer("Eve", 5005)
	env.join(eve)
	task.wait(0.01)
	assert(env.Data.profile.get(eve) ~= nil and env.Data.profile.get(eve).coins == 0, "lyra L0: expected initial synced state")
	env.DataStore.update(eve, function(d)
		d.coins += 77
		return true
	end)
	assert(env.Data.profile.get(eve).coins == 77, "lyra L0: expected updated synced coins=77")
	env.leave(eve)
	env.shutdown()
end

print("ALL_TEMPLATE_RUNTIME_TESTS_PASSED")
"#,
    )
    .unwrap();

    let output = Command::new("lune")
        .arg("run")
        .arg(&harness_path)
        .arg(raw_dir.path().join(".rogrid/out"))
        .arg(doc_dir.path().join(".rogrid/out"))
        .arg(dk_dir.path().join(".rogrid/out"))
        .arg(lapis_dir.path().join(".rogrid/out"))
        .arg(lyra_dir.path().join(".rogrid/out"))
        .output()
        .expect("failed to run lune template runtime test");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("ALL_TEMPLATE_RUNTIME_TESTS_PASSED"),
        "Lune template runtime verification failed!\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
