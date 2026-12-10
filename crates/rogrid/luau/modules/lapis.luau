--!strict
--!optimize 2

local RoGrid = require("../runtime")
local internal: any = (RoGrid :: any)._internal

export type LapisBindOptions = {
	key: ((player: Player) -> string)?,
	beforeAttach: ((player: Player, doc: any) -> ())?,
	onAttached: ((player: Player, doc: any) -> ())?,
	beforeClose: ((player: Player, doc: any) -> ())?,
	loadFailMessage: string?,
}

export type LapisBinding = {
	getSession: (player: Player) -> any?,
}

local DEFAULT_LOAD_FAIL_MSG = "Failed to load your saved data. Please rejoin."

local boundStates: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any
local boundCollections: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any

local function logWarn(msg: string)
	if internal ~= nil and type(internal.logWarn) == "function" then
		(internal.logWarn :: any)(msg)
	else
		warn(msg)
	end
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

local function bind<T>(
	state: RoGrid.SavedStateHandle<T>,
	collection: any,
	opts: LapisBindOptions?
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
	local loadFailMsg = if opts ~= nil and type(opts.loadFailMessage) == "string"
		then opts.loadFailMessage
		else DEFAULT_LOAD_FAIL_MSG

	local activeDocs: { [Player]: any } = {}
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

		doc:beforeClose(function()
			closing = true
			if beforeCloseOpt ~= nil then
				local okUserClose, userCloseErr: any = pcall(beforeCloseOpt, player, doc)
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
				if not open or closing then
					return
				end
				closing = true
				activeDocs[player] = nil
				local okClose, closeErr: any = doc:close():await()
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

	local binding: LapisBinding = {
		getSession = function(player: Player): any?
			return activeDocs[player]
		end,
	}
	return (table.freeze(binding) :: any) :: LapisBinding
end

return table.freeze({
	bind = bind,
})
