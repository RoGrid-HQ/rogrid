use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rbx_dom_weak::types::{Tags, Variant};
use rbx_dom_weak::{InstanceBuilder, WeakDom};
use rogrid::check_place_with_packages;
use rogrid::check_project;
use rogrid::companion::{
    CompanionServer, CompanionSharedState, MAX_BODY_BYTES, default_log_emitter,
    map_studio_log_message,
};
use rogrid::dev::{BuildCycleOutcome, run_build_cycle_with_live_world};
use rogrid::diagnostics::codes;
use rogrid::emitter::EmitMode;
use rogrid::emitter::bootstrap::DevBootMeta;
use rogrid::plugin::{
    PLUGIN_FILENAME, PLUGIN_SOURCE, PluginStatus, UninstallOutcome,
    detect_linux_studio_plugins_dir_in, detect_linux_studio_plugins_dirs_in, export_plugin,
    install_plugin, install_plugins_in, plugin_status, plugin_statuses_in,
    should_show_plugin_install_tip_in, sync_installed_plugins_if_outdated_in, uninstall_plugin,
    uninstall_plugins_in,
};
use serde_json::{Value, json};
use tempfile::TempDir;

mod common;
use common::{create_dir_link, remove_dir_link, write_file};

fn send_http(port: u16, method: &str, path: &str, body: Option<&[u8]>) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to companion server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    let req = match body {
        Some(bytes) => format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        ),
        None => format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    };
    stream.write_all(req.as_bytes()).unwrap();
    if let Some(bytes) = body {
        stream.write_all(bytes).unwrap();
    }
    stream.flush().unwrap();

    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (headers, resp_body) = raw
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("invalid HTTP response: {raw:?}"));
    let status_code = headers
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("missing status line in response: {headers:?}"));
    (status_code, resp_body.to_string())
}

fn find_sourcemap_node<'a>(node: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = node;
    for &segment in path {
        let children = current.get("children")?.as_array()?;
        current = children
            .iter()
            .find(|c| c.get("name").and_then(Value::as_str) == Some(segment))?;
    }
    Some(current)
}

#[test]
fn plugin_install_status_and_uninstall_roundtrip_and_refuses_symlinks() {
    let tmp = TempDir::new().unwrap();
    let plugins_dir = tmp.path().join("StudioPlugins");

    // 1. Not installed yet
    let initial_status = plugin_status(Some(&plugins_dir)).unwrap();
    assert_eq!(
        initial_status,
        PluginStatus::NotInstalled {
            path: plugins_dir.join(PLUGIN_FILENAME)
        }
    );

    // 2. Install creates a valid rbx_binary RoGrid.rbxm containing the embedded plugin source
    let installed_path = install_plugin(Some(&plugins_dir)).unwrap();
    assert_eq!(installed_path, plugins_dir.join(PLUGIN_FILENAME));
    assert!(installed_path.is_file());

    let dom = rbx_binary::from_reader(BufReader::new(File::open(&installed_path).unwrap()))
        .expect("installed RoGrid.rbxm should parse as valid rbx_binary");
    let root_children = dom.root().children();
    assert_eq!(root_children.len(), 1);
    let folder = dom.get_by_ref(root_children[0]).unwrap();
    assert_eq!(folder.class.as_str(), "Folder");
    assert_eq!(folder.name, "RoGrid");
    assert_eq!(folder.children().len(), 1);
    let script = dom.get_by_ref(folder.children()[0]).unwrap();
    assert_eq!(script.class.as_str(), "Script");
    assert_eq!(script.name, "init");
    let Some(Variant::String(source)) = script.properties.get(&"Source".into()) else {
        panic!("expected Script.Source string property inside RoGrid.rbxm");
    };
    assert_eq!(
        source.replace("\r\n", "\n"),
        PLUGIN_SOURCE.replace("\r\n", "\n")
    );

    // 3. Status reports up to date
    let status = plugin_status(Some(&plugins_dir)).unwrap();
    assert_eq!(
        status,
        PluginStatus::UpToDate {
            path: installed_path.clone(),
            version: env!("CARGO_PKG_VERSION"),
        }
    );

    // 4. Export also works cleanly
    let exported = export_plugin(&tmp.path().join("dist/RoGrid.rbxm")).unwrap();
    assert!(exported.is_file());

    // 5. Symlink/junction target directory is refused with fs/unsafe-path
    let victim_dir = tmp.path().join("victim");
    fs::create_dir_all(&victim_dir).unwrap();
    let link_dir = tmp.path().join("linked_plugins");
    create_dir_link(&link_dir, &victim_dir);
    let err = install_plugin(Some(&link_dir)).expect_err("symlink plugin dir must be rejected");
    assert_eq!(err.code, codes::FS_UNSAFE_PATH);
    assert!(!victim_dir.join(PLUGIN_FILENAME).exists());
    remove_dir_link(&link_dir);

    // 6. Uninstall removes RoGrid.rbxm cleanly
    let removed = uninstall_plugin(Some(&plugins_dir)).unwrap();
    assert_eq!(removed, UninstallOutcome::Removed(installed_path.clone()));
    assert!(!installed_path.exists());
    assert_eq!(
        plugin_status(Some(&plugins_dir)).unwrap(),
        PluginStatus::NotInstalled {
            path: installed_path
        }
    );
}

#[test]
fn companion_world_endpoint_updates_sourcemap_and_world_tags_live() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();

    write_file(
        &root,
        "rogrid.toml",
        r#"[project]
name = "companion-game"

[world]
extra_tags = ["RuntimeFX"]
"#,
    );
    write_file(
        &root,
        "src/server/main.luau",
        "--!strict\nprint(\"hello server\")\nreturn nil\n",
    );
    write_file(
        &root,
        "src/client/main.luau",
        "--!strict\nprint(\"hello client\")\nreturn nil\n",
    );

    let initial = check_project(&root).expect("initial check_project should pass");
    let shared = Arc::new(Mutex::new(CompanionSharedState::new(
        root.clone(),
        initial.config.clone(),
        Some(initial.ir.clone()),
    )));
    let emit_lock = Arc::new(Mutex::new(()));

    let mut server = CompanionServer::start(
        0,
        Arc::clone(&shared),
        Arc::clone(&emit_lock),
        default_log_emitter(),
    )
    .expect("companion server should bind on ephemeral loopback port");
    let port = server.port();

    // 1. Handshake GET /v1/ping
    let (ping_status, ping_body) = send_http(port, "GET", "/v1/ping", None);
    assert_eq!(ping_status, 200);
    let ping_json: Value = serde_json::from_str(&ping_body).unwrap();
    assert_eq!(ping_json["ok"], true);
    assert_eq!(ping_json["projectName"], "companion-game");
    assert_eq!(ping_json["version"], env!("CARGO_PKG_VERSION"));

    // 2. POST /v1/world with live Studio hierarchy + tags
    let world_payload = json!({
        "services": [
            {
                "name": "Workspace",
                "className": "Workspace",
                "children": [
                    {
                        "name": "Lobby",
                        "className": "Folder",
                        "children": [
                            {
                                "name": "ShopDoor",
                                "className": "Model",
                                "children": [
                                    {
                                        "name": "ProximityPrompt",
                                        "className": "ProximityPrompt"
                                    }
                                ]
                            }
                        ]
                    }
                ]
            }
        ],
        "tags": ["Door", "Coin"]
    });
    let payload_bytes = serde_json::to_vec(&world_payload).unwrap();
    let (world_status, world_body) = send_http(port, "POST", "/v1/world", Some(&payload_bytes));
    assert_eq!(world_status, 200, "unexpected body: {world_body}");

    // Verify `.rogrid/sourcemap.json` contains the live Workspace tree AND preserves RoGrid scripts
    let sourcemap_raw = fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap();
    let sourcemap: Value = serde_json::from_str(&sourcemap_raw).unwrap();
    let prompt_node = find_sourcemap_node(
        &sourcemap,
        &["Workspace", "Lobby", "ShopDoor", "ProximityPrompt"],
    )
    .expect("live ProximityPrompt node should be merged into sourcemap.json");
    assert_eq!(prompt_node["className"], "ProximityPrompt");
    assert!(
        find_sourcemap_node(
            &sourcemap,
            &["ServerScriptService", "RoGrid", "Server", "main"]
        )
        .is_some(),
        "RoGrid server scripts must remain intact in sourcemap.json"
    );

    // Verify `.rogrid/stubs/rogrid/init.luau` updates `WorldTag` (merging live tags + extra_tags)
    let stub = fs::read_to_string(root.join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    assert!(
        stub.contains(r#"export type WorldTag = "Coin" | "Door" | "RuntimeFX""#),
        "expected updated WorldTag union in stub, got:\n{stub}"
    );

    // 3. Subsequent `src/` rebuild in `rogrid dev` preserves the live world snapshot
    let live_world = shared.lock().unwrap().live_world.clone();
    assert!(live_world.is_some());
    let outcome = run_build_cycle_with_live_world(&root, live_world.as_ref());
    assert!(matches!(outcome, BuildCycleOutcome::Ok { .. }));
    let sourcemap_after: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap())
            .unwrap();
    assert!(
        find_sourcemap_node(
            &sourcemap_after,
            &["Workspace", "Lobby", "ShopDoor", "ProximityPrompt"]
        )
        .is_some(),
        "live world snapshot must persist across src/ rebuilds"
    );

    server.shutdown();
}

#[test]
fn companion_server_rejects_oversized_body_with_413() {
    let tmp = TempDir::new().unwrap();
    let config = rogrid::config::RoGridConfig::default();
    let shared = Arc::new(Mutex::new(CompanionSharedState::new(
        tmp.path().to_path_buf(),
        config,
        None,
    )));
    let emit_lock = Arc::new(Mutex::new(()));

    let mut server = CompanionServer::start(0, shared, emit_lock, default_log_emitter()).unwrap();
    let port = server.port();

    // Send a Content-Length strictly above MAX_BODY_BYTES (4 MiB)
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let oversized_len = MAX_BODY_BYTES + 1;
    let headers = format!(
        "POST /v1/world HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {oversized_len}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(headers.as_bytes()).unwrap();
    stream.flush().unwrap();

    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    assert!(
        raw.starts_with("HTTP/1.1 413 "),
        "expected HTTP 413 Payload Too Large, got: {raw:?}"
    );

    server.shutdown();
}

#[test]
fn studio_log_mapper_rewrites_stack_traces_to_src_and_strips_ansi() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();

    write_file(&root, "rogrid.toml", "[project]\nname = \"log-test\"\n");
    write_file(&root, "src/server/Lobby.luau", "--!strict\nreturn {}\n");
    write_file(
        &root,
        "src/client/ui/Notifications.luau",
        "--!strict\nreturn {}\n",
    );
    write_file(&root, "src/client/hud/init.luau", "--!strict\nreturn {}\n");
    write_file(&root, "src/shared/Types.luau", "--!strict\nreturn {}\n");

    let check = check_project(&root).unwrap();

    let raw_trace = concat!(
        "\x1b[31mError in ServerScriptService.RoGrid.Server.Lobby:42: attempt to index nil\x1b[0m\n",
        "  Players.Builderman.PlayerScripts.RoGrid.Client.ui.Notifications:17 function show\n",
        "  StarterPlayer.StarterPlayerScripts.RoGrid.Client.hud:9\n",
        "  game.ReplicatedStorage.RoGrid.Shared.Types:5\x1b]0;injected-title\x07"
    );

    let mapped = map_studio_log_message(raw_trace, &check.config, Some(&check.ir), Some(&root));
    assert!(
        !mapped.contains('\x1b'),
        "ANSI escapes must be stripped: {mapped:?}"
    );
    assert!(
        !mapped.contains("injected-title"),
        "OSC payload must be stripped: {mapped:?}"
    );
    assert!(
        mapped.contains("Error in src/server/Lobby.luau:42: attempt to index nil"),
        "expected server path rewrite, got:\n{mapped}"
    );
    assert!(
        mapped.contains("src/client/ui/Notifications.luau:17 function show"),
        "expected Players.<name>.PlayerScripts.Client rewrite, got:\n{mapped}"
    );
    assert!(
        mapped.contains("src/client/hud/init.luau:9"),
        "expected StarterPlayerScripts init.luau rewrite, got:\n{mapped}"
    );
    assert!(
        mapped.contains("src/shared/Types.luau:5"),
        "expected ReplicatedStorage.Shared rewrite without `game.` prefix, got:\n{mapped}"
    );
}

fn send_raw_http(port: u16, raw_request: &[u8]) -> u16 {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to companion server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(raw_request).unwrap();
    stream.flush().unwrap();
    let mut raw = String::new();
    let _ = stream.read_to_string(&mut raw);
    raw.lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0)
}

#[test]
fn companion_blocks_csrf_bad_host_oversized_headers_and_quadratic_logs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    write_file(&root, "rogrid.toml", "[project]\nname = \"csrf-test\"\n");
    write_file(&root, "src/server/Ping.luau", "--!strict\nreturn {}\n");
    let check = check_project(&root).unwrap();

    let shared = Arc::new(Mutex::new(CompanionSharedState::new(
        root.clone(),
        check.config.clone(),
        Some(check.ir.clone()),
    )));
    let emit_lock = Arc::new(Mutex::new(()));
    let mut server = CompanionServer::start(0, shared, emit_lock, default_log_emitter()).unwrap();
    let port = server.port();

    // 1. Cross-origin browser request with Origin header -> 403
    let origin_req = format!(
        "POST /v1/logs HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\nContent-Type: application/json\r\nContent-Length: 14\r\n\r\n{{\"entries\":[]}}"
    );
    assert_eq!(send_raw_http(port, origin_req.as_bytes()), 403);

    // 2. DNS rebinding / unexpected Host header -> 403
    let rebind_req = "GET /v1/ping HTTP/1.1\r\nHost: attacker.example\r\n\r\n";
    assert_eq!(send_raw_http(port, rebind_req.as_bytes()), 403);

    // 3. Simple POST with text/plain (no CORS preflight) -> 415
    let text_plain_req = format!(
        "POST /v1/logs HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: text/plain\r\nContent-Length: 14\r\n\r\n{{\"entries\":[]}}"
    );
    assert_eq!(send_raw_http(port, text_plain_req.as_bytes()), 415);

    // 4. Unbounded header line without newline -> 400 (bounded memory, never hangs)
    let huge_header = vec![b'A'; rogrid::companion::MAX_HEADER_BYTES + 256];
    assert_eq!(send_raw_http(port, &huge_header), 400);

    // 5. Pathological repeated prefix log maps in linear time (< 500ms)
    let pathological = "ReplicatedStorage.RoGrid.Shared.".repeat(4000);
    let started = std::time::Instant::now();
    let _ = map_studio_log_message(&pathological, &check.config, Some(&check.ir), Some(&root));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "log mapper must run in linear time, took {:?}",
        started.elapsed()
    );

    server.shutdown();
}

fn join_rel(base: &std::path::Path, rel: &str) -> std::path::PathBuf {
    rel.split('/')
        .fold(base.to_path_buf(), |p, seg| p.join(seg))
}

#[test]
fn linux_studio_plugins_dir_auto_detects_tuxblox_and_vinegar() {
    // 1. Empty home -> None / empty (preserves headless Linux behavior)
    let empty_home = TempDir::new().unwrap();
    assert_eq!(
        detect_linux_studio_plugins_dir_in(empty_home.path(), Some("alice")),
        None
    );
    assert!(detect_linux_studio_plugins_dirs_in(empty_home.path(), Some("alice")).is_empty());

    // 2. Fresh TuxBlox (~/.tuxblox/roblox exists, Plugins/ not created yet)
    let fresh_tux_home = TempDir::new().unwrap();
    let fresh_tux_roblox = join_rel(fresh_tux_home.path(), ".tuxblox/roblox");
    fs::create_dir_all(&fresh_tux_roblox).unwrap();
    let expected_tux_plugins = fresh_tux_roblox.join("Plugins");
    assert_eq!(
        detect_linux_studio_plugins_dirs_in(fresh_tux_home.path(), Some("alice")),
        vec![expected_tux_plugins.clone()]
    );
    // Installing into the detected dir creates Plugins/ and writes RoGrid.rbxm
    let installed = install_plugins_in(std::slice::from_ref(&expected_tux_plugins)).unwrap();
    assert_eq!(installed.len(), 1);
    assert_eq!(
        installed[0].as_ref().unwrap(),
        &expected_tux_plugins.join(PLUGIN_FILENAME)
    );
    assert!(expected_tux_plugins.join(PLUGIN_FILENAME).is_file());

    // 3. Vinegar Flatpak (existing Plugins/, also verifies $USER is deduplicated against read_dir)
    let flatpak_home = TempDir::new().unwrap();
    let flatpak_plugins = join_rel(
        flatpak_home.path(),
        ".var/app/org.vinegarhq.Vinegar/data/vinegar/prefixes/studio/drive_c/users/alice/AppData/Local/Roblox/Plugins",
    );
    fs::create_dir_all(&flatpak_plugins).unwrap();
    assert_eq!(
        detect_linux_studio_plugins_dirs_in(flatpak_home.path(), Some("alice")),
        vec![flatpak_plugins]
    );

    // 4. Fresh Vinegar native (AppData/Local/Roblox exists without Plugins/, $USER differs)
    let native_home = TempDir::new().unwrap();
    let native_roblox = join_rel(
        native_home.path(),
        ".local/share/vinegar/prefixes/studio/drive_c/users/steamuser/AppData/Local/Roblox",
    );
    fs::create_dir_all(&native_roblox).unwrap();
    assert_eq!(
        detect_linux_studio_plugins_dirs_in(native_home.path(), Some("alice")),
        vec![native_roblox.join("Plugins")]
    );

    // 5. Multiple runners installed -> returns all of them
    let multi_home = TempDir::new().unwrap();
    let multi_tux = join_rel(multi_home.path(), ".tuxblox/roblox");
    let multi_flatpak = join_rel(
        multi_home.path(),
        ".var/app/org.vinegarhq.Vinegar/data/vinegar/prefixes/studio/drive_c/users/alice/AppData/Local/Roblox/Plugins",
    );
    let multi_native = join_rel(
        multi_home.path(),
        ".local/share/vinegar/prefixes/studio/drive_c/users/steamuser/AppData/Local/Roblox",
    );
    fs::create_dir_all(&multi_tux).unwrap();
    fs::create_dir_all(&multi_flatpak).unwrap();
    fs::create_dir_all(&multi_native).unwrap();
    assert_eq!(
        detect_linux_studio_plugins_dirs_in(multi_home.path(), Some("alice")),
        vec![
            multi_tux.join("Plugins"),
            multi_flatpak,
            multi_native.join("Plugins"),
        ]
    );

    // 6. Regular file named `Plugins` disqualifies fallback
    let bad_home = TempDir::new().unwrap();
    let bad_roblox = join_rel(bad_home.path(), ".tuxblox/roblox");
    fs::create_dir_all(&bad_roblox).unwrap();
    fs::write(bad_roblox.join("Plugins"), b"not a directory").unwrap();
    assert!(detect_linux_studio_plugins_dirs_in(bad_home.path(), Some("alice")).is_empty());

    // 7. Dangling `Plugins` symlink disqualifies fallback
    let dangling_home = TempDir::new().unwrap();
    let dangling_roblox = join_rel(dangling_home.path(), ".tuxblox/roblox");
    fs::create_dir_all(&dangling_roblox).unwrap();
    let missing_target = dangling_home.path().join("does_not_exist");
    let dangling_link = dangling_roblox.join("Plugins");
    create_dir_link(&dangling_link, &missing_target);
    assert!(detect_linux_studio_plugins_dirs_in(dangling_home.path(), Some("alice")).is_empty());
    remove_dir_link(&dangling_link);

    // 8. Symlink-aliased Vinegar native -> Flatpak deduplicates to a single entry
    let alias_home = TempDir::new().unwrap();
    let flatpak_vinegar = join_rel(
        alias_home.path(),
        ".var/app/org.vinegarhq.Vinegar/data/vinegar",
    );
    let flatpak_plugins = join_rel(
        &flatpak_vinegar,
        "prefixes/studio/drive_c/users/alice/AppData/Local/Roblox/Plugins",
    );
    fs::create_dir_all(&flatpak_plugins).unwrap();
    let native_share = join_rel(alias_home.path(), ".local/share");
    fs::create_dir_all(&native_share).unwrap();
    let native_vinegar_link = native_share.join("vinegar");
    create_dir_link(&native_vinegar_link, &flatpak_vinegar);
    assert_eq!(
        detect_linux_studio_plugins_dirs_in(alias_home.path(), Some("alice")),
        vec![flatpak_plugins]
    );
    remove_dir_link(&native_vinegar_link);
}

#[test]
fn multi_runner_install_status_uninstall_tip_and_partial_failures() {
    let tmp = TempDir::new().unwrap();
    let runner_a = tmp.path().join("runner_a").join("Plugins");
    let runner_b = tmp.path().join("runner_b").join("Plugins");
    let symlink_target = tmp.path().join("real_target");
    let symlink_runner = tmp.path().join("runner_link").join("Plugins");
    fs::create_dir_all(&symlink_target).unwrap();
    fs::create_dir_all(symlink_runner.parent().unwrap()).unwrap();
    create_dir_link(&symlink_runner, &symlink_target);

    // Tip logic: empty -> false, none installed -> true
    assert!(!should_show_plugin_install_tip_in(&[]));
    assert!(should_show_plugin_install_tip_in(&[
        runner_a.clone(),
        runner_b.clone()
    ]));

    // Partial failure: good dirs install even when one dir is a symlink
    let install_results =
        install_plugins_in(&[runner_a.clone(), symlink_runner.clone(), runner_b.clone()]).unwrap();
    assert_eq!(install_results.len(), 3);
    assert!(install_results[0].is_ok());
    assert_eq!(
        install_results[1].as_ref().unwrap_err().code,
        codes::FS_UNSAFE_PATH
    );
    assert!(install_results[2].is_ok());
    assert!(runner_a.join(PLUGIN_FILENAME).is_file());
    assert!(runner_b.join(PLUGIN_FILENAME).is_file());

    // Tip suppressed once installed in at least one detected dir
    assert!(!should_show_plugin_install_tip_in(&[
        runner_a.clone(),
        runner_b.clone()
    ]));

    // Multi-dir status reports each independently (including error on symlink dir)
    let statuses =
        plugin_statuses_in(&[runner_a.clone(), symlink_runner.clone(), runner_b.clone()]);
    assert!(matches!(statuses[0], Ok(PluginStatus::UpToDate { .. })));
    assert_eq!(
        statuses[1].as_ref().unwrap_err().code,
        codes::FS_UNSAFE_PATH
    );
    assert!(matches!(statuses[2], Ok(PluginStatus::UpToDate { .. })));

    // Sync reports symlink error without blocking other dirs
    let sync_results =
        sync_installed_plugins_if_outdated_in(&[runner_a.clone(), symlink_runner.clone()]);
    assert_eq!(sync_results.len(), 1);
    assert_eq!(
        sync_results[0].as_ref().unwrap_err().code,
        codes::FS_UNSAFE_PATH
    );

    // Uninstall removes from all good dirs and reports NotInstalled on second pass
    let removed = uninstall_plugins_in(&[runner_a.clone(), runner_b.clone()]);
    assert!(matches!(removed[0], Ok(UninstallOutcome::Removed(_))));
    assert!(matches!(removed[1], Ok(UninstallOutcome::Removed(_))));
    assert!(should_show_plugin_install_tip_in(&[
        runner_a.clone(),
        runner_b.clone()
    ]));

    remove_dir_link(&symlink_runner);
}

#[test]
fn sync_installed_plugins_updates_only_outdated_rogrid_copies() {
    let tmp = TempDir::new().unwrap();
    let outdated_dir = tmp.path().join("runner_outdated/Plugins");
    let absent_dir = tmp.path().join("runner_absent/Plugins");
    let invalid_dir = tmp.path().join("runner_invalid/Plugins");
    let uptodate_dir = tmp.path().join("runner_uptodate/Plugins");
    fs::create_dir_all(&outdated_dir).unwrap();
    fs::create_dir_all(&invalid_dir).unwrap();

    // Write an older valid RoGrid plugin to outdated_dir
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let folder = dom.insert(root, InstanceBuilder::new("Folder").with_name("RoGrid"));
    dom.insert(
        folder,
        InstanceBuilder::new("Script")
            .with_name("init")
            .with_property("Source", "-- older rogrid plugin".to_string()),
    );
    let mut outdated_bytes = Vec::new();
    rbx_binary::to_writer(&mut outdated_bytes, &dom, &[folder]).unwrap();
    fs::write(outdated_dir.join(PLUGIN_FILENAME), &outdated_bytes).unwrap();

    // Write a non-RoGrid/corrupt file to invalid_dir
    fs::write(invalid_dir.join(PLUGIN_FILENAME), b"custom invalid bytes").unwrap();

    // Install current plugin to uptodate_dir
    install_plugin(Some(&uptodate_dir)).unwrap();

    let results = sync_installed_plugins_if_outdated_in(&[
        outdated_dir.clone(),
        absent_dir.clone(),
        invalid_dir.clone(),
        uptodate_dir.clone(),
    ]);

    // Only outdated_dir should have been updated
    assert_eq!(results.len(), 1);
    assert_eq!(
        results[0].as_ref().unwrap(),
        &outdated_dir.join(PLUGIN_FILENAME)
    );
    assert!(matches!(
        plugin_status(Some(&outdated_dir)).unwrap(),
        PluginStatus::UpToDate { .. }
    ));

    // Absent dir was NOT created or installed into
    assert!(!absent_dir.exists());

    // Invalid file was NOT overwritten
    assert_eq!(
        fs::read(invalid_dir.join(PLUGIN_FILENAME)).unwrap(),
        b"custom invalid bytes"
    );
}

fn assert_world_tag(root: &std::path::Path, expected_rhs: &str) {
    let stub = fs::read_to_string(root.join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    let expected_line = format!("export type WorldTag = {expected_rhs}");
    assert!(
        stub.lines().any(|line| line.trim() == expected_line),
        "expected exact WorldTag line `{expected_line}`, got:\n{stub}"
    );
}

fn post_world(port: u16, payload: Value) {
    let bytes = serde_json::to_vec(&payload).unwrap();
    let (status, body) = send_http(port, "POST", "/v1/world", Some(&bytes));
    assert_eq!(status, 200, "unexpected /v1/world body: {body}");
}

#[test]
fn live_world_cache_excludes_extra_tags_and_drops_removed_live_tags() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();

    write_file(
        &root,
        "rogrid.toml",
        r#"[project]
name = "tag-cache-game"

[world]
extra_tags = ["RuntimeFX", "OldExtra"]
"#,
    );
    write_file(&root, "src/server/main.luau", "--!strict\nreturn nil\n");
    write_file(&root, "src/client/main.luau", "--!strict\nreturn nil\n");

    let initial = check_project(&root).expect("initial check_project should pass");
    let shared = Arc::new(Mutex::new(CompanionSharedState::new(
        root.clone(),
        initial.config.clone(),
        Some(initial.ir.clone()),
    )));
    let emit_lock = Arc::new(Mutex::new(()));

    let mut server = CompanionServer::start(
        0,
        Arc::clone(&shared),
        Arc::clone(&emit_lock),
        default_log_emitter(),
    )
    .expect("companion server should bind");
    let port = server.port();

    // 1. Live snapshot with two tags; stub merges live tags + extra_tags, but cache stores raw live tags only
    post_world(
        port,
        json!({
            "services": [{ "name": "Workspace", "className": "Workspace" }],
            "tags": ["Door", "OldLive"]
        }),
    );
    assert_world_tag(&root, r#""Door" | "OldExtra" | "OldLive" | "RuntimeFX""#);

    let cached_raw: Value = serde_json::from_str(
        &fs::read_to_string(root.join(".rogrid/worlds/default.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        cached_raw["tags"],
        json!(["Door", "OldLive"]),
        "cached world must store raw live tags without baking in extra_tags"
    );

    // 2. Removing an extra_tags entry and running standalone `rogrid check` drops it cleanly
    write_file(
        &root,
        "rogrid.toml",
        r#"[project]
name = "tag-cache-game"

[world]
extra_tags = ["RuntimeFX"]
"#,
    );
    check_project(&root).expect("standalone check_project should pass");
    assert_world_tag(&root, r#""Door" | "OldLive" | "RuntimeFX""#);

    // 3. Removing a live tag and running a subsequent `src/` rebuild must not resurrect the removed tag
    post_world(
        port,
        json!({
            "services": [{ "name": "Workspace", "className": "Workspace" }],
            "tags": ["Door"]
        }),
    );

    let live_world = shared.lock().unwrap().live_world.clone();
    assert!(live_world.is_some());
    let outcome = run_build_cycle_with_live_world(&root, live_world.as_ref());
    assert!(matches!(outcome, BuildCycleOutcome::Ok { .. }));
    assert_world_tag(&root, r#""Door" | "RuntimeFX""#);

    server.shutdown();
}

fn write_tagged_rbxl(path: &std::path::Path, tags: &[&str]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let workspace = dom.insert(
        root,
        InstanceBuilder::new("Workspace").with_name("Workspace"),
    );
    for (idx, tag) in tags.iter().enumerate() {
        let mut t = Tags::new();
        t.push(tag);
        dom.insert(
            workspace,
            InstanceBuilder::new("Part")
                .with_name(format!("TaggedPart{idx}"))
                .with_property("Tags", Variant::Tags(t)),
        );
    }
    let file = File::create(path).unwrap();
    rbx_binary::to_writer(file, &dom, dom.root().children()).unwrap();
}

#[test]
fn single_place_live_world_replaces_stale_place_file_tags_across_post_and_rebuild() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();

    write_tagged_rbxl(&root.join("map.rbxl"), &["Door", "StalePlaceTag"]);
    write_file(
        &root,
        "rogrid.toml",
        r#"[project]
name = "stale-place-file-game"

[world]
file = "map.rbxl"
extra_tags = ["RuntimeFX"]
"#,
    );
    write_file(&root, "src/server/main.luau", "--!strict\nreturn nil\n");
    write_file(&root, "src/client/main.luau", "--!strict\nreturn nil\n");

    let initial = check_project(&root).expect("initial check_project should pass");
    assert_world_tag(&root, r#""Door" | "RuntimeFX" | "StalePlaceTag""#);

    let mut state = CompanionSharedState::new(
        root.clone(),
        initial.config.clone(),
        Some(initial.ir.clone()),
    );
    state.full_ir = initial.full_ir.clone().map(Arc::new);
    let shared = Arc::new(Mutex::new(state));
    let emit_lock = Arc::new(Mutex::new(()));

    let mut server = CompanionServer::start(
        0,
        Arc::clone(&shared),
        Arc::clone(&emit_lock),
        default_log_emitter(),
    )
    .expect("companion server should bind");
    let port = server.port();

    // 1. Live snapshot drops StalePlaceTag (even though map.rbxl on disk still contains it)
    post_world(
        port,
        json!({
            "services": [{ "name": "Workspace", "className": "Workspace" }],
            "tags": ["Door"]
        }),
    );
    assert_world_tag(&root, r#""Door" | "RuntimeFX""#);

    // 2. Subsequent `src/` rebuild with the same live snapshot must not resurrect StalePlaceTag from map.rbxl
    let live_world = shared.lock().unwrap().live_world.clone();
    let outcome = run_build_cycle_with_live_world(&root, live_world.as_ref());
    assert!(matches!(outcome, BuildCycleOutcome::Ok { .. }));
    assert_world_tag(&root, r#""Door" | "RuntimeFX""#);

    server.shutdown();
}

#[test]
fn multi_place_live_world_replaces_active_stale_tags_and_preserves_sibling_tags() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();

    write_tagged_rbxl(
        &root.join("maps/lobby.rbxl"),
        &["LobbyDoor", "StaleLobbyTag"],
    );
    write_tagged_rbxl(&root.join("maps/arena.rbxl"), &["ArenaDoor"]);
    write_file(
        &root,
        "rogrid.toml",
        r#"[project]
name = "multi-place-tags"

[places.lobby]
world = "maps/lobby.rbxl"
extra_tags = ["LobbyExtra"]

[places.arena]
world = "maps/arena.rbxl"
extra_tags = ["ArenaExtra"]
"#,
    );
    write_file(&root, "src/server/main.luau", "--!strict\nreturn nil\n");
    write_file(&root, "src/client/main.luau", "--!strict\nreturn nil\n");

    let initial = check_place_with_packages(
        &root,
        Some("lobby"),
        None,
        EmitMode::Dev,
        &DevBootMeta::default(),
        None,
        true,
        None,
    )
    .expect("initial multi-place check should pass");
    assert_world_tag(
        &root,
        r#""ArenaDoor" | "ArenaExtra" | "LobbyDoor" | "LobbyExtra" | "StaleLobbyTag""#,
    );

    let mut state = CompanionSharedState::new_for_place(
        root.clone(),
        initial.config.clone(),
        initial.place.clone(),
        true,
        Some(initial.ir.clone()),
    );
    state.full_ir = initial.full_ir.clone().map(Arc::new);
    let shared = Arc::new(Mutex::new(state));
    let emit_lock = Arc::new(Mutex::new(()));

    let mut server = CompanionServer::start(
        0,
        Arc::clone(&shared),
        Arc::clone(&emit_lock),
        default_log_emitter(),
    )
    .expect("companion server should bind");
    let port = server.port();

    // 1. Live snapshot for `lobby` removes StaleLobbyTag; sibling `arena` tags must remain intact
    post_world(
        port,
        json!({
            "place": "lobby",
            "placeId": 0,
            "services": [{ "name": "Workspace", "className": "Workspace" }],
            "tags": ["LobbyDoor"]
        }),
    );
    assert_world_tag(
        &root,
        r#""ArenaDoor" | "ArenaExtra" | "LobbyDoor" | "LobbyExtra""#,
    );

    // 2. Subsequent `src/` rebuild for `lobby` with live snapshot must keep the same clean union
    let live_world = shared.lock().unwrap().live_world.clone();
    check_place_with_packages(
        &root,
        Some("lobby"),
        live_world.as_ref(),
        EmitMode::Dev,
        &DevBootMeta::default(),
        None,
        true,
        None,
    )
    .expect("multi-place rebuild with live world should pass");
    assert_world_tag(
        &root,
        r#""ArenaDoor" | "ArenaExtra" | "LobbyDoor" | "LobbyExtra""#,
    );

    server.shutdown();
}

#[test]
fn plugin_source_parses_as_valid_luau() {
    full_moon::parse(PLUGIN_SOURCE).expect("embedded Studio plugin source must parse cleanly");
}
