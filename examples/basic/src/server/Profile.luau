--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Profile = {}

-- Private per-player state: replicated ONLY to that specific Player.
-- Do not store server-only anti-cheat secrets here.
Profile.data = RoGrid.playerState(function(_player: Player): Types.PlayerData
	return {
		loaded = false,
		coins = 0,
		inventory = {},
	}
end)

function Profile.awardCoins(player: Player, amount: number)
	Profile.data.update(player, function(d)
		d.coins += amount
	end)
end

function Profile.save(player: Player)
	local data = Profile.data.get(player)
	-- Guard against overwriting persisted DataStore saves before initial load completes
	if not data.loaded then
		return
	end
	-- Save `data` to DataStore here
	local _ = data
end

return Profile
