--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Bench = {}

-- S1: Simple boolean toggle (auto -> standard)
Bench.setReady = RoGrid.event(function(_player: Player, ready: boolean)
	local _ = ready
end)

-- S2: Single Vector3 aim (auto -> standard)
Bench.aim = RoGrid.unreliable(function(_player: Player, dir: Vector3)
	local _ = dir
end)

-- S3: 5-arg movement tick (auto -> buffer)
Bench.moveTick = RoGrid.unreliable(function(
	_player: Player,
	seq: RoGrid.u32,
	pos: Vector3,
	dir: Vector3,
	jumping: boolean,
	sprinting: boolean
)
	local _ = { seq, pos, dir, jumping, sprinting }
end)

-- S4: 20 orthonormal CFrames (auto -> buffer)
Bench.syncCFrames = RoGrid.unreliable(function(_player: Player, frames: { CFrame })
	local _ = frames
end)

-- S5: 20-entity combat/NPC snapshot (auto -> buffer)
Bench.snapshot = RoGrid.unreliable(function(_player: Player, entities: { Types.EntitySnapshot })
	local _ = entities
end)

-- S6: Struct request + reply (auto -> buffer)
Bench.getLoadout = RoGrid.request(function(_player: Player, slot: RoGrid.u16): Types.Loadout
	return {
		id = slot,
		name = "Starter Kit",
		rarity = "common",
		icon = nil,
		tags = { "default", "pvp" },
		stats = { damage = 10, speed = 16 },
	}
end)

-- S7: 20x same-frame reliable hit burst (auto -> buffer + adaptive RLE batch)
Bench.hitBurst = RoGrid.event(function(_player: Player, targetId: RoGrid.u16, dmg: RoGrid.u16, crit: boolean)
	local _ = targetId + dmg
	local _c = crit
end)

return Bench
