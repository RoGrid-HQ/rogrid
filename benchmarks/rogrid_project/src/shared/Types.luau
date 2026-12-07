--!strict
local RoGrid = require("@rogrid")

export type EntityState = "idle" | "run" | "jump"

export type EntitySnapshot = {
	id: RoGrid.u16,
	pos: Vector3,
	hp: RoGrid.f32,
	state: EntityState,
}

export type Rarity = "common" | "rare" | "epic"

export type Loadout = {
	id: RoGrid.u16,
	name: string,
	rarity: Rarity,
	icon: string?,
	tags: { string },
	stats: { [string]: number },
}

return {}
