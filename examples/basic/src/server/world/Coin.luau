--!strict
local RoGrid = require("@rogrid")

RoGrid.tag("Coin", function(coin: BasePart)
	local conn = coin.Touched:Connect(function(hit: BasePart)
		local _ = hit
	end)

	return function()
		conn:Disconnect()
	end
end)
