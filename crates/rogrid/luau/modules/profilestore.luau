--!strict
--!optimize 2

local RoGrid = require("../runtime")
local internal: any = (RoGrid :: any)._internal
local _loadDefaultLib: (() -> any)? = nil

export type ProfileStoreBindOptions = {
	key: ((player: Player) -> string)?,
	beforeAttach: ((player: Player, profile: any) -> ())?,
	onAttached: ((player: Player, profile: any) -> ())?,
	onSessionEnd: ((player: Player) -> ())?,
	loadFailMessage: string?,
	sessionEndMessage: string?,
}

export type ProfileStoreOptions = {
	mock: (boolean | "studio")?,
	lib: any?,
	key: ((player: Player) -> string)?,
	beforeAttach: ((player: Player, profile: any) -> ())?,
	onAttached: ((player: Player, profile: any) -> ())?,
	onSessionEnd: ((player: Player) -> ())?,
	loadFailMessage: string?,
	sessionEndMessage: string?,
}

export type ProfileStoreBinding = {
	getSession: (player: Player) -> any?,
}

export type ProfileStoreHandle<T = any> = RoGrid.SavedStateHandle<T> & {
	store: any,
	getSession: (player: Player) -> any?,
}

local DEFAULT_LOAD_FAIL_MSG = "Failed to load your saved data. Please rejoin."
local DEFAULT_SESSION_END_MSG = "Your data session ended. Please rejoin."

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

local function isPlayerConnected(player: any, left: boolean): boolean
	if left then
		return false
	end
	local players: any = if internal ~= nil and type(internal.getPlayers) == "function"
		then (internal.getPlayers :: any)()
		else game:GetService("Players")
	return player.Parent == players
end

local function assertOptionalFn(name: string, value: any)
	if value ~= nil then
		assert(
			type(value) == "function",
			string.format("RoGrid (@rogrid/profilestore): options.%s must be a function", name)
		)
	end
end

local function isStudioEnv(): boolean
	return internal ~= nil and type(internal.isStudioEnv) == "function" and (internal.isStudioEnv :: any)() == true
end

local function findChildCaseInsensitive(container: any, name: string): any?
	if container == nil then
		return nil
	end
	local okExact, exact = pcall(function()
		return container:FindFirstChild(name)
	end)
	if okExact and exact ~= nil then
		return exact
	end
	local okChildren, children = pcall(function()
		return container:GetChildren()
	end)
	if okChildren and type(children) == "table" then
		local lower = string.lower(name)
		for _, child in ipairs(children) do
			if string.lower(tostring(child.Name)) == lower then
				return child
			end
		end
	end
	return nil
end

local function resolveProfileStoreLib(optsLib: any): any
	if optsLib ~= nil then
		return optsLib
	end
	if _loadDefaultLib ~= nil then
		return _loadDefaultLib()
	end
	local serverStorage = if internal ~= nil and type(internal.getServerStorage) == "function"
		then (internal.getServerStorage :: any)()
		else nil
	if serverStorage ~= nil then
		local sp = findChildCaseInsensitive(serverStorage, "ServerPackages")
		local found = findChildCaseInsensitive(sp, "ProfileStore")
			or findChildCaseInsensitive(serverStorage, "ProfileStore")
		if found ~= nil then
			return (require :: any)(found)
		end
	end
	local repStorage = if internal ~= nil and type(internal.getReplicatedStorage) == "function"
		then (internal.getReplicatedStorage :: any)()
		else nil
	if repStorage ~= nil then
		local pkgs = findChildCaseInsensitive(repStorage, "Packages")
		if findChildCaseInsensitive(pkgs, "ProfileStore") ~= nil then
			error(
				"RoGrid (@rogrid/profilestore): found ProfileStore in ReplicatedStorage.Packages; move it to ServerPackages so server DataStore code is not replicated to clients, or pass { lib = ... }",
				3
			)
		end
	end
	error(
		"RoGrid (@rogrid/profilestore): could not find ProfileStore in ServerStorage.ServerPackages; install it via Wally/Pesde, place it in ServerPackages/, or pass { lib = require(...) }",
		3
	)
end

local function bindWithProfiles<T>(
	state: RoGrid.SavedStateHandle<T>,
	store: any,
	opts: ProfileStoreBindOptions?,
	activeProfiles: { [Player]: any }
): ProfileStoreBinding
	assert(
		type(state) == "table" and (state :: any).kind == "savedState",
		"RoGrid (@rogrid/profilestore): expected a RoGrid.savedState handle as the 1st argument"
	)
	assert(
		type(store) == "table" and type(store.StartSessionAsync) == "function",
		"RoGrid (@rogrid/profilestore): expected a ProfileStore store with StartSessionAsync as the 2nd argument"
	)
	if opts ~= nil then
		assert(type(opts) == "table", "RoGrid (@rogrid/profilestore): options must be a table")
		assertOptionalFn("key", opts.key)
		assertOptionalFn("beforeAttach", opts.beforeAttach)
		assertOptionalFn("onAttached", opts.onAttached)
		assertOptionalFn("onSessionEnd", opts.onSessionEnd)
	end
	assert(
		not boundStates[state],
		"RoGrid (@rogrid/profilestore): this savedState handle is already bound"
	)
	assert(
		not boundStores[store],
		"RoGrid (@rogrid/profilestore): this ProfileStore store is already bound"
	)
	boundStates[state] = true
	boundStores[store] = true

	local keyFn: any = if opts ~= nil then opts.key else nil
	local beforeAttach: any = if opts ~= nil then opts.beforeAttach else nil
	local onAttached: any = if opts ~= nil then opts.onAttached else nil
	local onSessionEnd: any = if opts ~= nil then opts.onSessionEnd else nil
	local loadFailMsg = if opts ~= nil and type(opts.loadFailMessage) == "string"
		then opts.loadFailMessage
		else DEFAULT_LOAD_FAIL_MSG
	local sessionEndMsg = if opts ~= nil and type(opts.sessionEndMessage) == "string"
		then opts.sessionEndMessage
		else DEFAULT_SESSION_END_MSG

	local storeObj: any = store

	RoGrid.onPlayer(function(player: Player): RoGrid.Cleanable?
		local left = false
		RoGrid.onLeave(player, function()
			left = true
		end)

		if not isPlayerConnected(player, left) then
			return nil
		end

		local profileKey: any
		if keyFn ~= nil then
			local okKey, resolvedKey: any = pcall(keyFn, player)
			if not okKey or type(resolvedKey) ~= "string" then
				logWarn(
					string.format(
						"[RoGrid/profilestore] key function failed for %s: %s",
						tostring(player.Name),
						tostring(resolvedKey)
					)
				)
				if isPlayerConnected(player, left) then
					player:Kick(loadFailMsg)
				end
				return nil
			end
			profileKey = resolvedKey
		else
			profileKey = "Player_" .. tostring(player.UserId)
		end

		local okLoad, loadedProfile: any = pcall(function(): any
			return storeObj:StartSessionAsync(profileKey, {
				Cancel = function()
					return not isPlayerConnected(player, left)
				end,
			})
		end)
		if not okLoad or loadedProfile == nil then
			if not okLoad then
				logWarn(
					string.format(
						"[RoGrid/profilestore] StartSessionAsync failed for %s: %s",
						tostring(player.Name),
						tostring(loadedProfile)
					)
				)
			end
			if isPlayerConnected(player, left) then
				player:Kick(loadFailMsg)
			end
			return nil
		end

		local profile: any = loadedProfile

		if not isPlayerConnected(player, left) then
			pcall(function()
				profile:EndSession()
			end)
			return nil
		end

		local okAddId, addIdErr: any = pcall(function()
			profile:AddUserId(player.UserId)
		end)
		if not okAddId then
			logWarn(
				string.format(
					"[RoGrid/profilestore] AddUserId failed for %s: %s",
					tostring(player.Name),
					tostring(addIdErr)
				)
			)
			pcall(function()
				profile:EndSession()
			end)
			if isPlayerConnected(player, left) then
				player:Kick(loadFailMsg)
			end
			return nil
		end

		if beforeAttach ~= nil then
			local okBefore, beforeErr: any = pcall(beforeAttach, player, profile)
			if not okBefore then
				logWarn(
					string.format(
						"[RoGrid/profilestore] beforeAttach failed for %s: %s",
						tostring(player.Name),
						tostring(beforeErr)
					)
				)
				pcall(function()
					profile:EndSession()
				end)
				if isPlayerConnected(player, left) then
					player:Kick(loadFailMsg)
				end
				return nil
			end
			if not isPlayerConnected(player, left) then
				pcall(function()
					profile:EndSession()
				end)
				return nil
			end
		end

		local attached = false
		local expectedEnd = false
		local lastSaveReason: any = nil

		if profile.OnLastSave ~= nil then
			profile.OnLastSave:Connect(function(reason: any)
				lastSaveReason = reason
				pcall(state.finalize :: any, player)
			end)
		end

		if profile.OnSessionEnd ~= nil then
			profile.OnSessionEnd:Connect(function()
				local wasUnexpected = attached
					and not left
					and not expectedEnd
					and not isServerClosing()
					and lastSaveReason ~= "Shutdown"
				activeProfiles[player] = nil
				state.detach(player)
				if wasUnexpected and isPlayerConnected(player, left) then
					if onSessionEnd ~= nil then
						local okEnd, endErr: any = pcall(onSessionEnd, player)
						if not okEnd then
							logWarn(
								string.format(
									"[RoGrid/profilestore] onSessionEnd error for %s: %s",
									tostring(player.Name),
									tostring(endErr)
								)
							)
						end
					else
						player:Kick(sessionEndMsg)
					end
				end
			end)
		end

		local ok, reason, detail = state.attach(player, profile.Data, {
			commit = function(nextData: T)
				profile.Data = nextData
			end,
			read = function()
				return profile.Data
			end,
			alive = function()
				return profile:IsActive()
			end,
			release = function()
				if left or isServerClosing() then
					expectedEnd = true
				end
				activeProfiles[player] = nil
				profile:EndSession()
			end,
		})
		if not ok then
			if reason ~= "player_left" then
				logWarn(
					string.format(
						"[RoGrid/profilestore] attach failed for %s (%s): %s",
						tostring(player.Name),
						tostring(reason),
						tostring(detail)
					)
				)
			end
			if reason ~= "player_left" and reason ~= "detached" then
				expectedEnd = true
				pcall(function()
					profile:EndSession()
				end)
			end
			if reason ~= "player_left" and isPlayerConnected(player, left) then
				player:Kick(loadFailMsg)
			end
			return nil
		end

		attached = true
		activeProfiles[player] = profile

		if onAttached ~= nil then
			local okHook, hookErr: any = pcall(onAttached, player, profile)
			if not okHook then
				logWarn(
					string.format(
						"[RoGrid/profilestore] onAttached error for %s: %s",
						tostring(player.Name),
						tostring(hookErr)
					)
				)
			end
		end

		return nil
	end)

	local binding: any = {}
	function binding.getSession(player: Player): any?
		if (player :: any) == binding then
			error("RoGrid (@rogrid/profilestore): use .getSession(player) with a dot (.), not a colon (:)", 2)
		end
		return activeProfiles[player]
	end
	return (table.freeze(binding) :: any) :: ProfileStoreBinding
end

local function bind<T>(
	state: RoGrid.SavedStateHandle<T>,
	storeObj: any,
	opts: ProfileStoreBindOptions?
): ProfileStoreBinding
	local activeProfiles: { [Player]: any } = {}
	return bindWithProfiles(state, storeObj, opts, activeProfiles)
end

local function store<T>(
	name: string,
	defaults: T,
	opts: ProfileStoreOptions?
): ProfileStoreHandle<T>
	assert(
		type(name) == "string" and #name > 0,
		"RoGrid (@rogrid/profilestore): store() expects a non-empty store name string as the 1st argument"
	)
	assert(
		type(defaults) ~= "function",
		"RoGrid (@rogrid/profilestore): store() expects a defaults table as the 2nd argument, not a function"
	)
	if opts ~= nil then
		assert(type(opts) == "table", "RoGrid (@rogrid/profilestore): options must be a table")
		assertOptionalFn("key", opts.key)
		assertOptionalFn("beforeAttach", opts.beforeAttach)
		assertOptionalFn("onAttached", opts.onAttached)
		assertOptionalFn("onSessionEnd", opts.onSessionEnd)
		if opts.mock ~= nil and type(opts.mock) ~= "boolean" and opts.mock ~= "studio" then
			error(
				"RoGrid (@rogrid/profilestore): options.mock must be a boolean or \"studio\"",
				2
			)
		end
	end

	local lib = resolveProfileStoreLib(if opts ~= nil then opts.lib else nil)
	assert(
		type(lib) == "table" and type(lib.New) == "function",
		"RoGrid (@rogrid/profilestore): expected ProfileStore library with .New(name, template)"
	)

	local rawStore = (lib.New :: any)(name, (internal.deepClone :: any)(defaults))
	assert(
		type(rawStore) == "table",
		"RoGrid (@rogrid/profilestore): ProfileStore.New did not return a store table"
	)

	local mockOpt = if opts ~= nil then opts.mock else nil
	local inStudio = isStudioEnv()
	if mockOpt == true and not inStudio then
		error(
			string.format(
				"RoGrid (@rogrid/profilestore): store '%s' has mock = true outside Studio; use mock = \"studio\" or mock = RunService:IsStudio() instead so live player data is never silently dropped",
				name
			),
			2
		)
	end
	local shouldMock = if mockOpt == "studio" then inStudio else mockOpt == true

	local activeStore = rawStore
	if shouldMock then
		assert(
			rawStore.Mock ~= nil,
			"RoGrid (@rogrid/profilestore): ProfileStore store does not expose .Mock"
		)
		activeStore = rawStore.Mock
	end

	local activeProfiles: { [Player]: any } = {}

	local handle = (internal.createSavedState :: any)(
		defaults,
		function(h: any)
			h.store = activeStore
			h.getSession = function(player: Player): any?
				if (player :: any) == h then
					error("RoGrid (@rogrid/profilestore): use .getSession(player) with a dot (.), not a colon (:)", 2)
				end
				return activeProfiles[player]
			end
		end,
		function(h: any)
			bindWithProfiles(h, activeStore, opts :: any, activeProfiles)
		end
	)
	return (handle :: any) :: ProfileStoreHandle<T>
end

return table.freeze({
	store = store,
	bind = bind,
})
