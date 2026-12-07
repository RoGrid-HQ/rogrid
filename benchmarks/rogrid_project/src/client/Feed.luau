--!strict
local RoGrid = require("@rogrid")

local Feed = {}

-- S8: 20x same-frame S->C reliable fireAll burst across 20 players (auto -> buffer + O(1) FireAllClients RLE)
Feed.damageBroadcast = RoGrid.event(function(targetId: RoGrid.u16, dmg: RoGrid.u16, crit: boolean)
	local _ = targetId + dmg
	local _c = crit
end)

return Feed
