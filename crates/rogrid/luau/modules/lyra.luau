--!strict
--!optimize 2

local RoGrid = require("../runtime")
local internal: any = (RoGrid :: any)._internal
local _loadDefaultLib: (() -> any)? = nil

export type LyraStoreOptions = {
	bindToClose: boolean?,
	loadFailMessage: string?,
}

export type LyraOptions = {
	mock: (boolean | "studio")?,
	lib: any?,
	schema: ((value: any) -> (boolean, string?))?,
	migrationSteps: { any }?,
	changedCallbacks: { any }?,
	importLegacyData: ((key: string) -> any)?,
	dataStoreService: any?,
	memoryStoreService: any?,
	logCallback: any?,
	disableReferenceProtection: boolean?,
	bindToClose: boolean?,
	loadFailMessage: string?,
}

export type LyraStoreHandle<T = any> = {
	store: any,
	update: (player: Player, mutator: (draft: T) -> boolean) -> boolean,
}

export type LyraPlayerStoreHandle<T = any> = RoGrid.MirrorStateHandle<T> & {
	store: any,
	update: (player: Player, mutator: (draft: T) -> boolean) -> boolean,
}

local DEFAULT_LOAD_FAIL_MSG = "Failed to load your saved data. Please rejoin."

local boundStates: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any
local boundStores: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any

local TAG = "@rogrid/lyra"
local logWarn = internal.logWarn
local isServerClosing = internal.isClosing
local getPlayersService = internal.getPlayers
local isPlayerConnected = internal.isPlayerConnected
local getTask = internal.getTask

local function makeUpdateFn<T>(owner: any, storeObj: any): (player: Player, mutator: (draft: T) -> boolean) -> boolean
	return function(player: Player, mutator: (draft: T) -> boolean): boolean
		if (player :: any) == owner then
			error("RoGrid (@rogrid/lyra): use .update(player, mutator) with a dot (.), not a colon (:)", 2)
		end
		return storeObj:updateAsync(player, mutator)
	end
end

local function setupLyraStore<T>(
	Lyra: any,
	state: RoGrid.MirrorStateHandle<T>,
	config: { [string]: any },
	opts: LyraStoreOptions?
): (any, () -> ())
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
	if clonedConfig.template == nil and type((state :: any).defaults) == "function" then
		clonedConfig.template = (state :: any).defaults()
	end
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

	local function startLifecycle()
		RoGrid.onPlayer(function(player: Player): RoGrid.Cleanable?
			local uid = player.UserId
			local left = false
			local loadStarted = false
			local unloaded = false

			local function unloadOnce()
				if unloaded or not loadStarted or isShuttingDown() then
					return
				end
				unloaded = true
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

			RoGrid.onLeave(player, function()
				left = true
				if playersByUserId[uid] == player then
					playersByUserId[uid] = nil
				end
				-- Defer detach & unloadAsync so synchronous user onLeave handlers run first
				-- regardless of module boot / registration order, and cancel in-flight loads.
				getTask().defer(function()
					state.detach(player)
					unloadOnce()
				end)
			end)

			if not isPlayerConnected(player, left) or isShuttingDown() then
				return nil
			end

			playersByUserId[uid] = player
			loadStarted = true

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
				unloadOnce()
				return nil
			end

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
	end

	return store, startLifecycle
end

local function createPlayerStore<T>(
	Lyra: any,
	state: RoGrid.MirrorStateHandle<T>,
	config: { [string]: any },
	opts: LyraStoreOptions?
): LyraStoreHandle<T>
	local storeObj, startLifecycle = setupLyraStore(Lyra, state, config, opts)
	startLifecycle()
	local handle: any = {
		store = storeObj,
	}
	handle.update = makeUpdateFn(handle, storeObj)
	return (table.freeze(handle) :: any) :: LyraStoreHandle<T>
end

local function store<T>(
	name: string,
	defaults: T,
	opts: LyraOptions?
): LyraPlayerStoreHandle<T>
	assert(
		type(name) == "string" and #name > 0,
		"RoGrid (@rogrid/lyra): store() expects a non-empty store name string as the 1st argument"
	)
	assert(
		type(defaults) ~= "function",
		"RoGrid (@rogrid/lyra): store() expects a defaults table as the 2nd argument, not a function"
	)
	if opts ~= nil then
		assert(type(opts) == "table", "RoGrid (@rogrid/lyra): options must be a table")
		if opts.mock ~= nil and type(opts.mock) ~= "boolean" and opts.mock ~= "studio" then
			error("RoGrid (@rogrid/lyra): options.mock must be a boolean or \"studio\"", 2)
		end
	end

	local lib = internal.resolveServerLib(TAG, "Lyra", if opts ~= nil then opts.lib else nil, _loadDefaultLib)
	assert(
		type(lib) == "table" and type(lib.createPlayerStore) == "function",
		"RoGrid (@rogrid/lyra): expected Lyra library with .createPlayerStore(config)"
	)

	local shouldMock = internal.resolveMockOption(TAG, name, if opts ~= nil then opts.mock else nil)

	local lyraConfig: { [string]: any } = {
		name = name,
	}
	local lifecycleOpts: LyraStoreOptions? = nil
	if opts ~= nil then
		if opts.schema ~= nil then
			lyraConfig.schema = opts.schema
		end
		if opts.migrationSteps ~= nil then
			lyraConfig.migrationSteps = opts.migrationSteps
		end
		if opts.changedCallbacks ~= nil then
			lyraConfig.changedCallbacks = opts.changedCallbacks
		end
		if opts.importLegacyData ~= nil then
			lyraConfig.importLegacyData = opts.importLegacyData
		end
		if opts.dataStoreService ~= nil then
			lyraConfig.dataStoreService = opts.dataStoreService
		end
		if opts.memoryStoreService ~= nil then
			lyraConfig.memoryStoreService = opts.memoryStoreService
		end
		if opts.logCallback ~= nil then
			lyraConfig.logCallback = opts.logCallback
		end
		if opts.disableReferenceProtection ~= nil then
			lyraConfig.disableReferenceProtection = opts.disableReferenceProtection
		end
		if opts.bindToClose ~= nil or opts.loadFailMessage ~= nil then
			lifecycleOpts = {
				bindToClose = opts.bindToClose,
				loadFailMessage = opts.loadFailMessage,
			}
		end
	end

	if shouldMock then
		if lyraConfig.dataStoreService == nil then
			assert(
				type(lib.MockDataStoreService) == "table" and type(lib.MockDataStoreService.new) == "function",
				"RoGrid (@rogrid/lyra): options.mock requires Lyra.MockDataStoreService.new()"
			)
			lyraConfig.dataStoreService = (lib.MockDataStoreService.new :: any)()
		end
		if lyraConfig.memoryStoreService == nil then
			assert(
				type(lib.MockMemoryStoreService) == "table" and type(lib.MockMemoryStoreService.new) == "function",
				"RoGrid (@rogrid/lyra): options.mock requires Lyra.MockMemoryStoreService.new()"
			)
			lyraConfig.memoryStoreService = (lib.MockMemoryStoreService.new :: any)()
		end
	end

	local startLifecycleFn: (() -> ())? = nil
	local handle = (internal.createMirrorState :: any)(
		defaults,
		function(h: any)
			local createdStore, startFn = setupLyraStore(lib, h, lyraConfig, lifecycleOpts)
			startLifecycleFn = startFn
			h.store = createdStore
			h.update = makeUpdateFn(h, createdStore)
		end,
		function()
			if startLifecycleFn ~= nil then
				local fn = startLifecycleFn
				startLifecycleFn = nil
				fn()
			end
		end
	)
	return (handle :: any) :: LyraPlayerStoreHandle<T>
end

return table.freeze({
	store = store,
	createPlayerStore = createPlayerStore,
})
