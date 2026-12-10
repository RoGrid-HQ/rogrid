--!strict
--!optimize 2

local RoGrid = require("../runtime")
local internal: any = (RoGrid :: any)._internal

export type LyraStoreOptions = {
	bindToClose: boolean?,
	loadFailMessage: string?,
}

export type LyraStoreHandle<T = any> = {
	store: any,
	update: (player: Player, mutator: (draft: T) -> boolean) -> boolean,
}

local DEFAULT_LOAD_FAIL_MSG = "Failed to load your saved data. Please rejoin."

local boundStates: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any
local boundStores: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any

local function logWarn(msg: string)
	if internal ~= nil and type(internal.logWarn) == "function" then
		(internal.logWarn :: any)(msg)
	else
		warn(msg)
	end
end

local function isServerClosing(): boolean
	return internal ~= nil and type(internal.isClosing) == "function" and (internal.isClosing :: any)() == true
end

local function getPlayersService(): any
	return if internal ~= nil and type(internal.getPlayers) == "function"
		then (internal.getPlayers :: any)()
		else game:GetService("Players")
end

local function isPlayerConnected(player: any, left: boolean): boolean
	if left then
		return false
	end
	return player.Parent == getPlayersService()
end

local function createPlayerStore<T>(
	Lyra: any,
	state: RoGrid.MirrorStateHandle<T>,
	config: { [string]: any },
	opts: LyraStoreOptions?
): LyraStoreHandle<T>
	assert(
		type(Lyra) == "table" and type(Lyra.createPlayerStore) == "function",
		"RoGrid (@rogrid/lyra): expected a Lyra module table with createPlayerStore as the 1st argument"
	)
	assert(
		type(state) == "table" and (state :: any).kind == "mirrorState",
		"RoGrid (@rogrid/lyra): expected a RoGrid.mirrorState handle as the 2nd argument"
	)
	assert(
		type(config) == "table",
		"RoGrid (@rogrid/lyra): expected a Lyra store config table as the 3rd argument"
	)
	if opts ~= nil then
		assert(type(opts) == "table", "RoGrid (@rogrid/lyra): options must be a table")
	end
	assert(
		not boundStates[state],
		"RoGrid (@rogrid/lyra): this mirrorState handle is already bound"
	)

	local loadFailMsg = if opts ~= nil and type(opts.loadFailMessage) == "string"
		then opts.loadFailMessage
		else DEFAULT_LOAD_FAIL_MSG

	local clonedConfig: { [string]: any } = table.clone(config)
	if clonedConfig.schema == nil then
		clonedConfig.schema = state.validate
	end

	local callbacks: { any } = {}
	if config.changedCallbacks ~= nil then
		assert(
			type(config.changedCallbacks) == "table",
			"RoGrid (@rogrid/lyra): config.changedCallbacks must be an array of functions"
		)
		for i = 1, #config.changedCallbacks do
			table.insert(callbacks, config.changedCallbacks[i])
		end
	end

	local playersByUserId: { [number]: Player } = {}
	local manageBindToClose = opts == nil or opts.bindToClose ~= false
	local closing = false
	local function isShuttingDown(): boolean
		return closing or isServerClosing()
	end

	table.insert(callbacks, function(userIdKey: any, newData: any)
		local uid = tonumber(userIdKey)
		if uid == nil then
			return
		end
		local player: Player? = playersByUserId[uid]
		if player == nil then
			return
		end
		if newData == nil or isShuttingDown() then
			state.detach(player)
			return
		end
		local okSync, errSync = state.sync(player, newData)
		if not okSync and player.Parent == getPlayersService() then
			logWarn(
				string.format(
					"[RoGrid/lyra] sync failed for %s: %s",
					tostring(player.Name),
					tostring(errSync)
				)
			)
		end
	end)
	clonedConfig.changedCallbacks = callbacks

	local createdStore: any = (Lyra.createPlayerStore :: any)(clonedConfig)
	assert(
		type(createdStore) == "table",
		"RoGrid (@rogrid/lyra): Lyra.createPlayerStore did not return a store table"
	)
	local store: any = createdStore
	assert(
		not boundStores[store],
		"RoGrid (@rogrid/lyra): this Lyra store is already bound"
	)
	boundStates[state] = true
	boundStores[store] = true

	RoGrid.onPlayer(function(player: Player): RoGrid.Cleanable?
		local uid = player.UserId
		local left = false
		local loaded = false

		RoGrid.onLeave(player, function()
			left = true
			if playersByUserId[uid] == player then
				playersByUserId[uid] = nil
			end
			state.detach(player)
			if loaded and not isShuttingDown() then
				local okUnload, unloadErr: any = pcall(function()
					store:unloadAsync(player)
				end)
				if not okUnload then
					logWarn(
						string.format(
							"[RoGrid/lyra] unloadAsync failed for %s: %s",
							tostring(player.Name),
							tostring(unloadErr)
						)
					)
				end
			end
		end)

		if not isPlayerConnected(player, left) or isShuttingDown() then
			return nil
		end

		playersByUserId[uid] = player

		local okLoad, loadErr: any = pcall(function()
			store:loadAsync(player)
		end)
		if not okLoad then
			logWarn(
				string.format(
					"[RoGrid/lyra] loadAsync failed for %s: %s",
					tostring(player.Name),
					tostring(loadErr)
				)
			)
			if playersByUserId[uid] == player then
				playersByUserId[uid] = nil
			end
			if isPlayerConnected(player, left) then
				player:Kick(loadFailMsg)
			end
			return nil
		end

		if not isPlayerConnected(player, left) then
			if playersByUserId[uid] == player then
				playersByUserId[uid] = nil
			end
			state.detach(player)
			if not isShuttingDown() then
				pcall(function()
					store:unloadAsync(player)
				end)
			end
			return nil
		end

		loaded = true
		return nil
	end)

	if manageBindToClose then
		local function onClose()
			closing = true
			table.clear(playersByUserId)
			local okClose, closeErr: any = pcall(function()
				store:closeAsync()
			end)
			if not okClose then
				logWarn(string.format("[RoGrid/lyra] store:closeAsync() failed: %s", tostring(closeErr)))
			end
		end
		if internal ~= nil and type(internal.bindToClose) == "function" then
			(internal.bindToClose :: any)(onClose)
		elseif game ~= nil and type((game :: any).BindToClose) == "function" then
			pcall(function()
				(game :: any):BindToClose(onClose)
			end)
		end
	end

	local handle: LyraStoreHandle<T> = {
		store = store,
		update = function(player: Player, mutator: (draft: T) -> boolean): boolean
			return store:updateAsync(player, mutator)
		end,
	}
	return (table.freeze(handle) :: any) :: LyraStoreHandle<T>
end

return table.freeze({
	createPlayerStore = createPlayerStore,
})
