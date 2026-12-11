--!strict
--!optimize 2

local Types = require("./Types")
local Codec = require("./Codec")
local State = require("./State")
local Env = require("./Env")
local Lifecycle = require("./Lifecycle")

Env.registerRuntimeSource(if type(debug) == "table" and type((debug :: any).info) == "function" then (debug :: any).info(1, "s") else nil)

type RuntimeSchema = Types.RuntimeSchema
type StateSchema = Types.StateSchema
type StateConnection = Types.StateConnection

type SubscriberEntry = {
	fn: (value: any, ready: boolean) -> (),
	active: boolean,
}

local STATE_SCHEMA_GROUPS = {
	{ field = "state", isGlobal = true },
	{ field = "publicMap", isGlobal = true },
	{ field = "playerState", isGlobal = false },
	{ field = "savedState", isGlobal = false },
	{ field = "mirrorState", isGlobal = false },
	{ field = "privateMap", isGlobal = false },
}

local StateWire = {}

-- Server replicated state registries
local serverStateRemote: any = nil
local serverBinaryStateMode = false
local serverBinaryStatesById: { StateSchema } = {}
local serverBinaryGlobalCount = 0
local serverBinaryHasRefs = false
local stateChunkSeq = 0
local globalStates: { [string]: any } = {}
local playerStates: { [string]: any } = {}
local anyGlobalDirty = false
local anyPlayerDirty = false
local hydratedPlayers: { [any]: boolean } = {}
local hydratedAtByPlayer: { [any]: number } = {}
local activeInspector: any = nil

-- Client replicated state store
local stateClientConnection: any = nil
local clientHydrated = false
local clientHydrationWaiters: { thread } = {}
local clientManagedReady: { [string]: boolean } = {}
local clientManagedWaiters: { [string]: { thread } } = {}
local clientGlobalStore: { [string]: any } = {}
local clientPlayerStore: { [string]: any } = {}
type WatcherEntry = {
	fn: (value: any, previous: any?) -> (),
	active: boolean,
}

local clientWatchers: { [string]: { WatcherEntry } } = {}
local clientSubscribers: { [string]: { SubscriberEntry } } = {}
local clientMapViews: { [string]: any } = {}
local activeApplyEmbeddedBinaryState: ((
	buf: buffer,
	startOff: number,
	endOff: number,
	refs: { any }?,
	ri: number,
	rc: number
) -> (boolean, number))? = nil

StateWire.globalStates = globalStates
StateWire.playerStates = playerStates
StateWire.hydratedPlayers = hydratedPlayers
StateWire.hydratedAtByPlayer = hydratedAtByPlayer
StateWire.clientGlobalStore = clientGlobalStore
StateWire.clientPlayerStore = clientPlayerStore
StateWire.clientManagedReady = clientManagedReady
StateWire.clientWatchers = clientWatchers
StateWire.clientSubscribers = clientSubscribers
StateWire.clientMapViews = clientMapViews

Env.onInspector(function(inst: any)
	activeInspector = inst
end)

Env.onReset(function()
	Env.disconnect(stateClientConnection)
	stateClientConnection = nil

	serverStateRemote = nil
	serverBinaryStateMode = false
	table.clear(serverBinaryStatesById)
	serverBinaryGlobalCount = 0
	serverBinaryHasRefs = false
	stateChunkSeq = 0
	table.clear(globalStates)
	table.clear(playerStates)
	anyGlobalDirty = false
	anyPlayerDirty = false
	table.clear(hydratedPlayers)
	table.clear(hydratedAtByPlayer)

	clientHydrated = false
	table.clear(clientHydrationWaiters)
	table.clear(clientManagedReady)
	table.clear(clientManagedWaiters)
	table.clear(clientGlobalStore)
	table.clear(clientPlayerStore)
	table.clear(clientWatchers)
	for _, list in pairs(clientSubscribers) do
		for _, entry in ipairs(list) do
			entry.active = false
		end
	end
	table.clear(clientSubscribers)
	for _, view in pairs(clientMapViews) do
		if view.cleanup ~= nil then
			pcall(view.cleanup)
		end
	end
	table.clear(clientMapViews)
	activeApplyEmbeddedBinaryState = nil
end)

function StateWire.markGlobalDirty()
	anyGlobalDirty = true
end

function StateWire.markPlayerDirty()
	anyPlayerDirty = true
end

function StateWire.isGlobalDirty(): boolean
	return anyGlobalDirty
end

function StateWire.isPlayerDirty(): boolean
	return anyPlayerDirty
end

function StateWire.isAnyDirty(): boolean
	return anyGlobalDirty or anyPlayerDirty
end

function StateWire.isBinaryStateMode(): boolean
	return serverBinaryStateMode
end

function StateWire.getServerStateRemote(): any
	return serverStateRemote
end

function StateWire.isClientHydrated(): boolean
	return clientHydrated
end

function StateWire.dropHydratedPlayer(player: any)
	hydratedPlayers[player] = nil
	hydratedAtByPlayer[player] = nil
end

function StateWire.buildBinaryStateTable(schema: RuntimeSchema): (boolean, { StateSchema }, number, boolean)
	if schema.stateWire ~= "buffer" then
		return false, {}, 0, false
	end
	local list: { StateSchema } = {}
	local globalCount = 0
	local anyRefs = false
	for _, grp in ipairs(STATE_SCHEMA_GROUPS) do
		local bucket = (schema :: any)[grp.field]
		if bucket ~= nil then
			for _, states in pairs(bucket) do
				for _, st in pairs(states) do
					if type(st.id) == "number" then
						list[st.id] = st
						if grp.isGlobal then
							globalCount += 1
						end
						if st.hasRefs then
							anyRefs = true
						end
					end
				end
			end
		end
	end
	if #list == 0 then
		return false, {}, 0, false
	end
	return true, list, schema.globalStateCount or globalCount, anyRefs
end

function StateWire.hasAnySchemaState(schema: RuntimeSchema): boolean
	for _, grp in ipairs(STATE_SCHEMA_GROUPS) do
		local bucket = (schema :: any)[grp.field]
		if bucket ~= nil then
			for _ in pairs(bucket) do
				return true
			end
		end
	end
	return false
end

local function buildBinaryStateFrames(
	srcBuf: buffer,
	startOff: number,
	payloadLen: number,
	isSnapshot: boolean
): (buffer?, { buffer }?)
	local chunkLimit = Env.getStateChunkBytes()
	if payloadLen <= chunkLimit then
		local out = buffer.create(payloadLen)
		if payloadLen > 0 then
			buffer.copy(out, 0, srcBuf, startOff, payloadLen)
		end
		return out, nil
	end

	stateChunkSeq = (stateChunkSeq % 255) + 1
	local seqId = stateChunkSeq
	local chunkOp = if isSnapshot then Env.STATE_OP_SNAPSHOT_CHUNK else Env.STATE_OP_DELTA_CHUNK
	local chunks: { buffer } = {}
	local offset = 0
	while offset < payloadLen do
		local sliceLen = payloadLen - offset
		if sliceLen > chunkLimit then
			sliceLen = chunkLimit
		end
		local chunk = buffer.create(10 + sliceLen)
		buffer.writeu8(chunk, 0, chunkOp)
		buffer.writeu8(chunk, 1, seqId)
		buffer.writeu32(chunk, 2, payloadLen)
		buffer.writeu32(chunk, 6, offset)
		buffer.copy(chunk, 10, srcBuf, startOff + offset, sliceLen)
		table.insert(chunks, chunk)
		offset += sliceLen
	end
	return nil, chunks
end

local function sendBinaryStateFrames(
	remote: any,
	player: any,
	singleBuf: buffer?,
	chunks: { buffer }?,
	refs: { any }?,
	rc: number
)
	if singleBuf ~= nil then
		Env.fireClientPacked(remote, player, singleBuf, refs, rc)
		return
	end
	if chunks ~= nil then
		local count = #chunks
		for i = 1, count - 1 do
			remote:FireClient(player, chunks[i])
		end
		Env.fireClientPacked(remote, player, chunks[count], refs, rc)
	end
end

local function finalizeDeltaFrame(
	buf: buffer,
	off: number,
	changedCount: number
): (buffer, buffer?, { buffer }?)
	if changedCount == 1 then
		buffer.writeu8(buf, 1, Env.STATE_OP_DELTA_SINGLE)
		local singleBuf, chunks = buildBinaryStateFrames(buf, 1, off - 1, false)
		return buf, singleBuf, chunks
	elseif changedCount >= 2 then
		if changedCount < 254 then
			buffer.writeu8(buf, 0, Env.STATE_OP_DELTA_BATCH)
			buffer.writeu8(buf, 1, changedCount)
			local singleBuf, chunks = buildBinaryStateFrames(buf, 0, off, false)
			return buf, singleBuf, chunks
		end
		local payLen = off - 2
		buf = Codec.ensure(buf, off, 2, Env.STATE_MAX_BUFFER_BYTES)
		if payLen > 0 then
			buffer.copy(buf, 4, buf, 2, payLen)
		end
		buffer.writeu8(buf, 0, Env.STATE_OP_DELTA_BATCH)
		buffer.writeu8(buf, 1, 254)
		buffer.writeu16(buf, 2, changedCount)
		local singleBuf, chunks = buildBinaryStateFrames(buf, 0, off + 2, false)
		return buf, singleBuf, chunks
	end
	return buf, nil, nil
end

function StateWire.encodeGlobalBinaryDelta(): (boolean, any, buffer?, { buffer }?, { any }?, number)
	anyGlobalDirty = false
	local scratchBuf = Codec.acquireScratch()
	local refs: { any }? = if serverBinaryHasRefs then {} else nil
	local rc = 0
	local singleBuf: buffer? = nil
	local chunks: { buffer }? = nil
	local encOk, encErr = pcall(function()
		local buf = scratchBuf
		local off = 2 -- reserve 2B header: [0x02] at off=1 for single, or [0x03][count] at off=0..1 for batch
		local changedCount = 0
		for id = 1, serverBinaryGlobalCount do
			local st = serverBinaryStatesById[id]
			if st ~= nil and st.key ~= nil and st.writeDelta ~= nil then
				local record = globalStates[st.key]
				if record ~= nil and record._isDirty() then
					local prevVal, curVal = record._consumePair()
					local entryOff = off
					buf, off = Codec.writeU32Compact(buf, off, id, Env.STATE_MAX_BUFFER_BYTES)
					local ch: boolean
					ch, buf, off, rc =
						(st.writeDelta :: any)(buf, off, refs, rc, prevVal, curVal, Env.STATE_MAX_BUFFER_BYTES)
					if ch then
						changedCount += 1
					else
						off = entryOff
					end
				end
			end
		end
		buf, singleBuf, chunks = finalizeDeltaFrame(buf, off, changedCount)
		scratchBuf = buf
	end)
	Codec.releaseScratch(scratchBuf)
	return encOk, encErr, singleBuf, chunks, refs, rc
end

function StateWire.sendGlobalBinaryDelta(
	singleBuf: buffer?,
	chunks: { buffer }?,
	refs: { any }?,
	rc: number
)
	local remote = serverStateRemote
	if remote == nil or (singleBuf == nil and chunks == nil) then
		return
	end
	local playerLifecycle = Lifecycle.playerLifecycle
	for player in hydratedPlayers do
		if playerLifecycle[player] ~= "leaving" then
			sendBinaryStateFrames(remote, player, singleBuf, chunks, refs, rc)
		end
	end
end

function StateWire.initServerState(schema: RuntimeSchema, stateRemote: any)
	serverStateRemote = stateRemote
	serverBinaryStateMode, serverBinaryStatesById, serverBinaryGlobalCount, serverBinaryHasRefs =
		StateWire.buildBinaryStateTable(schema)
end

function StateWire.sendSnapshotToPlayer(player: any)
	local stateRemote = serverStateRemote
	if stateRemote == nil then
		return
	end
	local playerLifecycle = Lifecycle.playerLifecycle
	if serverBinaryStateMode then
		local scratchBuf = Codec.acquireScratch()
		local refs: { any }? = if serverBinaryHasRefs then {} else nil
		local rc = 0
		local singleBuf: buffer? = nil
		local chunks: { buffer }? = nil
		local encOk, encErr = pcall(function()
			local buf = scratchBuf
			buf = Codec.ensure(buf, 0, 1, Env.STATE_MAX_BUFFER_BYTES)
			buffer.writeu8(buf, 0, Env.STATE_OP_SNAPSHOT)
			local off = 1
			local totalStates = #serverBinaryStatesById
			for id = 1, totalStates do
				local st = serverBinaryStatesById[id]
				if st ~= nil and st.key ~= nil and st.writeValue ~= nil then
					if id <= serverBinaryGlobalCount then
						local gs = globalStates[st.key]
						local val = if gs ~= nil then gs._getSnapshot() else nil
						buf, off, rc =
							(st.writeValue :: any)(buf, off, refs, rc, val, Env.STATE_MAX_BUFFER_BYTES)
					elseif st.managed then
						local ps = playerStates[st.key]
						local hasVal, val = false, nil
						if ps ~= nil and ps._getManagedSnapshotForPlayer ~= nil then
							hasVal, val = ps._getManagedSnapshotForPlayer(player)
						end
						buf = Codec.ensure(buf, off, 1, Env.STATE_MAX_BUFFER_BYTES)
						if hasVal then
							buffer.writeu8(buf, off, 1)
							off += 1
							buf, off, rc = (st.writeValue :: any)(
								buf,
								off,
								refs,
								rc,
								val,
								Env.STATE_MAX_BUFFER_BYTES
							)
						else
							buffer.writeu8(buf, off, 0)
							off += 1
						end
					else
						local ps = playerStates[st.key]
						local val = if ps ~= nil then ps._getSnapshotForPlayer(player) else nil
						buf, off, rc =
							(st.writeValue :: any)(buf, off, refs, rc, val, Env.STATE_MAX_BUFFER_BYTES)
					end
				end
			end
			scratchBuf = buf
			singleBuf, chunks = buildBinaryStateFrames(buf, 0, off, true)
		end)
		Codec.releaseScratch(scratchBuf)
		if not encOk then
			error(encErr, 0)
		end
		hydratedPlayers[player] = true
		hydratedAtByPlayer[player] = Env.getClock()
		if activeInspector ~= nil then
			activeInspector.markStateDirty()
		end
		if playerLifecycle[player] == nil then
			playerLifecycle[player] = "active"
		end
		sendBinaryStateFrames(stateRemote, player, singleBuf, chunks, refs, rc)
		return
	end

	local globalSnap: { [string]: any } = {}
	for key, gs in pairs(globalStates) do
		globalSnap[key] = State.deepClone(gs._getSnapshot())
	end
	local playerSnap: { [string]: any } = {}
	local managedReadySnap: { [string]: boolean }? = nil
	for key, ps in pairs(playerStates) do
		if ps._getManagedSnapshotForPlayer ~= nil then
			local readyMap = managedReadySnap
			if readyMap == nil then
				readyMap = {}
				managedReadySnap = readyMap
			end
			local hasVal, val = ps._getManagedSnapshotForPlayer(player)
			if hasVal then
				playerSnap[key] = State.deepClone(val)
				readyMap[key] = true
			else
				readyMap[key] = false
			end
		else
			playerSnap[key] = State.deepClone(ps._getSnapshotForPlayer(player))
		end
	end
	hydratedPlayers[player] = true
	hydratedAtByPlayer[player] = Env.getClock()
	if activeInspector ~= nil then
		activeInspector.markStateDirty()
	end
	if playerLifecycle[player] == nil then
		playerLifecycle[player] = "active"
	end
	stateRemote:FireClient(player, "snapshot", {
		global = globalSnap,
		player = playerSnap,
		managedReady = managedReadySnap,
	})
end

--- Flushes all pending global and per-player state deltas to hydrated clients.
--- Automatically called on Heartbeat and synchronously before any reliable RoGrid event/request send.
function StateWire.flushStates()
	if not anyGlobalDirty and not anyPlayerDirty then
		return
	end
	local remote = serverStateRemote
	if remote == nil then
		return
	end
	local playerLifecycle = Lifecycle.playerLifecycle

	if serverBinaryStateMode then
		-- 1. Binary global deltas: encode ONCE, broadcast same buffer to all hydrated players
		if anyGlobalDirty then
			local encOk, encErr, singleBuf, chunks, refs, rc = StateWire.encodeGlobalBinaryDelta()
			if not encOk then
				Env.logWarn("[RoGrid] Failed to encode global state delta: " .. tostring(encErr))
			elseif singleBuf ~= nil or chunks ~= nil then
				StateWire.sendGlobalBinaryDelta(singleBuf, chunks, refs, rc)
			end
		end

		-- 2. Binary per-player deltas: encode privately per dirty player (strict per-player isolation)
		if anyPlayerDirty then
			anyPlayerDirty = false
			local dirtyPlayers: { [any]: boolean } = {}
			local hasAnyDirtyPlayer = false
			for _, record in playerStates do
				record._collectDirtyPlayers(hydratedPlayers, dirtyPlayers)
			end
			for _ in dirtyPlayers do
				hasAnyDirtyPlayer = true
				break
			end
			if hasAnyDirtyPlayer then
				local totalStates = #serverBinaryStatesById
				for player in dirtyPlayers do
					if hydratedPlayers[player] and playerLifecycle[player] ~= "leaving" then
						local scratchBuf = Codec.acquireScratch()
						local refs: { any }? = if serverBinaryHasRefs then {} else nil
						local rc = 0
						local singleBuf: buffer? = nil
						local chunks: { buffer }? = nil
						local consumedManaged: { { rec: any, op: string, prevLastSent: any } } = {}
						local encOk, encErr = pcall(function()
							local buf = scratchBuf
							local off = 2
							local changedCount = 0
							for id = serverBinaryGlobalCount + 1, totalStates do
								local st = serverBinaryStatesById[id]
								if st ~= nil and st.key ~= nil then
									local record = playerStates[st.key]
									if record ~= nil then
										if st.managed and record._consumeManagedForPlayer ~= nil then
											local managedOp, prevVal, curVal =
												record._consumeManagedForPlayer(player)
											if managedOp ~= nil then
												table.insert(consumedManaged, {
													rec = record,
													op = managedOp,
													prevLastSent = prevVal,
												})
											end
											if managedOp == "detach" then
												buf, off = Codec.writeU32Compact(buf, off, id, Env.STATE_MAX_BUFFER_BYTES)
												buf = Codec.ensure(buf, off, 1, Env.STATE_MAX_BUFFER_BYTES)
												buffer.writeu8(buf, off, Env.MANAGED_DELTA_DETACH)
												off += 1
												changedCount += 1
											elseif managedOp == "attach" and st.writeValue ~= nil then
												buf, off = Codec.writeU32Compact(buf, off, id, Env.STATE_MAX_BUFFER_BYTES)
												buf = Codec.ensure(buf, off, 1, Env.STATE_MAX_BUFFER_BYTES)
												buffer.writeu8(buf, off, Env.MANAGED_DELTA_ATTACH)
												off += 1
												buf, off, rc = (st.writeValue :: any)(
													buf,
													off,
													refs,
													rc,
													curVal,
													Env.STATE_MAX_BUFFER_BYTES
												)
												changedCount += 1
											elseif managedOp == "delta" and st.writeDelta ~= nil then
												local entryOff = off
												buf, off = Codec.writeU32Compact(buf, off, id, Env.STATE_MAX_BUFFER_BYTES)
												buf = Codec.ensure(buf, off, 1, Env.STATE_MAX_BUFFER_BYTES)
												buffer.writeu8(buf, off, Env.MANAGED_DELTA_PATCH)
												off += 1
												local ch: boolean
												ch, buf, off, rc = (st.writeDelta :: any)(
													buf,
													off,
													refs,
													rc,
													prevVal,
													curVal,
													Env.STATE_MAX_BUFFER_BYTES
												)
												if ch then
													changedCount += 1
												else
													off = entryOff
												end
											end
										elseif st.writeDelta ~= nil then
											local wasDirty, prevVal, curVal = record._consumePairForPlayer(player)
											if wasDirty then
												local entryOff = off
												buf, off = Codec.writeU32Compact(buf, off, id, Env.STATE_MAX_BUFFER_BYTES)
												local ch: boolean
												ch, buf, off, rc = (st.writeDelta :: any)(
													buf,
													off,
													refs,
													rc,
													prevVal,
													curVal,
													Env.STATE_MAX_BUFFER_BYTES
												)
												if ch then
													changedCount += 1
												else
													off = entryOff
												end
											end
										end
									end
								end
							end
							buf, singleBuf, chunks = finalizeDeltaFrame(buf, off, changedCount)
							scratchBuf = buf
						end)
						Codec.releaseScratch(scratchBuf)
						if not encOk then
							for _, item in ipairs(consumedManaged) do
								if item.rec._restoreManagedOpForPlayer ~= nil then
									item.rec._restoreManagedOpForPlayer(player, item.op, item.prevLastSent)
								end
							end
							if #consumedManaged > 0 then
								anyPlayerDirty = true
							end
							Env.logWarn(
								"[RoGrid] Failed to encode player state delta for "
									.. tostring(player)
									.. ": "
									.. tostring(encErr)
							)
						elseif singleBuf ~= nil or chunks ~= nil then
							sendBinaryStateFrames(remote, player, singleBuf, chunks, refs, rc)
						end
					end
				end
			end
		end
		return
	end

	-- Standard Lua table state wire fallback (`wire = "standard"` or hand-written test schemas)
	if anyGlobalDirty then
		anyGlobalDirty = false
		local globalBatch: { any }? = nil
		for key, record in globalStates do
			if record._isDirty() then
				local patch = record._consumePatch()
				if patch ~= nil then
					if globalBatch == nil then
						globalBatch = {}
					end
					table.insert(globalBatch :: { any }, {
						scope = "global",
						key = key,
						replace = patch.replace,
						value = patch.value,
						set = patch.set,
						remove = patch.remove,
					})
				end
			end
		end

		if globalBatch ~= nil then
			for player in hydratedPlayers do
				if playerLifecycle[player] ~= "leaving" then
					remote:FireClient(player, "delta", globalBatch)
				end
			end
		end
	end

	if anyPlayerDirty then
		anyPlayerDirty = false
		local perPlayerBatches: { [any]: { any } }? = nil
		for key, record in playerStates do
			if perPlayerBatches == nil then
				perPlayerBatches = {}
			end
			record._collectDirtyPatches(key, hydratedPlayers, perPlayerBatches)
		end

		if perPlayerBatches ~= nil then
			for player, batch in perPlayerBatches do
				if #batch > 0 and hydratedPlayers[player] and playerLifecycle[player] ~= "leaving" then
					remote:FireClient(player, "delta", batch)
				end
			end
		end
	end
end

-- Client state helpers

local function runWatcher(entry: WatcherEntry, storeKey: string, nextVal: any, prevVal: any)
	if not entry.active then
		return
	end
	local ok, err = xpcall(entry.fn, Env.captureTraceback, nextVal, prevVal)
	if not ok then
		Env.logWarn(
			string.format(
				"[RoGrid] Error in state watcher for '%s': %s",
				storeKey,
				tostring(err)
			)
		)
	end
end

StateWire.runWatcher = runWatcher

function StateWire.addWatcher(
	watchKey: string,
	fn: (value: any, previous: any?) -> ()
): (WatcherEntry, StateConnection)
	local list = clientWatchers[watchKey]
	if list == nil then
		list = {}
		clientWatchers[watchKey] = list
	end
	local entry: WatcherEntry = {
		fn = fn,
		active = true,
	}
	table.insert(list, entry)

	local conn: StateConnection = table.freeze({
		Disconnect = function(_self: any)
			if not entry.active then
				return
			end
			entry.active = false
			local currentList = clientWatchers[watchKey]
			if currentList ~= nil then
				local idx = table.find(currentList, entry)
				if idx ~= nil then
					table.remove(currentList, idx)
				end
				if #currentList == 0 then
					clientWatchers[watchKey] = nil
				end
			end
		end,
	})
	return entry, conn
end

local function runSubscriber(entry: SubscriberEntry, storeKey: string, nextVal: any, ready: boolean)
	if not entry.active then
		return
	end
	local ok, err = xpcall(entry.fn, Env.captureTraceback, nextVal, ready)
	if not ok then
		Env.logWarn(
			string.format(
				"[RoGrid] Error in state subscriber for '%s': %s",
				storeKey,
				tostring(err)
			)
		)
	end
end

local function notifySubscribers(storeKey: string, nextVal: any, ready: boolean)
	local list = clientSubscribers[storeKey]
	if list == nil or #list == 0 then
		return
	end
	local snapshotList = table.clone(list)
	local t = Env.getTask()
	for _, entry in ipairs(snapshotList) do
		if entry.active then
			t.spawn(runSubscriber, entry, storeKey, nextVal, ready)
		end
	end
end

function StateWire.addSubscriber(
	watchKey: string,
	fn: (value: any, ready: boolean) -> ()
): StateConnection
	local list = clientSubscribers[watchKey]
	if list == nil then
		list = {}
		clientSubscribers[watchKey] = list
	end
	local entry: SubscriberEntry = {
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
			local currentList = clientSubscribers[watchKey]
			if currentList ~= nil then
				local idx = table.find(currentList, entry)
				if idx ~= nil then
					table.remove(currentList, idx)
				end
				if #currentList == 0 then
					clientSubscribers[watchKey] = nil
				end
			end
		end,
	})
end

local function dispatchWatcherList(
	snapshotList: { WatcherEntry }?,
	storeKey: string,
	nextVal: any,
	prevVal: any
)
	if snapshotList == nil or #snapshotList == 0 then
		return
	end
	local t = Env.getTask()
	for _, entry in ipairs(snapshotList) do
		if entry.active then
			t.spawn(runWatcher, entry, storeKey, nextVal, prevVal)
		end
	end
end

local function notifyWatchers(storeKey: string, nextVal: any, prevVal: any)
	local mapView = clientMapViews[storeKey]
	if mapView ~= nil and mapView.onWireUpdate ~= nil then
		mapView.onWireUpdate(nextVal)
	end
	local list = clientWatchers[storeKey]
	if list ~= nil and #list > 0 then
		dispatchWatcherList(table.clone(list), storeKey, nextVal, prevVal)
	end
	notifySubscribers(storeKey, nextVal, true)
end

local function wakeManagedWaiters(key: string)
	local waiters = clientManagedWaiters[key]
	if waiters == nil then
		return
	end
	clientManagedWaiters[key] = nil
	local tWait = Env.getTask()
	for _, waiter in ipairs(waiters) do
		if coroutine.status(waiter) == "suspended" then
			tWait.spawn(waiter)
		end
	end
end

local function resumeHydrationWaiters()
	local waiters = table.clone(clientHydrationWaiters)
	table.clear(clientHydrationWaiters)
	local tWait = Env.getTask()
	for _, waiter in ipairs(waiters) do
		if coroutine.status(waiter) == "suspended" then
			tWait.spawn(waiter)
		end
	end
end

local function flushInitialMapHydrations()
	local views: { any } = {}
	for _, view in pairs(clientMapViews) do
		table.insert(views, view)
	end
	for _, view in ipairs(views) do
		if view.onInitialHydration ~= nil then
			view.onInitialHydration()
		end
	end
end

function StateWire.waitForClientHydration()
	if clientHydrated then
		return
	end
	local t = Env.getTask()
	local running = coroutine.running()
	local warnThread: thread? = t.delay(Env.HYDRATION_WARN_TIMEOUT, function()
		if not clientHydrated then
			Env.logWarn(
				"[RoGrid] Infinite yield possible waiting for replicated state hydration (did RoGridBoot.client run?)"
			)
		end
	end)
	table.insert(clientHydrationWaiters, running)
	coroutine.yield()
	if warnThread ~= nil then
		pcall(t.cancel, warnThread)
	end
end

function StateWire.waitForManagedStateReady(key: string)
	StateWire.waitForClientHydration()
	if clientManagedReady[key] then
		return
	end
	local t = Env.getTask()
	local running = coroutine.running()
	local warnThread: thread? = t.delay(Env.HYDRATION_WARN_TIMEOUT, function()
		if not clientManagedReady[key] then
			Env.logWarn(
				string.format(
					"[RoGrid] Infinite yield possible waiting for managed state '%s' to attach on the server (use .isReady() or .watch() for non-blocking UI)",
					key
				)
			)
		end
	end)
	local list = clientManagedWaiters[key]
	if list == nil then
		list = {}
		clientManagedWaiters[key] = list
	end
	table.insert(list, running)
	coroutine.yield()
	if warnThread ~= nil then
		pcall(t.cancel, warnThread)
	end
end

function StateWire.applyEmbeddedBinaryState(
	buf: buffer,
	startOff: number,
	endOff: number,
	refs: { any }?,
	ri: number,
	rc: number
): (boolean, number)
	if activeApplyEmbeddedBinaryState ~= nil then
		return activeApplyEmbeddedBinaryState(buf, startOff, endOff, refs, ri, rc)
	end
	return true, ri
end

local function createChunkReassembler(
	onComplete: (fullBuf: buffer, fullLen: number, refs: { any }?, rc: number) -> ()
): {
	reset: () -> (),
	feed: (rawBuf: buffer, len: number, refs: { any }?, rc: number) -> (),
}
	local pendingId: number? = nil
	local pendingBuf: buffer? = nil
	local pendingTotal = 0
	local pendingOff = 0

	local function reset()
		pendingBuf = nil
		pendingId = nil
		pendingTotal = 0
		pendingOff = 0
	end

	local function feed(rawBuf: buffer, len: number, refs: { any }?, rc: number)
		if len < 10 then
			return
		end
		local seqId = buffer.readu8(rawBuf, 1)
		local totalBytes = buffer.readu32(rawBuf, 2)
		local chunkOff = buffer.readu32(rawBuf, 6)
		local sliceLen = len - 10
		if totalBytes < 1 or totalBytes > Env.STATE_MAX_BUFFER_BYTES or chunkOff + sliceLen > totalBytes then
			return
		end
		if chunkOff == 0 then
			pendingId = seqId
			pendingTotal = totalBytes
			pendingOff = 0
			pendingBuf = buffer.create(totalBytes)
		elseif
			pendingBuf == nil
			or pendingId ~= seqId
			or pendingOff ~= chunkOff
			or pendingTotal ~= totalBytes
		then
			return
		end
		buffer.copy(pendingBuf :: buffer, chunkOff, rawBuf, 10, sliceLen)
		pendingOff += sliceLen
		if pendingOff == pendingTotal then
			local fullBuf = pendingBuf :: buffer
			local fullLen = pendingTotal
			reset()
			onComplete(fullBuf, fullLen, refs, rc)
		end
	end

	return {
		reset = reset,
		feed = feed,
	}
end

function StateWire.initClientState(schema: RuntimeSchema, root: any)
	if not StateWire.hasAnySchemaState(schema) then
		clientHydrated = true
		return
	end

	local stateRemote = root:WaitForChild(Env.STATE_REMOTE_NAME)
	Env.disconnect(stateClientConnection)
	stateClientConnection = nil

	local isBinaryState, clientStatesById, clientGlobalCount = StateWire.buildBinaryStateTable(schema)
	if isBinaryState then
		local totalStates = #clientStatesById

		local function applyBinarySnapshot(buf: buffer, startOff: number, len: number, refs: { any }?, rc: number)
			local ok, err = pcall(function()
				local off = startOff
				local ri = 0
				local budget = Env.STATE_DECODE_BUDGET
				local alreadyHydrated = clientHydrated
				local pendingInitialSubs: { { key: string, val: any } } = {}
				local pendingWatcherEvents: { { key: string, nextVal: any, prevVal: any } } = {}
				local pendingDetachSubs: { string } = {}
				local pendingManagedWake: { string } = {}
				for id = 1, totalStates do
					local st = clientStatesById[id]
					if st ~= nil and st.key ~= nil and st.readValue ~= nil then
						if id <= clientGlobalCount then
							local val: any
							val, off, ri, budget =
								(st.readValue :: any)(buf, off, len, refs, ri, rc, budget)
							local frozen = Codec.deepFreeze(val)
							local prevVal = clientGlobalStore[st.key]
							clientGlobalStore[st.key] = frozen
							if not alreadyHydrated then
								table.insert(pendingInitialSubs, { key = "global:" .. st.key, val = frozen })
							elseif not State.deepEqual(prevVal, frozen) then
								table.insert(pendingWatcherEvents, {
									key = "global:" .. st.key,
									nextVal = frozen,
									prevVal = prevVal,
								})
							end
						elseif st.managed then
							if off >= len then
								error("truncated managed state presence flag", 0)
							end
							local present = buffer.readu8(buf, off)
							off += 1
							if present == 1 then
								local val: any
								val, off, ri, budget =
									(st.readValue :: any)(buf, off, len, refs, ri, rc, budget)
								local frozen = Codec.deepFreeze(val)
								local wasReady = clientManagedReady[st.key] == true
								local prevVal = if wasReady then clientPlayerStore[st.key] else nil
								clientPlayerStore[st.key] = frozen
								clientManagedReady[st.key] = true
								table.insert(pendingManagedWake, st.key)
								if (not wasReady) or (alreadyHydrated and not State.deepEqual(prevVal, frozen)) then
									table.insert(pendingWatcherEvents, {
										key = "player:" .. st.key,
										nextVal = frozen,
										prevVal = prevVal,
									})
								end
							elseif present == 0 then
								local wasReady = clientManagedReady[st.key] == true
								clientManagedReady[st.key] = false
								clientPlayerStore[st.key] = nil
								if wasReady then
									table.insert(pendingDetachSubs, st.key)
								end
							else
								error("invalid managed state presence flag", 0)
							end
						else
							local val: any
							val, off, ri, budget =
								(st.readValue :: any)(buf, off, len, refs, ri, rc, budget)
							local frozen = Codec.deepFreeze(val)
							local prevVal = clientPlayerStore[st.key]
							clientPlayerStore[st.key] = frozen
							if not alreadyHydrated then
								table.insert(pendingInitialSubs, { key = "player:" .. st.key, val = frozen })
							elseif not State.deepEqual(prevVal, frozen) then
								table.insert(pendingWatcherEvents, {
									key = "player:" .. st.key,
									nextVal = frozen,
									prevVal = prevVal,
								})
							end
						end
					end
				end
				if off ~= len then
					error("trailing bytes in state snapshot", 0)
				end
				clientHydrated = true
				-- Capture watcher lists BEFORE any subscriber/watcher callback runs so newly
				-- registered watchers inside callbacks (which fire their own initial value)
				-- are never double-fired by this hydration pass.
				local initialWatcherSnaps: { [string]: { WatcherEntry } } = {}
				if not alreadyHydrated then
					for _, item in ipairs(pendingInitialSubs) do
						local wList = clientWatchers[item.key]
						if wList ~= nil and #wList > 0 then
							initialWatcherSnaps[item.key] = table.clone(wList)
						end
					end
				end
				local eventWatcherSnaps: { { WatcherEntry }? } = {}
				for i, ev in ipairs(pendingWatcherEvents) do
					local wList = clientWatchers[ev.key]
					if wList ~= nil and #wList > 0 then
						eventWatcherSnaps[i] = table.clone(wList)
					end
				end
				if not alreadyHydrated then
					flushInitialMapHydrations()
					for _, item in ipairs(pendingInitialSubs) do
						dispatchWatcherList(initialWatcherSnaps[item.key], item.key, item.val, nil)
						notifySubscribers(item.key, item.val, true)
					end
				end
				for i, ev in ipairs(pendingWatcherEvents) do
					local mapView = clientMapViews[ev.key]
					if mapView ~= nil and mapView.onWireUpdate ~= nil then
						mapView.onWireUpdate(ev.nextVal)
					end
					dispatchWatcherList(eventWatcherSnaps[i], ev.key, ev.nextVal, ev.prevVal)
					notifySubscribers(ev.key, ev.nextVal, true)
				end
				for _, dKey in ipairs(pendingDetachSubs) do
					notifySubscribers("player:" .. dKey, nil, false)
				end
				if not alreadyHydrated then
					resumeHydrationWaiters()
				end
				for _, mKey in ipairs(pendingManagedWake) do
					wakeManagedWaiters(mKey)
				end
			end)
			if not ok then
				Env.logWarn("[RoGrid] Failed to decode binary state snapshot: " .. tostring(err))
			end
		end

		local function applyBinaryDelta(buf: buffer, startOff: number, len: number, refs: { any }?, rc: number)
			if not clientHydrated then
				return
			end
			local ok, err = pcall(function()
				if startOff >= len then
					error("empty state delta", 0)
				end
				local op = buffer.readu8(buf, startOff)
				local off = startOff + 1
				local count: number
				if op == Env.STATE_OP_DELTA_SINGLE then
					count = 1
				elseif op == Env.STATE_OP_DELTA_BATCH then
					count, off = Codec.readLen(buf, off)
				else
					error("invalid state delta opcode", 0)
				end
				local ri = 0
				local budget = Env.STATE_DECODE_BUDGET
				for _ = 1, count do
					local id: number
					id, off = Codec.readU32Compact(buf, off)
					local st = clientStatesById[id]
					if st == nil or st.key == nil then
						error("unknown binary state id " .. tostring(id), 0)
					end
					local isGlobal = id <= clientGlobalCount
					if not isGlobal and st.managed then
						if off >= len then
							error("truncated managed delta sub-op", 0)
						end
						local subOp = buffer.readu8(buf, off)
						off += 1
						if subOp == Env.MANAGED_DELTA_DETACH then
							local wasReady = clientManagedReady[st.key] == true
							clientManagedReady[st.key] = false
							clientPlayerStore[st.key] = nil
							if wasReady then
								notifySubscribers("player:" .. st.key, nil, false)
							end
						elseif subOp == Env.MANAGED_DELTA_ATTACH then
							if st.readValue == nil then
								error("missing readValue for managed state " .. tostring(id), 0)
							end
							local val: any
							val, off, ri, budget =
								(st.readValue :: any)(buf, off, len, refs, ri, rc, budget)
							local frozen = Codec.deepFreeze(val)
							local wasReady = clientManagedReady[st.key] == true
							local prevVal = if wasReady then clientPlayerStore[st.key] else nil
							clientPlayerStore[st.key] = frozen
							clientManagedReady[st.key] = true
							notifyWatchers("player:" .. st.key, frozen, prevVal)
							wakeManagedWaiters(st.key)
						elseif subOp == Env.MANAGED_DELTA_PATCH then
							if st.applyDelta == nil then
								error("missing applyDelta for managed state " .. tostring(id), 0)
							end
							if not clientManagedReady[st.key] then
								error("delta received for unattached managed state " .. st.key, 0)
							end
							local prevVal = clientPlayerStore[st.key]
							local nextVal: any
							nextVal, off, ri, budget =
								(st.applyDelta :: any)(buf, off, len, refs, ri, rc, budget, prevVal)
							clientPlayerStore[st.key] = nextVal
							notifyWatchers("player:" .. st.key, nextVal, prevVal)
						else
							error("invalid managed delta sub-op " .. tostring(subOp), 0)
						end
					else
						if st.applyDelta == nil then
							error("unknown binary state id " .. tostring(id), 0)
						end
						local store = if isGlobal then clientGlobalStore else clientPlayerStore
						local prevVal = store[st.key]
						local nextVal: any
						nextVal, off, ri, budget =
							(st.applyDelta :: any)(buf, off, len, refs, ri, rc, budget, prevVal)
						store[st.key] = nextVal
						local watchKey = (if isGlobal then "global:" else "player:") .. st.key
						notifyWatchers(watchKey, nextVal, prevVal)
					end
				end
				if off ~= len then
					error("trailing bytes in state delta", 0)
				end
			end)
			if not ok then
				Env.logWarn("[RoGrid] Failed to apply binary state delta: " .. tostring(err))
			end
		end

		activeApplyEmbeddedBinaryState = function(
			buf: buffer,
			startOff: number,
			endOff: number,
			refs: { any }?,
			ri: number,
			rc: number
		): (boolean, number)
			applyBinaryDelta(buf, startOff, endOff, refs, rc)
			return true, ri
		end

		local snapReassembler = createChunkReassembler(function(fullBuf, fullLen, refs, rc)
			if buffer.readu8(fullBuf, 0) == Env.STATE_OP_SNAPSHOT then
				applyBinarySnapshot(fullBuf, 1, fullLen, refs, rc)
			end
		end)
		local deltaReassembler = createChunkReassembler(function(fullBuf, fullLen, refs, rc)
			applyBinaryDelta(fullBuf, 0, fullLen, refs, rc)
		end)

		stateClientConnection = stateRemote.OnClientEvent:Connect(function(rawBuf: any, ...: any)
			if type(rawBuf) ~= "buffer" then
				return
			end
			local len = buffer.len(rawBuf)
			if len < 1 then
				return
			end
			local op = buffer.readu8(rawBuf, 0)
			local rc = select("#", ...)
			local refs: { any }? = if rc > 0 then table.pack(...) else nil

			if op == Env.STATE_OP_SNAPSHOT then
				snapReassembler.reset()
				applyBinarySnapshot(rawBuf, 1, len, refs, rc)
			elseif op == Env.STATE_OP_DELTA_SINGLE or op == Env.STATE_OP_DELTA_BATCH then
				applyBinaryDelta(rawBuf, 0, len, refs, rc)
			elseif op == Env.STATE_OP_SNAPSHOT_CHUNK then
				snapReassembler.feed(rawBuf, len, refs, rc)
			elseif op == Env.STATE_OP_DELTA_CHUNK then
				if clientHydrated then
					deltaReassembler.feed(rawBuf, len, refs, rc)
				end
			end
		end)
	else
		stateClientConnection = stateRemote.OnClientEvent:Connect(function(msgType: any, payload: any)
			if msgType == "snapshot" and type(payload) == "table" then
				local alreadyHydrated = clientHydrated
				local pendingInitialSubs: { { key: string, val: any } } = {}
				local seenInitialSub: { [string]: boolean } = {}
				local pendingWatcherEvents: { { key: string, nextVal: any, prevVal: any } } = {}
				local pendingDetachSubs: { string } = {}
				local pendingManagedWake: { string } = {}
				if type(payload.global) == "table" then
					for key, val in pairs(payload.global) do
						local prevVal = clientGlobalStore[key]
						local frozen = State.deepFreeze(State.deepClone(val))
						clientGlobalStore[key] = frozen
						if not alreadyHydrated then
							local subKey = "global:" .. key
							seenInitialSub[subKey] = true
							table.insert(pendingInitialSubs, { key = subKey, val = frozen })
						elseif not State.deepEqual(prevVal, frozen) then
							table.insert(pendingWatcherEvents, {
								key = "global:" .. key,
								nextVal = frozen,
								prevVal = prevVal,
							})
						end
					end
				end
				local managedReadyMap = if type(payload.managedReady) == "table"
					then payload.managedReady
					else nil
				if type(payload.player) == "table" then
					for key, val in pairs(payload.player) do
						local isManaged = managedReadyMap ~= nil and managedReadyMap[key] ~= nil
						local wasReady = if isManaged then clientManagedReady[key] == true else alreadyHydrated
						local prevVal = if wasReady then clientPlayerStore[key] else nil
						local frozen = State.deepFreeze(State.deepClone(val))
						clientPlayerStore[key] = frozen
						if isManaged and managedReadyMap[key] == true then
							clientManagedReady[key] = true
							table.insert(pendingManagedWake, key)
						end
						if not isManaged and not alreadyHydrated then
							local subKey = "player:" .. key
							seenInitialSub[subKey] = true
							table.insert(pendingInitialSubs, { key = subKey, val = frozen })
						elseif (isManaged and not wasReady) or (alreadyHydrated and not State.deepEqual(prevVal, frozen)) then
							table.insert(pendingWatcherEvents, {
								key = "player:" .. key,
								nextVal = frozen,
								prevVal = prevVal,
							})
						end
					end
				end
				if not alreadyHydrated then
					-- Ensure nil-initialized plain global/player states still fire (nil, true) on standard wire
					if schema.state ~= nil then
						for modPath, modStates in pairs(schema.state) do
							for stateName, stSchema in pairs(modStates) do
								if stSchema.kind == "state" then
									local k = Env.makeRemoteName(modPath, stateName)
									local subKey = "global:" .. k
									if not seenInitialSub[subKey] then
										seenInitialSub[subKey] = true
										table.insert(pendingInitialSubs, { key = subKey, val = clientGlobalStore[k] })
									end
								end
							end
						end
					end
					if schema.playerState ~= nil then
						for modPath, modStates in pairs(schema.playerState) do
							for stateName, stSchema in pairs(modStates) do
								if stSchema.kind == "playerState" then
									local k = Env.makeRemoteName(modPath, stateName)
									local subKey = "player:" .. k
									if not seenInitialSub[subKey] then
										seenInitialSub[subKey] = true
										table.insert(pendingInitialSubs, { key = subKey, val = clientPlayerStore[k] })
									end
								end
							end
						end
					end
				end
				if managedReadyMap ~= nil then
					for key, isReady in pairs(managedReadyMap) do
						if isReady == false then
							local wasReady = clientManagedReady[key] == true
							clientManagedReady[key] = false
							clientPlayerStore[key] = nil
							if wasReady then
								table.insert(pendingDetachSubs, key)
							end
						end
					end
				end
				clientHydrated = true
				-- Capture watcher lists BEFORE any subscriber/watcher callback runs so newly
				-- registered watchers inside callbacks (which fire their own initial value)
				-- are never double-fired by this hydration pass.
				local initialWatcherSnaps: { [string]: { WatcherEntry } } = {}
				if not alreadyHydrated then
					for _, item in ipairs(pendingInitialSubs) do
						local wList = clientWatchers[item.key]
						if wList ~= nil and #wList > 0 then
							initialWatcherSnaps[item.key] = table.clone(wList)
						end
					end
				end
				local eventWatcherSnaps: { { WatcherEntry }? } = {}
				for i, ev in ipairs(pendingWatcherEvents) do
					local wList = clientWatchers[ev.key]
					if wList ~= nil and #wList > 0 then
						eventWatcherSnaps[i] = table.clone(wList)
					end
				end
				if not alreadyHydrated then
					flushInitialMapHydrations()
					for _, item in ipairs(pendingInitialSubs) do
						dispatchWatcherList(initialWatcherSnaps[item.key], item.key, item.val, nil)
						notifySubscribers(item.key, item.val, true)
					end
				end
				for i, ev in ipairs(pendingWatcherEvents) do
					local mapView = clientMapViews[ev.key]
					if mapView ~= nil and mapView.onWireUpdate ~= nil then
						mapView.onWireUpdate(ev.nextVal)
					end
					dispatchWatcherList(eventWatcherSnaps[i], ev.key, ev.nextVal, ev.prevVal)
					notifySubscribers(ev.key, ev.nextVal, true)
				end
				for _, dKey in ipairs(pendingDetachSubs) do
					notifySubscribers("player:" .. dKey, nil, false)
				end
				if not alreadyHydrated then
					resumeHydrationWaiters()
				end
				for _, mKey in ipairs(pendingManagedWake) do
					wakeManagedWaiters(mKey)
				end
			elseif msgType == "delta" and type(payload) == "table" then
				if not clientHydrated then
					return
				end
				for _, entry in ipairs(payload) do
					if type(entry) == "table" and type(entry.key) == "string" then
						if entry.managedOp == "detach" then
							local wasReady = clientManagedReady[entry.key] == true
							clientManagedReady[entry.key] = false
							clientPlayerStore[entry.key] = nil
							if wasReady then
								notifySubscribers("player:" .. entry.key, nil, false)
							end
						elseif entry.managedOp == "attach" then
							local wasReady = clientManagedReady[entry.key] == true
							local prevVal = if wasReady then clientPlayerStore[entry.key] else nil
							local nextVal = State.deepFreeze(State.deepClone(entry.value))
							clientPlayerStore[entry.key] = nextVal
							clientManagedReady[entry.key] = true
							notifyWatchers("player:" .. entry.key, nextVal, prevVal)
							wakeManagedWaiters(entry.key)
						elseif entry.managedOp == "delta" and not clientManagedReady[entry.key] then
							Env.logWarn(
								"[RoGrid] Ignored managed state delta received before attach for '"
									.. entry.key
									.. "'"
							)
						else
							local store = if entry.scope == "player"
								then clientPlayerStore
								else clientGlobalStore
							local prevVal = store[entry.key]
							local nextVal = State.applyPatch(prevVal, entry)
							store[entry.key] = nextVal
							if not State.deepEqual(prevVal, nextVal) then
								local watchKey = tostring(entry.scope) .. ":" .. entry.key
								notifyWatchers(watchKey, nextVal, prevVal)
							end
						end
					end
				end
			end
		end)
	end

	-- Pull initial snapshot with retry & visible warning if server doesn't respond
	local t = Env.getTask()
	local running = coroutine.running()
	local warnThread: thread? = t.delay(Env.HYDRATION_WARN_TIMEOUT, function()
		if not clientHydrated then
			Env.logWarn(
				"[RoGrid] Infinite yield possible waiting for initial replicated state snapshot from server"
			)
		end
	end)

	stateRemote:FireServer("hello")

	if not clientHydrated then
		local retryThread: thread? = t.spawn(function()
			while not clientHydrated do
				if t.wait ~= nil then
					t.wait(Env.HYDRATION_RETRY_INTERVAL)
				else
					break
				end
				if not clientHydrated then
					stateRemote:FireServer("hello")
				end
			end
		end)

		table.insert(clientHydrationWaiters, running)
		coroutine.yield()

		if retryThread ~= nil then
			pcall(t.cancel, retryThread)
		end
	end

	if warnThread ~= nil then
		pcall(t.cancel, warnThread)
	end
end

return table.freeze(StateWire)
