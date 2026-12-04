--!strict
-- End-to-end verification of RoGrid's generated output and built `.rbxl` for `examples/basic`.

local fs = require("@lune/fs")
local process = require("@lune/process")
local roblox = require("@lune/roblox")

local RoGrid = require("../../examples/basic/.rogrid/out/ReplicatedStorage/RoGrid")
local Schema = require("../../examples/basic/.rogrid/out/ReplicatedStorage/RoGrid/Schema")

local passed = 0
local failed = 0

local function test(name: string, fn: () -> ())
	local ok, err = pcall(fn)
	if ok then
		passed += 1
		print(`[PASS] {name}`)
	else
		failed += 1
		print(`[FAIL] {name}: {err}`)
	end
end

local function expect(cond: boolean, msg: string)
	if not cond then
		error(msg, 2)
	end
end

test("Generated Schema.luau loads and contains all examples/basic endpoints", function()
	expect(type(Schema.revision) == "string" and #Schema.revision == 16, "expected 16-char hex revision")
	expect((Schema :: any).maxInFlightDefault == nil, "maxInFlightDefault must not exist in Schema")
	expect((Schema :: any).defaultTimeout == nil, "defaultTimeout must not exist in Schema")
	expect(Schema.server["Lobby"] ~= nil, "expected Lobby server module")
	expect(Schema.server["Lobby"]["setReady"] ~= nil, "expected Lobby.setReady")
	expect(Schema.server["Lobby"]["aim"] ~= nil, "expected Lobby.aim")
	expect(Schema.server["Lobby"]["getLoadout"] ~= nil, "expected Lobby.getLoadout")
	expect(Schema.server["Lobby"]["uploadBadge"] ~= nil, "expected Lobby.uploadBadge")
	expect(Schema.client["ui/Notifications"]["show"] ~= nil, "expected ui/Notifications.show")
	expect(Schema.client["ui/Notifications"]["toast"] ~= nil, "expected ui/Notifications.toast")
	expect(Schema.state ~= nil and Schema.state["Match"] ~= nil and Schema.state["Match"]["state"] ~= nil, "expected Match.state schema")
	expect(Schema.playerState ~= nil and Schema.playerState["Profile"] ~= nil and Schema.playerState["Profile"]["data"] ~= nil, "expected Profile.data schema")
	expect((Schema :: any).serverTags == nil, "serverTags must not be exposed in ReplicatedStorage Schema")
end)

test("Generated Schema.luau validators enforce strict runtime rules", function()
	-- Lobby.setReady(ready: boolean)
	local ok1 = Schema.server["Lobby"]["setReady"].validateArgs(true)
	local ok2 = Schema.server["Lobby"]["setReady"].validateArgs("not-a-bool")
	expect(ok1 == true, "expected boolean true to pass")
	expect(ok2 == false, "expected string to fail boolean validator")

	-- Lobby.getLoadout(slot: number): Types.Loadout
	local okNum = Schema.server["Lobby"]["getLoadout"].validateArgs(1)
	local okNaN = Schema.server["Lobby"]["getLoadout"].validateArgs(0 / 0)
	local okInf = Schema.server["Lobby"]["getLoadout"].validateArgs(math.huge)
	expect(okNum == true, "expected finite number to pass")
	expect(okNaN == false, "expected NaN to fail number validator")
	expect(okInf == false, "expected inf to fail number validator")

	local validLoadout = {
		id = 1,
		name = "Starter Kit",
		rarity = "common",
		icon = nil,
		tags = { "default" },
		stats = { damage = 10 },
	}
	local okRet = Schema.server["Lobby"]["getLoadout"].validateReturn(validLoadout)
	expect(okRet == true, "expected valid Loadout to pass")

	local extraKeyLoadout = {
		id = 1,
		name = "Starter Kit",
		rarity = "common",
		icon = nil,
		tags = { "default" },
		stats = { damage = 10 },
		hacked = true,
	}
	local okExtra = Schema.server["Lobby"]["getLoadout"].validateReturn(extraKeyLoadout)
	expect(okExtra == false, "expected extra key on Loadout record to fail")

	local badRarityLoadout = {
		id = 1,
		name = "Starter Kit",
		rarity = "mythic",
		icon = nil,
		tags = { "default" },
		stats = { damage = 10 },
	}
	local okRarity = Schema.server["Lobby"]["getLoadout"].validateReturn(badRarityLoadout)
	expect(okRarity == false, "expected invalid union literal to fail")

	-- Lobby.uploadBadge(icon: Content, payload: buffer, hotkey: Enum.KeyCode)
	RoGrid._internal.setEnv({
		typeof = function(v: any): string
			if type(v) == "table" and v.__mockType then
				return v.__mockType
			end
			return typeof(v)
		end,
	})
	local mockContent = { __mockType = "Content" }
	local mockKeyCode = { __mockType = "EnumItem", EnumType = "KeyCode", Name = "E" }
	local buf = buffer.create(8)
	local okBadge = Schema.server["Lobby"]["uploadBadge"].validateArgs(mockContent, buf, mockKeyCode)
	local okBadBadge = Schema.server["Lobby"]["uploadBadge"].validateArgs("not-content", buf, mockKeyCode)
	RoGrid._internal.resetEnv()
	expect(okBadge == true, "expected Content + buffer + Enum.KeyCode to pass")
	expect(okBadBadge == false, "expected string instead of Content to fail")

	-- ui/Notifications.toast(title: string, priority: "low" | "high")
	expect(Schema.client["ui/Notifications"]["toast"].validateArgs("Hi", "high") == true, "expected valid toast")
	expect(Schema.client["ui/Notifications"]["toast"].validateArgs("Hi", "urgent") == false, "expected invalid priority to fail")
end)

test("Built examples/basic/basic.rbxl deserializes cleanly with expected DataModel tree", function()
	local raw = fs.readFile("examples/basic/basic.rbxl")
	local gameModel = roblox.deserializePlace(raw)

	local repStorage = gameModel:FindFirstChild("ReplicatedStorage")
	expect(repStorage ~= nil, "missing ReplicatedStorage")

	local rogridMod = repStorage:FindFirstChild("RoGrid")
	expect(rogridMod ~= nil and rogridMod.ClassName == "ModuleScript", "missing ReplicatedStorage.RoGrid ModuleScript")
	expect(rogridMod:FindFirstChild("Validators") ~= nil, "missing RoGrid.Validators")
	expect(rogridMod:FindFirstChild("Types") ~= nil, "missing RoGrid.Types")
	expect(rogridMod:FindFirstChild("State") ~= nil, "missing RoGrid.State")
	expect(rogridMod:FindFirstChild("Schema") ~= nil, "missing RoGrid.Schema")

	local sharedFolder = repStorage:FindFirstChild("Shared")
	expect(sharedFolder ~= nil and sharedFolder:FindFirstChild("Types") ~= nil, "missing ReplicatedStorage.Shared.Types")

	local netFolder = repStorage:FindFirstChild("Net")
	expect(netFolder ~= nil, "missing ReplicatedStorage.Net")
	local netServerLobby = netFolder:FindFirstChild("Server") and netFolder.Server:FindFirstChild("Lobby")
	expect(netServerLobby ~= nil and netServerLobby.ClassName == "ModuleScript", "missing Net.Server.Lobby")
	local netServerMatch = netFolder:FindFirstChild("Server") and netFolder.Server:FindFirstChild("Match")
	expect(netServerMatch ~= nil and netServerMatch.ClassName == "ModuleScript", "missing Net.Server.Match")
	local netServerProfile = netFolder:FindFirstChild("Server") and netFolder.Server:FindFirstChild("Profile")
	expect(netServerProfile ~= nil and netServerProfile.ClassName == "ModuleScript", "missing Net.Server.Profile")
	local netClientNotif = netFolder:FindFirstChild("Client")
		and netFolder.Client:FindFirstChild("ui")
		and netFolder.Client.ui:FindFirstChild("Notifications")
	expect(netClientNotif ~= nil and netClientNotif.ClassName == "ModuleScript", "missing Net.Client.ui.Notifications")

	local sss = gameModel:FindFirstChild("ServerScriptService")
	expect(sss ~= nil, "missing ServerScriptService")
	local serverBoot = sss:FindFirstChild("RoGridBoot")
	expect(serverBoot ~= nil and serverBoot.ClassName == "Script", "missing ServerScriptService.RoGridBoot Script")
	local serverFolder = sss:FindFirstChild("Server")
	expect(serverFolder ~= nil, "missing ServerScriptService.Server")
	local serverMain = serverFolder:FindFirstChild("main")
	expect(serverMain ~= nil and serverMain.ClassName == "ModuleScript", "missing Server.main ModuleScript")
	local serverLobby = serverFolder:FindFirstChild("Lobby")
	expect(serverLobby ~= nil and serverLobby.ClassName == "ModuleScript", "missing Server.Lobby ModuleScript")
	local coinMod = serverFolder:FindFirstChild("world") and serverFolder.world:FindFirstChild("Coin")
	expect(coinMod ~= nil and coinMod.ClassName == "ModuleScript", "missing Server.world.Coin ModuleScript")

	local starterPlayer = gameModel:FindFirstChild("StarterPlayer")
	expect(starterPlayer ~= nil, "missing StarterPlayer")
	local sps = starterPlayer:FindFirstChild("StarterPlayerScripts")
	expect(sps ~= nil, "missing StarterPlayerScripts")
	local clientBoot = sps:FindFirstChild("RoGridBoot")
	expect(clientBoot ~= nil and clientBoot.ClassName == "LocalScript", "missing StarterPlayerScripts.RoGridBoot LocalScript")
	local clientFolder = sps:FindFirstChild("Client")
	expect(clientFolder ~= nil, "missing StarterPlayerScripts.Client")
	expect(clientFolder:FindFirstChild("main") ~= nil, "missing Client.main")
	expect(
		clientFolder:FindFirstChild("ui") and clientFolder.ui:FindFirstChild("Notifications") ~= nil,
		"missing Client.ui.Notifications"
	)
end)

print(`\nExample E2E Test Summary: {passed} passed, {failed} failed`)
if failed > 0 then
	process.exit(1)
end
process.exit(0)
