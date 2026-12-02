--!strict
local Lobby = require("@net/server/Lobby")
local Match = require("@net/server/Match")
local Profile = require("@net/server/Profile")
local Notifications = require("@client/ui/Notifications")
local Types = require("@shared/Types")

local _ = Notifications

local currentMatch = Match.state.get()
print(`[Client] Match phase: {currentMatch.phase} on {currentMatch.mapName}`)

local conn = Profile.data.watch(function(data, previous)
	print(`[Client] Coins: {data.coins}`)
	if previous and data.coins > previous.coins then
		print(`[Client] Earned +{data.coins - previous.coins} coins!`)
	end
end)

Lobby.setReady.fire(true)
Lobby.aim.fire(Vector3.new(0, 0, -1))

local ok, loadout = pcall(Lobby.getLoadout.invoke, Types.DEFAULT_SLOT)
if ok then
	print("Loaded kit:", loadout.name)
end

conn:Disconnect()
