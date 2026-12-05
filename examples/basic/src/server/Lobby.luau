--!strict
local Players = game:GetService("Players")
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Lobby = {}

local readyPlayers: { [Player]: boolean } = {}
local loadouts: { [Player]: { [number]: Types.Loadout } } = {}

Players.PlayerRemoving:Connect(function(player: Player)
	readyPlayers[player] = nil
	loadouts[player] = nil
end)

Lobby.setReady = RoGrid.event(function(player: Player, ready: boolean)
	-- `ready` is validated at runtime before this runs
	readyPlayers[player] = ready
end)

Lobby.aim = RoGrid.unreliable(function(player: Player, dir: Vector3)
	-- Unreliable high-frequency aim update
	local _ = player
	local _ = dir
end)

Lobby.getLoadout = RoGrid.request(function(player: Player, slot: number): Types.Loadout
	local playerLoadouts = loadouts[player]
	if playerLoadouts and playerLoadouts[slot] then
		return playerLoadouts[slot]
	end

	return {
		id = slot,
		name = "Starter Kit",
		rarity = "common",
		icon = nil,
		tags = { "default" },
		stats = { damage = 10, speed = 16 },
	}
end)

Lobby.uploadBadge = RoGrid.event(function(
	player: Player,
	icon: Content,
	payload: buffer,
	hotkey: Enum.KeyCode
)
	local _ = player
	local _ = icon
	local _ = payload
	local _ = hotkey
end)

-- Plain function: private to the server, never exposed on `@net/server/Lobby`
function Lobby.resetAll()
	table.clear(readyPlayers)
end

return Lobby
