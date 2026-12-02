--!strict
local Players = game:GetService("Players")
local Lobby = require("@server/Lobby")
local Match = require("@server/Match")
local Profile = require("@server/Profile")
local Notifications = require("@net/client/ui/Notifications")

Lobby.resetAll()

Players.PlayerAdded:Connect(function(player: Player)
	-- Simulate async profile hydration then commit with `.set()`
	Profile.data.set(player, {
		loaded = true,
		coins = 100,
		inventory = { "StarterSword" },
	})
	Profile.awardCoins(player, 25)

	Notifications.show.fire(player, "Welcome to RoGrid!")
	Notifications.show.fireExcept(player, `{player.Name} joined the lobby`)
end)

Players.PlayerRemoving:Connect(function(player: Player)
	-- RoGrid defers playerState cleanup so `.get(player)` remains readable during save handlers
	Profile.save(player)
end)

Match.startRound()
Notifications.show.fireAll("Lobby ready")
Notifications.show.fireList(Players:GetPlayers(), "Sync complete")
