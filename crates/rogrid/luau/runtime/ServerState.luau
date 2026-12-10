--!strict
--!optimize 2

local Types = require("./Types")
local State = require("./State")
local Env = require("./Env")
local Lifecycle = require("./Lifecycle")
local StateWire = require("./StateWire")

Env.registerRuntimeSource(if type(debug) == "table" and type((debug :: any).info) == "function" then (debug :: any).info(1, "s") else nil)

type Validator = Types.Validator
type StateHandle<T> = Types.StateHandle<T>
type PlayerStateHandle<T> = Types.PlayerStateHandle<T>

local ServerState = {}

local activeInspector: any = nil
Env.onInspector(function(inst: any)
	activeInspector = inst
end)

local function validationMessage(
	validator: Validator?,
	value: any,
	fmt: string,
	stateLabel: string
): string?
	if validator ~= nil then
		local ok, err = validator(value)
		if not ok then
			return string.format(fmt, stateLabel, tostring(err))
		end
	end
	return nil
end

local function draftUpdateError(
	ok: boolean,
	ret: any,
	validator: Validator?,
	draft: any,
	stateLabel: string
): any
	if not ok then
		return ret
	end
	if ret ~= nil then
		return "RoGrid: update() mutates the draft in place and must not return a value; use .set() to replace the whole state"
	end
	if validator ~= nil then
		local validOk, validErr = validator(draft)
		if not validOk then
			return string.format(
				"RoGrid: invalid state after %s.update(): %s",
				stateLabel,
				tostring(validErr)
			)
		end
	end
	return nil
end

function ServerState.state<T>(initial: T): StateHandle<T>
	assert(
		type(initial) ~= "function",
		"RoGrid.state expects an initial value directly, not a factory function"
	)

	local current: any = State.deepFreeze(State.deepClone(initial))
	local lastSent: any = current
	local dirty = false
	local inUpdate = false
	local validator: Validator? = nil
	local stateLabel = "state"

	local handle: any = {}
	handle.__rogrid_state = true
	handle.kind = "state" :: "state"

	function handle.get(maybeSelf: any): T
		if maybeSelf == handle then
			error("RoGrid: use state.get() with a dot (.), not a colon (:)", 2)
		end
		return current
	end

	function handle.set(nextState: T)
		if (nextState :: any) == handle then
			error("RoGrid: use state.set(nextState) with a dot (.), not a colon (:)", 2)
		end
		if inUpdate then
			error("RoGrid: cannot call .set() inside .update()", 2)
		end
		local valErr = validationMessage(validator, nextState, "RoGrid: invalid value passed to %s.set(): %s", stateLabel)
		if valErr ~= nil then
			error(valErr, 2)
		end
		local prev = current
		current = State.deepFreeze(State.deepClone(nextState))
		dirty = true
		StateWire.markGlobalDirty()
		if activeInspector ~= nil then
			activeInspector.recordStateMutation("global", stateLabel, nil, prev, current)
		end
	end

	function handle.update(mutator: (draft: T) -> ())
		if (mutator :: any) == handle then
			error("RoGrid: use state.update(fn) with a dot (.), not a colon (:)", 2)
		end
		assert(type(mutator) == "function", "RoGrid: state.update expects a function")
		if inUpdate then
			error("RoGrid: nested/re-entrant .update() on the same state is not allowed", 2)
		end

		local draft = State.deepClone(current)
		inUpdate = true
		local ok, ret = pcall(State.runSyncNoYield, stateLabel .. ".update", mutator, draft)
		inUpdate = false
		local draftErr = draftUpdateError(ok, ret, validator, draft, stateLabel)
		if draftErr ~= nil then
			error(draftErr, 2)
		end

		local prev = current
		current = State.deepFreeze(draft)
		dirty = true
		StateWire.markGlobalDirty()
		if activeInspector ~= nil then
			activeInspector.recordStateMutation("global", stateLabel, nil, prev, current)
		end
	end

	function handle._bind(key: string, validateValue: Validator?)
		stateLabel = key
		validator = validateValue
		local initErr = validationMessage(validator, current, "RoGrid: initial value for %s failed validation: %s", key)
		if initErr ~= nil then
			error(initErr, 2)
		end
		lastSent = current
		dirty = false
		StateWire.globalStates[key] = handle
		if activeInspector ~= nil then
			activeInspector.markStateDirty()
		end
	end

	function handle._getSnapshot(): any
		return current
	end

	function handle._peek(): any
		return current
	end

	function handle._isDirty(): boolean
		return dirty
	end

	function handle._consumePatch(): State.StatePatch?
		dirty = false
		local patch = State.computePatch(lastSent, current)
		lastSent = current
		return patch
	end

	function handle._consumePair(): (any, any)
		dirty = false
		local prev = lastSent
		lastSent = current
		return prev, current
	end

	return table.freeze(handle) :: StateHandle<T>
end

function ServerState.playerState<T>(initial: T): PlayerStateHandle<T>
	assert(
		type(initial) ~= "function",
		"RoGrid.playerState expects an initial value directly, not a factory function"
	)

	type PlayerEntry = {
		current: any,
		lastSent: any,
		dirty: boolean,
		inUpdate: boolean,
	}

	local playerLifecycle = Lifecycle.playerLifecycle
	local defaultTemplate: any = State.deepFreeze(State.deepClone(initial))
	local entries: { [any]: PlayerEntry } = {}
	local validator: Validator? = nil
	local stateLabel = "playerState"

	local handle: any = {}
	handle.__rogrid_state = true
	handle.kind = "playerState" :: "playerState"

	local function assertDotAndPlayer(player: any, methodName: string)
		if player == handle then
			error(
				string.format(
					"RoGrid: use playerState.%s(player, ...) with a dot (.), not a colon (:)",
					methodName
				),
				3
			)
		end
		if player == nil or not Env.checkInstanceClass(player, "Player") then
			error(
				string.format("RoGrid: %s.%s expects a Player as its first argument", stateLabel, methodName),
				3
			)
		end
	end

	local function ensureEntry(player: any): PlayerEntry?
		local existing = entries[player]
		if existing ~= nil then
			return existing
		end
		if not Lifecycle.isPlayerCurrentlyInGame(player) then
			return nil
		end
		local entry: PlayerEntry = {
			current = defaultTemplate,
			lastSent = nil,
			dirty = false,
			inUpdate = false,
		}
		entries[player] = entry
		playerLifecycle[player] = "active"
		if activeInspector ~= nil then
			activeInspector.markStateDirty()
		end
		return entry
	end

	local function resolveWritableEntry(player: any, methodName: string): PlayerEntry?
		if
			playerLifecycle[player] == "leaving"
			or (entries[player] == nil and not Lifecycle.isPlayerCurrentlyInGame(player))
		then
			Env.logWarn(
				string.format(
					"[RoGrid] Ignoring %s.%s() for player '%s' who has already left",
					stateLabel,
					methodName,
					tostring(player)
				)
			)
			return nil
		end
		local entry = ensureEntry(player)
		if entry == nil then
			Env.logWarn(
				string.format(
					"[RoGrid] Ignoring %s.%s() for player '%s' who has already left",
					stateLabel,
					methodName,
					tostring(player)
				)
			)
			return nil
		end
		return entry
	end

	function handle.get(player: any): T
		assertDotAndPlayer(player, "get")
		local existing = entries[player]
		if existing ~= nil then
			return existing.current
		end
		local entry = ensureEntry(player)
		if entry == nil then
			error(
				string.format(
					"RoGrid: cannot read %s for player '%s' who has already left",
					stateLabel,
					tostring(player)
				),
				2
			)
		end
		return entry.current
	end

	function handle.set(player: any, nextState: T)
		assertDotAndPlayer(player, "set")
		local entry = resolveWritableEntry(player, "set")
		if entry == nil then
			return
		end
		if entry.inUpdate then
			error("RoGrid: cannot call .set() inside .update()", 2)
		end
		local valErr = validationMessage(validator, nextState, "RoGrid: invalid value passed to %s.set(): %s", stateLabel)
		if valErr ~= nil then
			error(valErr, 2)
		end
		local prev = entry.current
		entry.current = State.deepFreeze(State.deepClone(nextState))
		entry.dirty = true
		StateWire.markPlayerDirty()
		if activeInspector ~= nil then
			activeInspector.recordStateMutation("player", stateLabel, player, prev, entry.current)
		end
	end

	function handle.update(player: any, mutator: (draft: T) -> ())
		assertDotAndPlayer(player, "update")
		assert(type(mutator) == "function", "RoGrid: playerState.update expects a function")
		local entry = resolveWritableEntry(player, "update")
		if entry == nil then
			return
		end
		if entry.inUpdate then
			error("RoGrid: nested/re-entrant .update() on the same state is not allowed", 2)
		end

		local draft = State.deepClone(entry.current)
		entry.inUpdate = true
		local ok, ret = pcall(State.runSyncNoYield, stateLabel .. ".update", mutator, draft)
		entry.inUpdate = false
		local draftErr = draftUpdateError(ok, ret, validator, draft, stateLabel)
		if draftErr ~= nil then
			error(draftErr, 2)
		end

		local prev = entry.current
		entry.current = State.deepFreeze(draft)
		entry.dirty = true
		StateWire.markPlayerDirty()
		if activeInspector ~= nil then
			activeInspector.recordStateMutation("player", stateLabel, player, prev, entry.current)
		end
	end

	function handle._bind(key: string, validateValue: Validator?)
		stateLabel = key
		validator = validateValue
		if validator ~= nil then
			local initErr = validationMessage(validator, defaultTemplate, "RoGrid: initial value for %s failed validation: %s", key)
			if initErr ~= nil then
				error(initErr, 2)
			end
			for p, entry in pairs(entries) do
				local eOk, eErr = validator(entry.current)
				if not eOk then
					error(
						string.format(
							"RoGrid: pre-bound state for player '%s' in %s failed validation: %s",
							tostring(p),
							key,
							tostring(eErr)
						),
						2
					)
				end
			end
		end
		StateWire.playerStates[key] = handle
		if activeInspector ~= nil then
			activeInspector.markStateDirty()
		end
	end

	function handle._getSnapshotForPlayer(player: any): any
		local entry = ensureEntry(player)
		if entry == nil then
			return nil
		end
		entry.lastSent = entry.current
		entry.dirty = false
		return entry.current
	end

	function handle._peekAll(): { { player: any, value: any } }
		local list: { { player: any, value: any } } = {}
		for player, entry in pairs(entries) do
			table.insert(list, { player = player, value = entry.current })
		end
		return list
	end

	function handle._collectDirtyPatches(
		key: string,
		hydrated: { [any]: boolean },
		outBatches: { [any]: { any } }
	)
		for player, entry in pairs(entries) do
			if entry.dirty and hydrated[player] and playerLifecycle[player] ~= "leaving" then
				entry.dirty = false
				local patch = if entry.lastSent == nil
					then { replace = true, value = State.deepClone(entry.current) }
					else State.computePatch(entry.lastSent, entry.current)
				entry.lastSent = entry.current
				if patch ~= nil then
					local batch = outBatches[player]
					if batch == nil then
						batch = {}
						outBatches[player] = batch
					end
					table.insert(batch, {
						scope = "player",
						key = key,
						replace = patch.replace,
						value = patch.value,
						set = patch.set,
						remove = patch.remove,
					})
				end
			end
		end
	end

	function handle._collectDirtyPlayers(
		hydrated: { [any]: boolean },
		outSet: { [any]: boolean }
	)
		for player, entry in pairs(entries) do
			if entry.dirty and hydrated[player] and playerLifecycle[player] ~= "leaving" then
				outSet[player] = true
			end
		end
	end

	function handle._consumePairForPlayer(player: any): (boolean, any, any)
		local entry = entries[player]
		if entry == nil or not entry.dirty then
			return false, nil, nil
		end
		entry.dirty = false
		local prev = entry.lastSent
		entry.lastSent = entry.current
		return true, prev, entry.current
	end

	function handle._dropPlayer(player: any)
		entries[player] = nil
	end

	return table.freeze(handle) :: PlayerStateHandle<T>
end

return table.freeze(ServerState)
