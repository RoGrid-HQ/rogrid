--!strict
-- End-to-end verification of RoGrid's generated output and built `.rbxl` for `examples/basic`.

local fs = require("@lune/fs")
local process = require("@lune/process")
local roblox = require("@lune/roblox")

local RoGrid = require("../../examples/basic/.rogrid/out/ReplicatedStorage/RoGrid/Runtime")
local Schema = require("../../examples/basic/.rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema")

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

test("Generated Schema.luau enforces strict runtime rules across auto-selected standard & buffer endpoints", function()
	-- Auto mode picks standard for simple 1-arg endpoints: setReady, aim, show
	expect(Schema.server["Lobby"]["setReady"].wire == nil, "setReady should auto-select standard")
	expect(Schema.server["Lobby"]["aim"].wire == nil, "aim should auto-select standard")
	expect(Schema.client["ui/Notifications"]["show"].wire == nil, "show should auto-select standard")

	-- Auto mode picks buffer for requests, enums/3+ args, and unions: getLoadout, uploadBadge, toast
	expect(Schema.server["Lobby"]["getLoadout"].wire == "buffer", "getLoadout should auto-select buffer")
	expect(Schema.server["Lobby"]["uploadBadge"].wire == "buffer", "uploadBadge should auto-select buffer")
	expect(Schema.client["ui/Notifications"]["toast"].wire == "buffer", "toast should auto-select buffer")

	-- Lobby.setReady(ready: boolean) [standard]
	local ok1 = Schema.server["Lobby"]["setReady"].validateArgs(true)
	local ok2 = Schema.server["Lobby"]["setReady"].validateArgs("not-a-bool")
	expect(ok1 == true, "expected boolean true to pass")
	expect(ok2 == false, "expected string to fail boolean validator")

	-- Lobby.getLoadout(slot: number): Types.Loadout [buffer]
	local okNum, slotBuf = Schema.server["Lobby"]["getLoadout"].encodeArgs(1)
	local okNaN = Schema.server["Lobby"]["getLoadout"].encodeArgs(0 / 0)
	local okInf = Schema.server["Lobby"]["getLoadout"].encodeArgs(math.huge)
	expect(okNum == true and type(slotBuf) == "buffer", "expected finite number to encode")
	expect(okNaN == false, "expected NaN to fail number codec")
	expect(okInf == false, "expected inf to fail number codec")
	local decSlotOk, _, decSlot = Schema.server["Lobby"]["getLoadout"].decodeArgs(slotBuf, 0)
	expect(decSlotOk == true and decSlot == 1, "expected slot 1 to decode")

	local validLoadout = {
		id = 1,
		name = "Starter Kit",
		rarity = "common",
		icon = nil,
		tags = { "default" },
		stats = { damage = 10 },
	}
	local okRet, retBuf = Schema.server["Lobby"]["getLoadout"].encodeReturn(validLoadout)
	expect(okRet == true and type(retBuf) == "buffer", "expected valid Loadout to encode")
	local decRetOk, _, decRet = Schema.server["Lobby"]["getLoadout"].decodeReturn(retBuf, 0)
	expect(decRetOk == true and decRet.name == "Starter Kit" and decRet.rarity == "common", "expected Loadout to decode")

	local extraKeyLoadout = {
		id = 1,
		name = "Starter Kit",
		rarity = "common",
		icon = nil,
		tags = { "default" },
		stats = { damage = 10 },
		hacked = true,
	}
	local okExtra = Schema.server["Lobby"]["getLoadout"].encodeReturn(extraKeyLoadout)
	expect(okExtra == false, "expected extra key on Loadout record to fail")

	local badRarityLoadout = {
		id = 1,
		name = "Starter Kit",
		rarity = "mythic",
		icon = nil,
		tags = { "default" },
		stats = { damage = 10 },
	}
	local okRarity = Schema.server["Lobby"]["getLoadout"].encodeReturn(badRarityLoadout)
	expect(okRarity == false, "expected invalid union literal to fail")

	-- Lobby.uploadBadge(icon: Content, payload: buffer, hotkey: Enum.KeyCode) [buffer]
	RoGrid._internal.setEnv({
		typeof = function(v: any): string
			if type(v) == "table" and v.__mockType then
				return v.__mockType
			end
			return typeof(v)
		end,
		Enum = roblox.Enum,
	})
	local mockContent = { __mockType = "Content" }
	local buf = buffer.create(8)
	local okBadge, badgeBuf, badgeRefs, badgeRc =
		Schema.server["Lobby"]["uploadBadge"].encodeArgs(mockContent, buf, roblox.Enum.KeyCode.E)
	local okBadBadge =
		Schema.server["Lobby"]["uploadBadge"].encodeArgs("not-content", buf, roblox.Enum.KeyCode.E)
	expect(okBadge == true and badgeRc == 1, "expected Content + buffer + Enum.KeyCode to encode")
	local decBadgeOk, _, decContent, decBuf, decKey =
		Schema.server["Lobby"]["uploadBadge"].decodeArgs(badgeBuf, badgeRefs[1])
	RoGrid._internal.resetEnv()
	expect(decBadgeOk == true and decContent == mockContent and buffer.len(decBuf) == 8 and decKey == roblox.Enum.KeyCode.E, "expected uploadBadge round-trip")
	expect(okBadBadge == false, "expected string instead of Content to fail")

	-- ui/Notifications.toast(title: string, priority: "low" | "high") [buffer]
	local okToast, toastBuf = Schema.client["ui/Notifications"]["toast"].encodeArgs("Hi", "high")
	local okBadToast = Schema.client["ui/Notifications"]["toast"].encodeArgs("Hi", "urgent")
	expect(okToast == true and type(toastBuf) == "buffer", "expected valid toast to encode")
	local decToastOk, _, decTitle, decPrio = Schema.client["ui/Notifications"]["toast"].decodeArgs(toastBuf)
	expect(decToastOk == true and decTitle == "Hi" and decPrio == "high", "expected toast round-trip")
	expect(okBadToast == false, "expected invalid priority to fail")
end)

test("Built examples/basic/dist/basic.rbxl deserializes cleanly with expected DataModel tree", function()
	local raw = fs.readFile("examples/basic/dist/basic.rbxl")
	local gameModel = roblox.deserializePlace(raw)

	local repStorage = gameModel:FindFirstChild("ReplicatedStorage")
	expect(repStorage ~= nil, "missing ReplicatedStorage")

	local repRoGrid = repStorage:FindFirstChild("RoGrid")
	expect(repRoGrid ~= nil and repRoGrid.ClassName == "Folder", "missing ReplicatedStorage.RoGrid Folder")

	local rogridMod = repRoGrid:FindFirstChild("Runtime")
	expect(rogridMod ~= nil and rogridMod.ClassName == "ModuleScript", "missing ReplicatedStorage.RoGrid.Runtime ModuleScript")
	for _, childName in ipairs({
		"Types",
		"State",
		"Validators",
		"Codec",
		"Env",
		"Lifecycle",
		"StateWire",
		"ServerState",
		"SavedState",
		"Maps",
		"Batch",
		"Server",
		"Client",
		"Schema",
	}) do
		expect(rogridMod:FindFirstChild(childName) ~= nil, "missing RoGrid.Runtime." .. childName)
	end
	expect(rogridMod:FindFirstChild("Inspector") == nil, "Inspector must never be emitted under ReplicatedStorage.RoGrid.Runtime")

	local sharedFolder = repRoGrid:FindFirstChild("Shared")
	expect(sharedFolder ~= nil and sharedFolder:FindFirstChild("Types") ~= nil, "missing ReplicatedStorage.RoGrid.Shared.Types")

	local netFolder = repRoGrid:FindFirstChild("Net")
	expect(netFolder ~= nil, "missing ReplicatedStorage.RoGrid.Net")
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
	local sssRoGrid = sss:FindFirstChild("RoGrid")
	expect(sssRoGrid ~= nil and sssRoGrid.ClassName == "Folder", "missing ServerScriptService.RoGrid Folder")
	local serverBoot = sssRoGrid:FindFirstChild("RoGridBoot")
	expect(serverBoot ~= nil and serverBoot.ClassName == "Script", "missing ServerScriptService.RoGrid.RoGridBoot Script")
	expect(sssRoGrid:FindFirstChild("RoGridInspector") == nil, "RoGridInspector must never be emitted in release builds")
	local serverFolder = sssRoGrid:FindFirstChild("Server")
	expect(serverFolder ~= nil, "missing ServerScriptService.RoGrid.Server")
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
	local spsRoGrid = sps:FindFirstChild("RoGrid")
	expect(spsRoGrid ~= nil and spsRoGrid.ClassName == "Folder", "missing StarterPlayerScripts.RoGrid Folder")
	local clientBoot = spsRoGrid:FindFirstChild("RoGridBoot")
	expect(clientBoot ~= nil and clientBoot.ClassName == "LocalScript", "missing StarterPlayerScripts.RoGrid.RoGridBoot LocalScript")
	local clientFolder = spsRoGrid:FindFirstChild("Client")
	expect(clientFolder ~= nil, "missing StarterPlayerScripts.RoGrid.Client")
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
