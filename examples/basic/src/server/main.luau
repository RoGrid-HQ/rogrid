--!strict
local Players = game:GetService("Players")
local Lobby = require("@server/Lobby")
local Notifications = require("@net/client/ui/Notifications")

Lobby.resetAll()

Players.PlayerAdded:Connect(function(player: Player)
	Notifications.show.fire(player, "Welcome to RoGrid!")
	Notifications.show.fireExcept(player, `{player.Name} joined the lobby`)
end)

Notifications.show.fireAll("Lobby ready")
Notifications.show.fireList(Players:GetPlayers(), "Sync complete")
