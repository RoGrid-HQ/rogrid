use std::fs;

use full_moon::LuaVersion;
use rogrid::check_project;
use rogrid::diagnostics::codes;
use rogrid::summary::format_endpoint_summary;
use serde_json::Value;
use tempfile::TempDir;

mod common;
use common::{expect_error_code, write_file};

#[test]
fn compiles_global_and_player_state_emits_readonly_stubs_proxies_schema_and_boot() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    write_file(
        root,
        "rogrid.toml",
        r#"
[project]
name = "state-game"
"#,
    );

    write_file(
        root,
        "src/shared/Types.luau",
        r#"--!strict
export type Loadout = {
	read id: number,
	read name: string,
}

export type MatchState = {
	phase: "lobby" | "playing",
	timeLeft: number,
	mapName: string,
	-- Nested `read` value type is allowed (replace item rather than mutating in place)
	featuredLoadouts: { Loadout },
}

export type PlayerData = {
	loaded: boolean,
	coins: number,
	inventory: { string },
	scoresByKey: { [string]: number },
}

return {}
"#,
    );

    write_file(
        root,
        "src/server/Match.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Match = {}

Match.state = RoGrid.state({
	phase = "lobby",
	timeLeft = 30,
	mapName = "Arena",
	featuredLoadouts = {},
} :: Types.MatchState)

return Match
"#,
    );

    write_file(
        root,
        "src/server/Profile.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Profile = {}

Profile.data = RoGrid.playerState({
	loaded = false,
	coins = 0,
	inventory = {},
	scoresByKey = {},
} :: Types.PlayerData)

return Profile
"#,
    );

    write_file(
        root,
        "src/client/main.luau",
        r#"--!strict
local Match = require("@net/server/Match")
local Profile = require("@net/server/Profile")

local current = Match.state.get()
local conn = Profile.data.watch(function(data, previous)
	local _ = data
	local _ = previous
end)
conn:Disconnect()
local _ = current
"#,
    );

    let res = check_project(root).expect("state-only server modules should compile cleanly");
    assert_eq!(res.ir.total_states(), 2);

    // 1. `@rogrid` stub includes StateHandle, PlayerStateHandle, StateConnection, Client*Proxy, state, playerState
    let rogrid_stub = fs::read_to_string(root.join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    assert!(rogrid_stub.contains("export type StateHandle<T>"));
    assert!(rogrid_stub.contains("export type PlayerStateHandle<T>"));
    assert!(rogrid_stub.contains("export type ClientStateProxy<T>"));
    assert!(rogrid_stub.contains("export type ClientManagedStateProxy<T>"));
    assert!(rogrid_stub.contains("export type ClientMapProxy<K, T>"));
    assert!(rogrid_stub.contains("state: <T>(initial: T) -> StateHandle<T>"));
    assert!(rogrid_stub.contains("playerState: <T>(initial: T) -> PlayerStateHandle<T>"));
    let parsed_rogrid = full_moon::parse_fallible(&rogrid_stub, LuaVersion::luau());
    assert!(
        parsed_rogrid.errors().is_empty(),
        "rogrid stub must parse cleanly: {:?}",
        parsed_rogrid.errors()
    );
    // Generated stubs must not emit Luau `read ` property modifiers (old luau-lsp solver compatibility).
    assert!(
        !rogrid_stub.contains("\tread ") && !rogrid_stub.contains("{ read "),
        "rogrid stub must not emit `read ` property modifiers:\n{rogrid_stub}"
    );

    // 2. `@net/server/Match` and `@net/server/Profile` stubs use named `@rogrid` proxy types cleanly without `read ` modifiers
    let match_stub = fs::read_to_string(root.join(".rogrid/stubs/net/server/Match.luau")).unwrap();
    assert!(match_stub.contains("local __RoGrid = require(\"@rogrid\")"));
    assert!(match_stub.contains("export type StateConnection = __RoGrid.StateConnection"));
    assert!(match_stub.contains("export type ReadOnly_state ="));
    assert!(match_stub.contains("phase:"));
    assert!(match_stub.contains("timeLeft: number"));
    assert!(match_stub.contains("state: __RoGrid.ClientStateProxy<ReadOnly_state>,"));
    assert!(!match_stub.contains("read "));
    assert!(!match_stub.contains("set:"));
    assert!(!match_stub.contains("update:"));
    let parsed_match_stub = full_moon::parse_fallible(&match_stub, LuaVersion::luau());
    assert!(
        parsed_match_stub.errors().is_empty(),
        "Match stub must parse cleanly:\n{match_stub}\nerrors: {:?}",
        parsed_match_stub.errors()
    );

    let profile_stub =
        fs::read_to_string(root.join(".rogrid/stubs/net/server/Profile.luau")).unwrap();
    assert!(profile_stub.contains("local __RoGrid = require(\"@rogrid\")"));
    assert!(profile_stub.contains("data: __RoGrid.ClientStateProxy<ReadOnly_data>,"));
    assert!(!profile_stub.contains("read "));
    assert!(!profile_stub.contains("player: Player"));
    let parsed_profile_stub = full_moon::parse_fallible(&profile_stub, LuaVersion::luau());
    assert!(
        parsed_profile_stub.errors().is_empty(),
        "Profile stub must parse cleanly:\n{profile_stub}\nerrors: {:?}",
        parsed_profile_stub.errors()
    );

    // 3. Runtime proxies call createGlobalStateProxy / createPlayerStateProxy
    let match_proxy =
        fs::read_to_string(root.join(".rogrid/out/ReplicatedStorage/RoGrid/Net/Server/Match.luau"))
            .unwrap();
    assert!(match_proxy.contains("createGlobalStateProxy(\"Match\", \"state\")"));

    let profile_proxy = fs::read_to_string(
        root.join(".rogrid/out/ReplicatedStorage/RoGrid/Net/Server/Profile.luau"),
    )
    .unwrap();
    assert!(profile_proxy.contains("createPlayerStateProxy(\"Profile\", \"data\")"));

    // 4. Schema.luau includes `state` and `playerState` validators and binary state codecs by default (`wire = "auto"`)
    let schema =
        fs::read_to_string(root.join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"))
            .unwrap();
    assert!(full_moon::parse(&schema).is_ok());
    assert!(schema.contains("stateWire = \"buffer\","));
    assert!(schema.contains("globalStateCount = 1,"));
    assert!(schema.contains("\tstate = {"));
    assert!(schema.contains("\tplayerState = {"));
    assert!(schema.contains("[\"Match\"]"));
    assert!(schema.contains("[\"Profile\"]"));
    assert!(schema.contains("validateValue = Validators.record("));
    assert!(schema.contains("writeValue = "));
    assert!(schema.contains("readValue = "));
    assert!(schema.contains("writeDelta = "));
    assert!(schema.contains("applyDelta = "));

    // 4b. Explicit `[network] wire = "standard"` omits binary state codecs and changes revision
    let std_dir = TempDir::new().unwrap();
    write_file(
        std_dir.path(),
        "rogrid.toml",
        "[project]\nname = \"state-game\"\n[network]\nwire = \"standard\"\n",
    );
    write_file(
        std_dir.path(),
        "src/shared/Types.luau",
        &fs::read_to_string(root.join("src/shared/Types.luau")).unwrap(),
    );
    write_file(
        std_dir.path(),
        "src/server/Match.luau",
        &fs::read_to_string(root.join("src/server/Match.luau")).unwrap(),
    );
    write_file(
        std_dir.path(),
        "src/server/Profile.luau",
        &fs::read_to_string(root.join("src/server/Profile.luau")).unwrap(),
    );
    let std_res = check_project(std_dir.path()).expect("standard state project should compile");
    assert_ne!(
        res.ir.revision, std_res.ir.revision,
        "switching state wire mode between auto/buffer and standard must change Schema.revision"
    );
    let std_schema = fs::read_to_string(
        std_dir
            .path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(full_moon::parse(&std_schema).is_ok());
    assert!(!std_schema.contains("stateWire = \"buffer\""));
    assert!(!std_schema.contains("writeDelta = "));
    assert!(std_schema.contains("validateValue = Validators.record("));

    // 5. RoGridBoot.server.luau registers both state-only modules before markServerReady()
    let server_boot = fs::read_to_string(
        root.join(".rogrid/out/ServerScriptService/RoGrid/RoGridBoot.server.luau"),
    )
    .unwrap();
    let match_pos = server_boot
        .find("registerServerModule(\"Match\"")
        .expect("Match registered");
    let profile_pos = server_boot
        .find("registerServerModule(\"Profile\"")
        .expect("Profile registered");
    let ready_pos = server_boot
        .find("markServerReady()")
        .expect("markServerReady");
    assert!(match_pos < ready_pos && profile_pos < ready_pos);

    // 6. Sourcemap includes Net.Server.Match and Net.Server.Profile
    let sm: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".rogrid/sourcemap.json")).unwrap())
            .unwrap();
    let sm_str = sm.to_string();
    assert!(sm_str.contains(".rogrid/stubs/net/server/Match.luau"));
    assert!(sm_str.contains(".rogrid/stubs/net/server/Profile.luau"));

    // 7. Summary output displays Replicated State table
    let summary = format_endpoint_summary(&res.ir);
    assert!(summary.contains("Replicated State (2)"));
    assert!(summary.contains("Match.state"));
    assert!(summary.contains("Profile.data"));

    // 8. Changing a state schema changes the revision hash
    let rev1 = res.ir.revision.clone();
    write_file(
        root,
        "src/shared/Types.luau",
        r#"--!strict
export type Loadout = {
	read id: number,
	read name: string,
}

export type MatchState = {
	phase: "lobby" | "playing" | "ended",
	timeLeft: number,
	mapName: string,
	featuredLoadouts: { Loadout },
}

export type PlayerData = {
	loaded: boolean,
	coins: number,
	inventory: { string },
	scoresByKey: { [string]: number },
}

return {}
"#,
    );
    let rev2 = check_project(root).unwrap().ir.revision;
    assert_ne!(rev1, rev2, "state schema changes must bump revision hash");
}

#[test]
fn rejects_top_level_read_fields_on_state() {
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        dir.path(),
        "src/server/Match.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
type BadState = {
	read timeLeft: number,
}
local Match = {}
Match.state = RoGrid.state({ timeLeft = 10 } :: BadState)
return Match
"#,
    );

    let diags = check_project(dir.path())
        .err()
        .expect("should fail state/invalid-type");
    let d = expect_error_code(&diags, codes::STATE_INVALID_TYPE);
    assert!(d.message.contains("timeLeft") && d.message.contains("read"));
    assert!(
        d.help
            .as_deref()
            .is_some_and(|h| h.contains("remove `read`"))
    );
}

#[test]
fn rejects_non_string_map_keys_in_state_with_userid_help() {
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        dir.path(),
        "src/server/Scores.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
type ScoreState = {
	points: { [Player]: number },
}
local Scores = {}
Scores.state = RoGrid.state({ points = {} } :: ScoreState)
return Scores
"#,
    );

    let diags = check_project(dir.path())
        .err()
        .expect("should fail state/invalid-type");
    let d = expect_error_code(&diags, codes::STATE_INVALID_TYPE);
    assert!(d.message.contains("Player") && d.message.contains("not replicable"));
    assert!(
        d.help
            .as_deref()
            .is_some_and(|h| h.contains("tostring(player.UserId)"))
    );
}

#[test]
fn rejects_state_in_client_shared_inside_function_or_missing_annotations() {
    // 1. State declared in client -> api/disallowed-realm
    let d1 = TempDir::new().unwrap();
    write_file(d1.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d1.path(),
        "src/client/Bad.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Bad = {}
Bad.state = RoGrid.state({ x = 1 })
return Bad
"#,
    );
    expect_error_code(
        &check_project(d1.path()).err().unwrap(),
        codes::API_DISALLOWED_REALM,
    );

    // 2. State declared in shared -> api/disallowed-realm
    let d2 = TempDir::new().unwrap();
    write_file(d2.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d2.path(),
        "src/shared/Bad.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Bad = {}
Bad.data = RoGrid.playerState({ x = 1 })
return Bad
"#,
    );
    expect_error_code(
        &check_project(d2.path()).err().unwrap(),
        codes::API_DISALLOWED_REALM,
    );

    // 3. RoGrid.state declared inside a function -> api/malformed-call suggesting RoGrid.playerState
    let d3 = TempDir::new().unwrap();
    write_file(d3.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d3.path(),
        "src/server/Dynamic.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Dynamic = {}
function Dynamic.setup()
	local _s = RoGrid.state({ x = 1 })
end
return Dynamic
"#,
    );
    let err3 = check_project(d3.path()).err().unwrap();
    let diag3 = expect_error_code(&err3, codes::API_MALFORMED_CALL);
    assert!(
        diag3
            .help
            .as_deref()
            .is_some_and(|h| h.contains("RoGrid.playerState")),
        "expected playerState suggestion, got: {:?}",
        diag3.help
    );

    // 4. Passing a factory function to RoGrid.state -> api/malformed-call
    let d4 = TempDir::new().unwrap();
    write_file(d4.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d4.path(),
        "src/server/FactoryState.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local FactoryState = {}
FactoryState.state = RoGrid.state(function()
	return { x = 1 }
end)
return FactoryState
"#,
    );
    expect_error_code(
        &check_project(d4.path()).err().unwrap(),
        codes::API_MALFORMED_CALL,
    );

    // 5. Passing a factory function to RoGrid.playerState -> api/malformed-call
    let d5 = TempDir::new().unwrap();
    write_file(d5.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d5.path(),
        "src/server/FactoryPlayer.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local FactoryPlayer = {}
FactoryPlayer.data = RoGrid.playerState(function(_p: Player)
	return { coins = 0 }
end)
return FactoryPlayer
"#,
    );
    expect_error_code(
        &check_project(d5.path()).err().unwrap(),
        codes::API_MALFORMED_CALL,
    );
}

#[test]
fn compiles_public_and_private_maps_with_zero_type_inference_and_casts() {
    let dir = TempDir::new().unwrap();
    write_file(
        dir.path(),
        "rogrid.toml",
        r#"
[project]
name = "maps-test"
"#,
    );

    write_file(
        dir.path(),
        "src/server/Combat.luau",
        r#"local RoGrid = require("@rogrid")

local Combat = {}

Combat.stats = RoGrid.publicMap("Player", {
	kills = 0,
	alive = true,
	team = "Lobby" :: "Lobby" | "Red" | "Blue",
	target = nil :: Player?,
	items = {} :: { string },
})

Combat.teams = RoGrid.publicMap("string", {
	score = 0,
	spawn = Vector3.new(0, 5, 0),
	material = Enum.Material.Plastic,
})

Combat.secrets = RoGrid.privateMap("number", {
	code = "",
	ready = false,
})

-- Zero-type RoGrid.state & RoGrid.playerState with plain starting values
Combat.round = RoGrid.state({ phase = "lobby", timeLeft = 30 })

Combat.bag = RoGrid.playerState({ coins = 0 })

return Combat
"#,
    );

    write_file(
        dir.path(),
        "src/client/main.luau",
        r#"local Combat = require("@net/server/Combat")
local _ = Combat.stats.all()
"#,
    );

    let res = check_project(dir.path()).expect("map state project must compile cleanly");
    assert_eq!(res.ir.total_states(), 5);

    // 1. Editor @rogrid stub exposes all 4 map handles + overloaded constructors
    let rogrid_stub =
        fs::read_to_string(dir.path().join(".rogrid/stubs/rogrid/init.luau")).unwrap();
    assert!(rogrid_stub.contains("export type PublicPlayerMapHandle<T>"));
    assert!(rogrid_stub.contains("export type PublicKeyedMapHandle<K, T>"));
    assert!(rogrid_stub.contains("export type PrivatePlayerMapHandle<T>"));
    assert!(rogrid_stub.contains("export type PrivateKeyedMapHandle<K, T>"));
    assert!(rogrid_stub.contains("publicMap:"));
    assert!(rogrid_stub.contains("privateMap:"));

    // 2. Client @net/server/Combat stub uses named ClientMapProxy / ClientStateProxy types
    let net_stub =
        fs::read_to_string(dir.path().join(".rogrid/stubs/net/server/Combat.luau")).unwrap();
    assert!(net_stub.contains("local __RoGrid = require(\"@rogrid\")"));
    assert!(net_stub.contains("export type StateConnection = __RoGrid.StateConnection"));
    assert!(net_stub.contains("export type ReadOnly_stats ="));
    assert!(net_stub.contains("stats: __RoGrid.ClientMapProxy<Player, ReadOnly_stats>,"));
    assert!(net_stub.contains("teams: __RoGrid.ClientMapProxy<string, ReadOnly_teams>,"));
    assert!(net_stub.contains("secrets: __RoGrid.ClientMapProxy<number, ReadOnly_secrets>,"));
    assert!(net_stub.contains("round: __RoGrid.ClientStateProxy<ReadOnly_round>,"));
    assert!(net_stub.contains("bag: __RoGrid.ClientStateProxy<ReadOnly_bag>,"));
    assert!(!net_stub.contains("read "));

    // 3. Runtime client proxy uses createPublicMapProxy / createPrivateMapProxy
    let net_proxy = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Net/Server/Combat.luau"),
    )
    .unwrap();
    assert!(net_proxy.contains(r#"createPublicMapProxy("Combat", "stats", "Player")"#));
    assert!(net_proxy.contains(r#"createPublicMapProxy("Combat", "teams", "string")"#));
    assert!(net_proxy.contains(r#"createPrivateMapProxy("Combat", "secrets", "number")"#));

    // 4. Schema.luau emits publicMap & privateMap with binary state codecs and exact globalStateCount
    let schema = fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(schema.contains("stateWire = \"buffer\","));
    // 3 global-scope states: round (Global), stats (PublicMap), teams (PublicMap)
    assert!(schema.contains("globalStateCount = 3,"));
    assert!(schema.contains("publicMap = {"));
    assert!(schema.contains("privateMap = {"));
    assert!(schema.contains("kind = \"publicMap\","));
    assert!(schema.contains("kind = \"privateMap\","));
    assert!(schema.contains("keyKind = \"Player\","));
    assert!(schema.contains("keyKind = \"string\","));
    assert!(schema.contains("keyKind = \"number\","));

    // 5. Changing keyKind changes the deterministic schema revision hash
    let rev_before = res.ir.revision.clone();
    write_file(
        dir.path(),
        "src/server/Combat.luau",
        r#"local RoGrid = require("@rogrid")

local Combat = {}

Combat.stats = RoGrid.publicMap("string", {
	kills = 0,
	alive = true,
	team = "Lobby" :: "Lobby" | "Red" | "Blue",
	target = nil :: Player?,
	items = {} :: { string },
})

Combat.teams = RoGrid.publicMap("string", {
	score = 0,
	spawn = Vector3.new(0, 5, 0),
	material = Enum.Material.Plastic,
})

Combat.secrets = RoGrid.privateMap("number", {
	code = "",
	ready = false,
})

Combat.round = RoGrid.state({ phase = "lobby", timeLeft = 30 })

Combat.bag = RoGrid.playerState({ coins = 0 })

return Combat
"#,
    );
    let res_after = check_project(dir.path()).expect("modified map project must compile");
    assert_ne!(
        rev_before, res_after.ir.revision,
        "changing map keyKind must bump schema revision"
    );
}

#[test]
fn rejects_invalid_map_declarations_and_uninferrable_literals() {
    // 1. Disallowed key kind "Instance"
    let d1 = TempDir::new().unwrap();
    write_file(d1.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d1.path(),
        "src/server/BadKey.luau",
        r#"local RoGrid = require("@rogrid")
local M = {}
M.doors = RoGrid.publicMap("Instance", { open = false })
return M
"#,
    );
    expect_error_code(
        &check_project(d1.path()).err().unwrap(),
        codes::API_MALFORMED_CALL,
    );

    // 2. Primitive default row instead of table literal
    let d2 = TempDir::new().unwrap();
    write_file(d2.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d2.path(),
        "src/server/Prim.luau",
        r#"local RoGrid = require("@rogrid")
local M = {}
M.kills = RoGrid.publicMap("Player", 0)
return M
"#,
    );
    expect_error_code(
        &check_project(d2.path()).err().unwrap(),
        codes::API_MALFORMED_CALL,
    );

    // 3. Empty default row `{}` (even with `::` cast) -> api/malformed-call
    let d3 = TempDir::new().unwrap();
    write_file(d3.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d3.path(),
        "src/server/Empty.luau",
        r#"local RoGrid = require("@rogrid")
local M = {}
M.stats = RoGrid.publicMap("Player", {})
return M
"#,
    );
    expect_error_code(
        &check_project(d3.path()).err().unwrap(),
        codes::API_MALFORMED_CALL,
    );

    let d3b = TempDir::new().unwrap();
    write_file(d3b.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d3b.path(),
        "src/server/EmptyCast.luau",
        r#"local RoGrid = require("@rogrid")
type Row = { kills: number }
local M = {}
M.stats = RoGrid.publicMap("string", {} :: Row)
return M
"#,
    );
    expect_error_code(
        &check_project(d3b.path()).err().unwrap(),
        codes::API_MALFORMED_CALL,
    );

    // 3c. Bare Roblox datatype constructor reference (`Vector3.new` without `()`) -> type/unsupported
    let d3c = TempDir::new().unwrap();
    write_file(d3c.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d3c.path(),
        "src/server/BareCtor.luau",
        r#"local RoGrid = require("@rogrid")
local M = {}
M.pos = RoGrid.publicMap("string", { pos = Vector3.new })
return M
"#,
    );
    expect_error_code(
        &check_project(d3c.path()).err().unwrap(),
        codes::TYPE_UNSUPPORTED,
    );

    // 4. Bare `nil` field -> type/unsupported with `nil ::` hint
    let d4 = TempDir::new().unwrap();
    write_file(d4.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d4.path(),
        "src/server/BareNil.luau",
        r#"local RoGrid = require("@rogrid")
local M = {}
M.stats = RoGrid.publicMap("Player", { kills = 0, target = nil })
return M
"#,
    );
    let err4 = check_project(d4.path()).err().unwrap();
    let diag4 = expect_error_code(&err4, codes::TYPE_UNSUPPORTED);
    assert!(
        diag4.help.as_deref().is_some_and(|h| h.contains("nil ::")),
        "expected nil cast hint, got: {:?}",
        diag4.help
    );

    // 5. Empty nested table `{}` -> type/unsupported with `{} ::` hint
    let d5 = TempDir::new().unwrap();
    write_file(d5.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d5.path(),
        "src/server/EmptyNested.luau",
        r#"local RoGrid = require("@rogrid")
local M = {}
M.stats = RoGrid.publicMap("Player", { kills = 0, items = {} })
return M
"#,
    );
    let err5 = check_project(d5.path()).err().unwrap();
    let diag5 = expect_error_code(&err5, codes::TYPE_UNSUPPORTED);
    assert!(
        diag5.help.as_deref().is_some_and(|h| h.contains("{} ::")),
        "expected empty table cast hint, got: {:?}",
        diag5.help
    );

    // 6. publicMap in src/client/ -> api/disallowed-realm
    let d6 = TempDir::new().unwrap();
    write_file(d6.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d6.path(),
        "src/client/Bad.luau",
        r#"local RoGrid = require("@rogrid")
local M = {}
M.stats = RoGrid.publicMap("Player", { kills = 0 })
return M
"#,
    );
    expect_error_code(
        &check_project(d6.path()).err().unwrap(),
        codes::API_DISALLOWED_REALM,
    );

    // 7. Top-level `read` field via type cast -> state/invalid-type
    let d7 = TempDir::new().unwrap();
    write_file(d7.path(), "rogrid.toml", "[project]\nname = \"t\"\n");
    write_file(
        d7.path(),
        "src/server/ReadOnlyRow.luau",
        r#"local RoGrid = require("@rogrid")
local M = {}
M.stats = RoGrid.publicMap("Player", { kills = 0 } :: { read kills: number })
return M
"#,
    );
    expect_error_code(
        &check_project(d7.path()).err().unwrap(),
        codes::STATE_INVALID_TYPE,
    );
}

#[test]
fn saved_state_and_mirror_state_compile_validate_and_emit() {
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "rogrid.toml", "[project]\nname = \"saved\"\n");
    write_file(
        dir.path(),
        "src/server/Data.luau",
        r#"--!strict
local RoGrid = require("@rogrid")

local DEFAULTS = {
	coins = 0,
	inventory = {} :: { string },
	settings = {
		music = true,
		volume = 0.8,
	},
	note = nil :: string?,
}

local Data = {}
Data.profile = RoGrid.savedState(DEFAULTS)
Data.mirror = RoGrid.mirrorState({
	coins = 0,
	title = nil :: string?,
} :: { read coins: number, read title: string? })

function Data.cleanup(player: Player)
	RoGrid.detach(player)
end

return Data
"#,
    );

    let out = check_project(dir.path()).expect("savedState and mirrorState should compile cleanly");
    let schema = std::fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau"),
    )
    .unwrap();
    assert!(
        schema.contains("savedState = {"),
        "Schema.luau should emit savedState table:\n{schema}"
    );
    assert!(
        schema.contains("mirrorState = {"),
        "Schema.luau should emit mirrorState table:\n{schema}"
    );
    assert!(
        schema.contains("managed = true"),
        "managed flag must be emitted for savedState/mirrorState"
    );
    assert!(
        schema.contains("Validators.utf8String") && schema.contains("Validators.plainRecord"),
        "DataStore-safe validators must be emitted:\n{schema}"
    );
    assert!(
        schema.contains("reconcileShape = {"),
        "reconcileShape must be emitted for savedState:\n{schema}"
    );

    let client_net = std::fs::read_to_string(
        dir.path()
            .join(".rogrid/out/ReplicatedStorage/RoGrid/Net/Server/Data.luau"),
    )
    .unwrap();
    assert!(
        client_net.contains("createManagedStateProxy(\"Data\", \"profile\")"),
        "client proxy should use createManagedStateProxy for savedState:\n{client_net}"
    );
    assert!(
        client_net.contains("createManagedStateProxy(\"Data\", \"mirror\")"),
        "client proxy should use createManagedStateProxy for mirrorState:\n{client_net}"
    );

    let client_stub =
        std::fs::read_to_string(dir.path().join(".rogrid/stubs/net/server/Data.luau")).unwrap();
    assert!(
        client_stub.contains("profile: __RoGrid.ClientManagedStateProxy<ReadOnly_profile>,"),
        "client stub must use ClientManagedStateProxy for savedState:\n{client_stub}"
    );
    assert!(
        client_stub.contains("mirror: __RoGrid.ClientManagedStateProxy<ReadOnly_mirror>,"),
        "client stub must use ClientManagedStateProxy for mirrorState:\n{client_stub}"
    );
    assert!(!client_stub.contains("read "));

    // Verify revision changes when switching playerState <-> savedState
    let dir2 = TempDir::new().unwrap();
    write_file(dir2.path(), "rogrid.toml", "[project]\nname = \"saved\"\n");
    write_file(
        dir2.path(),
        "src/server/Data.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Data = {}
Data.profile = RoGrid.playerState({ coins = 0 })
return Data
"#,
    );
    let rev_player = check_project(dir2.path()).unwrap().ir.revision;
    write_file(
        dir2.path(),
        "src/server/Data.luau",
        r#"--!strict
local RoGrid = require("@rogrid")
local Data = {}
Data.profile = RoGrid.savedState({ coins = 0 })
return Data
"#,
    );
    let rev_saved = check_project(dir2.path()).unwrap().ir.revision;
    assert_ne!(
        rev_player, rev_saved,
        "switching playerState to savedState must update ProjectIR revision"
    );
    assert_eq!(out.ir.server_state_modules().len(), 1);
}

#[test]
fn saved_and_mirror_state_reject_non_datastore_types_and_client_realm() {
    let cases = [
        ("Instance", "target = nil :: BasePart?"),
        ("Vector3", "pos = Vector3.zero"),
        ("EnumItem", "mat = Enum.Material.Plastic"),
        ("buffer", "raw = buffer.create(4)"),
        ("optional array", "items = {} :: { string? }"),
    ];

    for (label, field_decl) in cases {
        for ctor in ["savedState", "mirrorState"] {
            let dir = TempDir::new().unwrap();
            write_file(dir.path(), "rogrid.toml", "[project]\nname = \"bad\"\n");
            write_file(
                dir.path(),
                "src/server/Bad.luau",
                &format!(
                    "local RoGrid = require(\"@rogrid\")\nlocal M = {{}}\nM.data = RoGrid.{ctor}({{ {field_decl} }})\nreturn M\n"
                ),
            );
            let err = check_project(dir.path())
                .err()
                .unwrap_or_else(|| panic!("{ctor} must reject non-DataStore type: {label}"));
            expect_error_code(&err, codes::STATE_INVALID_TYPE);
        }
    }

    // Client realm rejection for both savedState and mirrorState
    for ctor in ["savedState", "mirrorState"] {
        let dir = TempDir::new().unwrap();
        write_file(dir.path(), "rogrid.toml", "[project]\nname = \"bad\"\n");
        write_file(
            dir.path(),
            "src/client/Bad.luau",
            &format!(
                "local RoGrid = require(\"@rogrid\")\nlocal M = {{}}\nM.data = RoGrid.{ctor}({{ coins = 0 }})\nreturn M\n"
            ),
        );
        let err = check_project(dir.path())
            .err()
            .unwrap_or_else(|| panic!("{ctor} must be rejected in client realm"));
        expect_error_code(&err, codes::API_DISALLOWED_REALM);
    }

    // M3: Top-level non-record types rejected on managed stores
    for (label, expr) in [
        ("number", "0"),
        ("optional record", "nil :: { coins: number }?"),
        ("top-level array", "{} :: { string }"),
    ] {
        for ctor in ["savedState", "mirrorState"] {
            let dir = TempDir::new().unwrap();
            write_file(dir.path(), "rogrid.toml", "[project]\nname = \"badtop\"\n");
            write_file(
                dir.path(),
                "src/server/BadTop.luau",
                &format!(
                    "local RoGrid = require(\"@rogrid\")\nlocal M = {{}}\nM.data = RoGrid.{ctor}({expr})\nreturn M\n"
                ),
            );
            let err = check_project(dir.path())
                .err()
                .unwrap_or_else(|| panic!("{ctor} must reject top-level {label}"));
            expect_error_code(&err, codes::STATE_INVALID_TYPE);
        }
    }

    // L7: Forward-referenced or mutated local DEFAULTS must not silently resolve
    let dir_fwd = TempDir::new().unwrap();
    write_file(dir_fwd.path(), "rogrid.toml", "[project]\nname = \"fwd\"\n");
    write_file(
        dir_fwd.path(),
        "src/server/Fwd.luau",
        r#"local RoGrid = require("@rogrid")
local M = {}
M.profile = RoGrid.savedState(DEFAULTS)
local DEFAULTS = { coins = 0 }
return M
"#,
    );
    assert!(
        check_project(dir_fwd.path()).is_err(),
        "forward-referenced local DEFAULTS must not compile"
    );

    let dir_mut = TempDir::new().unwrap();
    write_file(dir_mut.path(), "rogrid.toml", "[project]\nname = \"mut\"\n");
    write_file(
        dir_mut.path(),
        "src/server/Mut.luau",
        r#"local RoGrid = require("@rogrid")
local DEFAULTS = { coins = 0 }
DEFAULTS.coins = 5
local M = {}
M.profile = RoGrid.savedState(DEFAULTS)
return M
"#,
    );
    assert!(
        check_project(dir_mut.path()).is_err(),
        "mutated local DEFAULTS must be poisoned"
    );
}
