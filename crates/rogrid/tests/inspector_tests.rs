use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rogrid::companion::{CompanionServer, CompanionSharedState, LogEmitter};
use rogrid::config::RoGridConfig;
use rogrid::eject::{EjectOptions, eject_project};
use rogrid::emitter::EmitMode;
use rogrid::inspect::{
    InspectClient, format_endpoints_human, format_events_table, format_state_human,
    format_summary_human,
};
use rogrid::inspector::{CompanionLockfile, EndpointIndex, InspectorStore};
use rogrid::{check_project, check_project_with_options};
use serde_json::{Value, json};
use tempfile::TempDir;

fn write_sample_project(root: &std::path::Path) {
    fs::create_dir_all(root.join("src/server")).unwrap();
    fs::create_dir_all(root.join("src/client")).unwrap();
    fs::create_dir_all(root.join("src/shared")).unwrap();

    fs::write(
        root.join("rogrid.toml"),
        r#"[project]
name = "InspectorDemo"

[paths]
server = "src/server"
client = "src/client"
shared = "src/shared"
"#,
    )
    .unwrap();

    fs::write(
        root.join("src/server/Shop.luau"),
        r#"--!strict
local RoGrid = require("@rogrid")

local function isAlive(_p: Player, _ep: any): boolean
	return true
end

local function hasGold(_p: Player, _ep: any): (boolean, string?)
	return false, "NotEnoughGold"
end

RoGrid.checks({ isAlive })

local Shop = {}

Shop.buyItem = RoGrid.request(function(player: Player, itemId: string, qty: number): boolean
	return true
end, { checks = { hasGold } })

Shop.unusedAdmin = RoGrid.event(function(player: Player, reason: string) end)

Shop.profile = RoGrid.playerState(function(_player: Player): { gold: number }
	return { gold = 100 }
end)

return Shop
"#,
    )
    .unwrap();

    fs::write(
        root.join("src/client/main.luau"),
        "--!strict\nlocal _Shop = require(\"@net/server/Shop\")\n",
    )
    .unwrap();
}

fn send_raw_http(port: u16, request: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).unwrap();
    let raw = String::from_utf8(buf).unwrap();
    let (headers, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let status = headers
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (status, headers.to_string(), body.to_string())
}

#[test]
fn release_emit_and_eject_strip_inspector_and_isolate_from_dev_out() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_sample_project(root);

    // 1. Dev emit (`check_project`) writes `.rogrid/out/` with ServerScriptService/RoGridInspector.luau
    // and server-only SERVER_INSPECTOR_META gated behind RunService:IsStudio().
    let dev_check = check_project(root).expect("dev check should succeed");
    assert_eq!(dev_check.emitted.out_dir, root.join(".rogrid/out"));

    let dev_inspector = root.join(".rogrid/out/ServerScriptService/RoGridInspector.luau");
    assert!(
        dev_inspector.is_file(),
        "Dev emit must place RoGridInspector.luau under ServerScriptService"
    );
    assert!(
        !root
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Inspector.luau")
            .exists(),
        "Inspector must NEVER be emitted under ReplicatedStorage"
    );

    let dev_boot =
        fs::read_to_string(root.join(".rogrid/out/ServerScriptService/RoGridBoot.server.luau"))
            .unwrap();
    assert!(dev_boot.contains("SERVER_INSPECTOR_META"));
    assert!(dev_boot.contains("IsStudio()"));
    assert!(dev_boot.contains("RoGridInspector"));
    assert!(dev_boot.contains("isAlive"));
    assert!(dev_boot.contains("hasGold"));

    let schema =
        fs::read_to_string(root.join(".rogrid/out/ReplicatedStorage/RoGrid/Schema.luau")).unwrap();
    assert!(
        !schema.contains("hasGold") && !schema.contains("RoGridInspector"),
        "Schema.luau must never leak server check labels or inspector metadata"
    );

    // 2. Release emit writes isolated `.rogrid/release-out/` and leaves `.rogrid/out/` untouched.
    let rel_check =
        check_project_with_options(root, None, EmitMode::Release, 0).expect("release emit ok");
    assert_eq!(rel_check.emitted.out_dir, root.join(".rogrid/release-out"));
    assert!(
        !root
            .join(".rogrid/release-out/ServerScriptService/RoGridInspector.luau")
            .exists(),
        "Release emit must not contain RoGridInspector.luau"
    );
    let rel_boot = fs::read_to_string(
        root.join(".rogrid/release-out/ServerScriptService/RoGridBoot.server.luau"),
    )
    .unwrap();
    assert!(!rel_boot.contains("RoGridInspector"));
    assert!(!rel_boot.contains("SERVER_INSPECTOR_META"));
    assert!(!rel_boot.contains("attachInspector"));

    // Dev out dir must still have its Dev inspector untouched!
    assert!(
        dev_inspector.is_file(),
        "Release emit must not clobber active Dev .rogrid/out"
    );

    // 3. Eject uses Release mode: `ejected/` has zero inspector files or references.
    eject_project(root, EjectOptions { force: true }).expect("eject ok");
    assert!(
        !root
            .join("ejected/ServerScriptService/RoGridInspector.luau")
            .exists()
    );
    let ejected_boot =
        fs::read_to_string(root.join("ejected/ServerScriptService/RoGridBoot.server.luau"))
            .unwrap();
    assert!(!ejected_boot.contains("RoGridInspector"));
    assert!(!ejected_boot.contains("attachInspector"));
}

#[test]
fn companion_inspector_security_ingest_cli_and_lockfile_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_sample_project(root);

    let check = check_project(root).expect("check ok");
    let config = RoGridConfig::load_from_dir(root).unwrap();
    // Simulate latest dev build #44 on disk while Studio reports build #41
    let index = Arc::new(EndpointIndex::from_ir(&check.ir, &config, 44));
    let store = Arc::new(Mutex::new(InspectorStore::new(index)));
    let shared = Arc::new(Mutex::new(CompanionSharedState::new(
        root.to_path_buf(),
        config,
        Some(check.ir),
    )));
    let emit_lock = Arc::new(Mutex::new(()));
    let captured_logs: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let logs_ref = Arc::clone(&captured_logs);
    let emitter: LogEmitter = Arc::new(move |level, msg| {
        logs_ref
            .lock()
            .unwrap()
            .push((level.to_string(), msg.to_string()));
    });

    let mut server =
        CompanionServer::start_with_inspector(0, shared, store, emit_lock, emitter, true).unwrap();
    let port = server.port();
    let token = server.token().to_string();
    assert_eq!(token.len(), 64);

    // Lockfile created atomically
    let lock = CompanionLockfile::read(root).expect("companion.json should exist");
    assert_eq!(lock.port, port);
    assert_eq!(lock.token, token);

    // 1. Auth required on /v1/inspect/*
    let (status_no_auth, _, _) = send_raw_http(
        port,
        &format!("GET /v1/inspect/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    );
    assert_eq!(status_no_auth, 401);

    let (status_bad_auth, _, _) = send_raw_http(
        port,
        &format!(
            "GET /v1/inspect/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer deadbeef\r\n\r\n"
        ),
    );
    assert_eq!(status_bad_auth, 401);

    // 2. Reject cross-origin requests (GET-only UI keeps reject-any-Origin rule intact)
    let (status_origin, _, _) = send_raw_http(
        port,
        &format!(
            "GET /v1/inspect/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\nAuthorization: Bearer {token}\r\n\r\n"
        ),
    );
    assert_eq!(status_origin, 403);

    // 3. Static V4 Inspector HTML/CSS/JS + strict CSP & zero innerHTML
    let (html_status, html_headers, html_body) = send_raw_http(
        port,
        &format!("GET /inspector HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    );
    assert_eq!(html_status, 200);
    assert!(html_headers.contains("require-trusted-types-for 'script'"));
    assert!(html_headers.contains("X-Content-Type-Options: nosniff"));
    assert!(html_headers.contains("Cross-Origin-Resource-Policy: same-origin"));
    assert!(html_headers.contains("Cache-Control: no-store"));
    assert!(html_body.contains("/inspector/app.js"));

    let (js_status, _, js_body) = send_raw_http(
        port,
        &format!("GET /inspector/app.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    );
    assert_eq!(js_status, 200);
    assert!(
        !js_body.contains("innerHTML"),
        "app.js must not use innerHTML"
    );

    // 4. Reject mismatched projectName on /v1/telemetry (multi-place isolation)
    let mismatch_body = json!({
        "projectName": "SomeOtherPlace",
        "sessionId": "s-other",
        "events": []
    })
    .to_string();
    let (mismatch_status, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/telemetry HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            mismatch_body.len(),
            mismatch_body
        ),
    );
    assert_eq!(mismatch_status, 409);

    // 5. Ingest valid telemetry + 1 malformed event + state + mutation + log (per-event resilience)
    let telemetry_body = json!({
        "dm": "server",
        "projectName": "InspectorDemo",
        "sessionId": "s-test-1",
        "buildId": 41,
        "revision": "rev1",
        "events": [
            { "bad": "missing endpoint should be skipped, not drop batch" },
            {
                "t": 12.5,
                "direction": "c2s",
                "module": "Shop",
                "name": "buyItem",
                "endpoint": "Shop::buyItem",
                "kind": "request",
                "player": { "name": "Player2\u{001b}[31m", "userId": 2 },
                "outcome": "rejected",
                "detail": "NotEnoughGold",
                "durationMs": 3.8,
                "approxBytes": 42,
                "args": ["void_blade", 1],
                "reply": "NotEnoughGold",
                "checks": [
                    { "index": 1, "label": "isAlive", "outcome": "pass", "durationMs": 0.03 },
                    { "index": 2, "label": "hasGold", "outcome": "reject", "durationMs": 0.05, "detail": "NotEnoughGold" }
                ]
            }
        ],
        "mutations": [
            {
                "t": 12.6,
                "scope": "player",
                "key": "Shop::profile",
                "player": { "name": "JustSammyyy", "userId": 1 },
                "diffs": [{ "path": "gold", "old": 150, "new": 50 }],
                "source": "ServerScriptService.Server.Shop:22",
                "via": "Shop::buyItem"
            }
        ],
        "states": {
            "full": true,
            "global": {},
            "player": {
                "Shop::profile": {
                    "JustSammyyy": {
                        "player": { "name": "JustSammyyy", "userId": 1 },
                        "value": { "gold": 50 }
                    }
                }
            },
            "hydrated": [{ "name": "JustSammyyy", "userId": 1, "hydratedAt": 1.0 }]
        },
        "logs": [
            { "level": "output", "message": "ServerScriptService.Server.Shop:18 purchase check" }
        ],
        "sessionEnd": true
    })
    .to_string();

    let (ingest_status, _, ingest_resp) = send_raw_http(
        port,
        &format!(
            "POST /v1/telemetry HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            telemetry_body.len(),
            telemetry_body
        ),
    );
    assert_eq!(ingest_status, 200);
    let ingest_json: Value = serde_json::from_str(&ingest_resp).unwrap();
    assert_eq!(ingest_json["events"], 1);
    assert_eq!(ingest_json["rejectedEvents"], 1);
    assert_eq!(ingest_json["mutations"], 1);
    assert_eq!(ingest_json["logs"], 1);
    assert_eq!(captured_logs.lock().unwrap().len(), 1);
    assert!(
        captured_logs.lock().unwrap()[0]
            .1
            .contains("src/server/Shop.luau:18")
    );

    // 6. InspectClient CLI roundtrip works even after session ended (post-hoc debugging!)
    let client = InspectClient::connect(root).expect("InspectClient should connect via lockfile");
    let events_res = client
        .get_json("/v1/inspect/events?outcome=rejected")
        .unwrap();
    assert_eq!(events_res["staleBuild"], true);
    assert_eq!(events_res["live"], false);
    assert_eq!(events_res["events"].as_array().unwrap().len(), 1);
    assert_eq!(events_res["events"][0]["src"], "src/server/Shop.luau:16");

    let human_events = format_events_table(&events_res);
    assert!(
        !human_events.contains('\x1b'),
        "human CLI output must strip ANSI escape sequences"
    );
    assert!(human_events.contains("STALE BUILD"));

    let state_res = client.get_json("/v1/inspect/state?store=profile").unwrap();
    assert_eq!(
        state_res["mutations"][0]["source"],
        "src/server/Shop.luau:22"
    );
    let human_state = format_state_human(&state_res);
    assert!(human_state.contains("src/server/Shop.luau:22"));

    let ep_res = client.get_json("/v1/inspect/endpoints?unused=1").unwrap();
    assert_eq!(ep_res["endpoints"].as_array().unwrap().len(), 1);
    assert_eq!(ep_res["endpoints"][0]["key"], "Shop::unusedAdmin");
    let human_eps = format_endpoints_human(&ep_res);
    assert!(human_eps.contains("[unused]"));

    let summary_res = client.get_json("/v1/inspect/summary").unwrap();
    assert_eq!(summary_res["staleBuild"], true);
    let human_summary = format_summary_human(&summary_res);
    assert!(human_summary.contains("build #41, latest on disk is build #44"));

    // 7. Shutdown removes owned lockfile
    server.shutdown();
    assert!(
        CompanionLockfile::read(root).is_none(),
        "companion.json must be removed on server shutdown"
    );
}
