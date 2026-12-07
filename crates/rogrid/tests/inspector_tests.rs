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
    eject_project(
        root,
        EjectOptions {
            force: true,
            wire: None,
        },
    )
    .expect("eject ok");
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
        .args(["inspect", "url"])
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
        .args(["inspect", "events"])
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
        .args(["inspect", "logs"])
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
        .args(["inspect", "summary"])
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
                        "source": "ServerScriptService.Server.Shop:12",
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
