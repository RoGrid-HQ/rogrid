use std::fs;
use std::process::Command;

use full_moon::LuaVersion;
use rogrid::check_project;
use rogrid::diagnostics::codes;
use rogrid::eject::{EjectOptions, eject_project};
use serde_json::Value;
use tempfile::TempDir;

mod common;
use common::{expect_error_code, write_file};

const ALL_SUBMODULES: &[&str] = &["react", "fusion", "vide", "profilestore", "lapis", "lyra"];

#[test]
fn valid_submodule_imports_rewrite_tree_shake_prune_and_always_emit_stubs() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    write_file(root, "rogrid.toml", "[project]\nname = \"submod-test\"\n");
    write_file(
        root,
        "src/server/Data.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

local Data = {}
Data.profile = RoGrid.savedState({ coins = 0 })
Data.mirror = RoGrid.mirrorState({ xp = 0 })
Data.round = RoGrid.state({ phase = "lobby" })
Data.scores = RoGrid.publicMap("string", { pts = 0 })
return Data
"#,
    );
    write_file(
        root,
        "src/client/main.luau",
        r#"--!strict
local Data = require("@net/server/Data")
local _ = Data.round.peek()
"#,
    );

    // 1. With ZERO submodule imports:
    //    - All 6 stubs are STILL emitted under `.rogrid/stubs/rogrid/<name>.luau`
    //    - Neither `ReplicatedStorage/RoGrid/Modules` nor `ServerScriptService/RoGrid/Modules` exists in `.rogrid/out/`
    let res0 = check_project(root).expect("project with zero submodule imports should compile");
    assert!(
        !root
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Modules")
            .exists(),
        "unused client Modules dir must not be emitted"
    );
    assert!(
        !root
            .join(".rogrid/out/ServerScriptService/RoGrid/Modules")
            .exists(),
        "unused server RoGrid/Modules dir must not be emitted"
    );

    for name in ALL_SUBMODULES {
        let stub_path = root.join(format!(".rogrid/stubs/rogrid/{name}.luau"));
        assert!(
            stub_path.exists(),
            "stub for @rogrid/{name} must always be emitted"
        );
        let stub_src = fs::read_to_string(&stub_path).unwrap();
        assert!(
            stub_src.contains("require(\"@rogrid\")"),
            "stub for @rogrid/{name} must rewrite runtime require to @rogrid"
        );
        assert!(
            !stub_src.contains("require(\"../runtime\")"),
            "stub for @rogrid/{name} must not leak ../runtime"
        );
        let parsed = full_moon::parse_fallible(&stub_src, LuaVersion::luau());
        assert!(
            parsed.errors().is_empty(),
            "stub for @rogrid/{name} must parse cleanly: {:?}",
            parsed.errors()
        );
    }

    // Sourcemap must NOT leak server submodule stubs under ReplicatedStorage/RoGrid
    let sm: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap())
            .unwrap();
    let sm_str = sm.to_string();
    assert!(!sm_str.contains("profilestore"));
    assert!(!sm_str.contains("lapis"));
    assert!(!sm_str.contains("lyra"));

    // `@rogrid` stub includes MirrorStateHandle.validate and named client proxy types
    let rogrid_stub = fs::read_to_string(root.join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    assert!(rogrid_stub.contains("validate: (value: any) -> (boolean, string?),"));
    assert!(rogrid_stub.contains("export type ClientStateProxy<T>"));
    assert!(rogrid_stub.contains("export type ClientManagedStateProxy<T>"));
    assert!(rogrid_stub.contains("export type ClientMapProxy<K, T>"));

    // `@net/server/Data` stub uses __RoGrid named proxy types and re-exports StateConnection
    let data_stub = fs::read_to_string(root.join(".rogrid/stubs/net/server/Data.luau")).unwrap();
    assert!(data_stub.contains("local __RoGrid = require(\"@rogrid\")"));
    assert!(data_stub.contains("export type StateConnection = __RoGrid.StateConnection"));
    assert!(data_stub.contains("profile: __RoGrid.ClientManagedStateProxy<ReadOnly_profile>,"));
    assert!(data_stub.contains("mirror: __RoGrid.ClientManagedStateProxy<ReadOnly_mirror>,"));
    assert!(data_stub.contains("round: __RoGrid.ClientStateProxy<ReadOnly_round>,"));
    assert!(data_stub.contains("scores: __RoGrid.ClientMapProxy<string, ReadOnly_scores>,"));
    assert_eq!(res0.ir.total_states(), 4);

    // 2. Import `@rogrid/react`, `@rogrid/fusion`, `@rogrid/vide` on client and
    //    `@rogrid/profilestore`, `@rogrid/lapis`, `@rogrid/lyra` on server.
    write_file(
        root,
        "src/client/UiBindings.luau",
        r#"--!strict
local RoGridReact = require("@rogrid/react")
local RoGridFusion = require("@rogrid/fusion")
local RoGridVide = require("@rogrid/vide")
return {
	react = RoGridReact,
	fusion = RoGridFusion,
	vide = RoGridVide,
}
"#,
    );
    write_file(
        root,
        "src/server/Stores.luau",
        r#"--!strict
local PS = require("@rogrid/profilestore")
local Lapis = require("@rogrid/lapis")
local Lyra = require("@rogrid/lyra")
return { PS = PS.bind, Lapis = Lapis.bind, Lyra = Lyra.createPlayerStore }
"#,
    );

    check_project(root).expect("all 6 valid submodule imports must compile");

    let client_out = fs::read_to_string(
        root.join(".rogrid/out/StarterPlayer/StarterPlayerScripts/RoGrid/Client/UiBindings.luau"),
    )
    .unwrap();
    assert!(client_out.contains("\"@game/ReplicatedStorage/RoGrid/Modules/react\""));
    assert!(client_out.contains("\"@game/ReplicatedStorage/RoGrid/Modules/fusion\""));
    assert!(client_out.contains("\"@game/ReplicatedStorage/RoGrid/Modules/vide\""));

    let server_out =
        fs::read_to_string(root.join(".rogrid/out/ServerScriptService/RoGrid/Server/Stores.luau"))
            .unwrap();
    assert!(server_out.contains("\"@game/ServerScriptService/RoGrid/Modules/profilestore\""));
    assert!(server_out.contains("\"@game/ServerScriptService/RoGrid/Modules/lapis\""));
    assert!(server_out.contains("\"@game/ServerScriptService/RoGrid/Modules/lyra\""));

    for name in ["react", "fusion", "vide"] {
        let p = root.join(format!(
            ".rogrid/out/ReplicatedStorage/RoGrid/Modules/{name}.luau"
        ));
        assert!(p.exists(), "client submodule {name} must be emitted");
        let content = fs::read_to_string(&p).unwrap();
        assert!(content.contains("require(\"@game/ReplicatedStorage/RoGrid/Runtime\")"));
        assert!(!content.contains("require(\"../runtime\")"));
        assert!(full_moon::parse(&content).is_ok());
    }
    for name in ["profilestore", "lapis", "lyra"] {
        let p = root.join(format!(
            ".rogrid/out/ServerScriptService/RoGrid/Modules/{name}.luau"
        ));
        assert!(p.exists(), "server submodule {name} must be emitted");
        assert!(
            !root
                .join(format!(
                    ".rogrid/out/ReplicatedStorage/RoGrid/Modules/{name}.luau"
                ))
                .exists(),
            "server submodule {name} must NEVER be emitted under ReplicatedStorage"
        );
        let content = fs::read_to_string(&p).unwrap();
        assert!(content.contains("require(\"@game/ReplicatedStorage/RoGrid/Runtime\")"));
        assert!(!content.contains("require(\"../runtime\")"));
        assert!(full_moon::parse(&content).is_ok());
    }
    // Re-checking unchanged project must not leak server submodules into ReplicatedStorage or sourcemap
    let sm_after = fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap();
    assert!(!sm_after.contains("profilestore"));
    assert!(!sm_after.contains("lapis"));
    assert!(!sm_after.contains("lyra"));

    // 3. Tree-shake down to ONLY `react` and `profilestore`: unused files disappear
    write_file(
        root,
        "src/client/UiBindings.luau",
        r#"--!strict
local RoGridReact = require("@rogrid/react")
return { react = RoGridReact }
"#,
    );
    write_file(
        root,
        "src/server/Stores.luau",
        r#"--!strict
local PS = require("@rogrid/profilestore")
return { PS = PS.bind }
"#,
    );
    check_project(root).expect("subset submodule imports must compile");

    assert!(
        root.join(".rogrid/out/ReplicatedStorage/RoGrid/Modules/react.luau")
            .exists()
    );
    assert!(
        !root
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Modules/fusion.luau")
            .exists()
    );
    assert!(
        !root
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Modules/vide.luau")
            .exists()
    );
    assert!(
        root.join(".rogrid/out/ServerScriptService/RoGrid/Modules/profilestore.luau")
            .exists()
    );
    assert!(
        !root
            .join(".rogrid/out/ServerScriptService/RoGrid/Modules/lapis.luau")
            .exists()
    );
    assert!(
        !root
            .join(".rogrid/out/ServerScriptService/RoGrid/Modules/lyra.luau")
            .exists()
    );

    // 4. Remove ALL submodule imports: incremental dev sync prunes the now-empty directories too!
    fs::remove_file(root.join("src/client/UiBindings.luau")).unwrap();
    fs::remove_file(root.join("src/server/Stores.luau")).unwrap();
    check_project(root).expect("removal of submodule imports must compile");

    assert!(
        !root
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Modules")
            .exists(),
        "empty Modules/ dir must be pruned on incremental dev rebuild"
    );
    assert!(
        !root
            .join(".rogrid/out/ServerScriptService/RoGrid/Modules")
            .exists(),
        "empty ServerScriptService/RoGrid/Modules/ dir must be pruned on incremental dev rebuild"
    );
}

#[test]
fn rejects_unknown_case_mismatch_nested_and_cross_realm_submodule_imports() {
    // 1. Unknown submodule
    let d1 = TempDir::new().unwrap();
    write_file(d1.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d1.path(),
        "src/client/main.luau",
        "local X = require(\"@rogrid/nonexistent\")\nlocal _ = X\n",
    );
    let errs1 = check_project(d1.path()).err().unwrap();
    let diag1 = expect_error_code(&errs1, codes::IMPORT_UNKNOWN_ALIAS);
    assert!(
        diag1
            .help
            .as_deref()
            .is_some_and(|h| h.contains("@rogrid/react") && h.contains("@rogrid/profilestore")),
        "unknown submodule diagnostic should list available modules: {:?}",
        diag1.help
    );

    // 2. Empty and nested subpaths
    for bad in ["@rogrid/", "@rogrid/react/extra"] {
        let d = TempDir::new().unwrap();
        write_file(d.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
        write_file(
            d.path(),
            "src/client/main.luau",
            &format!("local X = require(\"{bad}\")\nlocal _ = X\n"),
        );
        let errs = check_project(d.path()).err().unwrap();
        expect_error_code(&errs, codes::IMPORT_UNKNOWN_ALIAS);
    }

    // 3. Case-only typo -> IMPORT_CASE_MISMATCH suggesting lowercase
    for (realm_path, bad, expected) in [
        ("src/client/main.luau", "@rogrid/React", "@rogrid/react"),
        (
            "src/server/main.luau",
            "@rogrid/ProfileStore",
            "@rogrid/profilestore",
        ),
        ("src/server/main.luau", "@rogrid/Lyra", "@rogrid/lyra"),
    ] {
        let d = TempDir::new().unwrap();
        write_file(d.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
        write_file(
            d.path(),
            realm_path,
            &format!("local X = require(\"{bad}\")\nlocal _ = X\n"),
        );
        let errs = check_project(d.path()).err().unwrap();
        let diag = expect_error_code(&errs, codes::IMPORT_CASE_MISMATCH);
        assert!(
            diag.help.as_deref().is_some_and(|h| h.contains(expected)),
            "expected suggestion `{expected}`, got: {:?}",
            diag.help
        );
    }

    // 4. Cross-realm rejections: client module in server/shared, server module in client/shared
    let cross_cases = [
        ("src/server/Bad.luau", "@rogrid/react"),
        ("src/shared/Bad.luau", "@rogrid/fusion"),
        ("src/shared/Bad.luau", "@rogrid/vide"),
        ("src/client/Bad.luau", "@rogrid/profilestore"),
        ("src/shared/Bad.luau", "@rogrid/lapis"),
        ("src/client/Bad.luau", "@rogrid/lyra"),
    ];
    for (file, req) in cross_cases {
        let d = TempDir::new().unwrap();
        write_file(d.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
        write_file(
            d.path(),
            file,
            &format!("local X = require(\"{req}\")\nreturn X\n"),
        );
        let errs = check_project(d.path()).err().unwrap();
        expect_error_code(&errs, codes::IMPORT_CROSS_REALM);
    }
}

#[test]
fn standalone_datastore_module_auto_boots_without_rogrid_import_or_return_and_client_does_not() {
    for sub in ["profilestore", "lapis", "lyra"] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write_file(root, "rogrid.toml", "[project]\nname = \"autoboot\"\n");
        write_file(
            root,
            "src/server/Data.luau",
            r#"--!strict
local RoGrid = require("@rogrid")
local Data = {}
Data.profile = RoGrid.savedState({ coins = 0 })
Data.mirror = RoGrid.mirrorState({ coins = 0 })
return Data
"#,
        );
        // Standalone DataStore.luau: NO `require("@rogrid")`, NO trailing `return`!
        let helper_method = if sub == "lyra" {
            "createPlayerStore"
        } else {
            "bind"
        };
        write_file(
            root,
            "src/server/DataStore.luau",
            &format!(
                "--!strict\nlocal Sub = require(\"@rogrid/{sub}\")\nlocal Data = require(\"@server/Data\")\nlocal _ = Sub.{helper_method}\nlocal _ = Data\n"
            ),
        );
        write_file(root, "src/server/main.luau", "--!strict\nlocal _ = 1\n");
        // Client helper importing `@rogrid/react` (auto_boot: false) must NOT be auto-booted
        write_file(
            root,
            "src/client/Hud.luau",
            "--!strict\nlocal ReactBind = require(\"@rogrid/react\")\nreturn ReactBind\n",
        );

        let res = check_project(root)
            .unwrap_or_else(|e| panic!("auto-boot test for @rogrid/{sub} failed: {e:#?}"));
        let ds_mod = res
            .ir
            .modules
            .iter()
            .find(|m| m.module_path == "DataStore")
            .unwrap();
        assert!(ds_mod.is_auto_booted());

        let hud_mod = res
            .ir
            .modules
            .iter()
            .find(|m| m.module_path == "Hud")
            .unwrap();
        assert!(!hud_mod.is_auto_booted());

        // Emitted DataStore.luau gets `return nil` appended cleanly
        let ds_out = fs::read_to_string(
            root.join(".rogrid/out/ServerScriptService/RoGrid/Server/DataStore.luau"),
        )
        .unwrap();
        assert!(
            ds_out.ends_with("return nil\n"),
            "auto-booted DataStore.luau without return must get trailing return nil:\n{ds_out}"
        );

        // RoGridBoot.server.luau requires DataStore AFTER markServerReady() and BEFORE main
        let server_boot = fs::read_to_string(
            root.join(".rogrid/out/ServerScriptService/RoGrid/RoGridBoot.server.luau"),
        )
        .unwrap();
        let ready_pos = server_boot.find("markServerReady()").unwrap();
        let ds_pos = server_boot
            .find("require(\"@game/ServerScriptService/RoGrid/Server/DataStore\")")
            .expect("DataStore must be auto-required in RoGridBoot.server.luau");
        let main_pos = server_boot
            .find("require(\"@game/ServerScriptService/RoGrid/Server/main\")")
            .unwrap();
        assert!(ready_pos < ds_pos && ds_pos < main_pos);

        // RoGridBoot.client.luau must NOT auto-require Hud.luau
        let client_boot =
            fs::read_to_string(root.join(
                ".rogrid/out/StarterPlayer/StarterPlayerScripts/RoGrid/RoGridBoot.client.luau",
            ))
            .unwrap();
        assert!(!client_boot.contains("./Client/Hud"));
    }
}

#[test]
fn eject_includes_only_used_submodules_and_builds_standalone_rbxl() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    write_file(
        root,
        "rogrid.toml",
        "[project]\nname = \"eject-submod\"\nsync = \"rojo\"\n",
    );
    write_file(
        root,
        "src/server/Data.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Data = {}
Data.profile = RoGrid.savedState({ coins = 0 })
return Data
"#,
    );
    write_file(
        root,
        "src/server/DataStore.luau",
        r#"--!strict
local ProfileStoreBind = require("@rogrid/profilestore")
local Data = require("@server/Data")
local _ = ProfileStoreBind.bind
local _ = Data
"#,
    );
    write_file(
        root,
        "src/client/main.luau",
        r#"--!strict
local RoGridVide = require("@rogrid/vide")
local Data = require("@net/server/Data")
local _ = RoGridVide
local _ = Data
"#,
    );

    let ejected = eject_project(
        root,
        EjectOptions {
            force: false,
            wire: None,
            place: None,
        },
    )
    .expect("eject with submodules must succeed");
    assert!(ejected.project_json.exists());

    // Only used submodules exist in ejected/
    assert!(
        root.join("ejected/ReplicatedStorage/RoGrid/Modules/vide.luau")
            .exists()
    );
    assert!(
        !root
            .join("ejected/ReplicatedStorage/RoGrid/Modules/react.luau")
            .exists()
    );
    assert!(
        !root
            .join("ejected/ReplicatedStorage/RoGrid/Modules/fusion.luau")
            .exists()
    );
    assert!(
        root.join("ejected/ServerScriptService/RoGrid/Modules/profilestore.luau")
            .exists()
    );
    assert!(
        !root
            .join("ejected/ServerScriptService/RoGrid/Modules/lapis.luau")
            .exists()
    );
    assert!(
        !root
            .join("ejected/ServerScriptService/RoGrid/Modules/lyra.luau")
            .exists()
    );
    // Strict release isolation: Inspector.luau never in ejected/
    assert!(
        !root
            .join("ejected/ServerScriptService/RoGrid/RoGridInspector.luau")
            .exists()
    );
    assert!(
        !root
            .join("ejected/ReplicatedStorage/RoGrid/Inspector.luau")
            .exists()
    );

    // Delete `.rogrid/` completely and verify standalone `rojo build` succeeds!
    fs::remove_dir_all(root.join(".rogrid")).unwrap();
    let out_rbxl = root.join("standalone.rbxl");
    let status = Command::new("rojo")
        .arg("build")
        .arg(root.join("default.project.json"))
        .arg("-o")
        .arg(&out_rbxl)
        .status()
        .expect("rojo must be installed");
    assert!(
        status.success(),
        "standalone ejected project with submodules must build via rojo"
    );
    assert!(out_rbxl.exists());
}

#[test]
fn datastore_store_single_import_compiles_and_injects_package_loader() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    write_file(
        root,
        "rogrid.toml",
        "[project]\nname = \"ds-store-test\"\nsync = \"rojo\"\n",
    );
    // Wally-style `.lua` linker for ProfileStore + Pesde-style lowercase `.luau` for lapis
    write_file(root, "ServerPackages/ProfileStore.lua", "return {}\n");
    write_file(root, "ServerPackages/lapis.luau", "return {}\n");
    write_file(root, "ServerPackages/Lyra/init.lua", "return {}\n");

    write_file(
        root,
        "src/server/Data.luau",
        r#"--!strict
local ProfileStore = require("@rogrid/profilestore")

return {
	profile = ProfileStore.store("PlayerData_v1", {
		coins = 0,
		inventory = {} :: { string },
	}, { mock = "studio" }),
}
"#,
    );
    write_file(
        root,
        "src/server/LapisData.luau",
        r#"--!strict
local Lapis = require("@rogrid/lapis")

local DEFAULTS = {
	xp = 0,
}

local LapisData = {}
LapisData.stats = Lapis.store("Stats_v1", DEFAULTS)
return LapisData
"#,
    );
    write_file(
        root,
        "src/server/LyraData.luau",
        r#"--!strict
local Lyra = require("@rogrid/lyra")

local LyraData = {
	bag = Lyra.store("Bag_v1", {
		items = {} :: { string },
	}),
}
return LyraData
"#,
    );
    write_file(
        root,
        "src/client/main.luau",
        r#"--!strict
local Data = require("@net/server/Data")
local LapisData = require("@net/server/LapisData")
local LyraData = require("@net/server/LyraData")
local _ = { Data, LapisData, LyraData }
"#,
    );

    let res = rogrid::check_project(root)
        .expect("single-import DataStore.store() declarations must compile");

    let data_mod = res
        .ir
        .modules
        .iter()
        .find(|m| m.module_path == "Data")
        .unwrap();
    assert_eq!(data_mod.states.len(), 1);
    assert_eq!(data_mod.states[0].name, "profile");
    assert_eq!(data_mod.states[0].kind, rogrid::ir::StateKind::SavedPlayer);

    let lapis_mod = res
        .ir
        .modules
        .iter()
        .find(|m| m.module_path == "LapisData")
        .unwrap();
    assert_eq!(lapis_mod.states.len(), 1);
    assert_eq!(lapis_mod.states[0].name, "stats");
    assert_eq!(lapis_mod.states[0].kind, rogrid::ir::StateKind::SavedPlayer);

    let lyra_mod = res
        .ir
        .modules
        .iter()
        .find(|m| m.module_path == "LyraData")
        .unwrap();
    assert_eq!(lyra_mod.states.len(), 1);
    assert_eq!(lyra_mod.states[0].name, "bag");
    assert_eq!(lyra_mod.states[0].kind, rogrid::ir::StateKind::MirrorPlayer);

    // Emitted submodules receive exact-casing compile-time lazy requires
    let emitted_ps = fs::read_to_string(
        root.join(".rogrid/out/ServerScriptService/RoGrid/Modules/profilestore.luau"),
    )
    .unwrap();
    assert!(
        emitted_ps.contains("require(\"@game/ServerStorage/ServerPackages/ProfileStore\")"),
        "expected ProfileStore loader injection, got:\n{emitted_ps}"
    );
    let emitted_lapis =
        fs::read_to_string(root.join(".rogrid/out/ServerScriptService/RoGrid/Modules/lapis.luau"))
            .unwrap();
    assert!(
        emitted_lapis.contains("require(\"@game/ServerStorage/ServerPackages/lapis\")"),
        "expected exact lowercase lapis loader injection"
    );
    let emitted_lyra =
        fs::read_to_string(root.join(".rogrid/out/ServerScriptService/RoGrid/Modules/lyra.luau"))
            .unwrap();
    assert!(
        emitted_lyra.contains("require(\"@game/ServerStorage/ServerPackages/Lyra\")"),
        "expected Lyra init.lua loader injection"
    );

    // Editor stubs NEVER receive the package loader injection (keeps luau-lsp clean)
    let stub_ps = fs::read_to_string(root.join(".rogrid/stubs/rogrid/profilestore.luau")).unwrap();
    assert!(stub_ps.contains("local _loadDefaultLib: (() -> any)? = nil"));
}

#[test]
fn datastore_store_rejects_malformed_unsafe_and_client_package_misplacement() {
    // 1. Bare unreturned call
    {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write_file(root, "rogrid.toml", "[project]\nname = \"bad-bare\"\n");
        write_file(
            root,
            "src/server/Data.luau",
            r#"--!strict
local ProfileStore = require("@rogrid/profilestore")
ProfileStore.store("PlayerData_v1", { coins = 0 })
"#,
        );
        let diags = rogrid::check_project(root)
            .err()
            .expect("bare ProfileStore.store() must fail");
        assert!(
            diags.iter().any(|d| d.code == "api/malformed-call"),
            "expected api/malformed-call, got: {diags:?}"
        );
    }

    // 2. Non-DataStore-safe field type
    {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write_file(root, "rogrid.toml", "[project]\nname = \"bad-type\"\n");
        write_file(
            root,
            "src/server/Data.luau",
            r#"--!strict
local ProfileStore = require("@rogrid/profilestore")
return {
	profile = ProfileStore.store("PlayerData_v1", { pos = Vector3.zero }),
}
"#,
        );
        let diags = rogrid::check_project(root)
            .err()
            .expect("Vector3 in ProfileStore.store() must fail");
        assert!(
            diags
                .iter()
                .any(|d| d.code == "state/invalid-type" && d.message.contains("ProfileStore.store")),
            "expected state/invalid-type mentioning ProfileStore.store, got: {diags:?}"
        );
    }

    // 3. Library accidentally installed in client Packages/ instead of ServerPackages/
    {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write_file(root, "rogrid.toml", "[project]\nname = \"bad-realm\"\n");
        write_file(root, "Packages/ProfileStore.lua", "return {}\n");
        write_file(
            root,
            "src/server/Data.luau",
            r#"--!strict
local ProfileStore = require("@rogrid/profilestore")
return {
	profile = ProfileStore.store("PlayerData_v1", { coins = 0 }),
}
"#,
        );
        let diags = rogrid::check_project(root)
            .err()
            .expect("ProfileStore in client Packages/ must fail");
        assert!(
            diags.iter().any(|d| d.code == "import/cross-realm"),
            "expected import/cross-realm, got: {diags:?}"
        );
    }

    // 4. Colon call, non-canonical require, indirect reference, and shadowing alias are all rejected
    for (label, code) in [
        (
            "colon call",
            r#"--!strict
local ProfileStore = require("@rogrid/profilestore")
return {
	profile = ProfileStore:store("PlayerData_v1", { coins = 0 }),
}
"#,
        ),
        (
            "non-canonical inline require",
            r#"--!strict
return {
	profile = require("@rogrid/profilestore").store("PlayerData_v1", { coins = 0 }),
}
"#,
        ),
        (
            "indirect .store reference",
            r#"--!strict
local ProfileStore = require("@rogrid/profilestore")
local mk = ProfileStore.store
return {
	profile = mk("PlayerData_v1", { coins = 0 }),
}
"#,
        ),
        (
            "shadowing adapter binding",
            r#"--!strict
local S = require("@rogrid/profilestore")
local S = require("@rogrid/lyra")
return {
	profile = S.store("PlayerData_v1", { coins = 0 }),
}
"#,
        ),
        (
            "aliased adapter local (M1)",
            r#"--!strict
local ProfileStore = require("@rogrid/profilestore")
local PS = ProfileStore
return {
	profile = PS.store("PlayerData_v1", { coins = 0 }),
}
"#,
        ),
        (
            "parenthesized adapter call (M1)",
            r#"--!strict
local ProfileStore = require("@rogrid/profilestore")
return {
	profile = (ProfileStore).store("PlayerData_v1", { coins = 0 }),
}
"#,
        ),
        (
            "passing adapter to helper (M1)",
            r#"--!strict
local ProfileStore = require("@rogrid/profilestore")
local function make(lib: any)
	return lib.store("PlayerData_v1", { coins = 0 })
end
return {
	profile = make(ProfileStore),
}
"#,
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write_file(root, "rogrid.toml", "[project]\nname = \"bad-ds\"\n");
        write_file(root, "src/server/Data.luau", code);
        let diags = rogrid::check_project(root)
            .err()
            .unwrap_or_else(|| panic!("{label} must fail"));
        assert!(
            diags.iter().any(|d| d.code == "api/malformed-call"),
            "{label}: expected api/malformed-call, got: {diags:?}"
        );
    }

    // 5. `.lua` files in `src/server/` are NOT resolved (only `Packages/` / `ServerPackages/` allow `.lua`)
    {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write_file(root, "rogrid.toml", "[project]\nname = \"no-src-lua\"\n");
        write_file(root, "src/server/Helper.lua", "return {}\n");
        write_file(
            root,
            "src/server/main.luau",
            "--!strict\nlocal Helper = require(\"@server/Helper\")\nlocal _ = Helper\n",
        );
        let diags = rogrid::check_project(root)
            .err()
            .expect("require(\"@server/Helper\") targeting a .lua file in src/ must fail");
        assert!(
            diags.iter().any(|d| d.code == "import/not-found"),
            "expected import/not-found for src/server/Helper.lua, got: {diags:?}"
        );
    }
}

#[test]
fn eject_with_datastore_store_and_wally_lua_package_builds_standalone_rbxl() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    write_file(
        root,
        "rogrid.toml",
        "[project]\nname = \"eject-ds-store\"\nsync = \"rojo\"\n",
    );
    write_file(
        root,
        "ServerPackages/ProfileStore.lua",
        "return { New = function() return { StartSessionAsync = function() return nil end } end }\n",
    );
    write_file(
        root,
        "src/server/Data.luau",
        r#"--!strict
local ProfileStore = require("@rogrid/profilestore")

return {
	profile = ProfileStore.store("PlayerData_v1", {
		coins = 0,
	}),
}
"#,
    );
    write_file(
        root,
        "src/client/main.luau",
        r#"--!strict
local Data = require("@net/server/Data")
local _ = Data
"#,
    );

    let ejected = eject_project(
        root,
        EjectOptions {
            force: false,
            wire: None,
            place: None,
        },
    )
    .expect("eject with ProfileStore.store() must succeed");

    let ejected_ps = fs::read_to_string(
        root.join("ejected/ServerScriptService/RoGrid/Modules/profilestore.luau"),
    )
    .unwrap();
    assert!(
        ejected_ps.contains("require(\"@game/ServerStorage/ServerPackages/ProfileStore\")"),
        "ejected profilestore adapter must include injected static require"
    );

    fs::remove_dir_all(root.join(".rogrid")).unwrap();
    let out_rbxl = root.join("standalone.rbxl");
    let status = Command::new("rojo")
        .arg("build")
        .arg(ejected.project_json)
        .arg("-o")
        .arg(&out_rbxl)
        .status()
        .expect("rojo must be installed");
    assert!(
        status.success(),
        "standalone ejected project using ProfileStore.store() must build via rojo"
    );
    assert!(out_rbxl.exists());
}
