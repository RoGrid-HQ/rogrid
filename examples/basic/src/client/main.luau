--!strict
local Lobby = require("@net/server/Lobby")
local Notifications = require("@client/ui/Notifications")
local Types = require("@shared/Types")

local _ = Notifications

Lobby.setReady.fire(true)
Lobby.aim.fire(Vector3.new(0, 0, -1))

local ok, loadout = pcall(Lobby.getLoadout.invoke, Types.DEFAULT_SLOT)
if ok then
	print("Loaded kit:", loadout.name)
end
