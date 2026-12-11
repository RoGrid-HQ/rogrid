--!strict
--!optimize 2

local Types = require("./Types")
local State = require("./State")
local Env = require("./Env")
local Lifecycle = require("./Lifecycle")
local StateWire = require("./StateWire")

Env.registerRuntimeSource(if type(debug) == "table" and type((debug :: any).info) == "function" then (debug :: any).info(1, "s") else nil)

type Validator = Types.Validator
type MapKeyKind = Types.MapKeyKind
type StateConnection = Types.StateConnection
type ClientMapProxy<K, T> = Types.ClientMapProxy<K, T>

local MAX_SAFE_INT_KEY = 9007199254740992

local Maps = {}

local activeInspector: any = nil
Env.onInspector(function(inst: any)
	activeInspector = inst
end)

local function formatIntegerWireKey(n: number): string
	if n == 0 then
		return "0"
	end
	return string.format("%.0f", n)
end

local function isValidIntegerKey(k: any): boolean
	return type(k) == "number" and k * 0 == 0 and k % 1 == 0 and math.abs(k) <= MAX_SAFE_INT_KEY
end

local function getPlayerWireKey(player: any): (string?, string?)
	local ok, uid = pcall(function()
		return player.UserId
	end)
	if not ok or type(uid) ~= "number" or uid * 0 ~= 0 or uid % 1 ~= 0 then
		return nil, "RoGrid: Player instance is missing a valid integer UserId"
	end
	return formatIntegerWireKey(uid), nil
end

local function encodeMapKey(
	keyKind: MapKeyKind,
	key: any,
	handle: any,
	stateLabel: string,
	methodName: string
): (string?, any, string?)
	if key == handle then
		return nil, nil, string.format(
			"RoGrid: use %s.%s(key, ...) with a dot (.), not a colon (:)",
			stateLabel,
			methodName
		)
	end
	if keyKind == "Player" then
		if key == nil or not Env.checkInstanceClass(key, "Player") then
			return nil, nil, string.format(
				"RoGrid: %s.%s expects a Player key as its first argument",
				stateLabel,
				methodName
			)
		end
		local wk, wkErr = getPlayerWireKey(key)
		if wk == nil then
			return nil, nil, wkErr
		end
		return wk, key, nil
	elseif keyKind == "string" then
		if type(key) ~= "string" then
			return nil, nil, string.format(
				"RoGrid: %s.%s expects a string key as its first argument",
				stateLabel,
				methodName
			)
		end
		return key, key, nil
	elseif keyKind == "number" then
		if not isValidIntegerKey(key) then
			return nil, nil, string.format(
				"RoGrid: %s.%s expects a finite integer number key as its first argument",
				stateLabel,
				methodName
			)
		end
		local norm = if key == 0 then 0 else key
		return formatIntegerWireKey(norm), norm, nil
	else
		return nil, nil, "RoGrid: unsupported map keyKind: " .. tostring(keyKind)
	end
end

local function validateMapConstructorArgs(ctorName: string, keyKind: any, defaultRow: any)
	assert(
		keyKind == "Player" or keyKind == "string" or keyKind == "number",
		string.format(
			'RoGrid.%s expects keyKind "Player", "string", or "number" as its first argument',
			ctorName
		)
	)
	assert(
		State.isPlainTable(defaultRow),
		string.format("RoGrid.%s expects a plain table literal as its default row", ctorName)
	)
end

--- Shared row-store core backing both `RoGrid.publicMap` and `RoGrid.privateMap`.
local function createMapStore<T>(isPrivate: boolean, keyKind: MapKeyKind, defaultRow: T): any
	local kind: "publicMap" | "privateMap" = if isPrivate then "privateMap" else "publicMap"
	validateMapConstructorArgs(kind, keyKind, defaultRow)

	local playerLifecycle = Lifecycle.playerLifecycle
	local defaultTemplate: any = State.deepFreeze(State.deepClone(defaultRow))
	local rowsByWire: { [string]: any } = {}
	local extKeysByWire: { [string]: any } = {}
	local wireByExt: { [any]: string } = {}
	local cachedAllSnap: { [any]: any }? = nil
	local inUpdateByWire: { [string]: boolean } = {}
	local validator: Validator? = nil
	local stateLabel: string = kind

	-- Public-only state
	local cachedWireSnap: { [string]: any }? = nil
	local lastSent: { [string]: any } = table.freeze({})
	local dirty = false

	-- Private-only state
	local rowViewers: { [string]: { [any]: boolean } } = {}
	local lastSentByPlayer: { [any]: { [string]: any } } = {}
	local dirtyViewers: { [any]: boolean } = {}

	local handle: any = {}
	handle.__rogrid_state = true
	handle.kind = kind
	handle.keyKind = keyKind

	local function buildAllSnapshot(): { [any]: any }
		if cachedAllSnap ~= nil then
			return cachedAllSnap
		end
		local snap: { [any]: any } = {}
		for wk, row in pairs(rowsByWire) do
			local extKey = extKeysByWire[wk]
			if extKey ~= nil then
				snap[extKey] = row
			end
		end
		table.freeze(snap)
		cachedAllSnap = snap
		return snap
	end

	local function buildPublicWireSnapshot(): { [string]: any }
		if cachedWireSnap ~= nil then
			return cachedWireSnap
		end
		local snap: { [string]: any } = {}
		for wk, row in pairs(rowsByWire) do
			snap[wk] = row
		end
		table.freeze(snap)
		cachedWireSnap = snap
		return snap
	end

	local function buildWireSnapshotForPlayer(player: any): { [string]: any }
		local snap: { [string]: any } = {}
		for wk, row in pairs(rowsByWire) do
			local viewers = rowViewers[wk]
			if viewers ~= nil and viewers[player] == true then
				snap[wk] = row
			end
		end
		table.freeze(snap)
		return snap
	end

	local function invalidateCaches()
		cachedWireSnap = nil
		cachedAllSnap = nil
	end

	local function markPublicMutated(prevWireSnap: { [string]: any }?)
		dirty = true
		StateWire.markGlobalDirty()
		if activeInspector ~= nil then
			activeInspector.recordStateMutation(
				"global",
				stateLabel,
				nil,
				prevWireSnap,
				buildPublicWireSnapshot()
			)
		end
	end

	local function markViewersDirty(wk: string)
		local viewers = rowViewers[wk]
		if viewers == nil then
			return
		end
		for viewer in pairs(viewers) do
			if playerLifecycle[viewer] ~= "leaving" then
				dirtyViewers[viewer] = true
				StateWire.markPlayerDirty()
			end
		end
	end

	local function capturePrevForViewers(viewers: { [any]: boolean }?): { [any]: any }?
		if activeInspector == nil or viewers == nil then
			return nil
		end
		local prevs: { [any]: any } = {}
		for viewer in pairs(viewers) do
			prevs[viewer] = buildWireSnapshotForPlayer(viewer)
		end
		return prevs
	end

	local function recordInspectorForViewers(viewers: { [any]: boolean }?, prevByViewer: { [any]: any }?)
		if activeInspector == nil then
			return
		end
		if viewers ~= nil and prevByViewer ~= nil then
			for viewer in pairs(viewers) do
				activeInspector.recordStateMutation(
					"player",
					stateLabel,
					viewer,
					prevByViewer[viewer],
					buildWireSnapshotForPlayer(viewer)
				)
			end
		else
			activeInspector.markStateDirty()
		end
	end

	local function ensurePlayerRow(player: any): (string?, any, string?)
		local existingWk = wireByExt[player]
		if existingWk ~= nil then
			return existingWk, rowsByWire[existingWk], nil
		end
		if not Lifecycle.isPlayerCurrentlyInGame(player) then
			return nil, nil, nil
		end
		local wk, wkErr = getPlayerWireKey(player)
		if wk == nil then
			return nil, nil, wkErr
		end
		local prevOwner = extKeysByWire[wk]
		if prevOwner ~= nil and prevOwner ~= player then
			wireByExt[prevOwner] = nil
		end
		local prevSnap = if not isPrivate and activeInspector ~= nil then buildPublicWireSnapshot() else nil
		rowsByWire[wk] = defaultTemplate
		extKeysByWire[wk] = player
		wireByExt[player] = wk
		if isPrivate then
			rowViewers[wk] = {}
		end
		playerLifecycle[player] = "active"
		invalidateCaches()
		if isPrivate then
			if activeInspector ~= nil then
				activeInspector.markStateDirty()
			end
		else
			markPublicMutated(prevSnap)
		end
		return wk, defaultTemplate, nil
	end

	local function isPlayerRowBlocked(player: any, methodName: string): boolean
		if
			playerLifecycle[player] == "leaving"
			or (wireByExt[player] == nil and not Lifecycle.isPlayerCurrentlyInGame(player))
		then
			Env.logWarn(
				string.format(
					"[RoGrid] Ignoring %s.%s() for player '%s' who has already left",
					stateLabel,
					methodName,
					tostring(player)
				)
			)
			return true
		end
		return false
	end

	function handle.get(key: any): any
		if keyKind == "Player" then
			local existingWk = wireByExt[key]
			if existingWk ~= nil then
				return rowsByWire[existingWk]
			end
			if key == handle then
				error(
					string.format("RoGrid: use %s.get(key, ...) with a dot (.), not a colon (:)", stateLabel),
					2
				)
			end
			if key == nil or not Env.checkInstanceClass(key, "Player") then
				error(
					string.format("RoGrid: %s.get expects a Player key as its first argument", stateLabel),
					2
				)
			end
			local ensuredWk, ensuredRow, ensuredErr = ensurePlayerRow(key)
			if ensuredErr ~= nil then
				error(ensuredErr, 2)
			end
			if ensuredWk == nil then
				error(
					string.format(
						"RoGrid: cannot read %s for player '%s' who has already left",
						stateLabel,
						tostring(key)
					),
					2
				)
			end
			return ensuredRow
		end
		local wk, _, keyErr = encodeMapKey(keyKind, key, handle, stateLabel, "get")
		if keyErr ~= nil then
			error(keyErr, 2)
		end
		return rowsByWire[wk :: string]
	end

	function handle.all(maybeSelf: any): { [any]: T }
		if maybeSelf == handle then
			error(
				string.format("RoGrid: use %s.all() with a dot (.), not a colon (:)", stateLabel),
				2
			)
		end
		return buildAllSnapshot()
	end

	if keyKind ~= "Player" then
		function handle.add(key: any)
			local wkOpt, normKey, keyErr = encodeMapKey(keyKind, key, handle, stateLabel, "add")
			if keyErr ~= nil then
				error(keyErr, 2)
			end
			local wk = wkOpt :: string
			if rowsByWire[wk] ~= nil then
				return
			end
			if inUpdateByWire[wk] then
				error("RoGrid: cannot call .add() inside .update() for the same key", 2)
			end
			local prevSnap = if not isPrivate and activeInspector ~= nil then buildPublicWireSnapshot() else nil
			rowsByWire[wk] = defaultTemplate
			extKeysByWire[wk] = normKey
			wireByExt[normKey] = wk
			if isPrivate then
				rowViewers[wk] = {}
			end
			invalidateCaches()
			if isPrivate then
				if activeInspector ~= nil then
					activeInspector.markStateDirty()
				end
			else
				markPublicMutated(prevSnap)
			end
		end

		function handle.remove(key: any)
			local wkOpt, normKey, keyErr = encodeMapKey(keyKind, key, handle, stateLabel, "remove")
			if keyErr ~= nil then
				error(keyErr, 2)
			end
			local wk = wkOpt :: string
			if rowsByWire[wk] == nil then
				return
			end
			if inUpdateByWire[wk] then
				error("RoGrid: cannot call .remove() inside .update() for the same key", 2)
			end
			if isPrivate then
				local prevViewers = rowViewers[wk]
				local prevByViewer = capturePrevForViewers(prevViewers)
				markViewersDirty(wk)
				rowsByWire[wk] = nil
				extKeysByWire[wk] = nil
				wireByExt[normKey] = nil
				rowViewers[wk] = nil
				cachedAllSnap = nil
				recordInspectorForViewers(prevViewers, prevByViewer)
			else
				local prevSnap = if activeInspector ~= nil then buildPublicWireSnapshot() else nil
				rowsByWire[wk] = nil
				extKeysByWire[wk] = nil
				wireByExt[normKey] = nil
				invalidateCaches()
				markPublicMutated(prevSnap)
			end
		end
	end

	function handle.set(key: any, nextRow: T)
		local wkOpt, normKey, keyErr = encodeMapKey(keyKind, key, handle, stateLabel, "set")
		if keyErr ~= nil then
			error(keyErr, 2)
		end
		local wk = wkOpt :: string
		if keyKind == "Player" and isPlayerRowBlocked(normKey, "set") then
			return
		end
		if inUpdateByWire[wk] then
			error("RoGrid: cannot call .set() inside .update()", 2)
		end
		if nextRow == nil or not State.isPlainTable(nextRow) then
			error(
				string.format("RoGrid: invalid value passed to %s.set(): expected table row", stateLabel),
				2
			)
		end
		if validator ~= nil then
			local ok, err = validator(nextRow)
			if not ok then
				error(
					string.format("RoGrid: invalid value passed to %s.set(): %s", stateLabel, tostring(err)),
					2
				)
			end
		end
		if isPrivate then
			if rowViewers[wk] == nil then
				rowViewers[wk] = {}
			end
			local viewers = rowViewers[wk]
			local prevByViewer = capturePrevForViewers(viewers)
			rowsByWire[wk] = State.deepFreeze(State.deepClone(nextRow))
			extKeysByWire[wk] = normKey
			wireByExt[normKey] = wk
			if keyKind == "Player" then
				playerLifecycle[normKey] = "active"
			end
			cachedAllSnap = nil
			markViewersDirty(wk)
			recordInspectorForViewers(viewers, prevByViewer)
		else
			local prevSnap = if activeInspector ~= nil then buildPublicWireSnapshot() else nil
			rowsByWire[wk] = State.deepFreeze(State.deepClone(nextRow))
			extKeysByWire[wk] = normKey
			wireByExt[normKey] = wk
			if keyKind == "Player" then
				playerLifecycle[normKey] = "active"
			end
			invalidateCaches()
			markPublicMutated(prevSnap)
		end
	end

	function handle.update(key: any, mutator: (draft: T) -> ())
		local wkOpt, normKey, keyErr = encodeMapKey(keyKind, key, handle, stateLabel, "update")
		if keyErr ~= nil then
			error(keyErr, 2)
		end
		local wk = wkOpt :: string
		assert(type(mutator) == "function", string.format("RoGrid: %s.update expects a function", kind))
		if keyKind == "Player" then
			if isPlayerRowBlocked(normKey, "update") then
				return
			end
			local ensuredWk, _, ensuredErr = ensurePlayerRow(normKey)
			if ensuredErr ~= nil then
				error(ensuredErr, 2)
			end
			if ensuredWk == nil then
				Env.logWarn(
					string.format(
						"[RoGrid] Ignoring %s.update() for player '%s' who has already left",
						stateLabel,
						tostring(normKey)
					)
				)
				return
			end
			wk = ensuredWk
		elseif rowsByWire[wk] == nil then
			Env.logWarn(
				string.format(
					"[RoGrid] Ignoring %s.update() for missing key '%s' (call .add() or .set() first)",
					stateLabel,
					tostring(normKey)
				)
			)
			return
		end

		if inUpdateByWire[wk] then
			error("RoGrid: nested/re-entrant .update() on the same map key is not allowed", 2)
		end

		local draft = State.deepClone(rowsByWire[wk])
		inUpdateByWire[wk] = true
		local ok, ret = pcall(State.runSyncNoYield, stateLabel .. ".update", mutator, draft)
		inUpdateByWire[wk] = nil

		if not ok then
			error(ret, 2)
		end
		if ret ~= nil then
			error(
				"RoGrid: update() mutates the draft in place and must not return a value; use .set() to replace the whole row",
				2
			)
		end
		if validator ~= nil then
			local validOk, validErr = validator(draft)
			if not validOk then
				error(
					string.format("RoGrid: invalid row after %s.update(): %s", stateLabel, tostring(validErr)),
					2
				)
			end
		end

		if isPrivate then
			local viewers = rowViewers[wk]
			local prevByViewer = capturePrevForViewers(viewers)
			rowsByWire[wk] = State.deepFreeze(draft)
			cachedAllSnap = nil
			markViewersDirty(wk)
			recordInspectorForViewers(viewers, prevByViewer)
		else
			local prevSnap = if activeInspector ~= nil then buildPublicWireSnapshot() else nil
			rowsByWire[wk] = State.deepFreeze(draft)
			invalidateCaches()
			markPublicMutated(prevSnap)
		end
	end

	if isPrivate then
		function handle.setViewers(key: any, players: { any })
			local wkOpt, normKey, keyErr = encodeMapKey(keyKind, key, handle, stateLabel, "setViewers")
			if keyErr ~= nil then
				error(keyErr, 2)
			end
			local wk = wkOpt :: string
			assert(type(players) == "table", "RoGrid: privateMap.setViewers expects a table of Players")
			if keyKind == "Player" then
				if isPlayerRowBlocked(normKey, "setViewers") then
					return
				end
				local ensuredWk, _, ensuredErr = ensurePlayerRow(normKey)
				if ensuredErr ~= nil then
					error(ensuredErr, 2)
				end
				if ensuredWk == nil then
					return
				end
				wk = ensuredWk
			elseif rowsByWire[wk] == nil then
				Env.logWarn(
					string.format(
						"[RoGrid] Ignoring %s.setViewers() for missing key '%s' (call .add() or .set() first)",
						stateLabel,
						tostring(normKey)
					)
				)
				return
			end

			local expectedLen = #players
			local keyCount = 0
			for k in pairs(players) do
				if type(k) ~= "number" or k < 1 or k > expectedLen or k % 1 ~= 0 then
					error(
						string.format(
							"RoGrid: %s.setViewers() expects an array of Player instances (got non-array key '%s')",
							stateLabel,
							tostring(k)
						),
						2
					)
				end
				keyCount += 1
			end
			if keyCount ~= expectedLen then
				error(
					string.format(
						"RoGrid: %s.setViewers() expects a contiguous array of Player instances (no nil holes)",
						stateLabel
					),
					2
				)
			end

			local newSet: { [any]: boolean } = {}
			for i = 1, expectedLen do
				local p = players[i]
				if p == nil or not Env.checkInstanceClass(p, "Player") then
					error(
						string.format("RoGrid: %s.setViewers() expects an array of Player instances", stateLabel),
						2
					)
				end
				if Lifecycle.isPlayerCurrentlyInGame(p) then
					newSet[p] = true
				end
			end

			local oldSet = rowViewers[wk] or {}
			local affected: { [any]: boolean } = {}
			for p in pairs(newSet) do
				if not oldSet[p] then
					affected[p] = true
				end
			end
			for p in pairs(oldSet) do
				if not newSet[p] then
					affected[p] = true
				end
			end

			local prevByViewer = capturePrevForViewers(affected)
			rowViewers[wk] = newSet
			for p in pairs(affected) do
				if playerLifecycle[p] ~= "leaving" then
					dirtyViewers[p] = true
					StateWire.markPlayerDirty()
				end
			end
			recordInspectorForViewers(affected, prevByViewer)
		end
	end

	function handle._bind(key: string, validateValue: Validator?)
		stateLabel = key
		validator = validateValue
		if validator ~= nil then
			local ok, err = validator(defaultTemplate)
			if not ok then
				error(
					string.format("RoGrid: default row for %s failed validation: %s", key, tostring(err)),
					2
				)
			end
			for wk, row in pairs(rowsByWire) do
				local rOk, rErr = validator(row)
				if not rOk then
					error(
						string.format(
							"RoGrid: pre-bound row '%s' in %s failed validation: %s",
							tostring(wk),
							key,
							tostring(rErr)
						),
						2
					)
				end
			end
		end
		if keyKind == "Player" then
			local okP, list = pcall(function()
				return Env.getPlayers():GetPlayers()
			end)
			if okP and type(list) == "table" then
				for _, p in ipairs(list) do
					if wireByExt[p] == nil and playerLifecycle[p] ~= "leaving" then
						local wk, wkErr = getPlayerWireKey(p)
						if wk == nil then
							error(wkErr :: string, 2)
						end
						rowsByWire[wk] = defaultTemplate
						extKeysByWire[wk] = p
						wireByExt[p] = wk
						if isPrivate then
							rowViewers[wk] = {}
						end
						playerLifecycle[p] = "active"
					end
				end
				invalidateCaches()
			end
		end
		if isPrivate then
			StateWire.playerStates[key] = handle
		else
			lastSent = buildPublicWireSnapshot()
			dirty = false
			StateWire.globalStates[key] = handle
		end
		if activeInspector ~= nil then
			activeInspector.markStateDirty()
		end
	end

	function handle._onPlayerAdded(player: any)
		if keyKind ~= "Player" then
			return
		end
		ensurePlayerRow(player)
	end

	if isPrivate then
		function handle._getSnapshotForPlayer(player: any): any
			if keyKind == "Player" then
				ensurePlayerRow(player)
			end
			local snap = buildWireSnapshotForPlayer(player)
			lastSentByPlayer[player] = snap
			dirtyViewers[player] = nil
			return snap
		end

		function handle._peekAll(): { { player: any, value: any } }
			local seen: { [any]: boolean } = {}
			for p in pairs(StateWire.hydratedPlayers) do
				seen[p] = true
			end
			for _, viewers in pairs(rowViewers) do
				for p in pairs(viewers) do
					seen[p] = true
				end
			end
			if keyKind == "Player" then
				for _, p in pairs(extKeysByWire) do
					seen[p] = true
				end
			end
			local list: { { player: any, value: any } } = {}
			for p in pairs(seen) do
				table.insert(list, { player = p, value = buildWireSnapshotForPlayer(p) })
			end
			return list
		end

		function handle._peekViewers(key: any): { any }
			local wk = wireByExt[key]
			if wk == nil then
				return {}
			end
			local viewers = rowViewers[wk]
			if viewers == nil then
				return {}
			end
			local list: { any } = {}
			for p in pairs(viewers) do
				table.insert(list, p)
			end
			return list
		end

		function handle._collectDirtyPatches(
			key: string,
			hydrated: { [any]: boolean },
			outBatches: { [any]: { any } }
		)
			local toProcess: { any } = {}
			for player in pairs(dirtyViewers) do
				if hydrated[player] and playerLifecycle[player] ~= "leaving" then
					table.insert(toProcess, player)
				end
			end
			for _, player in ipairs(toProcess) do
				dirtyViewers[player] = nil
				local prev = lastSentByPlayer[player]
				local cur = buildWireSnapshotForPlayer(player)
				lastSentByPlayer[player] = cur
				local patch = if prev == nil
					then { replace = true, value = State.deepClone(cur) }
					else State.computePatch(prev, cur)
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

		function handle._collectDirtyPlayers(
			hydrated: { [any]: boolean },
			outSet: { [any]: boolean }
		)
			for player in pairs(dirtyViewers) do
				if hydrated[player] and playerLifecycle[player] ~= "leaving" then
					outSet[player] = true
				end
			end
		end

		function handle._consumePairForPlayer(player: any): (boolean, any, any)
			if not dirtyViewers[player] then
				return false, nil, nil
			end
			dirtyViewers[player] = nil
			local prev = lastSentByPlayer[player]
			local cur = buildWireSnapshotForPlayer(player)
			lastSentByPlayer[player] = cur
			return true, prev, cur
		end

		function handle._dropPlayer(player: any)
			dirtyViewers[player] = nil
			lastSentByPlayer[player] = nil
			for _, viewers in pairs(rowViewers) do
				viewers[player] = nil
			end
			if keyKind == "Player" then
				local wk = wireByExt[player]
				if wk ~= nil then
					wireByExt[player] = nil
					if extKeysByWire[wk] == player then
						local remainingViewers = rowViewers[wk]
						local prevByViewer = capturePrevForViewers(remainingViewers)
						markViewersDirty(wk)
						rowsByWire[wk] = nil
						extKeysByWire[wk] = nil
						rowViewers[wk] = nil
						cachedAllSnap = nil
						recordInspectorForViewers(remainingViewers, prevByViewer)
					end
				end
			end
		end
	else
		function handle._dropPlayer(player: any)
			if keyKind ~= "Player" then
				return
			end
			local wk = wireByExt[player]
			if wk == nil then
				return
			end
			wireByExt[player] = nil
			if extKeysByWire[wk] ~= player then
				return
			end
			local prevSnap = if activeInspector ~= nil then buildPublicWireSnapshot() else nil
			rowsByWire[wk] = nil
			extKeysByWire[wk] = nil
			invalidateCaches()
			markPublicMutated(prevSnap)
		end

		function handle._getSnapshot(): any
			return buildPublicWireSnapshot()
		end

		function handle._peek(): any
			return buildPublicWireSnapshot()
		end

		function handle._isDirty(): boolean
			return dirty
		end

		function handle._consumePatch(): State.StatePatch?
			dirty = false
			local cur = buildPublicWireSnapshot()
			local patch = State.computePatch(lastSent, cur)
			lastSent = cur
			return patch
		end

		function handle._consumePair(): (any, any)
			dirty = false
			local cur = buildPublicWireSnapshot()
			local prev = lastSent
			lastSent = cur
			return prev, cur
		end
	end

	return table.freeze(handle)
end

function Maps.publicMap<T>(keyKind: MapKeyKind, defaultRow: T): any
	return createMapStore(false, keyKind, defaultRow)
end

function Maps.privateMap<T>(keyKind: MapKeyKind, defaultRow: T): any
	return createMapStore(true, keyKind, defaultRow)
end

-- Client map view & proxy

local function findPlayerByWireKey(wireKey: string): any
	local ok, list = pcall(function()
		return Env.getPlayers():GetPlayers()
	end)
	if ok and type(list) == "table" then
		for _, p in ipairs(list) do
			local okUid, uid = pcall(function()
				return p.UserId
			end)
			if okUid and type(uid) == "number" and uid * 0 == 0 and uid % 1 == 0 then
				if formatIntegerWireKey(uid) == wireKey then
					return p
				end
			end
		end
	end
	return nil
end

type MapWatcherEntry = {
	fn: (...any) -> (),
	active: boolean,
}

local function runMapWatcher(entry: MapWatcherEntry, label: string, ...: any)
	if not entry.active then
		return
	end
	local ok, err = xpcall(entry.fn, Env.captureTraceback, ...)
	if not ok then
		Env.logWarn(string.format("[RoGrid] Error in map watcher for '%s': %s", label, tostring(err)))
	end
end

type MapSubscriberEntry = {
	fn: (value: any, ready: boolean) -> (),
	active: boolean,
}

local function runMapSubscriber(entry: MapSubscriberEntry, label: string, val: any, ready: boolean)
	if not entry.active then
		return
	end
	local ok, err = xpcall(entry.fn, Env.captureTraceback, val, ready)
	if not ok then
		Env.logWarn(string.format("[RoGrid] Error in map subscriber for '%s': %s", label, tostring(err)))
	end
end

local function getOrCreateClientMapView(
	scope: "global" | "player",
	key: string,
	keyKind: MapKeyKind
): any
	local watchKey = scope .. ":" .. key
	local existing = StateWire.clientMapViews[watchKey]
	if existing ~= nil then
		return existing
	end

	local store = if scope == "player" then StateWire.clientPlayerStore else StateWire.clientGlobalStore
	local rows: { [any]: any } = {}
	local resolvedPlayers: { [string]: any } = {}
	local pendingByWireKey: { [string]: any } = {}
	local keyWatchers: { [any]: { MapWatcherEntry } } = {}
	local allWatchers: { MapWatcherEntry } = {}
	local keySubscribers: { [any]: { MapSubscriberEntry } } = {}
	local allSubscribers: { MapSubscriberEntry } = {}
	local cachedAll: { [any]: any }? = nil
	local lastRaw: { [string]: any } = {}
	local synced = false
	local hydrationNotified = StateWire.isClientHydrated()
	local addedConn: any = nil

	local function getAllFrozen(): { [any]: any }
		if cachedAll ~= nil then
			return cachedAll
		end
		local copy: { [any]: any } = {}
		for k, v in pairs(rows) do
			copy[k] = v
		end
		table.freeze(copy)
		cachedAll = copy
		return copy
	end

	local function fireNotifications(
		changes: { { key: any, nextVal: any, prevVal: any } }
	)
		local t = Env.getTask()
		for _, ch in ipairs(changes) do
			local kList = keyWatchers[ch.key]
			if kList ~= nil then
				local snap = table.clone(kList)
				for _, entry in ipairs(snap) do
					if entry.active then
						t.spawn(runMapWatcher, entry, watchKey, ch.nextVal, ch.prevVal)
					end
				end
			end
			if #allWatchers > 0 then
				local snap = table.clone(allWatchers)
				for _, entry in ipairs(snap) do
					if entry.active then
						t.spawn(runMapWatcher, entry, watchKey, ch.key, ch.nextVal, ch.prevVal)
					end
				end
			end
			local ksList = keySubscribers[ch.key]
			if ksList ~= nil then
				local snap = table.clone(ksList)
				for _, entry in ipairs(snap) do
					if entry.active then
						t.spawn(runMapSubscriber, entry, watchKey, ch.nextVal, true)
					end
				end
			end
		end
		if #changes > 0 and #allSubscribers > 0 then
			local snapAll = getAllFrozen()
			local snap = table.clone(allSubscribers)
			for _, entry in ipairs(snap) do
				if entry.active then
					t.spawn(runMapSubscriber, entry, watchKey, snapAll, true)
				end
			end
		end
	end

	local function decodeWireKey(wk: string): any
		if keyKind == "string" then
			return wk
		elseif keyKind == "number" then
			return tonumber(wk)
		else
			return resolvedPlayers[wk] or findPlayerByWireKey(wk)
		end
	end

	local function onWireUpdate(nextRawAny: any)
		if not synced then
			return
		end
		local nextRaw: { [string]: any } = if type(nextRawAny) == "table" then nextRawAny else {}
		local prevRaw = lastRaw
		lastRaw = nextRaw

		local changes: { { key: any, nextVal: any, prevVal: any } } = {}

		for wk, nextRow in pairs(nextRaw) do
			if prevRaw[wk] ~= nextRow then
				local extKey = decodeWireKey(wk)
				if extKey == nil then
					if keyKind == "Player" then
						pendingByWireKey[wk] = nextRow
					end
				else
					if keyKind == "Player" then
						resolvedPlayers[wk] = extKey
						pendingByWireKey[wk] = nil
					end
					local prevExposed = rows[extKey]
					if prevExposed ~= nil and State.deepEqual(prevExposed, nextRow) then
						continue
					end
					rows[extKey] = nextRow
					cachedAll = nil
					table.insert(changes, {
						key = extKey,
						nextVal = nextRow,
						prevVal = prevExposed,
					})
				end
			end
		end

		for wk in pairs(prevRaw) do
			if nextRaw[wk] == nil then
				if keyKind == "Player" then
					if pendingByWireKey[wk] ~= nil then
						pendingByWireKey[wk] = nil
					end
					local extKey = resolvedPlayers[wk]
					resolvedPlayers[wk] = nil
					if extKey ~= nil then
						local prevExposed = rows[extKey]
						rows[extKey] = nil
						cachedAll = nil
						if prevExposed ~= nil then
							table.insert(changes, {
								key = extKey,
								nextVal = nil,
								prevVal = prevExposed,
							})
						end
					end
				else
					local extKey = if keyKind == "number" then tonumber(wk) else wk
					if extKey ~= nil then
						local prevExposed = rows[extKey]
						rows[extKey] = nil
						cachedAll = nil
						if prevExposed ~= nil then
							table.insert(changes, {
								key = extKey,
								nextVal = nil,
								prevVal = prevExposed,
							})
						end
					end
				end
			end
		end

		if #changes > 0 then
			fireNotifications(changes)
		end
	end

	local function syncIfHydrated(): boolean
		if synced then
			return true
		end
		if not StateWire.isClientHydrated() then
			return false
		end
		synced = true
		local rawAny = store[key]
		local raw: { [string]: any } = if type(rawAny) == "table" then rawAny else {}
		lastRaw = raw
		for wk, row in pairs(raw) do
			local extKey = decodeWireKey(wk)
			if extKey ~= nil then
				if keyKind == "Player" then
					resolvedPlayers[wk] = extKey
				end
				rows[extKey] = row
			elseif keyKind == "Player" then
				pendingByWireKey[wk] = row
			end
		end
		cachedAll = nil

		if keyKind == "Player" then
			local okP, players = pcall(Env.getPlayers)
			if okP and players ~= nil and players.PlayerAdded ~= nil then
				addedConn = players.PlayerAdded:Connect(function(player: any)
					local okUid, uid = pcall(function()
						return player.UserId
					end)
					if not okUid or type(uid) ~= "number" or uid * 0 ~= 0 or uid % 1 ~= 0 then
						return
					end
					local wk = formatIntegerWireKey(uid)
					local pendingRow = pendingByWireKey[wk]
					if pendingRow ~= nil then
						pendingByWireKey[wk] = nil
						resolvedPlayers[wk] = player
						rows[player] = pendingRow
						cachedAll = nil
						fireNotifications({
							{ key = player, nextVal = pendingRow, prevVal = nil },
						})
					end
				end)
			end
		end
		return true
	end

	local function ensureSynced()
		StateWire.waitForClientHydration()
		syncIfHydrated()
	end

	local function onInitialHydration()
		if hydrationNotified then
			return
		end
		if not syncIfHydrated() then
			return
		end
		hydrationNotified = true
		local t = Env.getTask()
		-- Capture all watcher & subscriber lists BEFORE firing any callback so newly
		-- registered watchers inside callbacks are never double-fired by this pass.
		local snapAllWatchers = if #allWatchers > 0 then table.clone(allWatchers) else nil
		local keyWatcherBatches: { { key: any, entries: { MapWatcherEntry } } } = {}
		for extKey, wList in pairs(keyWatchers) do
			if #wList > 0 then
				table.insert(keyWatcherBatches, { key = extKey, entries = table.clone(wList) })
			end
		end
		local snapAllSubs = if #allSubscribers > 0 then table.clone(allSubscribers) else nil
		local keySubBatches: { { key: any, entries: { MapSubscriberEntry } } } = {}
		for extKey, kList in pairs(keySubscribers) do
			if #kList > 0 then
				table.insert(keySubBatches, { key = extKey, entries = table.clone(kList) })
			end
		end
		local snapAll = if (snapAllWatchers ~= nil or snapAllSubs ~= nil) then getAllFrozen() else nil

		if snapAllWatchers ~= nil and snapAll ~= nil then
			for _, entry in ipairs(snapAllWatchers) do
				if entry.active then
					for extKey, row in pairs(snapAll) do
						if not entry.active then
							break
						end
						t.spawn(runMapWatcher, entry, watchKey, extKey, row, nil)
					end
				end
			end
		end
		for _, batch in ipairs(keyWatcherBatches) do
			local currentVal = rows[batch.key]
			for _, entry in ipairs(batch.entries) do
				if entry.active then
					t.spawn(runMapWatcher, entry, watchKey, currentVal, nil)
				end
			end
		end
		if snapAllSubs ~= nil and snapAll ~= nil then
			for _, entry in ipairs(snapAllSubs) do
				if entry.active then
					t.spawn(runMapSubscriber, entry, watchKey, snapAll, true)
				end
			end
		end
		for _, batch in ipairs(keySubBatches) do
			local currentVal = rows[batch.key]
			for _, entry in ipairs(batch.entries) do
				if entry.active then
					t.spawn(runMapSubscriber, entry, watchKey, currentVal, true)
				end
			end
		end
	end

	local view = {
		rows = rows,
		keyWatchers = keyWatchers,
		allWatchers = allWatchers,
		keySubscribers = keySubscribers,
		allSubscribers = allSubscribers,
		syncIfHydrated = syncIfHydrated,
		ensureSynced = ensureSynced,
		onInitialHydration = onInitialHydration,
		getAllFrozen = getAllFrozen,
		onWireUpdate = onWireUpdate,
		cleanup = function()
			Env.disconnect(addedConn)
			addedConn = nil
			for _, entry in ipairs(allSubscribers) do
				entry.active = false
			end
			table.clear(allSubscribers)
			for _, kList in pairs(keySubscribers) do
				for _, entry in ipairs(kList) do
					entry.active = false
				end
			end
			table.clear(keySubscribers)
		end,
	}
	StateWire.clientMapViews[watchKey] = view
	return view
end

function Maps.createClientMapProxy(
	scope: "global" | "player",
	modulePath: string,
	stateName: string,
	keyKind: MapKeyKind
): ClientMapProxy<any, any>
	local key = Env.makeRemoteName(modulePath, stateName)
	local watchKey = scope .. ":" .. key
	local proxy: any = {}

	function proxy.isReady(maybeSelf: any): boolean
		if maybeSelf == proxy then
			error(string.format("RoGrid: use %s.isReady() with a dot (.), not a colon (:)", key), 2)
		end
		return StateWire.isClientHydrated()
	end

	function proxy.peek(k: any): any
		local _, normKey, keyErr = encodeMapKey(keyKind, k, proxy, key, "peek")
		if keyErr ~= nil then
			error(keyErr, 2)
		end
		if not StateWire.isClientHydrated() then
			return nil
		end
		local view = getOrCreateClientMapView(scope, key, keyKind)
		view.syncIfHydrated()
		return view.rows[normKey]
	end

	function proxy.peekAll(maybeSelf: any): { [any]: any }?
		if maybeSelf == proxy then
			error(string.format("RoGrid: use %s.peekAll() with a dot (.), not a colon (:)", key), 2)
		end
		if not StateWire.isClientHydrated() then
			return nil
		end
		local view = getOrCreateClientMapView(scope, key, keyKind)
		view.syncIfHydrated()
		return view.getAllFrozen()
	end

	function proxy.get(k: any): any
		local _, normKey, keyErr = encodeMapKey(keyKind, k, proxy, key, "get")
		if keyErr ~= nil then
			error(keyErr, 2)
		end
		local view = getOrCreateClientMapView(scope, key, keyKind)
		view.ensureSynced()
		return view.rows[normKey]
	end

	function proxy.all(maybeSelf: any): { [any]: any }
		if maybeSelf == proxy then
			error(
				string.format("RoGrid: use %s.all() with a dot (.), not a colon (:)", key),
				2
			)
		end
		local view = getOrCreateClientMapView(scope, key, keyKind)
		view.ensureSynced()
		return view.getAllFrozen()
	end

	function proxy.watch(k: any, fn: (value: any, previous: any?) -> ()): StateConnection
		local _, normKey, keyErr = encodeMapKey(keyKind, k, proxy, key, "watch")
		if keyErr ~= nil then
			error(keyErr, 2)
		end
		assert(type(fn) == "function", "RoGrid: map.watch expects a callback function")
		local view = getOrCreateClientMapView(scope, key, keyKind)

		local list = view.keyWatchers[normKey]
		if list == nil then
			list = {}
			view.keyWatchers[normKey] = list
		end
		local entry: MapWatcherEntry = {
			fn = fn,
			active = true,
		}
		table.insert(list, entry)

		if view.syncIfHydrated() then
			local currentVal = view.rows[normKey]
			Env.getTask().spawn(runMapWatcher, entry, watchKey, currentVal, nil)
		end

		return table.freeze({
			Disconnect = function(_self: any)
				if not entry.active then
					return
				end
				entry.active = false
				local currentList = view.keyWatchers[normKey]
				if currentList ~= nil then
					local idx = table.find(currentList, entry)
					if idx ~= nil then
						table.remove(currentList, idx)
					end
					if #currentList == 0 then
						view.keyWatchers[normKey] = nil
					end
				end
			end,
		})
	end

	function proxy.watchAll(fn: (key: any, value: any, previous: any?) -> ()): StateConnection
		if (fn :: any) == proxy then
			error(
				string.format("RoGrid: use %s.watchAll(fn) with a dot (.), not a colon (:)", key),
				2
			)
		end
		assert(type(fn) == "function", "RoGrid: map.watchAll expects a callback function")
		local view = getOrCreateClientMapView(scope, key, keyKind)

		local entry: MapWatcherEntry = {
			fn = fn,
			active = true,
		}
		table.insert(view.allWatchers, entry)

		if view.syncIfHydrated() then
			local snap = view.getAllFrozen()
			local t = Env.getTask()
			for extKey, row in pairs(snap) do
				if not entry.active then
					break
				end
				t.spawn(runMapWatcher, entry, watchKey, extKey, row, nil)
			end
		end

		return table.freeze({
			Disconnect = function(_self: any)
				if not entry.active then
					return
				end
				entry.active = false
				local idx = table.find(view.allWatchers, entry)
				if idx ~= nil then
					table.remove(view.allWatchers, idx)
				end
			end,
		})
	end

	function proxy.subscribe(fn: (all: any, ready: boolean) -> ()): StateConnection
		if (fn :: any) == proxy then
			error(
				string.format("RoGrid: use %s.subscribe(fn) with a dot (.), not a colon (:)", key),
				2
			)
		end
		assert(type(fn) == "function", "RoGrid: map.subscribe expects a callback function")
		local view = getOrCreateClientMapView(scope, key, keyKind)
		view.syncIfHydrated()

		local entry: MapSubscriberEntry = {
			fn = fn,
			active = true,
		}
		table.insert(view.allSubscribers, entry)

		return table.freeze({
			Disconnect = function(_self: any)
				if not entry.active then
					return
				end
				entry.active = false
				local idx = table.find(view.allSubscribers, entry)
				if idx ~= nil then
					table.remove(view.allSubscribers, idx)
				end
			end,
		})
	end

	function proxy.subscribeKey(k: any, fn: (value: any, ready: boolean) -> ()): StateConnection
		local _, normKey, keyErr = encodeMapKey(keyKind, k, proxy, key, "subscribeKey")
		if keyErr ~= nil then
			error(keyErr, 2)
		end
		assert(type(fn) == "function", "RoGrid: map.subscribeKey expects a callback function")
		local view = getOrCreateClientMapView(scope, key, keyKind)
		view.syncIfHydrated()

		local list = view.keySubscribers[normKey]
		if list == nil then
			list = {}
			view.keySubscribers[normKey] = list
		end
		local entry: MapSubscriberEntry = {
			fn = fn,
			active = true,
		}
		table.insert(list, entry)

		return table.freeze({
			Disconnect = function(_self: any)
				if not entry.active then
					return
				end
				entry.active = false
				local currentList = view.keySubscribers[normKey]
				if currentList ~= nil then
					local idx = table.find(currentList, entry)
					if idx ~= nil then
						table.remove(currentList, idx)
					end
					if #currentList == 0 then
						view.keySubscribers[normKey] = nil
					end
				end
			end,
		})
	end

	return table.freeze(proxy) :: ClientMapProxy<any, any>
end

return table.freeze(Maps)
