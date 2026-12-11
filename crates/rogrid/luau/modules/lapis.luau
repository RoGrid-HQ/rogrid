--!strict
--!optimize 2

local RoGrid = require("../runtime")
local internal: any = (RoGrid :: any)._internal
local _loadDefaultLib: (() -> any)? = nil

export type LapisBindOptions = {
	key: ((player: Player) -> string)?,
	beforeAttach: ((player: Player, doc: any) -> ())?,
	onAttached: ((player: Player, doc: any) -> ())?,
	beforeClose: ((player: Player, doc: any) -> ())?,
	onSessionEnd: ((player: Player) -> ())?,
	loadFailMessage: string?,
	sessionEndMessage: string?,
}

export type LapisStoreOptions = {
	lib: any?,
	migrations: { any }?,
	validate: ((value: any) -> (boolean, string?))?,
	freezeData: boolean?,
	key: ((player: Player) -> string)?,
	beforeAttach: ((player: Player, doc: any) -> ())?,
	onAttached: ((player: Player, doc: any) -> ())?,
	beforeClose: ((player: Player, doc: any) -> ())?,
	onSessionEnd: ((player: Player) -> ())?,
	loadFailMessage: string?,
	sessionEndMessage: string?,
}

export type LapisBinding = {
	getSession: (player: Player) -> any?,
}

export type LapisStoreHandle<T = any> = RoGrid.SavedStateHandle<T> & {
	collection: any,
	getSession: (player: Player) -> any?,
}

local DEFAULT_LOAD_FAIL_MSG = "Failed to load your saved data. Please rejoin."
local DEFAULT_SESSION_END_MSG = "Your data session ended. Please rejoin."

local boundStates: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any
local boundCollections: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any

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

local function getTask(): any
	if internal ~= nil and type(internal.getTask) == "function" then
		return (internal.getTask :: any)()
	end
	return task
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
			string.format("RoGrid (@rogrid/lapis): options.%s must be a function", name)
		)
	end
end

local function closeDocumentAsync(doc: any, playerName: string)
	local okClose, res: any = pcall(function(): any
		return doc:close()
	end)
	if not okClose then
		logWarn(string.format("[RoGrid/lapis] doc:close() failed for %s: %s", playerName, tostring(res)))
	elseif type(res) == "table" and type(res.catch) == "function" then
		(res.catch :: any)(res, function(err: any)
			logWarn(string.format("[RoGrid/lapis] doc:close() rejected for %s: %s", playerName, tostring(err)))
		end)
	end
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

local function resolveLapisLib(optsLib: any): any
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
		local found = findChildCaseInsensitive(sp, "Lapis")
			or findChildCaseInsensitive(serverStorage, "Lapis")
		if found ~= nil then
			return (require :: any)(found)
		end
	end
	local repStorage = if internal ~= nil and type(internal.getReplicatedStorage) == "function"
		then (internal.getReplicatedStorage :: any)()
		else nil
	if repStorage ~= nil then
		local pkgs = findChildCaseInsensitive(repStorage, "Packages")
		if findChildCaseInsensitive(pkgs, "Lapis") ~= nil then
			error(
				"RoGrid (@rogrid/lapis): found Lapis in ReplicatedStorage.Packages; move it to ServerPackages so server DataStore code is not replicated to clients, or pass { lib = ... }",
				3
			)
		end
	end
	error(
		"RoGrid (@rogrid/lapis): could not find Lapis in ServerStorage.ServerPackages; install it via Wally/Pesde, place it in ServerPackages/, or pass { lib = require(...) }",
		3
	)
end

local function bindWithDocs<T>(
	state: RoGrid.SavedStateHandle<T>,
	collection: any,
	opts: LapisBindOptions?,
	activeDocs: { [Player]: any }
): LapisBinding
	assert(
		type(state) == "table" and (state :: any).kind == "savedState",
		"RoGrid (@rogrid/lapis): expected a RoGrid.savedState handle as the 1st argument"
	)
	assert(
		type(collection) == "table" and type(collection.load) == "function",
		"RoGrid (@rogrid/lapis): expected a Lapis collection with load as the 2nd argument"
	)
	if opts ~= nil then
		assert(type(opts) == "table", "RoGrid (@rogrid/lapis): options must be a table")
		assertOptionalFn("key", opts.key)
		assertOptionalFn("beforeAttach", opts.beforeAttach)
		assertOptionalFn("onAttached", opts.onAttached)
		assertOptionalFn("beforeClose", opts.beforeClose)
		assertOptionalFn("onSessionEnd", opts.onSessionEnd)
	end
	assert(
		not boundStates[state],
		"RoGrid (@rogrid/lapis): this savedState handle is already bound"
	)
	assert(
		not boundCollections[collection],
		"RoGrid (@rogrid/lapis): this Lapis collection is already bound"
	)
	boundStates[state] = true
	boundCollections[collection] = true

	local keyFn: any = if opts ~= nil then opts.key else nil
	local beforeAttach: any = if opts ~= nil then opts.beforeAttach else nil
	local onAttached: any = if opts ~= nil then opts.onAttached else nil
	local beforeCloseOpt: any = if opts ~= nil then opts.beforeClose else nil
	local onSessionEnd: any = if opts ~= nil then opts.onSessionEnd else nil
	local loadFailMsg = if opts ~= nil and type(opts.loadFailMessage) == "string"
		then opts.loadFailMessage
		else DEFAULT_LOAD_FAIL_MSG
	local sessionEndMsg = if opts ~= nil and type(opts.sessionEndMessage) == "string"
		then opts.sessionEndMessage
		else DEFAULT_SESSION_END_MSG

	local collectionObj: any = collection

	RoGrid.onPlayer(function(player: Player): RoGrid.Cleanable?
		local left = false
		RoGrid.onLeave(player, function()
			left = true
		end)

		if not isPlayerConnected(player, left) then
			return nil
		end

		local docKey: any
		if keyFn ~= nil then
			local okKey, resolvedKey: any = pcall(keyFn, player)
			if not okKey or type(resolvedKey) ~= "string" then
				logWarn(
					string.format(
						"[RoGrid/lapis] key function failed for %s: %s",
						tostring(player.Name),
						tostring(resolvedKey)
					)
				)
				if isPlayerConnected(player, left) then
					player:Kick(loadFailMsg)
				end
				return nil
			end
			docKey = resolvedKey
		else
			docKey = "Player_" .. tostring(player.UserId)
		end

		local okLoad, loadedDoc: any = collectionObj:load(docKey, { player.UserId }):await()
		if not okLoad or loadedDoc == nil then
			if not okLoad then
				logWarn(
					string.format(
						"[RoGrid/lapis] collection:load failed for %s: %s",
						tostring(player.Name),
						tostring(loadedDoc)
					)
				)
			end
			if isPlayerConnected(player, left) then
				player:Kick(loadFailMsg)
			end
			return nil
		end

		local doc: any = loadedDoc

		if not isPlayerConnected(player, left) then
			closeDocumentAsync(doc, tostring(player.Name))
			return nil
		end

		local open = true
		local closing = false
		local attached = false
		local sessionEndNotified = false

		local function notifyUnexpectedEnd()
			if sessionEndNotified or not attached or left or isServerClosing() then
				return
			end
			sessionEndNotified = true
			if not isPlayerConnected(player, left) then
				return
			end
			if onSessionEnd ~= nil then
				local okEnd, endErr: any = pcall(onSessionEnd, player)
				if not okEnd then
					logWarn(
						string.format(
							"[RoGrid/lapis] onSessionEnd error for %s: %s",
							tostring(player.Name),
							tostring(endErr)
						)
					)
				end
			else
				player:Kick(sessionEndMsg)
			end
		end

		doc:beforeClose(function()
			closing = true
			if beforeCloseOpt ~= nil then
				local okUserClose, userCloseErr: any = pcall(function()
					if internal ~= nil and type(internal.runSyncNoYield) == "function" then
						(internal.runSyncNoYield :: any)("Lapis.beforeClose", beforeCloseOpt, player, doc)
					else
						beforeCloseOpt(player, doc)
					end
				end)
				if not okUserClose then
					logWarn(
						string.format(
							"[RoGrid/lapis] beforeClose error for %s: %s",
							tostring(player.Name),
							tostring(userCloseErr)
						)
					)
				end
			end
			pcall(state.finalize :: any, player)
			open = false
			activeDocs[player] = nil
			if attached then
				pcall(state.detach :: any, player)
			end
		end)

		if beforeAttach ~= nil then
			local okBefore, beforeErr: any = pcall(beforeAttach, player, doc)
			if not okBefore then
				logWarn(
					string.format(
						"[RoGrid/lapis] beforeAttach failed for %s: %s",
						tostring(player.Name),
						tostring(beforeErr)
					)
				)
				if open and not closing then
					closing = true
					open = false
					closeDocumentAsync(doc, tostring(player.Name))
				end
				if isPlayerConnected(player, left) then
					player:Kick(loadFailMsg)
				end
				return nil
			end
			if not open or closing then
				if isPlayerConnected(player, left) then
					player:Kick(loadFailMsg)
				end
				return nil
			end
			if not isPlayerConnected(player, left) then
				if open and not closing then
					closing = true
					open = false
					closeDocumentAsync(doc, tostring(player.Name))
				end
				return nil
			end
		end

		local ok, reason, detail = state.attach(player, doc:read(), {
			commit = function(nextData: T)
				doc:write(nextData)
			end,
			read = function()
				return doc:read()
			end,
			alive = function()
				return open
			end,
			release = function()
				notifyUnexpectedEnd()
				if not open or closing then
					return
				end
				closing = true
				activeDocs[player] = nil
				local function closeWithRetry(retried: boolean)
					local okCall, closePromise: any = pcall(function(): any
						return doc:close()
					end)
					if not okCall then
						closing = false
						logWarn(
							string.format(
								"[RoGrid/lapis] doc:close() threw for %s: %s",
								tostring(player.Name),
								tostring(closePromise)
							)
						)
						if not retried and open then
							getTask().defer(function()
								if open and not closing then
									closing = true
									closeWithRetry(true)
								end
							end)
						else
							open = false
						end
						return
					end
					if type(closePromise) == "table" and type(closePromise.await) == "function" then
						local okClose, closeErr: any = closePromise:await()
						open = false
						closing = false
						if not okClose then
							logWarn(
								string.format(
									"[RoGrid/lapis] doc:close() failed for %s: %s",
									tostring(player.Name),
									tostring(closeErr)
								)
							)
						end
					else
						open = false
						closing = false
					end
				end
				closeWithRetry(false)
			end,
		})
		if not ok then
			if reason ~= "player_left" then
				logWarn(
					string.format(
						"[RoGrid/lapis] attach failed for %s (%s): %s",
						tostring(player.Name),
						tostring(reason),
						tostring(detail)
					)
				)
			end
			local shouldClose = open and not closing and reason ~= "player_left" and reason ~= "detached"
			open = false
			if shouldClose then
				closing = true
				closeDocumentAsync(doc, tostring(player.Name))
			end
			if reason ~= "player_left" and isPlayerConnected(player, left) then
				player:Kick(loadFailMsg)
			end
			return nil
		end

		attached = true
		activeDocs[player] = doc

		if onAttached ~= nil then
			local okHook, hookErr: any = pcall(onAttached, player, doc)
			if not okHook then
				logWarn(
					string.format(
						"[RoGrid/lapis] onAttached error for %s: %s",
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
			error("RoGrid (@rogrid/lapis): use .getSession(player) with a dot (.), not a colon (:)", 2)
		end
		return activeDocs[player]
	end
	return (table.freeze(binding) :: any) :: LapisBinding
end

local function bind<T>(
	state: RoGrid.SavedStateHandle<T>,
	collection: any,
	opts: LapisBindOptions?
): LapisBinding
	local activeDocs: { [Player]: any } = {}
	return bindWithDocs(state, collection, opts, activeDocs)
end

local function store<T>(
	name: string,
	defaults: T,
	opts: LapisStoreOptions?
): LapisStoreHandle<T>
	assert(
		type(name) == "string" and #name > 0,
		"RoGrid (@rogrid/lapis): store() expects a non-empty collection name string as the 1st argument"
	)
	assert(
		type(defaults) ~= "function",
		"RoGrid (@rogrid/lapis): store() expects a defaults table as the 2nd argument, not a function"
	)
	if opts ~= nil then
		assert(type(opts) == "table", "RoGrid (@rogrid/lapis): options must be a table")
		assertOptionalFn("key", opts.key)
		assertOptionalFn("beforeAttach", opts.beforeAttach)
		assertOptionalFn("onAttached", opts.onAttached)
		assertOptionalFn("beforeClose", opts.beforeClose)
		assertOptionalFn("onSessionEnd", opts.onSessionEnd)
		assertOptionalFn("validate", opts.validate)
		if opts.migrations ~= nil then
			assert(type(opts.migrations) == "table", "RoGrid (@rogrid/lapis): options.migrations must be a table")
		end
	end

	local lib = resolveLapisLib(if opts ~= nil then opts.lib else nil)
	assert(
		type(lib) == "table" and type(lib.createCollection) == "function",
		"RoGrid (@rogrid/lapis): expected Lapis library with .createCollection(name, options)"
	)

	local collectionOpts: { [string]: any } = {
		defaultData = (internal.deepClone :: any)(defaults),
	}
	if opts ~= nil then
		if opts.migrations ~= nil then
			collectionOpts.migrations = opts.migrations
		end
		if opts.validate ~= nil then
			collectionOpts.validate = opts.validate
		end
		if opts.freezeData ~= nil then
			collectionOpts.freezeData = opts.freezeData
		end
	end

	local collection = (lib.createCollection :: any)(name, collectionOpts)
	assert(
		type(collection) == "table" and type(collection.load) == "function",
		"RoGrid (@rogrid/lapis): Lapis.createCollection did not return a collection table"
	)

	local activeDocs: { [Player]: any } = {}

	local handle = (internal.createSavedState :: any)(
		defaults,
		function(h: any)
			h.collection = collection
			h.getSession = function(player: Player): any?
				if (player :: any) == h then
					error("RoGrid (@rogrid/lapis): use .getSession(player) with a dot (.), not a colon (:)", 2)
				end
				return activeDocs[player]
			end
		end,
		function(h: any)
			bindWithDocs(h, collection, opts :: any, activeDocs)
		end
	)
	return (handle :: any) :: LapisStoreHandle<T>
end

return table.freeze({
	store = store,
	bind = bind,
})
