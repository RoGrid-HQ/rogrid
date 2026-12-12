use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rogrid::companion::{CompanionServer, CompanionSharedState, LogEmitter};
use rogrid::config::RoGridConfig;
use rogrid::eject::{EjectOptions, eject_project};
use rogrid::emitter::EmitMode;
use rogrid::inspect::{
    InspectClient, format_endpoints_human, format_events_table, format_logs_human,
    format_state_human, format_summary_human,
};
use rogrid::inspector::{CompanionLockfile, EndpointIndex, EventQuery, InspectorStore, StateQuery};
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

Shop.profile = RoGrid.playerState({ gold = 100 })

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

fn send_http_bytes(port: u16, request: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).unwrap();
    buf
}

fn send_raw_http(port: u16, request: &str) -> (u16, String, String) {
    let raw = String::from_utf8(send_http_bytes(port, request)).unwrap();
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

    // 1. Dev emit (`check_project`) writes `.rogrid/out/` with ServerScriptService/RoGrid/RoGridInspector.luau
    // and server-only SERVER_INSPECTOR_META gated behind RunService:IsStudio().
    let dev_check = check_project(root).expect("dev check should succeed");
    assert_eq!(dev_check.emitted.out_dir, root.join(".rogrid/out"));

    let dev_inspector = root.join(".rogrid/out/ServerScriptService/RoGrid/RoGridInspector.luau");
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

    let dev_boot = fs::read_to_string(
        root.join(".rogrid/out/ServerScriptService/RoGrid/RoGridBoot.server.luau"),
    )
    .unwrap();
    assert!(dev_boot.contains("SERVER_INSPECTOR_META"));
    assert!(dev_boot.contains("IsStudio()"));
    assert!(dev_boot.contains("RoGridInspector"));
    assert!(dev_boot.contains("isAlive"));
    assert!(dev_boot.contains("hasGold"));

    let schema =
        fs::read_to_string(root.join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"))
            .unwrap();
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
            .join(".rogrid/release-out/ServerScriptService/RoGrid/RoGridInspector.luau")
            .exists(),
        "Release emit must not contain RoGridInspector.luau"
    );
    let rel_boot = fs::read_to_string(
        root.join(".rogrid/release-out/ServerScriptService/RoGrid/RoGridBoot.server.luau"),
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
    eject_project(
        root,
        EjectOptions {
            force: true,
            wire: None,
            place: None,
        },
    )
    .expect("eject ok");
    assert!(
        !root
            .join("ejected/ServerScriptService/RoGrid/RoGridInspector.luau")
            .exists()
    );
    let ejected_boot =
        fs::read_to_string(root.join("ejected/ServerScriptService/RoGrid/RoGridBoot.server.luau"))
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

    for (name, font) in [
        ("inter", rogrid::assets::INTER),
        ("jetbrains-mono", rogrid::assets::JETBRAINS_MONO),
    ] {
        let response = send_http_bytes(
            port,
            &format!(
                "GET /inspector/fonts/{name}.woff2 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
            ),
        );
        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\nContent-Type: font/woff2\r\n"));
        assert!(response.ends_with(font));
    }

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
                "source": "ServerScriptService.RoGrid.Server.Shop:22",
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
            { "level": "output", "message": "ServerScriptService.RoGrid.Server.Shop:18 purchase check" }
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

#[test]
fn inspector_store_query_filters_sessions_eviction_and_logs() {
    let cfg = RoGridConfig::default();
    let idx = Arc::new(EndpointIndex::empty("FilterDemo".to_string(), 1));
    let mut store = InspectorStore::new(idx);

    // 1. Ingest mixed events, states, and ANSI-polluted logs into session s-1
    store
        .ingest_telemetry(
            json!({
                "dm": "server",
                "projectName": "FilterDemo",
                "sessionId": "s-1",
                "buildId": 1,
                "events": [
                    { "t": 1.0, "endpoint": "Shop::buyItem", "kind": "request", "player": { "name": "Alice", "userId": 1 }, "outcome": "ok", "durationMs": 1.2, "args": ["sword"] },
                    { "t": 2.0, "endpoint": "Shop::buyItem", "kind": "request", "player": { "name": "Bob", "userId": 2 }, "outcome": "rejected", "detail": "NoGold", "durationMs": 0.4, "args": ["shield"] },
                    { "t": 3.0, "endpoint": "Move::tick", "kind": "unreliable", "player": { "name": "Alice", "userId": 1 }, "outcome": "ok", "approxBytes": 860, "sizeWarn": true, "args": ["big"] },
                    { "t": 4.0, "endpoint": "Combat::hit", "kind": "event", "player": { "name": "Charlie", "userId": 3 }, "outcome": "error", "detail": "boom", "args": [] }
                ],
                "states": {
                    "full": true,
                    "global": { "Match::state": { "round": 2 } },
                    "player": {
                        "Shop::profile": {
                            "Alice": { "player": { "name": "Alice", "userId": 1 }, "value": { "gold": 100 } },
                            "Bob": { "player": { "name": "Bob", "userId": 2 }, "value": { "gold": 5 } }
                        }
                    }
                },
                "logs": [
                    { "level": "output", "message": "normal info" },
                    { "level": "error", "message": "\u{001b}[31mboom error\u{001b}[0m" }
                ]
            }),
            &cfg,
            None,
        )
        .unwrap();

    // Endpoint filter supports both `::` and `.` case-insensitively + player + kind + since + limit
    let q_dot = store.query_events(&EventQuery {
        endpoint: Some("shop.buyitem".to_string()),
        player: Some("bob".to_string()),
        ..Default::default()
    });
    assert_eq!(q_dot["events"].as_array().unwrap().len(), 1);
    assert_eq!(q_dot["events"][0]["outcome"], "rejected");

    let q_colon = store.query_events(&EventQuery {
        endpoint: Some("Shop::buy".to_string()),
        kind: Some("request".to_string()),
        limit: 1,
        ..Default::default()
    });
    assert_eq!(q_colon["events"].as_array().unwrap().len(), 1);
    let newest_req_seq = q_colon["events"][0]["seq"].as_u64().unwrap();
    assert_eq!(newest_req_seq, 2);

    // `?since=` returns strictly newer events
    let q_since = store.query_events(&EventQuery {
        since: newest_req_seq,
        ..Default::default()
    });
    assert_eq!(q_since["events"].as_array().unwrap().len(), 2);

    // `?outcome=errors` matches rejected + error + sizeWarn
    let q_errs = store.query_events(&EventQuery {
        outcome: Some("errors".to_string()),
        ..Default::default()
    });
    assert_eq!(q_errs["events"].as_array().unwrap().len(), 3);

    // Impossible outcome/kind short-circuits cleanly to 0 results
    let q_imp = store.query_events(&EventQuery {
        outcome: Some("nonexistent_outcome".to_string()),
        ..Default::default()
    });
    assert_eq!(q_imp["events"].as_array().unwrap().len(), 0);

    // Player state removal (`removed: true`) cleans up departed player
    store
        .ingest_telemetry(
            json!({
                "dm": "server",
                "projectName": "FilterDemo",
                "sessionId": "s-1",
                "states": {
                    "full": false,
                    "player": {
                        "Shop::profile": {
                            "Bob": { "removed": true }
                        }
                    }
                }
            }),
            &cfg,
            None,
        )
        .unwrap();
    let st = store.query_state(&StateQuery::default());
    let players_obj = st["player"]["Shop::profile"]["players"]
        .as_object()
        .unwrap();
    assert!(players_obj.contains_key("Alice"));
    assert!(!players_obj.contains_key("Bob"));

    // `/v1/inspect/logs` level filter + ANSI sanitization in `format_logs_human`
    let logs_err = store.query_logs(Some("s-1"), Some("error"), 50);
    assert_eq!(logs_err["logs"].as_array().unwrap().len(), 1);
    let human_logs = format_logs_human(&logs_err);
    assert!(human_logs.contains("[error] boom error"));
    assert!(!human_logs.contains('\x1b'));

    // 2. Starting a new session on the same DM auto-ends s-1; querying `?session=s-1` still works
    store
        .ingest_telemetry(
            json!({
                "dm": "server",
                "projectName": "FilterDemo",
                "sessionId": "s-2",
                "events": [{ "t": 10.0, "endpoint": "Shop::buyItem", "kind": "event", "outcome": "ok", "args": [] }]
            }),
            &cfg,
            None,
        )
        .unwrap();
    let s1_after = store.query_events(&EventQuery {
        session_id: Some("s-1".to_string()),
        ..Default::default()
    });
    assert_eq!(s1_after["live"], false);
    assert_eq!(s1_after["events"].as_array().unwrap().len(), 4);

    // 3. Failure-ring overflow fallback: push >1,024 failures so `dropped_failures > 0`,
    //    then query `?since=0&outcome=rejected` and verify older failures in `events` still return.
    for batch_i in 0..12 {
        let evs: Vec<Value> = (0..100)
            .map(|j| {
                json!({
                    "t": (batch_i * 100 + j) as f64,
                    "endpoint": "Shop::buyItem",
                    "kind": "request",
                    "outcome": "rejected",
                    "detail": "fail",
                    "args": []
                })
            })
            .collect();
        store
            .ingest_telemetry(
                json!({
                    "dm": "server",
                    "projectName": "FilterDemo",
                    "sessionId": "s-2",
                    "events": evs
                }),
                &cfg,
                None,
            )
            .unwrap();
    }
    let q_all_rej = store.query_events(&EventQuery {
        session_id: Some("s-2".to_string()),
        since: 0,
        limit: 1000,
        outcome: Some("rejected".to_string()),
        ..Default::default()
    });
    assert_eq!(q_all_rej["events"].as_array().unwrap().len(), 1000);

    // 4. Retained session cap (16): pushing 18 sessions evicts the oldest (`s-1`)
    for n in 3..=20 {
        store
            .ingest_telemetry(
                json!({
                    "dm": "server",
                    "projectName": "FilterDemo",
                    "sessionId": format!("s-{n}"),
                    "events": []
                }),
                &cfg,
                None,
            )
            .unwrap();
    }
    let latest_list = store.query_events(&EventQuery::default());
    assert_eq!(latest_list["sessions"].as_array().unwrap().len(), 16);
    assert!(
        !latest_list["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["sessionId"] == "s-1"),
        "oldest session must be evicted past MAX_RETAINED_SESSIONS"
    );
}

#[test]
fn companion_http_smuggling_guards_methods_lockfile_ownership_and_cli_binary() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_sample_project(root);

    let check = check_project(root).expect("check ok");
    let config = RoGridConfig::load_from_dir(root).unwrap();
    let index = Arc::new(EndpointIndex::from_ir(&check.ir, &config, 1));
    let store = Arc::new(Mutex::new(InspectorStore::new(index)));
    let shared = Arc::new(Mutex::new(CompanionSharedState::new(
        root.to_path_buf(),
        config,
        Some(check.ir),
    )));
    let emit_lock = Arc::new(Mutex::new(()));
    let emitter: LogEmitter = Arc::new(|_, _| {});

    let mut server =
        CompanionServer::start_with_inspector(0, shared, store, emit_lock, emitter, true).unwrap();
    let port = server.port();
    let token = server.token().to_string();

    // 1. Sec-Fetch-Site: cross-site -> 403
    let (st_sfs, _, _) = send_raw_http(
        port,
        &format!(
            "GET /v1/inspect/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nSec-Fetch-Site: cross-site\r\nAuthorization: Bearer {token}\r\n\r\n"
        ),
    );
    assert_eq!(st_sfs, 403);

    // 2. 405 Method Not Allowed & 404 Not Found
    let (st_405_a, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/inspect/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{{}}"
        ),
    );
    assert_eq!(st_405_a, 405);
    let (st_405_b, _, _) = send_raw_http(
        port,
        &format!("GET /v1/telemetry HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    );
    assert_eq!(st_405_b, 405);
    let (st_404, _, _) = send_raw_http(
        port,
        &format!("GET /v1/nope HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    );
    assert_eq!(st_404, 404);

    // 3. HTTP request smuggling defenses -> 400
    let (st_chunked, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/telemetry HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
        ),
    );
    assert_eq!(st_chunked, 400);

    let (st_dup_cl, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/telemetry HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nContent-Length: 4\r\n\r\n{{}}"
        ),
    );
    assert_eq!(st_dup_cl, 400);

    let (st_dup_host, _, _) = send_raw_http(
        port,
        &format!(
            "GET /v1/ping HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nHost: 127.0.0.1:{port}\r\n\r\n"
        ),
    );
    assert_eq!(st_dup_host, 400);

    // 4. Actual `rogrid` CLI binary end-to-end tests (`inspect url`, `inspect events --json/--ndjson`, `inspect logs`)
    let bin = env!("CARGO_BIN_EXE_rogrid");
    let ingest_body = json!({
        "dm": "server",
        "projectName": "InspectorDemo",
        "sessionId": "s-cli-1",
        "events": [{ "t": 1.0, "endpoint": "Shop::buyItem", "kind": "request", "outcome": "ok", "args": ["axe", 2] }],
        "logs": [{ "level": "output", "message": "hello from studio" }]
    })
    .to_string();
    let (st_in, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/telemetry HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            ingest_body.len(),
            ingest_body
        ),
    );
    assert_eq!(st_in, 200);

    let url_out = Command::new(bin)
        .args(["inspect", "url", "--path"])
        .arg(root)
        .output()
        .expect("run rogrid inspect url");
    assert!(
        url_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&url_out.stderr)
    );
    let url_str = String::from_utf8(url_out.stdout).unwrap();
    assert_eq!(url_str.trim(), server.inspector_url());

    let ndjson_out = Command::new(bin)
        .args(["inspect", "events", "--path"])
        .arg(root)
        .arg("--ndjson")
        .output()
        .expect("run rogrid inspect events --ndjson");
    assert!(
        ndjson_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ndjson_out.stderr)
    );
    let ndjson_line = String::from_utf8(ndjson_out.stdout).unwrap();
    let parsed_ev: Value = serde_json::from_str(ndjson_line.trim()).unwrap();
    assert_eq!(parsed_ev["endpoint"], "Shop::buyItem");

    let logs_out = Command::new(bin)
        .args(["inspect", "logs", "--path"])
        .arg(root)
        .output()
        .expect("run rogrid inspect logs");
    assert!(
        logs_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&logs_out.stderr)
    );
    assert!(
        String::from_utf8(logs_out.stdout)
            .unwrap()
            .contains("hello from studio")
    );

    // 5. Lockfile ownership guard: if a newer instance overwrites companion.json with a new token,
    //    shutting down the older server MUST NOT delete the newer instance's lockfile!
    let newer_lock = CompanionLockfile {
        pid: std::process::id(),
        port: 39999,
        token: "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff".to_string(),
        project_name: "InspectorDemo".to_string(),
        place: None,
        started_at: 999,
        version: env!("CARGO_PKG_VERSION").to_string(),
    };
    newer_lock.write(root).unwrap();
    server.shutdown();
    let surviving = CompanionLockfile::read(root)
        .expect("shutdown of older server must not delete lockfile owned by newer token");
    assert_eq!(surviving.token, newer_lock.token);

    // 6. CLI returns non-zero exit when no companion server is reachable
    let empty_dir = TempDir::new().unwrap();
    let fail_out = Command::new(bin)
        .args(["inspect", "summary", "--path"])
        .arg(empty_dir.path())
        .output()
        .expect("run rogrid inspect summary on uninitialized dir");
    assert!(!fail_out.status.success());
}

#[test]
fn inspector_log_dedup_pre_session_stale_heartbeat_and_state_formatting() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write_sample_project(root);

    let check = check_project(root).expect("check ok");
    let config = RoGridConfig::load_from_dir(root).unwrap();
    let index = Arc::new(EndpointIndex::from_ir(&check.ir, &config, 1));
    let mut store = InspectorStore::new(index);

    // 1. Pre-session Edit-mode logs are queryable via inspect logs before any Play session exists
    let edit_kept = store.record_standalone_logs_with_dm(
        &[("warning".to_string(), "asset warning".to_string())],
        Some("edit"),
    );
    assert_eq!(edit_kept.len(), 1);
    let pre_logs = store.query_logs(None, None, 50);
    assert_eq!(pre_logs["logs"].as_array().unwrap().len(), 1);
    assert_eq!(pre_logs["logs"][0]["message"], "asset warning");

    // Same warning broadcast from a different DM within 2s is deduplicated
    let dup_from_client = store.record_standalone_logs_with_dm(
        &[("warning".to_string(), "asset warning".to_string())],
        Some("client"),
    );
    assert!(dup_from_client.is_empty());

    // Early Client Play startup prints arriving before Server session handshake are carried over
    // into the newly created session, and intentional repeated prints from the SAME DM are kept!
    let client_kept = store.record_standalone_logs_with_dm(
        &[
            ("output".to_string(), "[Client] Coins: 125".to_string()),
            ("output".to_string(), "[Client] Coins: 125".to_string()),
        ],
        Some("client"),
    );
    assert_eq!(client_kept.len(), 2);

    // Server Play session starts and also sends the same Studio warning (deduped) + its own log
    let ingest = store
        .ingest_telemetry(
            json!({
                "dm": "server",
                "projectName": "InspectorDemo",
                "sessionId": "s-polish-1",
                "buildId": 1,
                "states": {
                    "player": {
                        "Shop::profile": {
                            "Alice": {
                                "player": { "name": "Alice", "userId": 1 },
                                "value": {
                                    "gold": 125,
                                    "inventory": ["StarterSword"],
                                    "aim": { "t": "Vector3", "v": [0, 0, -1] }
                                }
                            }
                        }
                    }
                },
                "mutations": [
                    {
                        "t": 1.0,
                        "scope": "player",
                        "key": "Shop::profile",
                        "player": { "name": "Alice", "userId": 1 },
                        "source": "ServerScriptService.RoGrid.Server.Shop:12",
                        "diffs": [
                            { "path": "inventory[1]", "old": { "t": "nil" }, "new": "StarterSword" }
                        ]
                    }
                ],
                "logs": [
                    { "level": "warning", "message": "asset warning" },
                    { "level": "output", "message": "[Server] Ready" }
                ]
            }),
            &config,
            Some(root),
        )
        .expect("ingest ok");
    assert_eq!(
        ingest.accepted_logs, 1,
        "cross-DM Studio warning duplicate must be suppressed"
    );

    let sess_logs = store.query_logs(Some("s-polish-1"), None, 50);
    let msgs: Vec<&str> = sess_logs["logs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["message"].as_str())
        .collect();
    assert_eq!(
        msgs,
        vec![
            "[Client] Coins: 125",
            "[Client] Coins: 125",
            "[Server] Ready"
        ],
        "early Client startup prints must carry over into the new session without cross-DM duplicates"
    );

    // 2. CLI human state formatting renders `nil`, `Vector3(...)`, and clean `inventory[1]` path
    let state_json = store.query_state(&StateQuery::default());
    let human_state = format_state_human(&state_json);
    assert!(
        human_state.contains("Vector3(0, 0, -1)"),
        "expected formatted Vector3 in state:\n{human_state}"
    );
    assert!(
        human_state.contains("Shop.profile[Alice].inventory[1] : nil -> \"StarterSword\""),
        "expected clean array diff path and `nil` formatting:\n{human_state}"
    );
    assert!(
        !human_state.contains("{\"t\":\"nil\"}"),
        "raw tagged nil JSON must not leak into CLI state text:\n{human_state}"
    );

    // 3. Stale heartbeat timeout marks crashed/silent sessions as live=false
    assert_eq!(store.query_summary(Some("s-polish-1"))["live"], true);
    store.set_session_last_seen_for_test("s-polish-1", 1);
    assert_eq!(store.query_summary(Some("s-polish-1"))["live"], false);
    assert_eq!(
        store.query_events(&EventQuery {
            session_id: Some("s-polish-1".to_string()),
            ..Default::default()
        })["live"],
        false
    );
    assert_eq!(
        store.query_endpoints(Some("s-polish-1"), false)["live"],
        false
    );
}

#[test]
fn interactive_inspector_command_bridge_security_read_only_and_release_isolation() {
    use rogrid::check_project_with_all_options;
    use rogrid::inspector_commands::DevInspectorKeys;

    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("src/server")).unwrap();
    fs::create_dir_all(root.join("src/client")).unwrap();
    fs::create_dir_all(root.join("src/shared")).unwrap();

    fs::write(
        root.join("rogrid.toml"),
        "[project]\nname = \"InteractiveLab\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/server/Game.luau"),
        r#"--!strict
local RoGrid = require("@rogrid")
local Game = {}

Game.match = RoGrid.state({
	phase = "lobby" :: "lobby" | "playing",
	timeLeft = 30,
	banner = nil :: string?,
})

Game.profile = RoGrid.playerState({
	coins = 0,
})

Game.scores = RoGrid.publicMap("string", {
	points = 0,
})

Game.roles = RoGrid.privateMap("Player", {
	role = "Villager",
})

Game.buy = RoGrid.request(function(_p: Player, item: string, qty: number): boolean
	local _ = item
	return qty > 0
end, { wire = "standard" })

Game.packedHit = RoGrid.event(function(_p: Player, dmg: RoGrid.u16)
	local _ = dmg
end, { wire = "buffer" })

return Game
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/client/Hud.luau"),
        r#"--!strict
local RoGrid = require("@rogrid")
local Hud = {}
Hud.notify = RoGrid.event(function(msg: string)
	local _ = msg
end)
return Hud
"#,
    )
    .unwrap();

    let dev_keys = DevInspectorKeys {
        command_key: "c".repeat(64),
        poll_key: "p".repeat(64),
    };

    // 1. Dev emit stamps keys into ServerScriptService/RoGrid/RoGridBoot.server.luau;
    //    Release emit ignores dev_keys completely and emits zero inspector/key identifiers.
    let dev_check =
        check_project_with_all_options(root, None, EmitMode::Dev, 1, None, Some(&dev_keys))
            .expect("dev check ok");
    let dev_boot = fs::read_to_string(
        dev_check
            .emitted
            .out_dir
            .join("ServerScriptService/RoGrid/RoGridBoot.server.luau"),
    )
    .unwrap();
    assert!(dev_boot.contains(&dev_keys.command_key));
    assert!(dev_boot.contains(&dev_keys.poll_key));

    let rel_check =
        check_project_with_all_options(root, None, EmitMode::Release, 0, None, Some(&dev_keys))
            .expect("release check ok");
    let rel_boot = fs::read_to_string(
        rel_check
            .emitted
            .out_dir
            .join("ServerScriptService/RoGrid/RoGridBoot.server.luau"),
    )
    .unwrap();
    assert!(!rel_boot.contains("SERVER_INSPECTOR_META"));
    assert!(!rel_boot.contains("commandKey"));
    assert!(!rel_boot.contains("pollKey"));
    assert!(!rel_boot.contains(&dev_keys.command_key));
    assert!(
        !rel_check
            .emitted
            .out_dir
            .join("ServerScriptService/RoGrid/RoGridInspector.luau")
            .exists()
    );

    // 2. Start companion server in --read-only mode: write commands return 403 immediately
    let config = RoGridConfig::load_from_dir(root).unwrap();
    let index = Arc::new(EndpointIndex::from_ir(&dev_check.ir, &config, 1));
    let ro_store = Arc::new(Mutex::new(InspectorStore::new(Arc::clone(&index))));
    let ro_shared = Arc::new(Mutex::new(CompanionSharedState::new(
        root.to_path_buf(),
        config.clone(),
        Some(dev_check.ir.clone()),
    )));
    let ro_server = CompanionServer::start_with_inspector_options(
        0,
        ro_shared,
        ro_store,
        Arc::new(Mutex::new(())),
        Arc::new(|_, _| {}),
        false,
        true,
        Some(dev_keys.clone()),
    )
    .unwrap();
    let ro_port = ro_server.port();
    let ro_tok = ro_server.token().to_string();
    let body = r#"{"kind":"setState","store":"Game.match","action":"patch","ops":[{"op":"set","path":["timeLeft"],"value":5}]}"#;
    let (st_ro, _, ro_resp) = send_raw_http(
        ro_port,
        &format!(
            "POST /v1/inspect/command HTTP/1.1\r\nHost: 127.0.0.1:{ro_port}\r\nAuthorization: Bearer {ro_tok}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    assert_eq!(st_ro, 403, "read-only mode must block commands: {ro_resp}");
    let ro_poll_body = json!({
        "pollKey": dev_keys.poll_key,
        "sessionId": "s-ro",
        "projectName": "InteractiveLab",
        "waitMs": 10
    })
    .to_string();
    let (st_ro_poll, _, ro_poll_resp) = send_raw_http(
        ro_port,
        &format!(
            "POST /v1/commands HTTP/1.1\r\nHost: 127.0.0.1:{ro_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{ro_poll_body}",
            ro_poll_body.len()
        ),
    );
    assert_eq!(
        st_ro_poll, 403,
        "read-only mode must also block plugin /v1/commands polling: {ro_poll_resp}"
    );
    drop(ro_server);

    // 3. Start interactive companion server
    let store = Arc::new(Mutex::new(InspectorStore::new(Arc::clone(&index))));
    let shared = Arc::new(Mutex::new(CompanionSharedState::new(
        root.to_path_buf(),
        config.clone(),
        Some(dev_check.ir.clone()),
    )));
    let audit_logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let audit_ref = Arc::clone(&audit_logs);
    let emitter: LogEmitter = Arc::new(move |_lvl, msg| {
        audit_ref.lock().unwrap().push(msg.to_string());
    });
    let mut server = CompanionServer::start_with_inspector_options(
        0,
        shared,
        Arc::clone(&store),
        Arc::new(Mutex::new(())),
        emitter,
        true,
        false,
        Some(dev_keys.clone()),
    )
    .unwrap();
    let port = server.port();
    let token = server.token().to_string();

    // 3a. Origin security checks:
    //     - Foreign Origin and Origin: null rejected (403)
    //     - Any Origin on plugin route `/v1/commands` rejected (403)
    //     - Exact same-origin `http://127.0.0.1:<port>` allowed on `/v1/inspect/command`
    let (st_evil, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/inspect/command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://evil.example\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    assert_eq!(st_evil, 403);

    let (st_null, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/inspect/command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: null\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    assert_eq!(st_null, 403);

    let poll_bad = json!({ "pollKey": "wrong", "sessionId": "s-1", "projectName": "InteractiveLab", "waitMs": 10 }).to_string();
    let (st_bad_key, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/commands HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{poll_bad}",
            poll_bad.len()
        ),
    );
    assert_eq!(st_bad_key, 403, "wrong pollKey must be rejected");

    let poll_origin = json!({ "pollKey": dev_keys.poll_key, "sessionId": "s-1", "projectName": "InteractiveLab", "waitMs": 10 }).to_string();
    let (st_plug_orig, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/commands HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{poll_origin}",
            poll_origin.len()
        ),
    );
    assert_eq!(
        st_plug_orig, 403,
        "Origin must be forbidden on plugin routes"
    );

    // 3b. Submitting with NO live Studio poller fails fast with 409 Conflict
    let (st_no_live, _, no_live_body) = send_raw_http(
        port,
        &format!(
            "POST /v1/inspect/command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    assert_eq!(
        st_no_live, 409,
        "must return 409 when no live poller is connected: {no_live_body}"
    );

    // 3c. Register live poller via valid `POST /v1/commands`
    let (st_poll_init, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/commands HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{poll_origin}",
            poll_origin.len()
        ),
    );
    assert_eq!(st_poll_init, 200);

    // 3d. Validation rules:
    //     - Invalid union literal -> 400
    //     - Unset non-optional field -> 400
    //     - add on Player-keyed map -> 400
    //     - --raw on buffer-wire endpoint -> 400
    //     - Calling s2c endpoint -> 400
    for bad_cmd in [
        json!({"kind":"setState","store":"Game.match","action":"patch","ops":[{"op":"set","path":["phase"],"value":"invalid"}]}),
        json!({"kind":"setState","store":"Game.match","action":"patch","ops":[{"op":"unset","path":["timeLeft"]}]}),
        json!({"kind":"setState","store":"Game.roles","action":"add","key":"Alice"}),
        json!({"kind":"callEndpoint","endpoint":"Game.packedHit","player":"Alice","args":["bad"],"raw":true}),
        json!({"kind":"callEndpoint","endpoint":"Hud.notify","player":"Alice","args":["hi"]}),
    ] {
        let s = bad_cmd.to_string();
        let (st_bad, _, resp_bad) = send_raw_http(
            port,
            &format!(
                "POST /v1/inspect/command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{s}",
                s.len()
            ),
        );
        assert_eq!(st_bad, 400, "expected 400 for {bad_cmd}, got {resp_bad}");
    }

    // 3e. Full 2-way async command round-trip: submit (202) -> Studio polls & receives commandKey -> posts result -> GET status returns completed
    let valid_patch = json!({
        "kind": "setState",
        "store": "Game.match",
        "action": "patch",
        "ops": [
            { "op": "set", "path": ["phase"], "value": "playing" },
            { "op": "unset", "path": ["banner"] }
        ]
    })
    .to_string();
    let (st_sub, _, sub_body) = send_raw_http(
        port,
        &format!(
            "POST /v1/inspect/command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nSec-Fetch-Site: same-origin\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{valid_patch}",
            valid_patch.len()
        ),
    );
    assert_eq!(st_sub, 202, "expected 202 Accepted: {sub_body}");
    let sub_val: Value = serde_json::from_str(&sub_body).unwrap();
    let cmd_id = sub_val["id"].as_str().unwrap().to_string();

    // Audit echo written to terminal log emitter
    assert!(
        audit_logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("[Inspector] set-state Game.match")),
        "injected command must be echoed to dev terminal"
    );

    // Studio polls and receives compiled tagged ops + commandKey
    let (st_poll, _, poll_body) = send_raw_http(
        port,
        &format!(
            "POST /v1/commands HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{poll_origin}",
            poll_origin.len()
        ),
    );
    assert_eq!(st_poll, 200);
    let poll_val: Value = serde_json::from_str(&poll_body).unwrap();
    let cmds = poll_val["commands"].as_array().unwrap();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0]["id"], cmd_id);
    assert_eq!(cmds[0]["commandKey"], dev_keys.command_key);
    assert_eq!(cmds[0]["ops"][0]["value"]["k"], "str");
    assert_eq!(cmds[0]["ops"][0]["value"]["v"], "playing");
    assert_eq!(cmds[0]["ops"][1]["op"], "unset");

    // Studio posts result
    let res_payload = json!({
        "pollKey": dev_keys.poll_key,
        "id": cmd_id,
        "ok": true,
        "result": { "store": "Game::match", "action": "patch", "value": { "phase": "playing", "timeLeft": 30 } }
    })
    .to_string();
    let (st_res, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/commands/result HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{res_payload}",
            res_payload.len()
        ),
    );
    assert_eq!(st_res, 200);

    // UI/CLI polls GET /v1/inspect/command/<id>
    let (st_get, _, get_body) = send_raw_http(
        port,
        &format!(
            "GET /v1/inspect/command/{cmd_id} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\n\r\n"
        ),
    );
    assert_eq!(st_get, 200);
    let get_val: Value = serde_json::from_str(&get_body).unwrap();
    assert_eq!(get_val["status"], "completed");
    assert_eq!(get_val["result"]["value"]["phase"], "playing");

    // 4. Test `extract_replayable_event` refuses aggregated & truncated events
    let trunc_ev = json!({
        "direction": "c2s",
        "endpoint": "Game::buy",
        "aggregated": false,
        "args": [{ "t": "string", "v": "abc", "len": 5000, "truncated": true }]
    });
    assert!(rogrid::inspect::extract_replayable_event(&trunc_ev).is_err());

    let agg_ev = json!({
        "direction": "c2s",
        "endpoint": "Game::buy",
        "aggregated": true,
        "args": ["Sword", 1]
    });
    assert!(rogrid::inspect::extract_replayable_event(&agg_ev).is_err());

    let ok_ev = json!({
        "direction": "c2s",
        "endpoint": "Game::buy",
        "aggregated": false,
        "player": { "name": "Alice", "userId": 1 },
        "args": ["Sword", 1]
    });
    let (ep, pl, args) = rogrid::inspect::extract_replayable_event(&ok_ev).unwrap();
    assert_eq!(ep, "Game::buy");
    assert_eq!(pl, Some(json!(1)));
    assert_eq!(args, vec![json!("Sword"), json!(1)]);

    // 5. Audit regressions:
    //    - M3: Release ReplicatedStorage/RoGrid/*.luau files have zero `devInjectors` code
    let rel_rogrid_dir = rel_check
        .emitted
        .out_dir
        .join("ReplicatedStorage/RoGrid/Runtime");
    let mut checked_runtime_files = 0usize;
    for entry in fs::read_dir(&rel_rogrid_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) == Some("luau") {
            checked_runtime_files += 1;
            let content = fs::read_to_string(&path).unwrap();
            assert!(
                !content.contains("devInjectors"),
                "release {} must not contain devInjectors",
                path.display()
            );
        }
    }
    assert!(
        checked_runtime_files >= rogrid::assets::REPLICATED_RUNTIME_FILES.len(),
        "expected all replicated runtime files in release output"
    );

    //    - M6: explicit `value: null` on optional field succeeds; `__truncated` table rejected;
    //      empty `[]` accepted for Map type
    let null_patch = json!({
        "kind": "setState",
        "store": "Game.match",
        "action": "patch",
        "ops": [{ "op": "set", "path": ["banner"], "value": null }]
    })
    .to_string();
    let (st_null_op, _, null_op_body) = send_raw_http(
        port,
        &format!(
            "POST /v1/inspect/command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{null_patch}",
            null_patch.len()
        ),
    );
    assert_eq!(
        st_null_op, 202,
        "explicit null on optional field must succeed: {null_op_body}"
    );

    //    - M4: command bound to `s-1` is NOT dequeued by a different session `s-2`
    let poll_other = json!({
        "pollKey": dev_keys.poll_key,
        "sessionId": "s-2",
        "projectName": "InteractiveLab",
        "waitMs": 10
    })
    .to_string();
    let (st_p2, _, p2_body) = send_raw_http(
        port,
        &format!(
            "POST /v1/commands HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{poll_other}",
            poll_other.len()
        ),
    );
    assert_eq!(st_p2, 200);
    let p2_val: Value = serde_json::from_str(&p2_body).unwrap();
    assert_eq!(
        p2_val["commands"].as_array().unwrap().len(),
        0,
        "session s-2 must NOT dequeue command bound to s-1"
    );

    //    - M6: `__truncated` table preview rejected by `extract_replayable_event` and `compile_json_to_tagged_value`
    let trunc_tbl = json!({
        "direction": "c2s",
        "endpoint": "Game::buy",
        "aggregated": false,
        "args": [{ "a": 1, "__truncated": true }]
    });
    assert!(rogrid::inspect::extract_replayable_event(&trunc_tbl).is_err());

    let map_ty = rogrid::ir::TypeIR::Map {
        key: Box::new(rogrid::ir::TypeIR::String),
        value: Box::new(rogrid::ir::TypeIR::Boolean),
    };
    assert!(rogrid::inspector_commands::compile_json_to_tagged_value(&json!([]), &map_ty).is_ok());
    assert!(
        rogrid::inspector_commands::compile_json_to_tagged_value(
            &json!({ "a": true, "__truncated": true }),
            &map_ty
        )
        .is_err()
    );

    //    - M7: Enum method names rejected at compile time
    let enum_ty = rogrid::ir::TypeIR::RobloxEnum("Material".to_string());
    assert!(
        rogrid::inspector_commands::compile_json_to_tagged_value(&json!("GetEnumItems"), &enum_ty)
            .is_err()
    );

    server.shutdown();
}

#[test]
fn inspector_blocks_set_state_on_saved_and_mirror_states() {
    use rogrid::check_project_with_all_options;
    use rogrid::inspector_commands::DevInspectorKeys;

    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("src/server")).unwrap();
    fs::write(
        root.join("rogrid.toml"),
        "[project]\nname = \"SavedInsp\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/server/Vault.luau"),
        r#"--!strict
local RoGrid = require("@rogrid")
local Vault = {}
Vault.profile = RoGrid.savedState({ coins = 0 })
Vault.lyra = RoGrid.mirrorState({ gems = 0 })
return Vault
"#,
    )
    .unwrap();

    let dev_keys = DevInspectorKeys {
        command_key: "c".repeat(64),
        poll_key: "p".repeat(64),
    };
    let dev_check =
        check_project_with_all_options(root, None, EmitMode::Dev, 1, None, Some(&dev_keys))
            .expect("dev check ok");

    let config = dev_check.config.clone();
    let index = Arc::new(EndpointIndex::from_ir(&dev_check.ir, &config, 1));
    let store = Arc::new(Mutex::new(InspectorStore::new(Arc::clone(&index))));

    {
        let s = store.lock().unwrap();
        let state_json = s.query_state(&StateQuery::default());
        let decls = state_json["declaredStates"].as_array().unwrap();
        assert_eq!(decls.len(), 2);
        for d in decls {
            assert_eq!(
                d["readOnly"], true,
                "savedState/mirrorState must be marked readOnly in declaredStates: {d}"
            );
        }
    }

    let shared = Arc::new(Mutex::new(CompanionSharedState::new(
        root.to_path_buf(),
        config,
        Some(dev_check.ir.clone()),
    )));
    let emitter: LogEmitter = Arc::new(|_lvl, _msg| {});
    let mut server = CompanionServer::start_with_inspector_options(
        0,
        shared,
        Arc::clone(&store),
        Arc::new(Mutex::new(())),
        emitter,
        true,
        false,
        Some(dev_keys.clone()),
    )
    .unwrap();
    let port = server.port();
    let token = server.token().to_string();

    let poll_body = json!({
        "pollKey": dev_keys.poll_key,
        "sessionId": "s-saved-1",
        "projectName": "SavedInsp",
        "waitMs": 10
    })
    .to_string();
    let (st_poll, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/commands HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{poll_body}",
            poll_body.len()
        ),
    );
    assert_eq!(st_poll, 200);

    for store_key in ["Vault.profile", "Vault.lyra"] {
        let cmd = json!({
            "kind": "setState",
            "store": store_key,
            "action": "patch",
            "player": "Alice",
            "ops": [{ "op": "set", "path": ["coins"], "value": 999 }]
        })
        .to_string();
        let (st, _, resp) = send_raw_http(
            port,
            &format!(
                "POST /v1/inspect/command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{cmd}",
                cmd.len()
            ),
        );
        assert_eq!(st, 400, "setState on {store_key} must return 400: {resp}");
        assert!(
            resp.contains("read-only"),
            "response for {store_key} must explain read-only protection: {resp}"
        );
    }

    server.shutdown();
}

#[test]
fn client_logs_telemetry_and_revision_gated_stale_build() {
    use rogrid::check_project_with_all_options;
    use rogrid::inspector_commands::DevInspectorKeys;

    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("src/server")).unwrap();
    fs::create_dir_all(root.join("src/client")).unwrap();
    fs::write(root.join("rogrid.toml"), "[project]\nname = \"RevGate\"\n").unwrap();
    fs::write(
        root.join("src/server/Game.luau"),
        r#"--!strict
local RoGrid = require("@rogrid")
local Game = {}
Game.state = RoGrid.state({ score = 0 })
return Game
"#,
    )
    .unwrap();
    fs::write(
        root.join("src/client/Hud.luau"),
        "--!strict\nprint(\"hud\")\nreturn nil\n",
    )
    .unwrap();

    let dev_keys = DevInspectorKeys {
        command_key: "e".repeat(64),
        poll_key: "f".repeat(64),
    };
    let dev_check =
        check_project_with_all_options(root, None, EmitMode::Dev, 1, None, Some(&dev_keys))
            .expect("dev check ok");
    let config = dev_check.config.clone();
    let rev1 = dev_check.ir.revision.clone();
    let index = Arc::new(EndpointIndex::from_ir(&dev_check.ir, &config, 1));
    let store = Arc::new(Mutex::new(InspectorStore::new(Arc::clone(&index))));

    // 1. Early synthetic `s-studio-*` Play session logs + telemetry `clientLogs` both land in real session
    {
        let mut s = store.lock().unwrap();
        let early = s
            .ingest_telemetry(
                json!({
                    "dm": "server",
                    "projectName": "RevGate",
                    "sessionId": "s-studio-early",
                    "logs": [
                        { "level": "output", "message": "[Server] early pre-attach line" }
                    ]
                }),
                &config,
                Some(root),
            )
            .expect("early synthetic ingest ok");
        assert_eq!(early.accepted_logs, 1);

        let ingest = s
            .ingest_telemetry(
                json!({
                    "dm": "server",
                    "projectName": "RevGate",
                    "sessionId": "s-revgate-1",
                    "buildId": 1,
                    "revision": rev1,
                    "logs": [
                        { "level": "output", "message": "[Server] booted" },
                        { "level": "warning", "message": "shared studio warning" }
                    ],
                    "clientLogs": [
                        { "level": "warning", "message": "shared studio warning", "player": "Alice" },
                        { "level": "output", "message": "Players.Alice.PlayerScripts.RoGrid.Client.Hud:2: [Client] hi", "player": "Alice" }
                    ]
                }),
                &config,
                Some(root),
            )
            .expect("ingest ok");
        assert_eq!(
            ingest.accepted_logs, 3,
            "cross-DM duplicate warning between logs and clientLogs must be deduped"
        );

        let logs = s.query_logs(Some("s-revgate-1"), None, 50);
        let arr = logs["logs"].as_array().unwrap();
        assert!(
            arr.iter()
                .any(|l| l["message"] == "[Server] early pre-attach line"),
            "early synthetic s-studio-* session log must migrate into real session: {arr:?}"
        );
        let client_entry = arr
            .iter()
            .find(|l| {
                l["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("src/client/Hud.luau:2")
            })
            .expect("clientLogs must be ingested and mapped back to src/client");
        assert_eq!(client_entry["dm"], "client");
        assert_eq!(client_entry["player"], "Alice");

        let human_logs = format_logs_human(&logs);
        assert!(
            human_logs.contains("[server] [output] [Server] booted"),
            "human logs should tag server DM:\n{human_logs}"
        );
        assert!(
            human_logs.contains("[client Alice] [output] src/client/Hud.luau:2: [Client] hi"),
            "human logs should tag client DM and player:\n{human_logs}"
        );

        // Oversized or spoofed `dm` values must be rejected to `None` (no memory amplification or bracket spoofing)
        let spoof_dm = format!("client] [admin {}", "x".repeat(4096));
        s.record_standalone_logs_with_dm(
            &[("output".to_string(), "spoofed dm line".to_string())],
            Some(&spoof_dm),
        );
        let logs_after = s.query_logs(Some("s-revgate-1"), None, 50);
        let spoof_entry = logs_after["logs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["message"] == "spoofed dm line")
            .expect("spoofed dm log entry present");
        assert!(
            spoof_entry.get("dm").is_none(),
            "unknown/oversized dm must be normalized to None: {spoof_entry}"
        );

        // `format_state_human` renders `(via Inspector)` and `(source, via Endpoint)` cleanly
        let synthetic_state = json!({
            "projectName": "RevGate",
            "sessionId": "s-revgate-1",
            "mutations": [
                {
                    "key": "Game::state",
                    "via": "Inspector",
                    "diffs": [{ "path": "score", "old": 0, "new": 37 }]
                },
                {
                    "key": "Game::state",
                    "source": "src/server/Game.luau:12",
                    "via": "Game::award",
                    "diffs": [{ "path": "score", "old": 37, "new": 50 }]
                }
            ]
        });
        let human_state = format_state_human(&synthetic_state);
        assert!(
            human_state.contains("Game.state.score : 0 -> 37  (via Inspector)"),
            "Inspector mutation must display (via Inspector):\n{human_state}"
        );
        assert!(
            human_state
                .contains("Game.state.score : 37 -> 50  (src/server/Game.luau:12, via Game.award)"),
            "Endpoint mutation must display source and via:\n{human_state}"
        );
        assert_eq!(
            arr.iter()
                .filter(|l| l["message"] == "shared studio warning")
                .count(),
            1,
            "cross-DM warning duplicate must appear once: {arr:?}"
        );
        // Migrated synthetic `s-studio-early` pre-session must be removed (no ghost session)
        let summary = s.query_summary(None);
        assert_eq!(
            summary["sessionsCount"], 1,
            "migrated synthetic s-studio-* session must not remain as a ghost session: {summary}"
        );
    }

    // 2. Stale build gating uses schema revision, NOT buildId increments with the same revision
    let shared = Arc::new(Mutex::new(CompanionSharedState::new(
        root.to_path_buf(),
        config.clone(),
        Some(dev_check.ir.clone()),
    )));
    let emitter: LogEmitter = Arc::new(|_lvl, _msg| {});
    let mut server = CompanionServer::start_with_inspector_options(
        0,
        shared,
        Arc::clone(&store),
        Arc::new(Mutex::new(())),
        emitter,
        true,
        false,
        Some(dev_keys.clone()),
    )
    .unwrap();
    let port = server.port();
    let token = server.token().to_string();

    // Advance disk buildId to 2 with the SAME schema revision rev1
    {
        let idx2 = Arc::new(EndpointIndex::from_ir(&dev_check.ir, &config, 2));
        store.lock().unwrap().update_index(idx2);
    }

    // Poller reports buildId = 1, revision = rev1
    let poll_body = json!({
        "pollKey": dev_keys.poll_key,
        "sessionId": "s-revgate-1",
        "projectName": "RevGate",
        "buildId": 1,
        "revision": rev1,
        "waitMs": 10
    })
    .to_string();
    let (st_poll, _, _) = send_raw_http(
        port,
        &format!(
            "POST /v1/commands HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{poll_body}",
            poll_body.len()
        ),
    );
    assert_eq!(st_poll, 200);

    // Submitting a command with an invalid store fails validation (400) rather than 409 StaleBuild,
    // proving a same-revision buildId bump does NOT trigger 409 StaleBuild.
    let bad_store_cmd = json!({
        "kind": "setState",
        "store": "Game.nonexistent",
        "action": "patch",
        "ops": [{ "op": "set", "path": ["score"], "value": 1 }]
    })
    .to_string();
    let (st_same_rev, _, resp_same_rev) = send_raw_http(
        port,
        &format!(
            "POST /v1/inspect/command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{bad_store_cmd}",
            bad_store_cmd.len()
        ),
    );
    assert_eq!(
        st_same_rev, 400,
        "same schema revision with higher buildId must NOT trigger 409 StaleBuild: {resp_same_rev}"
    );

    // Now change the schema revision on disk (rev2 != rev1) -> MUST return 409 StaleBuild
    fs::write(
        root.join("src/server/Game.luau"),
        r#"--!strict
local RoGrid = require("@rogrid")
local Game = {}
Game.state = RoGrid.state({ score = 0, round = 1 })
return Game
"#,
    )
    .unwrap();
    let dev_check_v2 =
        check_project_with_all_options(root, None, EmitMode::Dev, 3, None, Some(&dev_keys))
            .expect("dev check v2 ok");
    assert_ne!(dev_check_v2.ir.revision, rev1);
    {
        let idx3 = Arc::new(EndpointIndex::from_ir(&dev_check_v2.ir, &config, 3));
        store.lock().unwrap().update_index(idx3);
    }

    let valid_cmd = json!({
        "kind": "setState",
        "store": "Game.state",
        "action": "patch",
        "ops": [{ "op": "set", "path": ["score"], "value": 10 }]
    })
    .to_string();
    let (st_diff_rev, _, resp_diff_rev) = send_raw_http(
        port,
        &format!(
            "POST /v1/inspect/command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{valid_cmd}",
            valid_cmd.len()
        ),
    );
    assert_eq!(
        st_diff_rev, 409,
        "different schema revision must return 409 StaleBuild: {resp_diff_rev}"
    );

    server.shutdown();
}
