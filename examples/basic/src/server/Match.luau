--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Match = {}

Match.state = RoGrid.state(function(): Types.MatchState
	return {
		phase = "lobby",
		timeLeft = 30,
		mapName = "Arena",
	}
end)

function Match.startRound()
	Match.state.update(function(s)
		s.phase = "playing"
		s.timeLeft = 60
	end)
end

return Match
