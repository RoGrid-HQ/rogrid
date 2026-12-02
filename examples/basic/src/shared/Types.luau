--!strict

export type Rarity = "common" | "rare" | "legendary"

export type Loadout = {
	read id: number,
	read name: string,
	read rarity: Rarity,
	read icon: Content?,
	read tags: { string },
	read stats: { [string]: number },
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
