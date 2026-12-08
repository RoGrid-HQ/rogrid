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
    assert!(err3.message.contains("Data.DEFAULTS"));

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
        AddDatastoreOutcome::UpToDate {
            version: 1,
            locally_modified: false,
            ..
        }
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
            .join("src/server/DataStore.luau")
            .exists()
            || ejected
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
