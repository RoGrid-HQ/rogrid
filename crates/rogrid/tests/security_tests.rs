use std::fs;
use std::path::Path;

use full_moon::LuaVersion;
use rogrid::check_project;
use rogrid::config::RoGridConfig;
use rogrid::dev::{
    BuildCycleOutcome, CLIENT_ERROR_OVERLAY_REL, SERVER_ERROR_OVERLAY_REL, run_build_cycle,
};
use rogrid::diagnostics::{Diagnostic, codes};
use rogrid::emitter::validators::{luau_string_literal, render_validator_expr};
use rogrid::ir::TypeIR;
use tempfile::TempDir;

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn expect_error_code<'a>(diags: &'a [Diagnostic], code: &str) -> &'a Diagnostic {
    diags
        .iter()
        .find(|d| d.code == code)
        .unwrap_or_else(|| panic!("expected diagnostic `{code}`, got: {diags:#?}"))
}

fn create_dir_link(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd")
            .arg("/c")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .output()
            .expect("failed to run mklink /J");
        assert!(
            output.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("failed to create directory symlink");
    }
}

fn remove_dir_link(link: &Path) {
    #[cfg(windows)]
    {
        let _ = fs::remove_dir(link);
    }
    #[cfg(unix)]
    {
        let _ = fs::remove_file(link);
    }
}

#[test]
fn rejects_symlink_or_junction_output_dir() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("project");
    let victim = tmp.path().join("victim");

    fs::create_dir_all(&victim).unwrap();
    let sentinel = victim.join("keep.txt");
    fs::write(&sentinel, "do-not-touch").unwrap();

    write_file(&project, "rogrid.toml", "[project]\nname = \"safe-game\"\n");
    write_file(&project, "src/server/main.luau", "--!strict\nreturn nil\n");

    let rogrid_link = project.join(".rogrid");
    create_dir_link(&rogrid_link, &victim);

    let result = check_project(&project);
    remove_dir_link(&rogrid_link);

    let diags = result
        .err()
        .expect("check_project must reject linked .rogrid");
    expect_error_code(&diags, codes::FS_UNSAFE_PATH);

    assert!(
        sentinel.exists(),
        "sentinel file in victim dir must survive"
    );
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "do-not-touch");
    assert!(
        !victim.join("out").exists() && !victim.join("default.project.json").exists(),
        "compiler must not write any files into linked victim directory"
    );
}

#[test]
fn rejects_overlapping_realm_roots() {
    let tmp = TempDir::new().unwrap();
    write_file(
        tmp.path(),
        "rogrid.toml",
        r#"
[project]
name = "overlap-game"

[paths]
shared = "src"
server = "src/server"
client = "src/client"
"#,
    );
    write_file(
        tmp.path(),
        "src/server/Secret.luau",
        "--!strict\nreturn {}\n",
    );

    let err = RoGridConfig::load_from_dir(tmp.path())
        .expect_err("shared root containing server root must be rejected");
    assert_eq!(err.code, codes::CONFIG_INVALID);
    assert!(
        err.message.contains("overlap"),
        "unexpected diagnostic message: {}",
        err.message
    );

    let diags = check_project(tmp.path())
        .err()
        .expect("check_project must also reject overlapping realms");
    expect_error_code(&diags, codes::CONFIG_INVALID);
}

#[test]
fn rejects_config_paths_escaping_project_root() {
    let cases = [
        (
            "project.out",
            "[project]\nname = \"escape-out\"\nout = \"../escaped/out.rbxl\"\n",
            "escaped",
        ),
        (
            "paths.packages",
            "[project]\nname = \"escape-pkg\"\n\n[paths]\npackages = \"../../outside\"\n",
            "outside",
        ),
        (
            "tree.$path",
            "[project]\nname = \"escape-tree\"\n\n[tree.Extra]\n\"$path\" = \"../outside\"\n",
            "outside",
        ),
    ];

    for (label, toml_content, outside_name) in cases {
        let outer = TempDir::new().unwrap();
        let project = outer.path().join("nested").join("project");
        write_file(&project, "rogrid.toml", toml_content);

        let err = match RoGridConfig::load_from_dir(&project) {
            Ok(_) => panic!("{label} traversal must fail config load"),
            Err(err) => err,
        };
        assert_eq!(
            err.code,
            codes::CONFIG_INVALID,
            "unexpected code for {label}: {err:?}"
        );
        assert!(
            !outer.path().join("nested").join(outside_name).exists()
                && !outer.path().join(outside_name).exists(),
            "{label} rejection must not create directories outside project root"
        );
    }
}

#[test]
fn rejects_unreplicable_roblox_datatypes() {
    for bad_type in ["RBXScriptSignal", "Secret"] {
        let dir = TempDir::new().unwrap();
        write_file(dir.path(), "rogrid.toml", "[project]\nname = \"dt-game\"\n");
        write_file(
            dir.path(),
            "src/server/Bad.luau",
            &format!(
                "--!strict\n\
                 local RoGrid = require(\"@rogrid\")\n\
                 local Bad = {{}}\n\
                 Bad.send = RoGrid.event(function(player: Player, value: {bad_type})\n\
                 \tlocal _ = player\n\
                 \tlocal _ = value\n\
                 end)\n\
                 return Bad\n"
            ),
        );

        let diags = check_project(dir.path())
            .err()
            .unwrap_or_else(|| panic!("datatype `{bad_type}` must fail compilation"));
        let d = expect_error_code(&diags, codes::TYPE_UNSUPPORTED);
        assert!(
            d.message.contains(bad_type),
            "expected diagnostic to mention `{bad_type}`, got: {}",
            d.message
        );
    }
}

#[test]
fn escapes_control_chars_unambiguously_in_luau_string_literals() {
    let nul_followed_by_digit = luau_string_literal("\x001");
    assert_eq!(nul_followed_by_digit, "\"\\x001\"");
    assert!(
        !nul_followed_by_digit.contains("\\01"),
        "NUL followed by digit must not emit ambiguous decimal escape: {nul_followed_by_digit}"
    );

    let validator_expr = render_validator_expr(&TypeIR::LiteralString("\x001\x1B\x7F".to_string()));
    assert!(validator_expr.contains("\\x001\\x1B\\x7F"));
    let snippet = format!("local v = {validator_expr}\nreturn v\n");
    let parsed = full_moon::parse_fallible(&snippet, LuaVersion::luau());
    assert!(
        parsed.errors().is_empty(),
        "generated validator literal must parse as valid Luau: {:?}",
        parsed.errors()
    );
}

#[test]
fn redacts_client_dev_error_overlay_on_server_compile_error() {
    let tmp = TempDir::new().unwrap();
    let project = tmp.path().join("host-secret-workspace").join("game");

    write_file(&project, "rogrid.toml", "[project]\nname = \"redacted\"\n");
    write_file(
        &project,
        "src/server/Vault.luau",
        "--!strict\n\
         local RoGrid = require(\"@rogrid\")\n\
         local Vault = {}\n\
         local _INTERNAL_TOKEN = \"sk_live_never_expose\"; Vault.bad = RoGrid.event(function(x: number) end)\n\
         return Vault\n",
    );

    match run_build_cycle(&project) {
        BuildCycleOutcome::Err { diagnostics, .. } => {
            expect_error_code(&diagnostics, codes::API_MISSING_PLAYER);
        }
        BuildCycleOutcome::Ok { .. } => panic!("expected server compile error"),
    }

    let server_overlay = fs::read_to_string(project.join(SERVER_ERROR_OVERLAY_REL)).unwrap();
    let client_overlay = fs::read_to_string(project.join(CLIENT_ERROR_OVERLAY_REL)).unwrap();

    assert!(server_overlay.contains(codes::API_MISSING_PLAYER));
    assert!(client_overlay.contains(codes::API_MISSING_PLAYER));
    assert!(client_overlay.contains("src/server/Vault.luau"));

    let abs_raw = project.display().to_string();
    let abs_posix = abs_raw.replace('\\', "/");
    assert!(
        !client_overlay.contains(&abs_raw)
            && !client_overlay.contains(&abs_posix)
            && !client_overlay.contains("host-secret-workspace"),
        "client overlay must not leak local host paths:\n{client_overlay}"
    );
    assert!(
        !client_overlay.contains("_INTERNAL_TOKEN")
            && !client_overlay.contains("sk_live_never_expose"),
        "client overlay must not leak server source snippets:\n{client_overlay}"
    );
}

#[test]
fn rejects_object_form_tree_path_escape_deep_xml_and_sanitizes_summary() {
    // 1. Object-form `$path = { optional = "../../escape" }` in [tree] must be rejected (config/invalid)
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"tree-opt\"\n\n[tree.ReplicatedStorage.Loot]\n\"$path\" = { optional = \"../../outside.json\" }\n",
    );
    write_file(dir.path(), "src/server/Main.luau", "--!strict\nreturn {}\n");
    let diags = check_project(dir.path()).err().unwrap();
    expect_error_code(&diags, codes::CONFIG_INVALID);

    // 2. Deeply nested XML `.rbxlx` must return world/invalid-place cleanly without stack overflow
    let xml_dir = TempDir::new().unwrap();
    let depth = 120;
    let mut xml = String::from("<roblox version=\"4\">");
    for _ in 0..depth {
        xml.push_str(
            "<Item class=\"Folder\"><Properties><string name=\"Name\">F</string></Properties>",
        );
    }
    for _ in 0..depth {
        xml.push_str("</Item>");
    }
    xml.push_str("</roblox>");
    write_file(xml_dir.path(), "deep.rbxlx", &xml);
    write_file(
        xml_dir.path(),
        "rogrid.toml",
        "[project]\nname = \"deep-xml\"\nplace = \"deep.rbxlx\"\n",
    );
    write_file(
        xml_dir.path(),
        "src/server/Main.luau",
        "--!strict\nreturn {}\n",
    );
    let xml_diags = check_project(xml_dir.path()).err().unwrap();
    expect_error_code(&xml_diags, codes::WORLD_INVALID_PLACE);

    // 3. Client-safe diagnostic rendering redacts embedded project_root paths in message/help
    let msg_diag = rogrid::diagnostics::Diagnostic::error(
        codes::IMPORT_CROSS_REALM,
        format!(
            "cannot import `{}/src/server/Secret.luau`",
            dir.path().display()
        ),
    )
    .with_help(format!("check {}", dir.path().display()));
    let client_text = msg_diag.render_client_safe(dir.path());
    assert!(
        !client_text.contains(&dir.path().display().to_string()),
        "client-safe diagnostic must redact project root from message/help: {client_text}"
    );

    // 4. Summary table sanitizes raw ANSI ESC sequences in tag literals
    let esc_dir = TempDir::new().unwrap();
    write_file(esc_dir.path(), "rogrid.toml", "[project]\nname = \"esc\"\n");
    write_file(
        esc_dir.path(),
        "src/server/Tag.luau",
        "--!strict\nlocal RoGrid = require(\"@rogrid\")\nRoGrid.tag(\"Tag\x1b[31mRed\", function(_i: BasePart) end)\nreturn {}\n",
    );
    let check = check_project(esc_dir.path()).unwrap();
    let summary = rogrid::summary::format_endpoint_summary(&check.ir);
    assert!(
        !summary.contains('\x1b'),
        "endpoint/tag summary must not contain raw ESC bytes: {summary:?}"
    );
}
