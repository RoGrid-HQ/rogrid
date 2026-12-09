--!strict

export type Rarity = "common" | "rare" | "legendary"

export type Loadout = {
	id: number,
	name: string,
	rarity: Rarity,
	icon: Content?,
	tags: { string },
	stats: { [string]: number },
}

export type MatchState = {
	phase: "lobby" | "playing",
	timeLeft: number,
	mapName: string,
}

export type PlayerData = {
	loaded: boolean,
	coins: number,
	inventory: { string },
}

local Types = {}

Types.DEFAULT_SLOT = 1

return Types
