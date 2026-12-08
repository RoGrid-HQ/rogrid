--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Match = {}

Match.state = RoGrid.state({
	phase = "lobby",
	timeLeft = 30,
	mapName = "Arena",
} :: Types.MatchState)

function Match.startRound()
	Match.state.update(function(s)
		s.phase = "playing"
		s.timeLeft = 60
	end)
end

return Match
