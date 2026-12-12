use std::fs;
use std::path::Path;

use rogrid::check_project;
use rogrid::config::WireEncoding;
use rogrid::diagnostics::codes;
use rogrid::eject::{EjectOptions, eject_project};
use rogrid::ir::EndpointWire;
use rogrid::summary::format_endpoint_summary;
use tempfile::tempdir;

mod common;
use common::write_file;

fn scaffold_rich_project(root: &Path, extra_toml: &str) {
    write_file(
        root,
        "rogrid.toml",
        &format!(
            r#"[project]
name = "CodecTest"
{extra_toml}
"#
        ),
    );

    write_file(
        root,
        "src/shared/Types.luau",
        r#"--!strict

export type Rarity = "common" | "rare" | "epic"

export type SharedPayload = {
	id: number,
	title: string,
	pos: Vector3,
	rarity: Rarity,
	tags: { string },
	scores: { [string]: number },
}

export type MixedUnion = number | string | { x: number } | { string } | BasePart

return {}
"#,
    );

    write_file(
        root,
        "src/server/CodecLab.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local CodecLab = {}

CodecLab.ping = RoGrid.event(function(_player: Player) end)

CodecLab.aim = RoGrid.unreliable(function(_player: Player, dir: Vector3, cf: CoordinateFrame)
	local _ = dir
	local _2 = cf
end)

CodecLab.sendShared = RoGrid.event(function(_player: Player, a: Types.SharedPayload, b: Types.SharedPayload)
	local _ = a
	local _2 = b
end)

CodecLab.allDatatypes = RoGrid.event(function(
	_player: Player,
	b: boolean,
	n: number,
	s: string,
	buf: buffer,
	v2: Vector2,
	v3i: Vector3int16,
	v2i: Vector2int16,
	c3: Color3,
	bc: BrickColor,
	u1: UDim,
	u2: UDim2,
	dt: DateTime,
	fc: Faces,
	ax: Axes,
	r3i: Region3int16,
	kc: Enum.KeyCode,
	mat: Enum.Material,
	icon: Content,
	part: BasePart?,
	optUnion: (Types.Rarity | nil)?,
	optNil: nil?,
	optArr: { number? }
)
	local _ = { b, n, s, buf, v2, v3i, v2i, c3, bc, u1, u2, dt, fc, ax, r3i, kc, mat, icon, part, optUnion, optNil, optArr }
end)

CodecLab.echoShared = RoGrid.request(function(_player: Player, item: Types.SharedPayload): Types.SharedPayload
	return item
end)

CodecLab.zeroArgReq = RoGrid.request(function(_player: Player): boolean
	return true
end)

CodecLab.mixed = RoGrid.request(function(_player: Player, u: Types.MixedUnion, m: { [number]: Vector3 }): Types.MixedUnion
	local _ = m
	return u
end)

return CodecLab
"#,
    );

    write_file(
        root,
        "src/client/Receiver.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Receiver = {}

Receiver.notify = RoGrid.event(function(msg: string, item: Types.SharedPayload)
	local _ = msg
	local _2 = item
end)

Receiver.tick = RoGrid.unreliable(function(pos: Vector3)
	local _ = pos
end)

return Receiver
"#,
    );

    write_file(
        root,
        "src/client/Main.client.luau",
        r#"--!strict
local CodecLab = require("@net/server/CodecLab")
local _ = CodecLab
"#,
    );
}

#[test]
fn standard_wire_emits_no_codecs_and_preserves_validators() {
    let dir = tempdir().unwrap();
    scaffold_rich_project(dir.path(), "[network]\nwire = \"standard\"");

    let check = check_project(dir.path()).expect("standard check failed");
    assert_eq!(check.ir.wire, WireEncoding::Standard);
    assert!(!check.ir.has_any_buffer_endpoint());

    let schema = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();

    assert!(schema.contains("validateArgs = Validators.tuple"));
    assert!(schema.contains("validateReturn = "));
    assert!(!schema.contains("require(\"./Codec\")"));
    assert!(!schema.contains("wire = \"buffer\""));
    assert!(!schema.contains("encodeArgs"));
    assert!(
        full_moon::parse(&schema).is_ok(),
        "standard Schema.luau must parse cleanly"
    );

    // CoordinateFrame should be normalized to CFrame even in standard mode
    assert!(
        !schema.contains("CoordinateFrame"),
        "CoordinateFrame should normalize to CFrame"
    );
    assert!(schema.contains("Validators.datatype(\"CFrame\")"));

    // Proxy should pass endpoint schema from Schema.luau
    let server_proxy = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Net/Server/CodecLab.luau"),
    )
    .unwrap();
    assert!(
        server_proxy
            .contains("local Schema = require(\"@game/ReplicatedStorage/RoGrid/Runtime/Schema\")")
    );
    assert!(server_proxy.contains("_modSchema[\"aim\"]"));
    assert!(
        full_moon::parse(&server_proxy).is_ok(),
        "server net proxy must parse cleanly"
    );
}

#[test]
fn buffer_wire_emits_valid_deduped_codecs_and_updates_revision() {
    let std_dir = tempdir().unwrap();
    scaffold_rich_project(std_dir.path(), "[network]\nwire = \"standard\"");
    let std_check = check_project(std_dir.path()).unwrap();

    let buf_dir = tempdir().unwrap();
    scaffold_rich_project(buf_dir.path(), "[network]\nwire = \"buffer\"");
    let buf_check = check_project(buf_dir.path()).expect("buffer check failed");
    assert_eq!(buf_check.ir.wire, WireEncoding::Buffer);

    // Revision must change when wire mode changes
    assert_ne!(
        std_check.ir.revision, buf_check.ir.revision,
        "schema revision must differ between standard and buffer wire modes"
    );

    let schema_path = buf_dir
        .path()
        .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau");
    let schema = fs::read_to_string(&schema_path).unwrap();

    if let Err(err) = full_moon::parse(&schema) {
        panic!("generated buffer Schema.luau failed to parse:\n{err:?}\n---\n{schema}");
    }

    assert!(schema.contains("--!optimize 2"));
    assert!(schema.contains("local Codec = require(\"./Codec\")"));
    assert!(schema.contains("wire = \"buffer\","));
    assert!(schema.contains("encodeArgs = function"));
    assert!(schema.contains("decodeArgs = function"));
    assert!(schema.contains("encodeReturn = function"));
    assert!(schema.contains("decodeReturn = function"));
    assert!(
        !schema.contains("validateArgs = "),
        "buffer mode should omit redundant validateArgs"
    );
    assert!(
        !schema.contains("validateReturn = "),
        "buffer mode should omit redundant validateReturn"
    );
    assert!(
        !schema.contains("CoordinateFrame"),
        "CoordinateFrame must normalize to CFrame"
    );

    // Codec.luau must be emitted in runtime folder
    let codec_luau = fs::read_to_string(
        buf_dir
            .path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Codec.luau"),
    )
    .unwrap();
    assert!(full_moon::parse(&codec_luau).is_ok());

    // SharedPayload is used 4 times (sendShared a & b, echoShared arg & return, Receiver.notify item),
    // yet its record writer body should be hoisted and deduplicated to a single helper function!
    let shared_record_occurrences =
        schema.matches("if v[\"rarity\"] == nil").count() + schema.matches("v[\"rarity\"]").count();
    assert!(
        shared_record_occurrences > 0 && shared_record_occurrences <= 3,
        "expected SharedPayload record codec to be deduplicated, saw {shared_record_occurrences} references to v[\"rarity\"]"
    );
}

#[test]
fn buffer_wire_rejects_table_map_keys() {
    let dir = tempdir().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"BadMapKey\"\n[network]\nwire = \"buffer\"\n",
    );
    write_file(
        dir.path(),
        "src/server/Bad.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Bad = {}
Bad.send = RoGrid.event(function(_player: Player, tbl: { [{ id: number }]: string })
	local _ = tbl
end)
return Bad
"#,
    );

    let err = match check_project(dir.path()) {
        Ok(_) => panic!("expected error for table-valued map key"),
        Err(e) => e,
    };
    assert!(
        err.iter().any(|d| d.message.contains("table map key")
            && d.message.contains("network.wire = \"buffer\"")),
        "expected diagnostic rejecting table-valued map key, got: {:?}",
        err
    );
}

#[test]
fn eject_supports_buffer_wire_and_standard_override() {
    let dir = tempdir().unwrap();
    scaffold_rich_project(dir.path(), "[network]\nwire = \"buffer\"");

    // 1. Default eject respects rogrid.toml wire = "buffer"
    let res = eject_project(
        dir.path(),
        EjectOptions {
            force: false,
            wire: None,
            place: None,
        },
    )
    .expect("buffer eject failed");
    assert_eq!(res.wire, WireEncoding::Buffer);
    let ejected_schema = fs::read_to_string(
        dir.path()
            .join("ejected/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(ejected_schema.contains("wire = \"buffer\""));
    assert!(
        dir.path()
            .join("ejected/ReplicatedStorage/RoGrid/Runtime/Codec.luau")
            .exists()
    );

    // 2. `--wire standard` overrides rogrid.toml to emit readable standard validators
    let res_std = eject_project(
        dir.path(),
        EjectOptions {
            force: true,
            wire: Some(WireEncoding::Standard),
            place: None,
        },
    )
    .expect("standard override eject failed");
    assert_eq!(res_std.wire, WireEncoding::Standard);
    assert!(!res_std.has_buffer_endpoints);
    let ejected_std_schema = fs::read_to_string(
        dir.path()
            .join("ejected/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(!ejected_std_schema.contains("wire = \"buffer\""));
    assert!(ejected_std_schema.contains("validateArgs = Validators.tuple"));
}

#[test]
fn auto_wire_is_default_and_picks_optimal_mode_per_endpoint() {
    let dir = tempdir().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"AutoWire\"\n",
    );
    write_file(
        dir.path(),
        "src/shared/Types.luau",
        r#"--!strict
export type Loadout = { id: number, name: string }
return {}
"#,
    );
    write_file(
        dir.path(),
        "src/server/Game.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")
local Game = {}

-- Simple endpoints -> stay standard
Game.ping = RoGrid.event(function(_p: Player) end)
Game.setReady = RoGrid.event(function(_p: Player, ready: boolean) local _ = ready end)
Game.aim = RoGrid.unreliable(function(_p: Player, dir: Vector3) local _ = dir end)
Game.pair = RoGrid.event(function(_p: Player, id: number, tag: string) local _ = id; local _2 = tag end)
-- Unsupported table map key -> auto falls back gracefully to standard without failing
Game.tableMap = RoGrid.event(function(_p: Player, m: { [{ id: number }]: string }) local _ = m end)

-- Compound / compactable / request / 3+ arg endpoints -> automatically use buffer
Game.getLoadout = RoGrid.request(function(_p: Player, slot: number): Types.Loadout
	return { id = slot, name = "Kit" }
end)
Game.uploadBadge = RoGrid.event(function(_p: Player, icon: Content, payload: buffer, key: Enum.KeyCode)
	local _ = { icon, payload, key }
end)
Game.moveTick = RoGrid.unreliable(function(_p: Player, seq: number, pos: Vector3, dir: Vector3)
	local _ = { seq, pos, dir }
end)
Game.moveCf = RoGrid.unreliable(function(_p: Player, cf: CFrame) local _ = cf end)

return Game
"#,
    );
    write_file(
        dir.path(),
        "src/client/Ui.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Ui = {}
Ui.show = RoGrid.event(function(msg: string) local _ = msg end)
Ui.toast = RoGrid.unreliable(function(title: string, priority: "low" | "high")
	local _ = title
	local _2 = priority
end)
return Ui
"#,
    );

    let check = check_project(dir.path()).expect("auto check failed");
    assert_eq!(check.ir.wire, WireEncoding::Auto);
    assert!(check.ir.has_any_buffer_endpoint());

    let wire_of = |mod_name: &str, ep_name: &str| -> EndpointWire {
        check
            .ir
            .modules
            .iter()
            .find(|m| m.module_path == mod_name)
            .and_then(|m| m.endpoints.iter().find(|e| e.name == ep_name))
            .map(|e| e.wire)
            .unwrap_or_else(|| panic!("missing endpoint {mod_name}.{ep_name}"))
    };

    assert_eq!(wire_of("Game", "ping"), EndpointWire::Standard);
    assert_eq!(wire_of("Game", "setReady"), EndpointWire::Standard);
    assert_eq!(wire_of("Game", "aim"), EndpointWire::Standard);
    assert_eq!(wire_of("Game", "pair"), EndpointWire::Standard);
    assert_eq!(wire_of("Game", "tableMap"), EndpointWire::Standard);
    assert_eq!(wire_of("Ui", "show"), EndpointWire::Standard);

    assert_eq!(wire_of("Game", "getLoadout"), EndpointWire::Buffer);
    assert_eq!(wire_of("Game", "uploadBadge"), EndpointWire::Buffer);
    assert_eq!(wire_of("Game", "moveTick"), EndpointWire::Buffer);
    assert_eq!(wire_of("Game", "moveCf"), EndpointWire::Buffer);
    assert_eq!(wire_of("Ui", "toast"), EndpointWire::Buffer);

    let schema = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(full_moon::parse(&schema).is_ok());
    assert!(schema.contains("local Codec = require(\"./Codec\")"));
    assert!(schema.contains("validateArgs = Validators.tuple"));
    assert!(schema.contains("wire = \"buffer\","));

    let summary = format_endpoint_summary(&check.ir);
    assert!(summary.contains("WIRE"));
    assert!(summary.contains("standard"));
    assert!(summary.contains("buffer"));
}

#[test]
fn per_endpoint_wire_override_on_server_and_client_and_validation() {
    let dir = tempdir().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"PerEpWire\"\n",
    );
    write_file(
        dir.path(),
        "src/server/Api.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local function isAlive(_p: Player): boolean return true end
local Api = {}

-- Force simple event to buffer
Api.setReady = RoGrid.event(function(_p: Player, ready: boolean)
	local _ = ready
end, { wire = "buffer" })

-- Force request to standard alongside server checks
Api.getFlag = RoGrid.request(function(_p: Player, id: number): boolean
	local _ = id
	return true
end, { wire = "standard", checks = { isAlive } })

return Api
"#,
    );
    write_file(
        dir.path(),
        "src/client/Notice.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Notice = {}
-- Client endpoint supports `{ wire = "buffer" }` without server checks
Notice.show = RoGrid.event(function(msg: string)
	local _ = msg
end, { wire = "buffer" })
return Notice
"#,
    );

    let check = check_project(dir.path()).expect("per-endpoint override check failed");
    let find_wire = |mod_name: &str, ep_name: &str| {
        check
            .ir
            .modules
            .iter()
            .find(|m| m.module_path == mod_name)
            .unwrap()
            .endpoints
            .iter()
            .find(|e| e.name == ep_name)
            .unwrap()
            .wire
    };
    assert_eq!(find_wire("Api", "setReady"), EndpointWire::Buffer);
    assert_eq!(find_wire("Api", "getFlag"), EndpointWire::Standard);
    assert_eq!(find_wire("Notice", "show"), EndpointWire::Buffer);

    // `rogrid eject --wire standard` overrides even per-endpoint `{ wire = "buffer" }`!
    let ejected = eject_project(
        dir.path(),
        EjectOptions {
            force: true,
            wire: Some(WireEncoding::Standard),
            place: None,
        },
    )
    .expect("eject --wire standard failed");
    assert!(!ejected.has_buffer_endpoints);
    let ejected_schema = fs::read_to_string(
        dir.path()
            .join("ejected/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(!ejected_schema.contains("wire = \"buffer\""));

    // Invalid wire value rejected
    let bad_dir = tempdir().unwrap();
    write_file(
        bad_dir.path(),
        "rogrid.toml",
        "[project]\nname = \"BadWireOpt\"\n",
    );
    write_file(
        bad_dir.path(),
        "src/server/Api.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Api = {}
Api.ping = RoGrid.event(function(_p: Player) end, { wire = "auto" })
return Api
"#,
    );
    let errs = match check_project(bad_dir.path()) {
        Ok(_) => panic!("expected invalid wire option error"),
        Err(e) => e,
    };
    assert!(errs.iter().any(|d| d.code == codes::API_INVALID_OPTIONS));

    // Explicit `{ wire = "buffer" }` on table-key map is rejected cleanly
    let bad_map_dir = tempdir().unwrap();
    write_file(
        bad_map_dir.path(),
        "rogrid.toml",
        "[project]\nname = \"BadMapOpt\"\n",
    );
    write_file(
        bad_map_dir.path(),
        "src/server/Api.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Api = {}
Api.send = RoGrid.event(function(_p: Player, m: { [{ id: number }]: string }) local _ = m end, { wire = "buffer" })
return Api
"#,
    );
    let map_errs = match check_project(bad_map_dir.path()) {
        Ok(_) => panic!("expected table map key error when forced to buffer"),
        Err(e) => e,
    };
    assert!(
        map_errs
            .iter()
            .any(|d| d.code == codes::TYPE_UNSUPPORTED && d.message.contains("table map key"))
    );
}

#[test]
fn configurable_max_packet_bytes_max_refs_and_world_config() {
    // 1. Custom `[network] max_packet_bytes` emits custom limit, raises MAX_REFS to 2048, and updates revision
    let default_dir = tempdir().unwrap();
    scaffold_rich_project(default_dir.path(), "[network]\nwire = \"buffer\"");
    let default_check = check_project(default_dir.path()).unwrap();

    let custom_dir = tempdir().unwrap();
    scaffold_rich_project(
        custom_dir.path(),
        "[network]\nwire = \"buffer\"\nmax_packet_bytes = 262144\n[world]\nmax_nodes = 100000\nservices = [\"Workspace\", \"Lighting\"]\n",
    );
    let custom_check = check_project(custom_dir.path()).expect("custom config check failed");
    assert_eq!(custom_check.ir.max_packet_bytes, 262_144);
    assert_eq!(custom_check.config.world.max_nodes, 100_000);
    assert_eq!(
        custom_check.config.world.services.as_deref(),
        Some(&["Workspace".to_string(), "Lighting".to_string()][..])
    );
    assert_ne!(
        default_check.ir.revision, custom_check.ir.revision,
        "changing max_packet_bytes must change schema revision"
    );

    let schema = fs::read_to_string(
        custom_dir
            .path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(full_moon::parse(&schema).is_ok());
    assert!(schema.contains("262144"));
    assert!(schema.contains("maxBytes = 262144,"));
    assert!(schema.contains("rc > 2048"));
    assert!(!schema.contains("rc > 256"));

    // 2. Out-of-range `network.max_packet_bytes` rejected
    let bad_net = tempdir().unwrap();
    write_file(
        bad_net.path(),
        "rogrid.toml",
        "[project]\nname = \"BadNet\"\n[network]\nmax_packet_bytes = 512\n",
    );
    let net_err = match check_project(bad_net.path()) {
        Ok(_) => panic!("expected error for too-small max_packet_bytes"),
        Err(e) => e,
    };
    assert!(net_err.iter().any(|d| d.code == codes::CONFIG_INVALID));

    // 3. Out-of-range `world.max_nodes` and empty `world.services` entry rejected
    let bad_world = tempdir().unwrap();
    write_file(
        bad_world.path(),
        "rogrid.toml",
        "[project]\nname = \"BadWorld\"\n[world]\nmax_nodes = 10\n",
    );
    let world_err = match check_project(bad_world.path()) {
        Ok(_) => panic!("expected error for too-small world.max_nodes"),
        Err(e) => e,
    };
    assert!(world_err.iter().any(|d| d.code == codes::CONFIG_INVALID));

    let bad_svc = tempdir().unwrap();
    write_file(
        bad_svc.path(),
        "rogrid.toml",
        "[project]\nname = \"BadSvc\"\n[world]\nservices = [\"Workspace\", \"   \"]\n",
    );
    let svc_err = match check_project(bad_svc.path()) {
        Ok(_) => panic!("expected error for empty world.services entry"),
        Err(e) => e,
    };
    assert!(svc_err.iter().any(|d| d.code == codes::CONFIG_INVALID));

    // 4. `parse_live_world_with_limit` honors configured `max_nodes`
    let payload = rogrid::companion::LiveWorldPayload {
        place: None,
        place_id: None,
        services: vec![rogrid::companion::LiveWorldNode {
            name: "Workspace".to_string(),
            class_name: "Workspace".to_string(),
            children: (0..120)
                .map(|i| rogrid::companion::LiveWorldNode {
                    name: format!("Part{i}"),
                    class_name: "Part".to_string(),
                    children: vec![],
                })
                .collect(),
        }],
        tags: vec![],
    };
    assert!(rogrid::companion::parse_live_world_with_limit(payload.clone(), 100).is_err());
    assert!(rogrid::companion::parse_live_world_with_limit(payload, 200).is_ok());
}

#[test]
fn compact_numeric_types_and_bitpacking_compile_validate_and_update_revision() {
    let dir = tempdir().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"CompactWire\"\n",
    );
    write_file(
        dir.path(),
        "src/shared/Types.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

export type Entity = {
	id: RoGrid.u16,
	pos: Vector3,
	hp: RoGrid.f32,
	alive: boolean,
	shielded: boolean,
	label: string?,
}

return {}
"#,
    );
    write_file(
        dir.path(),
        "src/server/Net.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Net = {}

Net.moveTick = RoGrid.unreliable(function(
	_p: Player,
	seq: RoGrid.u32,
	pos: Vector3,
	jump: boolean,
	sprint: boolean
)
	local _ = { seq, pos, jump, sprint }
end)

Net.compactAll = RoGrid.event(function(
	_p: Player,
	a: RoGrid.u8,
	b: RoGrid.u16,
	c: RoGrid.u32,
	d: RoGrid.i8,
	e: RoGrid.i16,
	f: RoGrid.i32,
	g: RoGrid.f32
)
	local _ = { a, b, c, d, e, f, g }
end)

Net.sync = RoGrid.unreliable(function(_p: Player, list: { Types.Entity })
	local _ = list
end)

Net.stdCompact = RoGrid.event(function(_p: Player, level: RoGrid.u8)
	local _ = level
end, { wire = "standard" })

return Net
"#,
    );

    let res = check_project(dir.path()).expect("compact types check failed");
    let net_mod = res
        .ir
        .modules
        .iter()
        .find(|m| m.module_path == "Net")
        .unwrap();
    let wire_of = |name: &str| {
        net_mod
            .endpoints
            .iter()
            .find(|e| e.name == name)
            .unwrap()
            .wire
    };
    assert_eq!(wire_of("moveTick"), EndpointWire::Buffer);
    assert_eq!(wire_of("compactAll"), EndpointWire::Buffer);
    assert_eq!(wire_of("sync"), EndpointWire::Buffer);
    assert_eq!(wire_of("stdCompact"), EndpointWire::Standard);

    // 1. `@rogrid` stub exports all 7 compact numeric aliases + validators
    let rogrid_stub =
        fs::read_to_string(dir.path().join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    for ty_name in ["u8", "u16", "u32", "i8", "i16", "i32", "f32"] {
        assert!(rogrid_stub.contains(&format!("export type {ty_name} = number")));
        assert!(rogrid_stub.contains(&format!("{ty_name}: Validator")));
    }

    // 2. `@net/server/Net` stub preserves `RoGrid.u32` and imports `@rogrid`
    let net_stub =
        fs::read_to_string(dir.path().join(".rogrid/stubs/net/server/Net.luau")).unwrap();
    assert!(net_stub.contains("local RoGrid = require(\"@rogrid\")"));
    assert!(net_stub.contains("seq: RoGrid.u32"));
    assert!(net_stub.contains("level: RoGrid.u8"));

    // 3. Schema emits range validators in standard mode and bitpacking/compact ops in buffer mode
    let schema = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(schema.contains("Validators.u8"));
    assert!(schema.contains("_wU32"));
    assert!(schema.contains("_wI16"));
    assert!(schema.contains("_wF32"));
    assert!(schema.contains("_band(_bm0"));

    // 4. Changing `RoGrid.u8` -> `number` changes Schema.revision
    let rev_before = res.ir.revision.clone();
    write_file(
        dir.path(),
        "src/server/Net.luau",
        &fs::read_to_string(dir.path().join("src/server/Net.luau"))
            .unwrap()
            .replace("level: RoGrid.u8", "level: number"),
    );
    let res2 = check_project(dir.path()).expect("second check failed");
    assert_ne!(rev_before, res2.ir.revision);

    // 5. Unknown `RoGrid.u64` produces clean `type/unresolved` error
    let bad = tempdir().unwrap();
    write_file(
        bad.path(),
        "rogrid.toml",
        "[project]\nname = \"BadCompact\"\n",
    );
    write_file(
        bad.path(),
        "src/server/Net.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Net = {}
Net.bad = RoGrid.event(function(_p: Player, x: RoGrid.u64) local _ = x end)
return Net
"#,
    );
    let errs = match check_project(bad.path()) {
        Ok(_) => panic!("expected error for unknown RoGrid.u64"),
        Err(e) => e,
    };
    assert!(errs.iter().any(|d| d.code == codes::TYPE_UNRESOLVED));
}

#[test]
fn adaptive_reliable_batching_config_options_flush_and_revision() {
    let dir = tempdir().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"BatchTest\"\n",
    );
    write_file(
        dir.path(),
        "src/server/Combat.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

local Combat = {}

Combat.setReady = RoGrid.event(function(_player: Player, ready: boolean)
	local _ = ready
end)

Combat.hit = RoGrid.event(function(_player: Player, targetId: RoGrid.u16, dmg: RoGrid.u16, crit: boolean)
	local _ = targetId + dmg
	local _c = crit
end)

Combat.aim = RoGrid.unreliable(function(_player: Player, dir: Vector3)
	local _ = dir
end)

Combat.getScore = RoGrid.request(function(_player: Player, id: RoGrid.u16): RoGrid.u32
	RoGrid.flush()
	return id * 10
end)

Combat.kickNotice = RoGrid.event(function(_player: Player, reason: string)
	local _ = reason
	RoGrid.flush()
end, { batch = false })

return Combat
"#,
    );
    write_file(
        dir.path(),
        "src/client/Hud.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

local Hud = {}

Hud.toast = RoGrid.event(function(msg: string)
	local _ = msg
end)

Hud.immediateKick = RoGrid.event(function(msg: string)
	local _ = msg
end, { batch = false })

return Hud
"#,
    );

    // 1. Default `batch = "auto"` enables reliable batching on reliable endpoints only
    let res = check_project(dir.path()).expect("batch auto check failed");
    assert!(res.ir.uses_reliable_batch());
    let combat = res
        .ir
        .modules
        .iter()
        .find(|m| m.module_path == "Combat")
        .unwrap();
    let batched_of = |name: &str| {
        combat
            .endpoints
            .iter()
            .find(|e| e.name == name)
            .unwrap()
            .batched
    };
    assert!(batched_of("setReady"));
    assert!(batched_of("hit"));
    assert!(batched_of("getScore"));
    assert!(!batched_of("aim"), "unreliable must never be batched");
    assert!(
        !batched_of("kickNotice"),
        "batch = false must disable batching"
    );

    let schema = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(schema.contains("reliableBatch = true"));
    assert!(schema.contains("batchId = 1"));
    assert!(schema.contains("replyBatchId ="));
    assert!(schema.contains("writeArgs ="));
    assert!(schema.contains("readArgs ="));
    assert!(schema.contains("writeReturn ="));
    assert!(schema.contains("readReturn ="));
    assert!(schema.contains("batch = false"));

    let stub = fs::read_to_string(dir.path().join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    assert!(stub.contains("batch: boolean?"));
    assert!(stub.contains("flush: () -> ()"));

    let rev_auto = res.ir.revision.clone();

    // 2. `[network] batch = "off"` disables reliableBatch and changes schema revision
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"BatchTest\"\n[network]\nbatch = \"off\"\n",
    );
    let res_off = check_project(dir.path()).expect("batch off check failed");
    assert!(!res_off.ir.uses_reliable_batch());
    assert_ne!(rev_auto, res_off.ir.revision);
    let schema_off = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(!schema_off.contains("reliableBatch = true"));
    assert!(!schema_off.contains("batchId ="));

    // 3. Custom `max_batch_messages` emits into Schema and changes revision
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"BatchTest\"\n[network]\nmax_batch_messages = 512\n",
    );
    let res_cap = check_project(dir.path()).expect("custom max_batch_messages failed");
    assert_ne!(rev_auto, res_cap.ir.revision);
    let schema_cap = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(schema_cap.contains("maxBatchMessages = 512"));

    // 4. Invalid `max_batch_messages` (< 16) fails config validation cleanly
    write_file(
        dir.path(),
        "rogrid.toml",
        "[project]\nname = \"BatchTest\"\n[network]\nmax_batch_messages = 4\n",
    );
    let cfg_errs = match check_project(dir.path()) {
        Ok(_) => panic!("expected invalid max_batch_messages error"),
        Err(e) => e,
    };
    assert!(cfg_errs.iter().any(|d| d.code == codes::CONFIG_INVALID));

    // 5. `{ batch = false }` on `RoGrid.unreliable` is rejected with a clear diagnostic
    let bad_unrel = tempdir().unwrap();
    write_file(
        bad_unrel.path(),
        "rogrid.toml",
        "[project]\nname = \"BadBatch\"\n",
    );
    write_file(
        bad_unrel.path(),
        "src/server/Net.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Net = {}
Net.aim = RoGrid.unreliable(function(_p: Player, v: Vector3) local _ = v end, { batch = false })
return Net
"#,
    );
    let unrel_errs = match check_project(bad_unrel.path()) {
        Ok(_) => panic!("expected error for batch option on unreliable"),
        Err(e) => e,
    };
    assert!(
        unrel_errs
            .iter()
            .any(|d| d.code == codes::API_INVALID_OPTIONS)
    );
}
