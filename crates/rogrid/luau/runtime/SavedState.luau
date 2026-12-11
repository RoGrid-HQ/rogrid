--!strict
--!optimize 2

local Types = require("./Types")
local State = require("./State")
local Env = require("./Env")
local Lifecycle = require("./Lifecycle")
local StateWire = require("./StateWire")

Env.registerRuntimeSource(if type(debug) == "table" and type((debug :: any).info) == "function" then (debug :: any).info(1, "s") else nil)

type Validator = Types.Validator
type SavedStateStatus = Types.SavedStateStatus
type SavedStateAttachReason = Types.SavedStateAttachReason
type SavedStateBinding<T> = Types.SavedStateBinding<T>
type SavedStateHandle<T> = Types.SavedStateHandle<T>
type MirrorStateHandle<T> = Types.MirrorStateHandle<T>

local SavedState = {}

local releasedSessions: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any
local inFlightReleases = 0
local activeInspector: any = nil

Env.onInspector(function(inst: any)
	activeInspector = inst
end)

Env.onReset(function()
	table.clear(releasedSessions)
	inFlightReleases = 0
end)

function SavedState.getInFlightReleases(): number
	return inFlightReleases
end

local function clonePlainData(
	value: any,
	seen: { [any]: boolean },
	depth: number
): (boolean, any)
	if type(value) ~= "table" then
		return true, value
	end
	if depth > 32 then
		return false, "exceeded maximum nesting depth (32)"
	end
	if getmetatable(value) ~= nil then
		return false, "expected plain table without metatable (DataStore-safe)"
	end
	if seen[value] then
		return false, "circular table reference is not DataStore-safe"
	end
	seen[value] = true
	local out: { [any]: any } = {}
	for k, v in pairs(value) do
		local okV, clonedV = clonePlainData(v, seen, depth + 1)
		if not okV then
			seen[value] = nil
			return false, clonedV
		end
		out[k] = clonedV
	end
	seen[value] = nil
	return true, out
end

local function invokeReleaseOnce(releaseFn: (() -> ())?, token: any, label: string)
	if releaseFn == nil then
		return
	end
	if token ~= nil then
		if releasedSessions[token] then
			return
		end
		releasedSessions[token] = true
	end
	inFlightReleases += 1
	Env.getTask().spawn(function()
		local ok, err = pcall(releaseFn)
		inFlightReleases -= 1
		if not ok then
			Env.logWarn(string.format("[RoGrid] Error in %s release(): %s", label, tostring(err)))
		end
	end)
end

local function detachSessionStores(player: any, sessionToken: any, skipFinalize: boolean): boolean
	local playerStates = StateWire.playerStates
	if not skipFinalize then
		for _, ps in pairs(playerStates) do
			if
				ps._hasSessionToken ~= nil
				and ps._hasSessionToken(player, sessionToken)
				and ps._finalizeForDetach ~= nil
			then
				ps._finalizeForDetach(player)
			end
		end
	end
	local matched = false
	local pendingReleases: { { fn: () -> (), token: any } } = {}
	for _, ps in pairs(playerStates) do
		if
			ps._hasSessionToken ~= nil
			and ps._hasSessionToken(player, sessionToken)
			and ps._lockForDetach ~= nil
		then
			matched = true
			local relFn, relTok = ps._lockForDetach(player)
			if relFn ~= nil then
				table.insert(pendingReleases, { fn = relFn, token = relTok })
			end
		end
	end
	for _, item in ipairs(pendingReleases) do
		invokeReleaseOnce(item.fn, item.token, "savedState")
	end
	return matched
end

local function attachManagedWireMethods(handle: any, entries: { [any]: any })
	local playerLifecycle = Lifecycle.playerLifecycle

	function handle._getManagedSnapshotForPlayer(player: any): (boolean, any)
		local entry = entries[player]
		if entry == nil or entry.status == "detached" then
			return false, nil
		end
		entry.lastSent = entry.current
		entry.wireOp = nil
		return true, entry.current
	end

	function handle._getSnapshotForPlayer(player: any): any
		local hasVal, val = handle._getManagedSnapshotForPlayer(player)
		return if hasVal then val else nil
	end

	function handle._peekAll(): { { player: any, value: any, status: string? } }
		local list: { { player: any, value: any, status: string? } } = {}
		for player, entry in pairs(entries) do
			if entry.current ~= nil and entry.status ~= "detached" then
				table.insert(list, { player = player, value = entry.current, status = "attached" })
			end
		end
		return list
	end

	function handle._collectTrackedPlayers(seen: { [any]: boolean }, out: { any })
		for player, entry in pairs(entries) do
			if entry.status ~= "detached" and not seen[player] then
				seen[player] = true
				table.insert(out, player)
			end
		end
	end

	function handle._collectDirtyPatches(
		key: string,
		hydrated: { [any]: boolean },
		outBatches: { [any]: { any } }
	)
		for player, entry in pairs(entries) do
			if entry.wireOp ~= nil and hydrated[player] and playerLifecycle[player] ~= "leaving" then
				local op = entry.wireOp
				entry.wireOp = nil
				if op == "detach" then
					entry.lastSent = nil
					local batch = outBatches[player]
					if batch == nil then
						batch = {}
						outBatches[player] = batch
					end
					table.insert(batch, {
						scope = "player",
						key = key,
						managedOp = "detach",
					})
				elseif op == "attach" then
					entry.lastSent = entry.current
					local batch = outBatches[player]
					if batch == nil then
						batch = {}
						outBatches[player] = batch
					end
					table.insert(batch, {
						scope = "player",
						key = key,
						managedOp = "attach",
						replace = true,
						value = State.deepClone(entry.current),
					})
				elseif op == "delta" then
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
							managedOp = "delta",
							replace = patch.replace,
							value = patch.value,
							set = patch.set,
							remove = patch.remove,
						})
					end
				end
			end
		end
	end

	function handle._collectDirtyPlayers(
		hydrated: { [any]: boolean },
		outSet: { [any]: boolean }
	)
		for player, entry in pairs(entries) do
			if entry.wireOp ~= nil and hydrated[player] and playerLifecycle[player] ~= "leaving" then
				outSet[player] = true
			end
		end
	end

	function handle._consumeManagedForPlayer(player: any): (("attach" | "delta" | "detach")?, any, any)
		local entry = entries[player]
		if entry == nil or entry.wireOp == nil then
			return nil, nil, nil
		end
		local op = entry.wireOp
		entry.wireOp = nil
		if op == "detach" then
			local prev = entry.lastSent
			entry.lastSent = nil
			return "detach", prev, nil
		elseif op == "attach" then
			entry.lastSent = entry.current
			return "attach", nil, entry.current
		else
			local prev = entry.lastSent
			entry.lastSent = entry.current
			return "delta", prev, entry.current
		end
	end

	function handle._restoreManagedOpForPlayer(
		player: any,
		op: "attach" | "delta" | "detach",
		prevLastSent: any
	)
		local entry = entries[player]
		if entry == nil then
			return
		end
		if op == "attach" then
			entry.lastSent = nil
			entry.wireOp = "attach"
		elseif op == "detach" then
			entry.lastSent = prevLastSent
			entry.wireOp = "detach"
		elseif op == "delta" and entry.wireOp ~= "attach" and entry.wireOp ~= "detach" then
			entry.lastSent = prevLastSent
			entry.wireOp = "delta"
		end
	end

	function handle._consumePairForPlayer(player: any): (boolean, any, any)
		local op, prev, cur = handle._consumeManagedForPlayer(player)
		return op ~= nil, prev, cur
	end
end

local function assertManagedDotAndPlayer(
	handle: any,
	kindName: string,
	stateLabel: string,
	player: any,
	methodName: string
)
	if player == handle then
		error(
			string.format(
				"RoGrid: use %s.%s(player, ...) with a dot (.), not a colon (:)",
				kindName,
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

local function returnFalse(): boolean
	return false
end

local function createSavedStateInternal<T>(
	defaults: T,
	configure: ((handle: any) -> ())?,
	onBound: ((handle: any) -> ())?
): SavedStateHandle<T>
	assert(
		type(defaults) ~= "function",
		"RoGrid.savedState expects a defaults value directly, not a factory function"
	)

	type SavedEntry = {
		status: "attached" | "detaching" | "detached",
		current: any,
		lastSent: any,
		wireOp: ("attach" | "delta" | "detach")?,
		busy: boolean,
		commit: (nextState: any) -> (),
		read: (() -> any)?,
		alive: () -> boolean,
		release: () -> (),
		releaseToken: any,
		finalized: boolean,
		released: boolean,
	}

	local departedPlayers = Lifecycle.departedPlayers
	local defaultTemplate: any = State.deepFreeze(State.deepClone(defaults))
	local entries: { [any]: SavedEntry } = {}
	local beforeDetachHooks: { [any]: { () -> () } } = {}
	local validator: Validator? = nil
	local reconcileShape: any = nil
	local bound = false
	local stateLabel = "savedState"

	local handle: any = {}
	handle.__rogrid_state = true
	handle.kind = "savedState" :: "savedState"
	handle.managed = true

	local function checkAliveSync(aliveFn: () -> boolean): (boolean, boolean, any)
		local ok, res = pcall(State.runSyncNoYield, stateLabel .. ".alive", aliveFn)
		if not ok then
			return false, false, res
		end
		return true, res == true, res
	end

	local function runFinalizeHooks(player: any, entry: SavedEntry)
		if entry.finalized then
			return
		end
		entry.finalized = true
		local hooks = beforeDetachHooks[player]
		beforeDetachHooks[player] = nil
		if hooks == nil or #hooks == 0 then
			return
		end
		local aliveOk, isAlive = checkAliveSync(entry.alive)
		if not aliveOk or not isAlive then
			Env.logWarn(
				string.format(
					"[RoGrid] Skipping %d beforeDetach hook(s) for %s (player '%s'): session is no longer alive",
					#hooks,
					stateLabel,
					tostring(player)
				)
			)
			return
		end
		local snapshot = table.clone(hooks)
		for i = 1, #snapshot do
			local okHook, errHook =
				pcall(State.runSyncNoYield, stateLabel .. ".beforeDetach", snapshot[i])
			if not okHook then
				Env.logWarn(
					string.format(
						"[RoGrid] Error in beforeDetach hook for %s (player '%s'): %s",
						stateLabel,
						tostring(player),
						tostring(errHook)
					)
				)
			end
		end
	end

	local function lockEntry(player: any): ((() -> ())?, any)
		local entry = entries[player]
		beforeDetachHooks[player] = nil
		if entry == nil then
			-- M2: Do not allocate a tombstone after `_dropPlayer` has already run for a departed player.
			if departedPlayers[player] == true then
				return nil, nil
			end
			entries[player] = {
				status = "detached",
				current = nil,
				lastSent = nil,
				wireOp = nil,
				busy = false,
				commit = Env.noop :: any,
				read = nil,
				alive = returnFalse,
				release = Env.noop,
				releaseToken = nil,
				finalized = true,
				released = true,
			}
			return nil, nil
		end
		if entry.status == "detached" then
			return nil, nil
		end
		local prevLastSent = entry.lastSent
		entry.status = "detached"
		entry.current = nil
		if prevLastSent ~= nil then
			entry.wireOp = "detach"
			StateWire.markPlayerDirty()
		else
			entry.wireOp = nil
		end
		if activeInspector ~= nil then
			pcall(activeInspector.markStateDirty)
		end
		if not entry.released then
			entry.released = true
			return entry.release, entry.releaseToken
		end
		return nil, nil
	end

	local function requireWritableEntry(player: any): SavedEntry
		local entry = entries[player]
		if entry == nil then
			if departedPlayers[player] == true then
				error(
					string.format(
						"RoGrid: cannot write %s for player '%s' after detach() (status: detached)",
						stateLabel,
						tostring(player)
					),
					3
				)
			end
			error(
				string.format(
					"RoGrid: cannot write %s for player '%s' before attach() (status: pending)",
					stateLabel,
					tostring(player)
				),
				3
			)
		end
		if entry.status == "detached" then
			error(
				string.format(
					"RoGrid: cannot write %s for player '%s' after detach() (status: detached)",
					stateLabel,
					tostring(player)
				),
				3
			)
		end
		if entry.busy then
			error(
				string.format(
					"RoGrid: nested/re-entrant write to %s for player '%s' is not allowed",
					stateLabel,
					tostring(player)
				),
				3
			)
		end
		return entry
	end

	function handle.status(player: any): SavedStateStatus
		assertManagedDotAndPlayer(handle, "savedState", stateLabel, player, "status")
		local entry = entries[player]
		if entry == nil then
			return if departedPlayers[player] == true then "detached" else "pending"
		end
		if entry.status == "detached" then
			return "detached"
		end
		return "attached"
	end

	function handle.canWrite(player: any): boolean
		assertManagedDotAndPlayer(handle, "savedState", stateLabel, player, "canWrite")
		local entry = entries[player]
		if entry == nil or entry.status == "detached" or entry.busy then
			return false
		end
		local aliveOk, isAlive = checkAliveSync(entry.alive)
		return aliveOk and isAlive
	end

	function handle.get(player: any): T
		assertManagedDotAndPlayer(handle, "savedState", stateLabel, player, "get")
		local entry = entries[player]
		if entry == nil then
			if departedPlayers[player] == true then
				error(
					string.format(
						"RoGrid: cannot read %s for player '%s' after detach() (status: detached)",
						stateLabel,
						tostring(player)
					),
					2
				)
			end
			error(
				string.format(
					"RoGrid: cannot read %s for player '%s' before attach() (status: pending)",
					stateLabel,
					tostring(player)
				),
				2
			)
		end
		if entry.status == "detached" then
			error(
				string.format(
					"RoGrid: cannot read %s for player '%s' after detach() (status: detached)",
					stateLabel,
					tostring(player)
				),
				2
			)
		end
		return entry.current
	end

	function handle.attach(
		player: any,
		loadedData: any,
		binding: SavedStateBinding<T>
	): (boolean, SavedStateAttachReason?, string?)
		assertManagedDotAndPlayer(handle, "savedState", stateLabel, player, "attach")
		if not bound then
			error(
				string.format(
					"RoGrid: %s.attach() cannot be called before server startup binds the module",
					stateLabel
				),
				2
			)
		end
		assert(
			type(binding) == "table",
			string.format("RoGrid: %s.attach expects a binding table as its 3rd argument", stateLabel)
		)
		assert(
			type(binding.commit) == "function",
			string.format("RoGrid: %s.attach binding.commit must be a function", stateLabel)
		)
		if binding.read ~= nil then
			assert(
				type(binding.read) == "function",
				string.format("RoGrid: %s.attach binding.read must be a function", stateLabel)
			)
		end

		local aliveFn: () -> boolean
		local releaseFn: () -> ()
		local sharedToken: any = nil
		if binding.session ~= nil then
			assert(
				type(binding.session) == "table",
				string.format("RoGrid: %s.attach binding.session must be a table", stateLabel)
			)
			assert(
				type(binding.session.alive) == "function",
				string.format("RoGrid: %s.attach binding.session.alive must be a function", stateLabel)
			)
			assert(
				type(binding.session.release) == "function",
				string.format("RoGrid: %s.attach binding.session.release must be a function", stateLabel)
			)
			aliveFn = binding.session.alive
			releaseFn = binding.session.release
			sharedToken = binding.session
		else
			assert(
				type(binding.alive) == "function",
				string.format("RoGrid: %s.attach requires binding.alive or binding.session", stateLabel)
			)
			assert(
				type(binding.release) == "function",
				string.format("RoGrid: %s.attach requires binding.release or binding.session", stateLabel)
			)
			aliveFn = binding.alive :: () -> boolean
			releaseFn = binding.release :: () -> ()
		end

		local existing = entries[player]
		if existing ~= nil then
			if existing.status == "attached" or existing.status == "detaching" then
				return false, "already_attached", "player is already attached"
			end
			if sharedToken ~= nil then
				if not detachSessionStores(player, sharedToken, false) then
					invokeReleaseOnce(releaseFn, sharedToken, stateLabel)
				end
			else
				invokeReleaseOnce(releaseFn, sharedToken, stateLabel)
			end
			return false, "detached", "player session was already detached"
		end

		if Lifecycle.isPlayerDeparted(player) or not Lifecycle.isPlayerCurrentlyInGame(player) then
			invokeReleaseOnce(releaseFn, sharedToken, stateLabel)
			return false, "player_left", "player has already left"
		end

		local aliveOk, isAlive, aliveRes = checkAliveSync(aliveFn)
		if not aliveOk or not isAlive then
			return false,
				"session_dead",
				if not aliveOk then tostring(aliveRes) else "binding.alive() returned false"
		end

		local cloneOk, clonedOrErr = clonePlainData(loadedData, {}, 0)
		if not cloneOk then
			return false, "invalid_data", tostring(clonedOrErr)
		end
		local candidate = clonedOrErr
		if reconcileShape ~= nil and type(candidate) == "table" and type(defaultTemplate) == "table" then
			State.reconcileRecord(candidate, defaultTemplate, reconcileShape)
		end
		if validator ~= nil then
			local validOk, validErr = validator(candidate)
			if not validOk then
				return false, "invalid_data", tostring(validErr)
			end
		end

		local frozen = State.deepFreeze(candidate)

		local aliveOk2, isAlive2, aliveRes2 = checkAliveSync(aliveFn)
		if not aliveOk2 or not isAlive2 then
			return false,
				"session_dead",
				if not aliveOk2 then tostring(aliveRes2) else "binding.alive() returned false"
		end

		local commitOk, commitErr =
			pcall(State.runSyncNoYield, stateLabel .. ".commit", binding.commit, frozen)
		if not commitOk then
			return false, "commit_failed", tostring(commitErr)
		end

		if Lifecycle.isPlayerDeparted(player) then
			invokeReleaseOnce(releaseFn, sharedToken, stateLabel)
			return false, "player_left", "player left during attach"
		end

		local entry: SavedEntry = {
			status = "attached",
			current = frozen,
			lastSent = nil,
			wireOp = "attach",
			busy = false,
			commit = binding.commit,
			read = binding.read,
			alive = aliveFn,
			release = releaseFn,
			releaseToken = nil,
			finalized = false,
			released = false,
		}
		entry.releaseToken = if sharedToken ~= nil then sharedToken else entry
		entries[player] = entry
		StateWire.markPlayerDirty()
		if activeInspector ~= nil then
			pcall(activeInspector.markStateDirty)
		end
		return true, nil, nil
	end

	local function detachEntryOrSession(player: any, entry: SavedEntry, skipFinalize: boolean)
		if entry.releaseToken ~= nil and entry.releaseToken ~= entry then
			detachSessionStores(player, entry.releaseToken, skipFinalize)
			return
		end
		if not skipFinalize then
			handle._finalizeForDetach(player)
		end
		local relFn, relTok = lockEntry(player)
		invokeReleaseOnce(relFn, relTok, stateLabel)
	end

	local function commitValidatedWrite(
		player: any,
		entry: SavedEntry,
		nextFrozen: any,
		skipIfEqual: boolean
	): string?
		local function detachedMsg(phase: string): string?
			if entries[player] ~= entry or entry.status == "detached" then
				entry.busy = false
				return string.format(
					"RoGrid: %s for player '%s' was detached during %s; write discarded",
					stateLabel,
					tostring(player),
					phase
				)
			end
			return nil
		end

		local detErr = detachedMsg("write")
		if detErr ~= nil then
			return detErr
		end
		local aliveOk, isAlive, aliveRes = checkAliveSync(entry.alive)
		detErr = detachedMsg("write")
		if detErr ~= nil then
			return detErr
		end
		if not aliveOk or not isAlive then
			entry.busy = false
			detachEntryOrSession(player, entry, true)
			return string.format(
				"RoGrid: refused write to %s for player '%s' because DataStore session is no longer alive (store detached)%s",
				stateLabel,
				tostring(player),
				if not aliveOk then ": " .. tostring(aliveRes) else ""
			)
		end

		if entry.read ~= nil then
			local readOk, backedVal = pcall(State.runSyncNoYield, stateLabel .. ".read", entry.read)
			detErr = detachedMsg("write")
			if detErr ~= nil then
				return detErr
			end
			if not readOk then
				entry.busy = false
				detachEntryOrSession(player, entry, true)
				return string.format(
					"RoGrid: %s binding.read() failed for player '%s' (store detached): %s",
					stateLabel,
					tostring(player),
					tostring(backedVal)
				)
			end
			if backedVal ~= entry.current then
				entry.busy = false
				detachEntryOrSession(player, entry, true)
				return string.format(
					"RoGrid: detected out-of-band mutation of %s for player '%s' (DataStore value diverged from RoGrid snapshot, store detached); mutate only via savedState.set/update",
					stateLabel,
					tostring(player)
				)
			end
		end

		if skipIfEqual and State.deepEqual(entry.current, nextFrozen) then
			entry.busy = false
			return nil
		end

		local commitOk, commitErr =
			pcall(State.runSyncNoYield, stateLabel .. ".commit", entry.commit, nextFrozen)
		detErr = detachedMsg("commit()")
		if detErr ~= nil then
			return detErr
		end
		if not commitOk then
			entry.busy = false
			detachEntryOrSession(player, entry, true)
			return string.format(
				"RoGrid: commit() failed for %s (player '%s', store detached): %s",
				stateLabel,
				tostring(player),
				tostring(commitErr)
			)
		end

		local prev = entry.current
		entry.current = nextFrozen
		if entry.wireOp ~= "attach" then
			entry.wireOp = "delta"
		end
		StateWire.markPlayerDirty()
		entry.busy = false
		if activeInspector ~= nil then
			pcall(activeInspector.recordStateMutation, "player", stateLabel, player, prev, nextFrozen)
		end
		return nil
	end

	function handle.set(player: any, nextState: T)
		assertManagedDotAndPlayer(handle, "savedState", stateLabel, player, "set")
		local entry = requireWritableEntry(player)
		entry.busy = true
		if validator ~= nil then
			local ok, err = validator(nextState)
			if not ok then
				entry.busy = false
				error(
					string.format("RoGrid: invalid value passed to %s.set(): %s", stateLabel, tostring(err)),
					2
				)
			end
		end
		local nextFrozen = State.deepFreeze(State.deepClone(nextState))
		local writeErr = commitValidatedWrite(player, entry, nextFrozen, false)
		if writeErr ~= nil then
			error(writeErr, 2)
		end
	end

	function handle.update(player: any, mutator: (draft: T) -> ())
		assertManagedDotAndPlayer(handle, "savedState", stateLabel, player, "update")
		assert(type(mutator) == "function", "RoGrid: savedState.update expects a function")
		local entry = requireWritableEntry(player)

		local draft = State.deepClone(entry.current)
		entry.busy = true
		local ok, ret = pcall(State.runSyncNoYield, stateLabel .. ".update", mutator, draft)
		if not ok then
			entry.busy = false
			error(ret, 2)
		end
		if ret ~= nil then
			entry.busy = false
			error(
				"RoGrid: update() mutates the draft in place and must not return a value; use .set() to replace the whole state",
				2
			)
		end
		if validator ~= nil then
			local validOk, validErr = validator(draft)
			if not validOk then
				entry.busy = false
				error(
					string.format("RoGrid: invalid state after %s.update(): %s", stateLabel, tostring(validErr)),
					2
				)
			end
		end
		local nextFrozen = State.deepFreeze(draft)
		local writeErr = commitValidatedWrite(player, entry, nextFrozen, true)
		if writeErr ~= nil then
			error(writeErr, 2)
		end
	end

	function handle.beforeDetach(player: any, fn: () -> ()): () -> ()
		assertManagedDotAndPlayer(handle, "savedState", stateLabel, player, "beforeDetach")
		assert(type(fn) == "function", "RoGrid: savedState.beforeDetach expects a function")
		local entry = entries[player]
		if entry ~= nil and entry.status == "detached" then
			return Env.noop
		end
		if entry ~= nil and entry.finalized then
			Env.logWarn(
				string.format(
					"[RoGrid] Ignoring beforeDetach() registration on %s for player '%s': finalize() already ran",
					stateLabel,
					tostring(player)
				)
			)
			return Env.noop
		end
		if entry == nil and departedPlayers[player] == true then
			return Env.noop
		end
		local list = beforeDetachHooks[player]
		if list == nil then
			list = {}
			beforeDetachHooks[player] = list
		end
		table.insert(list, fn)
		local cancelled = false
		return function()
			if cancelled then
				return
			end
			cancelled = true
			local currentList = beforeDetachHooks[player]
			if currentList ~= nil then
				local idx = table.find(currentList, fn)
				if idx ~= nil then
					table.remove(currentList, idx)
				end
			end
		end
	end

	function handle.finalize(player: any)
		assertManagedDotAndPlayer(handle, "savedState", stateLabel, player, "finalize")
		local entry = entries[player]
		if entry == nil or entry.status ~= "attached" then
			return
		end
		entry.status = "detaching"
		runFinalizeHooks(player, entry)
		if entry.status == "detaching" then
			entry.status = "attached"
		end
	end

	function handle._finalizeForDetach(player: any)
		local entry = entries[player]
		if entry == nil or entry.status ~= "attached" then
			return
		end
		entry.status = "detaching"
		runFinalizeHooks(player, entry)
	end

	function handle._lockForDetach(player: any): ((() -> ())?, any)
		return lockEntry(player)
	end

	function handle._hasSessionToken(player: any, token: any): boolean
		local entry = entries[player]
		return entry ~= nil and entry.releaseToken == token
	end

	function handle.detach(player: any)
		assertManagedDotAndPlayer(handle, "savedState", stateLabel, player, "detach")
		local entry = entries[player]
		if entry ~= nil and entry.status == "detaching" then
			return
		end
		if entry ~= nil and entry.releaseToken ~= nil and entry.releaseToken ~= entry then
			detachSessionStores(player, entry.releaseToken, false)
			return
		end
		handle._finalizeForDetach(player)
		local relFn, relTok = lockEntry(player)
		invokeReleaseOnce(relFn, relTok, stateLabel)
	end

	function handle.defaults(): T
		return State.deepClone(defaultTemplate)
	end

	function handle._bind(key: string, validateValue: Validator?, shape: any?)
		stateLabel = key
		validator = validateValue
		reconcileShape = shape
		if validator ~= nil then
			local ok, err = validator(defaultTemplate)
			if not ok then
				error(
					string.format("RoGrid: defaults for %s failed validation: %s", key, tostring(err)),
					2
				)
			end
		end
		bound = true
		StateWire.playerStates[key] = handle
		if activeInspector ~= nil then
			pcall(activeInspector.markStateDirty)
		end
		if onBound ~= nil then
			local fn = onBound
			onBound = nil
			fn(handle)
		end
	end

	attachManagedWireMethods(handle, entries)

	function handle._dropPlayer(player: any)
		entries[player] = nil
		beforeDetachHooks[player] = nil
	end

	if configure ~= nil then
		configure(handle)
	end

	return table.freeze(handle) :: SavedStateHandle<T>
end

function SavedState.savedState<T>(defaults: T): SavedStateHandle<T>
	return createSavedStateInternal(defaults, nil, nil)
end

function SavedState.createSavedState<T>(
	defaults: T,
	configure: ((handle: any) -> ())?,
	onBound: ((handle: any) -> ())?
): SavedStateHandle<T>
	return createSavedStateInternal(defaults, configure, onBound)
end

local function createMirrorStateInternal<T>(
	defaults: T,
	configure: ((handle: any) -> ())?,
	onBound: ((handle: any) -> ())?
): MirrorStateHandle<T>
	assert(
		type(defaults) ~= "function",
		"RoGrid.mirrorState expects a defaults value directly, not a factory function"
	)

	type MirrorEntry = {
		status: "attached" | "detached",
		current: any,
		lastSent: any,
		wireOp: ("attach" | "delta" | "detach")?,
	}

	local departedPlayers = Lifecycle.departedPlayers
	local defaultTemplate: any = State.deepFreeze(State.deepClone(defaults))
	local entries: { [any]: MirrorEntry } = {}
	local validator: Validator? = nil
	local bound = false
	local stateLabel = "mirrorState"

	local handle: any = {}
	handle.__rogrid_state = true
	handle.kind = "mirrorState" :: "mirrorState"
	handle.managed = true

	function handle.status(player: any): SavedStateStatus
		assertManagedDotAndPlayer(handle, "mirrorState", stateLabel, player, "status")
		local entry = entries[player]
		if entry == nil then
			return if departedPlayers[player] == true then "detached" else "pending"
		end
		return entry.status
	end

	function handle.get(player: any): T
		assertManagedDotAndPlayer(handle, "mirrorState", stateLabel, player, "get")
		local entry = entries[player]
		if entry == nil then
			if departedPlayers[player] == true then
				error(
					string.format(
						"RoGrid: cannot read %s for player '%s' after detach() (status: detached)",
						stateLabel,
						tostring(player)
					),
					2
				)
			end
			error(
				string.format(
					"RoGrid: cannot read %s for player '%s' before sync() (status: pending)",
					stateLabel,
					tostring(player)
				),
				2
			)
		end
		if entry.status == "detached" then
			error(
				string.format(
					"RoGrid: cannot read %s for player '%s' after detach() (status: detached)",
					stateLabel,
					tostring(player)
				),
				2
			)
		end
		return entry.current
	end

	function handle.sync(player: any, data: T): (boolean, string?)
		assertManagedDotAndPlayer(handle, "mirrorState", stateLabel, player, "sync")
		if not bound then
			error(
				string.format(
					"RoGrid: %s.sync() cannot be called before server startup binds the module",
					stateLabel
				),
				2
			)
		end
		if Lifecycle.isPlayerDeparted(player) or not Lifecycle.isPlayerCurrentlyInGame(player) then
			return false, "player has already left"
		end
		local existing = entries[player]
		if existing ~= nil and existing.status == "detached" then
			return false, "player mirrorState is detached"
		end

		local cloneOk, clonedOrErr = clonePlainData(data, {}, 0)
		if not cloneOk then
			return false, tostring(clonedOrErr)
		end
		if validator ~= nil then
			local validOk, validErr = validator(clonedOrErr)
			if not validOk then
				return false, tostring(validErr)
			end
		end

		local frozen = State.deepFreeze(clonedOrErr)
		if existing == nil then
			entries[player] = {
				status = "attached",
				current = frozen,
				lastSent = nil,
				wireOp = "attach",
			}
			StateWire.markPlayerDirty()
			if activeInspector ~= nil then
				pcall(activeInspector.markStateDirty)
			end
			return true, nil
		end

		if State.deepEqual(existing.current, frozen) then
			return true, nil
		end
		local prev = existing.current
		existing.current = frozen
		if existing.wireOp ~= "attach" then
			existing.wireOp = "delta"
		end
		StateWire.markPlayerDirty()
		if activeInspector ~= nil then
			pcall(activeInspector.recordStateMutation, "player", stateLabel, player, prev, frozen)
		end
		return true, nil
	end

	function handle._lockForDetach(player: any): ((() -> ())?, any)
		local entry = entries[player]
		if entry == nil then
			-- M2: Do not allocate a tombstone after `_dropPlayer` has already run for a departed player.
			if departedPlayers[player] == true then
				return nil, nil
			end
			entries[player] = {
				status = "detached",
				current = nil,
				lastSent = nil,
				wireOp = nil,
			}
			return nil, nil
		end
		if entry.status == "detached" then
			return nil, nil
		end
		local prevLastSent = entry.lastSent
		entry.status = "detached"
		entry.current = nil
		if prevLastSent ~= nil then
			entry.wireOp = "detach"
			StateWire.markPlayerDirty()
		else
			entry.wireOp = nil
		end
		if activeInspector ~= nil then
			pcall(activeInspector.markStateDirty)
		end
		return nil, nil
	end

	function handle.detach(player: any)
		assertManagedDotAndPlayer(handle, "mirrorState", stateLabel, player, "detach")
		handle._lockForDetach(player)
	end

	function handle.validate(value: any): (boolean, string?)
		if validator ~= nil then
			return validator(value)
		end
		if type(value) == "table" then
			return true, nil
		end
		return false, "expected table"
	end

	function handle.defaults(): T
		return State.deepClone(defaultTemplate)
	end

	function handle._bind(key: string, validateValue: Validator?)
		stateLabel = key
		validator = validateValue
		if validator ~= nil then
			local ok, err = validator(defaultTemplate)
			if not ok then
				error(
					string.format("RoGrid: defaults for %s failed validation: %s", key, tostring(err)),
					2
				)
			end
		end
		bound = true
		StateWire.playerStates[key] = handle
		if activeInspector ~= nil then
			pcall(activeInspector.markStateDirty)
		end
		if onBound ~= nil then
			local fn = onBound
			onBound = nil
			fn(handle)
		end
	end

	attachManagedWireMethods(handle, entries)

	function handle._dropPlayer(player: any)
		entries[player] = nil
	end

	if configure ~= nil then
		configure(handle)
	end

	return table.freeze(handle) :: MirrorStateHandle<T>
end

function SavedState.mirrorState<T>(defaults: T): MirrorStateHandle<T>
	return createMirrorStateInternal(defaults, nil, nil)
end

function SavedState.createMirrorState<T>(
	defaults: T,
	configure: ((handle: any) -> ())?,
	onBound: ((handle: any) -> ())?
): MirrorStateHandle<T>
	return createMirrorStateInternal(defaults, configure, onBound)
end

function SavedState.detach(player: any)
	if player == Env.getRoGridFacade() then
		error("RoGrid: use RoGrid.detach(player) with a dot (.), not a colon (:)", 2)
	end
	if player == nil or not Env.checkInstanceClass(player, "Player") then
		error("RoGrid: RoGrid.detach expects a Player argument", 2)
	end
	local playerStates = StateWire.playerStates
	-- Phase 1: run beforeDetach hooks across all managed stores while all stores are still writable
	for _, ps in pairs(playerStates) do
		if ps._finalizeForDetach ~= nil then
			ps._finalizeForDetach(player)
		end
	end
	-- Phase 2: lock all managed stores for this player and collect unique releases
	local pendingReleases: { { fn: () -> (), token: any } } = {}
	for _, ps in pairs(playerStates) do
		if ps._lockForDetach ~= nil then
			local relFn, relTok = ps._lockForDetach(player)
			if relFn ~= nil then
				table.insert(pendingReleases, { fn = relFn, token = relTok })
			end
		end
	end
	-- Phase 3: invoke each unique release() at most once (isolated via task.spawn + pcall)
	for _, item in ipairs(pendingReleases) do
		invokeReleaseOnce(item.fn, item.token, "savedState")
	end
end

return table.freeze(SavedState)
