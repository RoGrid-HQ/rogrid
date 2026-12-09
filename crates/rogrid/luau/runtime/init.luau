--!strict
--!optimize 2

local Types = require("@self/Types")
local Validators = require("@self/Validators")
local Codec = require("@self/Codec")
local State = require("@self/State")

export type WireEncoding = Types.WireEncoding
export type u8 = Types.u8
export type u16 = Types.u16
export type u32 = Types.u32
export type i8 = Types.i8
export type i16 = Types.i16
export type i32 = Types.i32
export type f32 = Types.f32

export type Validator = Types.Validator
export type TupleValidator = Types.TupleValidator
export type EndpointKind = Types.EndpointKind
export type EventKind = Types.EventKind
export type Endpoint = Types.Endpoint
export type Check = Types.Check
export type EndpointOptions = Types.EndpointOptions
export type ServerModuleCheckMeta = Types.ServerModuleCheckMeta
export type EventMarker<T = (...any) -> ()> = Types.EventMarker<T>
export type UnreliableMarker<T = (...any) -> ()> = Types.UnreliableMarker<T>
export type RequestMarker<T = (...any) -> any> = Types.RequestMarker<T>
export type EndpointMarker = Types.EndpointMarker
export type StateSchema = Types.StateSchema
export type MapKeyKind = Types.MapKeyKind
export type StateHandle<T = any> = Types.StateHandle<T>
export type PlayerStateHandle<T = any> = Types.PlayerStateHandle<T>
export type SavedStateStatus = Types.SavedStateStatus
export type SavedStateAttachReason = Types.SavedStateAttachReason
export type SavedStateSession = Types.SavedStateSession
export type SavedStateBinding<T = any> = Types.SavedStateBinding<T>
export type SavedStateHandle<T = any> = Types.SavedStateHandle<T>
export type MirrorStateHandle<T = any> = Types.MirrorStateHandle<T>
export type PublicPlayerMapHandle<T = any> = Types.PublicPlayerMapHandle<T>
export type PublicKeyedMapHandle<K = any, T = any> = Types.PublicKeyedMapHandle<K, T>
export type PrivatePlayerMapHandle<T = any> = Types.PrivatePlayerMapHandle<T>
export type PrivateKeyedMapHandle<K = any, T = any> = Types.PrivateKeyedMapHandle<K, T>
export type StateConnection = Types.StateConnection
export type ClientStateProxy<T = any> = Types.ClientStateProxy<T>
export type ClientManagedStateProxy<T = any> = Types.ClientManagedStateProxy<T>
export type ClientMapProxy<K = any, T = any> = Types.ClientMapProxy<K, T>
export type ServerEndpointSchema = Types.ServerEndpointSchema
export type ClientEndpointSchema = Types.ClientEndpointSchema
export type RuntimeSchema = Types.RuntimeSchema
export type ServerEventProxy = Types.ServerEventProxy
export type ServerRequestProxy = Types.ServerRequestProxy
export type ClientEventProxy = Types.ClientEventProxy
export type RuntimeEnv = Types.RuntimeEnv

local ROOT_FOLDER_NAME = "__RoGridNet"
local SERVER_FOLDER_NAME = "Server"
local CLIENT_FOLDER_NAME = "Client"
local STATE_REMOTE_NAME = "__RoGridState"
local HELLO_RATE_WINDOW = 10
local HELLO_RATE_MAX = 3
local WARN_RATE_WINDOW = 10
local WARN_RATE_MAX = 5
local HYDRATION_RETRY_INTERVAL = 4
local HYDRATION_WARN_TIMEOUT = 5
local STATE_DEFAULT_CHUNK_BYTES = 56_000
local STATE_MAX_BUFFER_BYTES = 16 * 1024 * 1024
local STATE_DECODE_BUDGET = 1_000_000
local STATE_OP_SNAPSHOT = 1
local STATE_OP_DELTA_SINGLE = 2
local STATE_OP_DELTA_BATCH = 3
local STATE_OP_SNAPSHOT_CHUNK = 4
local STATE_OP_DELTA_CHUNK = 5
local MANAGED_DELTA_DETACH = 0
local MANAGED_DELTA_ATTACH = 1
local MANAGED_DELTA_PATCH = 2
local RELIABLE_REMOTE_NAME = "__RoGridReliable"
local BATCH_TAG_STATE = 0
local BATCH_TAG_EXT_SINGLE = 127
local BATCH_TAG_EXT_RLE = 255
local BATCH_RLE_MAX_PAYLOAD = 64
local BATCH_SCRATCH_INIT = 256
local BATCH_SCRATCH_SHRINK_THRESHOLD = 16384
local BATCH_MAX_REFS_PER_PACKET = 64
local BATCH_SERVER_MAX_MSGS = 4096
local BATCH_ZERO_SIZE_BUDGET = 4096

type BatchStream = {
	mode: number, -- 0 = empty, 1 = single standard deferred call, 2 = binary buffer active
	buf: buffer,
	cap: number,
	off: number,
	refs: { any }?,
	rc: number,
	msgCount: number,
	lastEpId: number,
	lastHeaderOff: number,
	lastPayloadOff: number,
	lastRunCount: number,
	singleRemote: any,
	singleEp: any,
	singleArgCount: number,
	singleArg1: any,
	singleArgs: { any }?,
}

local function createBatchStream(): BatchStream
	return {
		mode = 0,
		buf = buffer.create(BATCH_SCRATCH_INIT),
		cap = BATCH_SCRATCH_INIT,
		off = 0,
		refs = nil,
		rc = 0,
		msgCount = 0,
		lastEpId = 0,
		lastHeaderOff = 0,
		lastPayloadOff = 0,
		lastRunCount = 0,
		singleRemote = nil,
		singleEp = nil,
		singleArgCount = 0,
		singleArg1 = nil,
		singleArgs = nil,
	}
end

local function resetBatchStream(s: BatchStream)
	s.mode = 0
	if s.cap > BATCH_SCRATCH_SHRINK_THRESHOLD then
		s.buf = buffer.create(BATCH_SCRATCH_INIT)
		s.cap = BATCH_SCRATCH_INIT
	end
	s.off = 0
	if s.refs ~= nil and s.rc > 0 then
		for i = 1, s.rc do
			s.refs[i] = nil
		end
	end
	s.rc = 0
	s.msgCount = 0
	s.lastEpId = 0
	s.lastHeaderOff = 0
	s.lastPayloadOff = 0
	s.lastRunCount = 0
	s.singleRemote = nil
	s.singleEp = nil
	s.singleArgCount = 0
	s.singleArg1 = nil
	s.singleArgs = nil
end

type RequestRemoteState = {
	pendingThreads: { [number]: thread },
	pendingTimeouts: { [number]: thread },
	syncDone: { [number]: boolean },
	syncOk: { [number]: boolean },
	syncPayload: { [number]: any },
	nextId: number,
	spillId: number,
	connection: any,
}

local injectedEnv: RuntimeEnv? = nil
local envGeneration = 0
local cachedIsStudio: boolean? = nil
local playerAddedConnection: any = nil
local playerRemovingConnection: any = nil
local heartbeatConnection: any = nil
local clientHeartbeatConnection: any = nil
local stateServerConnection: any = nil
local stateClientConnection: any = nil
local serverReliableConnection: any = nil
local clientReliableConnection: any = nil
local requestRemoteStates: { [any]: RequestRemoteState } = {}
local tagConnections: { any } = {}
local playerHandlers: { (player: any) -> any } = {}
local playerDispatchedByHandler: { [(player: any) -> any]: { [any]: boolean } } = {}
local playerCleanups: { [any]: { any } } = {}
local playerCleanupSets: { [any]: { [any]: boolean } } = {}
local hookPlayerAddedConn: any = nil
local hookPlayerRemovingConn: any = nil
local serverInitPendingReady = false
local activeTagClasses: { [string]: string }? = nil
local activeServerChecks: { [string]: ServerModuleCheckMeta }? = nil
local activeInspector: any = nil
local moduleChecksBySource: { [string]: { Check } } = {}

-- Adaptive reliable frame-batcher state
local serverReliableRemote: any = nil
local clientReliableRemote: any = nil
local serverReliableBatchMode = false
local clientReliableBatchMode = false
local serverMaxPacketBytes = Codec.MAX_RELIABLE_BYTES
local serverMaxBatchMessages = Codec.MAX_BATCH_MESSAGES
local clientMaxPacketBytes = Codec.MAX_RELIABLE_BYTES
local clientMaxBatchMessages = Codec.MAX_BATCH_MESSAGES
local serverBatchById: { [number]: any } = {}
local clientBatchById: { [number]: any } = {}
local clientRequestStatesByReplyId: { [number]: RequestRemoteState } = {}
local serverGlobalBatch: BatchStream = createBatchStream()
local serverPlayerBatches: { [any]: BatchStream } = {}
local serverDirtyPlayers: { any } = {}
local serverDirtyPlayerSet: { [any]: boolean } = {}
local clientBatch: BatchStream = createBatchStream()
local cachedHasHeartbeat = false
local activeFlushPlayer: any = nil
local activeReplyReqId = 0
local activeReplyResult: any = nil
local activeReplyWriteReturn: any = nil
local activeReplyErrReason = ""
local applyEmbeddedBinaryState: ((
	buf: buffer,
	startOff: number,
	endOff: number,
	refs: { any }?,
	ri: number,
	rc: number
) -> (boolean, number))? = nil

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
local playerLifecycle: { [any]: "active" | "leaving" } = {}
local departedPlayers: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any
local releasedSessions: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any
local inFlightReleases = 0
local activeBindToCloseHandler: (() -> ())? = nil
local gameBindToCloseRegistered = false
local hydratedPlayers: { [any]: boolean } = {}
local hydratedAtByPlayer: { [any]: number } = {}
local helloRateState: { [any]: { count: number, windowStart: number } } = setmetatable({}, { __mode = "k" }) :: any
local warnRateState: { [any]: { count: number, windowStart: number } } = setmetatable({}, { __mode = "k" }) :: any

-- Client replicated state store
local clientHydrated = false
local clientHydrationWaiters: { thread } = {}
local clientManagedReady: { [string]: boolean } = {}
local clientManagedWaiters: { [string]: { thread } } = {}
local clientGlobalStore: { [string]: any } = {}
local clientPlayerStore: { [string]: any } = {}
local clientWatchers: { [string]: { (value: any, previous: any?) -> () } } = {}
local clientMapViews: { [string]: any } = {}

local function clearRuntimeState()
	if playerAddedConnection ~= nil then
		pcall(function()
			playerAddedConnection:Disconnect()
		end)
		playerAddedConnection = nil
	end
	if playerRemovingConnection ~= nil then
		pcall(function()
			playerRemovingConnection:Disconnect()
		end)
		playerRemovingConnection = nil
	end
	if heartbeatConnection ~= nil then
		pcall(function()
			heartbeatConnection:Disconnect()
		end)
		heartbeatConnection = nil
	end
	if clientHeartbeatConnection ~= nil then
		pcall(function()
			clientHeartbeatConnection:Disconnect()
		end)
		clientHeartbeatConnection = nil
	end
	if stateServerConnection ~= nil then
		pcall(function()
			stateServerConnection:Disconnect()
		end)
		stateServerConnection = nil
	end
	if stateClientConnection ~= nil then
		pcall(function()
			stateClientConnection:Disconnect()
		end)
		stateClientConnection = nil
	end
	if serverReliableConnection ~= nil then
		pcall(function()
			serverReliableConnection:Disconnect()
		end)
		serverReliableConnection = nil
	end
	if clientReliableConnection ~= nil then
		pcall(function()
			clientReliableConnection:Disconnect()
		end)
		clientReliableConnection = nil
	end
	for _, state in pairs(requestRemoteStates) do
		if state.connection ~= nil then
			pcall(function()
				state.connection:Disconnect()
			end)
		end
	end
	table.clear(requestRemoteStates)
	for _, conn in ipairs(tagConnections) do
		pcall(function()
			conn:Disconnect()
		end)
	end
	table.clear(tagConnections)
	if hookPlayerAddedConn ~= nil then
		pcall(function()
			hookPlayerAddedConn:Disconnect()
		end)
		hookPlayerAddedConn = nil
	end
	if hookPlayerRemovingConn ~= nil then
		pcall(function()
			hookPlayerRemovingConn:Disconnect()
		end)
		hookPlayerRemovingConn = nil
	end
	table.clear(playerHandlers)
	table.clear(playerDispatchedByHandler)
	table.clear(playerCleanups)
	table.clear(playerCleanupSets)
	serverInitPendingReady = false
	activeTagClasses = nil
	activeServerChecks = nil
	if activeInspector ~= nil then
		pcall(function()
			activeInspector.detach()
		end)
		activeInspector = nil
	end
	table.clear(moduleChecksBySource)
	envGeneration += 1
	cachedIsStudio = nil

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
	table.clear(playerLifecycle)
	table.clear(departedPlayers)
	table.clear(releasedSessions)
	inFlightReleases = 0
	activeBindToCloseHandler = nil
	table.clear(hydratedPlayers)
	table.clear(hydratedAtByPlayer)
	table.clear(helloRateState)
	table.clear(warnRateState)

	clientHydrated = false
	table.clear(clientHydrationWaiters)
	table.clear(clientManagedReady)
	table.clear(clientManagedWaiters)
	table.clear(clientGlobalStore)
	table.clear(clientPlayerStore)
	table.clear(clientWatchers)
	for _, view in pairs(clientMapViews) do
		if view.cleanup ~= nil then
			pcall(view.cleanup)
		end
	end
	table.clear(clientMapViews)

	serverReliableRemote = nil
	clientReliableRemote = nil
	serverReliableBatchMode = false
	clientReliableBatchMode = false
	serverMaxPacketBytes = Codec.MAX_RELIABLE_BYTES
	serverMaxBatchMessages = Codec.MAX_BATCH_MESSAGES
	clientMaxPacketBytes = Codec.MAX_RELIABLE_BYTES
	clientMaxBatchMessages = Codec.MAX_BATCH_MESSAGES
	table.clear(serverBatchById)
	table.clear(clientBatchById)
	table.clear(clientRequestStatesByReplyId)
	resetBatchStream(serverGlobalBatch)
	table.clear(serverPlayerBatches)
	table.clear(serverDirtyPlayers)
	table.clear(serverDirtyPlayerSet)
	resetBatchStream(clientBatch)
	cachedHasHeartbeat = false
	activeFlushPlayer = nil
	activeReplyResult = nil
	activeReplyWriteReturn = nil
	applyEmbeddedBinaryState = nil
end

local function getClock(): number
	if injectedEnv ~= nil and injectedEnv.clock ~= nil then
		return injectedEnv.clock()
	end
	return os.clock()
end

local function getHeartbeat(): any
	if injectedEnv ~= nil and injectedEnv.Heartbeat ~= nil then
		return injectedEnv.Heartbeat
	end
	if game ~= nil then
		local ok, runService = pcall(function()
			return (game :: any):GetService("RunService")
		end)
		if ok and runService ~= nil then
			return runService.Heartbeat
		end
	end
	return nil
end

local function getReplicatedStorage(): any
	if injectedEnv ~= nil and injectedEnv.ReplicatedStorage ~= nil then
		return injectedEnv.ReplicatedStorage
	end
	return (game :: any):GetService("ReplicatedStorage")
end

local function getServerStorage(): any
	if injectedEnv ~= nil and injectedEnv.ServerStorage ~= nil then
		return injectedEnv.ServerStorage
	end
	if game ~= nil then
		local ok, svc = pcall(function()
			return (game :: any):GetService("ServerStorage")
		end)
		if ok then
			return svc
		end
	end
	return nil
end

local function isStudioEnv(): boolean
	if cachedIsStudio ~= nil then
		return cachedIsStudio
	end
	if injectedEnv ~= nil and injectedEnv.isStudio ~= nil then
		local res = injectedEnv.isStudio == true
		cachedIsStudio = res
		return res
	end
	if game ~= nil then
		local ok, runService = pcall(function()
			return (game :: any):GetService("RunService")
		end)
		if ok and runService ~= nil then
			local okStudio, isStudio = pcall(function()
				return runService:IsStudio()
			end)
			local res = okStudio and isStudio == true
			cachedIsStudio = res
			return res
		end
	end
	cachedIsStudio = false
	return false
end

local function getTypeof(value: any): string
	if injectedEnv ~= nil and injectedEnv.typeof ~= nil then
		return injectedEnv.typeof(value)
	end
	return typeof(value)
end

local RUNTIME_SOURCE: string? = if type(debug) == "table" and type((debug :: any).info) == "function"
	then (debug :: any).info(1, "s")
	else nil

local function getMutationSourceSite(): string?
	if RUNTIME_SOURCE == nil then
		return nil
	end
	local firstSite: string? = nil
	local firstSrc: string? = nil
	for level = 2, 14 do
		local src, line = (debug :: any).info(level, "sl")
		if src == nil then
			break
		end
		if
			type(src) == "string"
			and src ~= RUNTIME_SOURCE
			and src ~= "[C]"
			and not string.find(src, "Inspector", 1, true)
			and not string.find(src, "RoGridBoot", 1, true)
			and type(line) == "number"
			and line > 0
		then
			if firstSite == nil then
				firstSite = string.format("%s:%d", src, line)
				firstSrc = src
			elseif src ~= firstSrc then
				return string.format("%s:%d -> %s", src, line, firstSite)
			end
		end
	end
	return firstSite
end

local function getPlayers(): any
	if injectedEnv ~= nil and injectedEnv.Players ~= nil then
		return injectedEnv.Players
	end
	return (game :: any):GetService("Players")
end

local function getCollectionService(): any
	if injectedEnv ~= nil and injectedEnv.CollectionService ~= nil then
		return injectedEnv.CollectionService
	end
	return (game :: any):GetService("CollectionService")
end

local function checkInstanceClass(instance: any, className: string): boolean
	if instance == nil then
		return false
	end
	local validator = Validators.instance(className)
	local ok = validator(instance)
	return ok
end

local function createInstance(className: string): any
	if injectedEnv ~= nil and injectedEnv.InstanceNew ~= nil then
		return injectedEnv.InstanceNew(className)
	end
	return (Instance :: any).new(className)
end

local function getTask(): Types.TaskLike
	if injectedEnv ~= nil and injectedEnv.task ~= nil then
		return injectedEnv.task
	end
	return (task :: any) :: Types.TaskLike
end

local function logWarn(...: any)
	if injectedEnv ~= nil and injectedEnv.warn ~= nil then
		injectedEnv.warn(...)
		return
	end
	(warn :: any)(...)
end

local function logWarnForPlayer(player: any, message: string)
	local now = getClock()
	local rl = warnRateState[player]
	if rl == nil or (now - rl.windowStart) >= WARN_RATE_WINDOW then
		warnRateState[player] = { count = 1, windowStart = now }
	else
		if rl.count >= WARN_RATE_MAX then
			return
		end
		rl.count += 1
	end
	logWarn(message)
end

local function makeRemoteName(modulePath: string, endpointName: string): string
	return modulePath .. "::" .. endpointName
end

local EMPTY_PACKED = table.freeze({ n = 0 })

local function sliceDecodedArgs(decPack: { [number]: any, n: number }): any
	local count = decPack.n - 2
	if count <= 0 then
		return EMPTY_PACKED
	end
	local out: any = table.create(count)
	for i = 1, count do
		out[i] = decPack[i + 2]
	end
	out.n = count
	return out
end

local function warnUnreliableSize(remoteName: string, buf: buffer?)
	if buf ~= nil and isStudioEnv() then
		local len = buffer.len(buf)
		if len >= Codec.UNRELIABLE_SEND_WARN_BYTES then
			logWarn(
				string.format(
					"[RoGrid] Unreliable payload for '%s' is %d bytes (near 1024-byte Roblox UnreliableRemoteEvent limit)",
					remoteName,
					len
				)
			)
		end
	end
end

local function fireServerPacked(remote: any, buf: buffer?, refs: { any }?, refCount: number?)
	local rc = if type(refCount) == "number" then refCount else 0
	if buf == nil then
		remote:FireServer()
	elseif rc == 0 or refs == nil then
		remote:FireServer(buf)
	else
		remote:FireServer(buf, table.unpack(refs, 1, rc))
	end
end

local function fireClientPacked(remote: any, player: any, buf: buffer?, refs: { any }?, refCount: number?)
	local rc = if type(refCount) == "number" then refCount else 0
	if buf == nil then
		remote:FireClient(player)
	elseif rc == 0 or refs == nil then
		remote:FireClient(player, buf)
	else
		remote:FireClient(player, buf, table.unpack(refs, 1, rc))
	end
end

local function fireAllClientsPacked(remote: any, buf: buffer?, refs: { any }?, refCount: number?)
	local rc = if type(refCount) == "number" then refCount else 0
	if buf == nil then
		remote:FireAllClients()
	elseif rc == 0 or refs == nil then
		remote:FireAllClients(buf)
	else
		remote:FireAllClients(buf, table.unpack(refs, 1, rc))
	end
end

local function allocRequestId(state: RequestRemoteState): number
	local pending = state.pendingThreads
	local id = state.nextId
	if id > 125 then
		id = 1
	end
	if pending[id] == nil then
		state.nextId = id + 1
		return id
	end
	for offset = 1, 124 do
		local cand = ((id - 1 + offset) % 125) + 1
		if pending[cand] == nil then
			state.nextId = cand + 1
			return cand
		end
	end
	local sp = state.spillId
	while pending[sp] ~= nil do
		sp += 1
	end
	state.spillId = sp + 1
	return sp
end

local function resolvePendingRequest(
	state: RequestRemoteState,
	requestId: number,
	ok: boolean,
	payload: any
)
	local th = state.pendingThreads[requestId]
	if th == nil then
		return
	end
	state.pendingThreads[requestId] = nil

	local timeoutThread = state.pendingTimeouts[requestId]
	if timeoutThread ~= nil then
		state.pendingTimeouts[requestId] = nil
		pcall(getTask().cancel, timeoutThread)
	end

	if coroutine.status(th) == "suspended" then
		getTask().spawn(th, ok, payload)
	else
		state.syncDone[requestId] = true
		state.syncOk[requestId] = ok
		state.syncPayload[requestId] = payload
	end
end

local function getOrCreateBatchedRequestState(replyBatchId: number): RequestRemoteState
	local existing = clientRequestStatesByReplyId[replyBatchId]
	if existing ~= nil then
		return existing
	end
	local state: RequestRemoteState = {
		pendingThreads = {},
		pendingTimeouts = {},
		syncDone = {},
		syncOk = {},
		syncPayload = {},
		nextId = 1,
		spillId = 126,
		connection = nil,
	}
	clientRequestStatesByReplyId[replyBatchId] = state
	return state
end

local function getOrCreateRequestState(remote: any, epSchema: ServerEndpointSchema?): RequestRemoteState
	local existing = requestRemoteStates[remote]
	if existing ~= nil then
		return existing
	end

	local state: RequestRemoteState = {
		pendingThreads = {},
		pendingTimeouts = {},
		syncDone = {},
		syncOk = {},
		syncPayload = {},
		nextId = 1,
		spillId = 126,
		connection = nil,
	}

	if epSchema ~= nil and epSchema.wire == "buffer" then
		local decodeReturn = epSchema.decodeReturn
		local maxReplyBytes = epSchema.maxBytes or Codec.MAX_RELIABLE_BYTES
		local readReplyHeader = Codec.readReplyHeader
		state.connection = remote.OnClientEvent:Connect(function(rawBuf: any, ...: any)
			local valid, requestId, statusOk, payloadOff, errMsg =
				readReplyHeader(rawBuf, maxReplyBytes)
			if not valid then
				return
			end
			if state.pendingThreads[requestId] == nil then
				return
			end
			if not statusOk then
				resolvePendingRequest(state, requestId, false, errMsg or "Request failed")
				return
			end
			if decodeReturn == nil then
				resolvePendingRequest(state, requestId, true, nil)
				return
			end
			local decOk, decErr, val = decodeReturn(rawBuf, payloadOff, ...)
			if not decOk then
				logWarn(
					string.format("[RoGrid] Failed to decode request reply: %s", tostring(decErr))
				)
				resolvePendingRequest(state, requestId, false, "RoGrid: invalid response")
				return
			end
			resolvePendingRequest(state, requestId, true, val)
		end)
	else
		state.connection = remote.OnClientEvent:Connect(function(requestId: any, ok: any, payload: any)
			if type(requestId) ~= "number" then
				return
			end
			if state.pendingThreads[requestId] ~= nil then
				resolvePendingRequest(state, requestId, ok == true, payload)
			end
		end)
	end

	requestRemoteStates[remote] = state
	return state
end

local ENDPOINT_METATABLE = table.freeze({
	__call = function(self: any, ...: any)
		return self.handler(...)
	end,
})

local PUBLIC_VALIDATORS = table.freeze({
	boolean = Validators.boolean,
	number = Validators.number,
	u8 = Validators.u8,
	u16 = Validators.u16,
	u32 = Validators.u32,
	i8 = Validators.i8,
	i16 = Validators.i16,
	i32 = Validators.i32,
	f32 = Validators.f32,
	string = Validators.string,
	utf8String = Validators.utf8String,
	buffer = Validators.buffer,
	nilType = Validators.nilType,
	literal = Validators.literal,
	datatype = Validators.datatype,
	instance = Validators.instance,
	enum = Validators.enum,
	enumItem = Validators.enumItem,
	optional = Validators.optional,
	array = Validators.array,
	plainArray = Validators.plainArray,
	map = Validators.map,
	plainMap = Validators.plainMap,
	record = Validators.record,
	plainRecord = Validators.plainRecord,
	union = Validators.union,
	tuple = Validators.tuple,
})

local function getCallerSource(): string?
	if type(debug) ~= "table" or type((debug :: any).info) ~= "function" then
		return nil
	end
	local level = 1
	while true do
		local src = (debug :: any).info(level, "s")
		if src == nil then
			return nil
		end
		if type(src) == "string" and #src > 0 and src ~= RUNTIME_SOURCE and src ~= "[C]" then
			return src
		end
		level += 1
	end
end

local function safeToString(value: any): string
	local ok, str = pcall(tostring, value)
	if ok and type(str) == "string" then
		return str
	end
	return "<unprintable error>"
end

local function captureTraceback(err: any): string
	local msg = safeToString(err)
	if type(debug) == "table" and type((debug :: any).traceback) == "function" then
		local okTb, tb = pcall((debug :: any).traceback, msg, 2)
		if okTb and type(tb) == "string" then
			return tb
		end
	end
	return msg
end

local function sanitizeControlText(raw: string): string
	-- Strip ASCII controls, C1 controls (U+0080-U+009F), Unicode line/paragraph
	-- separators (U+2028-U+2029), and bidi control characters without truncating.
	local cleaned = string.gsub(raw, "[%z\1-\31\127]", " ")
	cleaned = string.gsub(cleaned, "\194[\128-\159]", " ")
	cleaned = string.gsub(cleaned, "\216\156", "")
	cleaned = string.gsub(cleaned, "\226\128[\142-\143]", "")
	cleaned = string.gsub(cleaned, "\226\128[\168-\174]", "")
	cleaned = string.gsub(cleaned, "\226\129[\166-\169]", "")
	return cleaned
end

local function validateCheckList(rawList: any, callerLabel: string): { Check }
	assert(
		type(rawList) == "table",
		string.format("%s expects a non-empty list of check functions", callerLabel)
	)

	local count = #rawList
	local totalKeys = 0
	for k, v in pairs(rawList) do
		totalKeys += 1
		assert(
			type(k) == "number" and k >= 1 and k <= count and k % 1 == 0,
			string.format(
				"%s expects a dense positional list of check functions (unexpected key '%s')",
				callerLabel,
				tostring(k)
			)
		)
		assert(
			type(v) == "function",
			string.format("%s check #%d must be a function (got %s)", callerLabel, k, typeof(v))
		)
	end

	assert(
		count >= 1 and totalKeys == count,
		string.format(
			"%s expects a non-empty list of check functions (did a check expression evaluate to nil?)",
			callerLabel
		)
	)

	local frozen: { Check } = table.create(count)
	for i = 1, count do
		frozen[i] = rawList[i]
	end
	return table.freeze(frozen)
end

local function sanitizeRejectReason(raw: any): string
	if type(raw) ~= "string" or #raw == 0 then
		return "Request rejected"
	end
	local cleaned = sanitizeControlText(raw)
	cleaned = string.match(cleaned, "^%s*(.-)%s*$") or ""
	if #cleaned == 0 then
		return "Request rejected"
	end
	return cleaned
end

local RoGrid = {}
RoGrid.Validators = PUBLIC_VALIDATORS

function RoGrid.checks(list: { Check })
	local validated = validateCheckList(list, "RoGrid.checks")
	local src = getCallerSource()
	assert(src ~= nil, "RoGrid.checks could not resolve caller module source")
	assert(
		moduleChecksBySource[src] == nil,
		"RoGrid.checks(...) can only be called once per module"
	)
	moduleChecksBySource[src] = validated
end

local function validateEndpointOptions(
	options: EndpointOptions?,
	callerLabel: string
): ({ Check }?, EndpointOptions?)
	if options == nil then
		return nil, nil
	end
	assert(type(options) == "table", callerLabel .. " options must be a table")
	local checks: { Check }? = nil
	if options.checks ~= nil then
		checks = validateCheckList(options.checks, callerLabel .. " checks")
	end
	if options.wire ~= nil then
		assert(
			options.wire == "standard" or options.wire == "buffer",
			callerLabel .. " options.wire must be 'standard' or 'buffer'"
		)
	end
	if options.batch ~= nil then
		assert(
			type(options.batch) == "boolean",
			callerLabel .. " options.batch must be a boolean"
		)
	end
	return checks, table.freeze(table.clone(options))
end

function RoGrid.event<T>(handler: T, options: EndpointOptions?): EventMarker<T>
	assert(type(handler) == "function", "RoGrid.event expects a handler function")
	local checks, frozenOptions = validateEndpointOptions(options, "RoGrid.event")
	return (table.freeze(setmetatable({
		__rogrid_endpoint = true,
		kind = "event" :: "event",
		handler = handler,
		options = frozenOptions,
		checks = checks,
		source = getCallerSource(),
	}, ENDPOINT_METATABLE)) :: any) :: EventMarker<T>
end

function RoGrid.unreliable<T>(handler: T, options: EndpointOptions?): UnreliableMarker<T>
	assert(type(handler) == "function", "RoGrid.unreliable expects a handler function")
	local checks, frozenOptions = validateEndpointOptions(options, "RoGrid.unreliable")
	return (table.freeze(setmetatable({
		__rogrid_endpoint = true,
		kind = "unreliable" :: "unreliable",
		handler = handler,
		options = frozenOptions,
		checks = checks,
		source = getCallerSource(),
	}, ENDPOINT_METATABLE)) :: any) :: UnreliableMarker<T>
end

function RoGrid.request<T>(handler: T, options: EndpointOptions?): RequestMarker<T>
	assert(type(handler) == "function", "RoGrid.request expects a handler function")
	local checks, frozenOptions = validateEndpointOptions(options, "RoGrid.request")
	return (table.freeze(setmetatable({
		__rogrid_endpoint = true,
		kind = "request" :: "request",
		handler = handler,
		options = frozenOptions,
		checks = checks,
		source = getCallerSource(),
	}, ENDPOINT_METATABLE)) :: any) :: RequestMarker<T>
end

local function isCleanable(resource: any): boolean
	local t = type(resource)
	if t == "function" or t == "thread" then
		return true
	end
	local rbxType = getTypeof(resource)
	if rbxType == "RBXScriptConnection" or rbxType == "Instance" then
		return true
	end
	if t == "table" then
		local okDisc, disc = pcall(function()
			return resource.Disconnect
		end)
		if okDisc and type(disc) == "function" then
			return true
		end
		local okDest, dest = pcall(function()
			return resource.Destroy
		end)
		if okDest and type(dest) == "function" then
			return true
		end
	end
	return false
end

local function isResourceDeadForCompaction(resource: any): boolean
	local t = type(resource)
	if t == "thread" then
		return coroutine.status(resource) == "dead"
	end
	if getTypeof(resource) == "RBXScriptConnection" then
		local ok, connected = pcall(function()
			return resource.Connected
		end)
		return ok and connected == false
	end
	return false
end

local function compactPlayerCleanups(player: any, list: { any }, seen: { [any]: boolean })
	local writeIdx = 0
	for readIdx = 1, #list do
		local item = list[readIdx]
		if item ~= nil and seen[item] and not isResourceDeadForCompaction(item) then
			writeIdx += 1
			list[writeIdx] = item
		elseif item ~= nil then
			seen[item] = nil
		end
	end
	for i = writeIdx + 1, #list do
		list[i] = nil
	end
end

local function runCleanable(resource: any, contextLabel: string)
	local ok, err = pcall(function()
		local t = type(resource)
		if t == "function" then
			resource()
		elseif t == "thread" then
			local status = coroutine.status(resource)
			local taskApi = getTask()
			if taskApi.cancel ~= nil then
				if status == "suspended" then
					taskApi.cancel(resource)
				elseif status == "running" or status == "normal" then
					local deferFn = taskApi.defer or taskApi.spawn
					deferFn(function()
						if coroutine.status(resource) == "suspended" then
							pcall(taskApi.cancel, resource)
						end
					end)
				end
			end
		elseif getTypeof(resource) == "RBXScriptConnection" then
			if resource.Connected ~= false then
				resource:Disconnect()
			end
		elseif getTypeof(resource) == "Instance" then
			resource:Destroy()
		elseif t == "table" then
			local okDisc, disc = pcall(function()
				return resource.Disconnect
			end)
			if okDisc and type(disc) == "function" then
				disc(resource)
				return
			end
			local okDest, dest = pcall(function()
				return resource.Destroy
			end)
			if okDest and type(dest) == "function" then
				dest(resource)
				return
			end
			if not okDisc then
				error(disc, 0)
			elseif not okDest then
				error(dest, 0)
			end
		end
	end)
	if not ok then
		local okStr, errStr = pcall(tostring, err)
		logWarn(
			string.format(
				"[RoGrid] Error in %s: %s",
				contextLabel,
				if okStr then errStr else "<error>"
			)
		)
	end
end

local function runCleanableIsolated(resource: any, contextLabel: string)
	local t = type(resource)
	if t == "function" or t == "table" then
		getTask().spawn(function()
			runCleanable(resource, contextLabel)
		end)
	else
		runCleanable(resource, contextLabel)
	end
end

type TagMountEntry = {
	state: "mounting" | "mounted" | "removed",
	cleanup: any,
}

function RoGrid.tag(
	tagName: string,
	handler: (instance: any) -> any,
	expectedClassName: string?
)
	assert(type(tagName) == "string" and #tagName > 0, "RoGrid.tag expects a non-empty string tag name")
	assert(type(handler) == "function", "RoGrid.tag expects a handler function")

	local resolvedClassName: string? = expectedClassName
	if resolvedClassName == nil and activeTagClasses ~= nil then
		resolvedClassName = activeTagClasses[tagName]
	end

	local collectionService = getCollectionService()
	local mounted: { [any]: TagMountEntry } = {}

	local function mountInstance(instance: any)
		if mounted[instance] ~= nil then
			return
		end

		if resolvedClassName ~= nil and not checkInstanceClass(instance, resolvedClassName) then
			local actualClass = if type(instance) == "table" or typeof(instance) == "Instance"
				then tostring((instance :: any).ClassName or typeof(instance))
				else typeof(instance)
			logWarn(
				string.format(
					"[RoGrid] Tag '%s' expected Instance of class '%s', got '%s' — skipping",
					tagName,
					resolvedClassName,
					actualClass
				)
			)
			return
		end

		local entry: TagMountEntry = {
			state = "mounting",
			cleanup = nil,
		}
		mounted[instance] = entry

		getTask().spawn(function()
			local ok, result = pcall(handler, instance)
			if not ok then
				logWarn(
					string.format("[RoGrid] Error in tag handler '%s': %s", tagName, tostring(result))
				)
				if mounted[instance] == entry then
					mounted[instance] = nil
				end
				return
			end

			if entry.state == "removed" then
				if result ~= nil then
					if isCleanable(result) then
						runCleanableIsolated(result, string.format("tag cleanup '%s'", tagName))
					else
						logWarn(
							string.format(
								"[RoGrid] Tag '%s' handler returned a non-cleanable value of type '%s' — ignoring",
								tagName,
								typeof(result)
							)
						)
					end
				end
				return
			end

			entry.state = "mounted"
			if result ~= nil then
				if isCleanable(result) then
					entry.cleanup = result
				else
					logWarn(
						string.format(
							"[RoGrid] Tag '%s' handler returned a non-cleanable value of type '%s' — ignoring",
							tagName,
							typeof(result)
						)
					)
				end
			end
		end)
	end

	local function unmountInstance(instance: any)
		local entry = mounted[instance]
		if entry == nil then
			return
		end
		mounted[instance] = nil

		if entry.state == "mounting" then
			entry.state = "removed"
			return
		end

		entry.state = "removed"
		if entry.cleanup ~= nil then
			runCleanableIsolated(entry.cleanup, string.format("tag cleanup '%s'", tagName))
		end
	end

	local addedConn = collectionService:GetInstanceAddedSignal(tagName):Connect(mountInstance)
	local removedConn = collectionService:GetInstanceRemovedSignal(tagName):Connect(unmountInstance)
	table.insert(tagConnections, addedConn)
	table.insert(tagConnections, removedConn)

	for _, instance in ipairs(collectionService:GetTagged(tagName)) do
		mountInstance(instance)
	end
end

local function isPlayerDeparted(player: any): boolean
	return departedPlayers[player] == true or playerLifecycle[player] == "leaving"
end

local function isPlayerCurrentlyInGame(player: any): boolean
	if departedPlayers[player] == true or playerLifecycle[player] == "leaving" then
		return false
	end
	if playerLifecycle[player] == "active" then
		return true
	end
	local ok, playersList = pcall(function()
		return getPlayers():GetPlayers()
	end)
	if ok and type(playersList) == "table" then
		for _, p in ipairs(playersList) do
			if p == player then
				playerLifecycle[player] = "active"
				return true
			end
		end
	end
	return false
end

local function flushPlayerCleanups(player: any)
	local list = playerCleanups[player]
	playerCleanups[player] = nil
	playerCleanupSets[player] = nil
	for _, dispatched in pairs(playerDispatchedByHandler) do
		dispatched[player] = nil
	end
	if list ~= nil then
		local label = string.format("onLeave cleanup for '%s'", tostring(player))
		for i = #list, 1, -1 do
			runCleanableIsolated(list[i], label)
		end
	end
end

local function dispatchPlayerToHandler(handler: (player: any) -> any, player: any)
	if playerLifecycle[player] == "leaving" then
		return
	end
	local dispatched = playerDispatchedByHandler[handler]
	if dispatched == nil then
		dispatched = {}
		playerDispatchedByHandler[handler] = dispatched
	end
	if dispatched[player] then
		return
	end
	dispatched[player] = true

	getTask().spawn(function()
		local ok, result = pcall(handler, player)
		if not ok then
			logWarn(
				string.format(
					"[RoGrid] Error in onPlayer handler for '%s': %s",
					tostring(player),
					tostring(result)
				)
			)
			return
		end
		if result ~= nil then
			if isCleanable(result) then
				RoGrid.onLeave(player, result)
			else
				logWarn(
					string.format(
						"[RoGrid] onPlayer handler returned a non-cleanable value of type '%s' — ignoring",
						typeof(result)
					)
				)
			end
		end
	end)
end

local function dispatchAllPlayerHandlers(player: any)
	for i = 1, #playerHandlers do
		dispatchPlayerToHandler(playerHandlers[i], player)
	end
end

local function ensureStandalonePlayerListeners()
	if playerRemovingConnection ~= nil or hookPlayerRemovingConn ~= nil then
		return
	end
	local okPlayers, players = pcall(getPlayers)
	if not okPlayers or players == nil then
		return
	end
	if players.PlayerAdded ~= nil then
		hookPlayerAddedConn = players.PlayerAdded:Connect(function(player: any)
			if playerLifecycle[player] == nil then
				playerLifecycle[player] = "active"
			end
			dispatchAllPlayerHandlers(player)
		end)
	end
	if players.PlayerRemoving ~= nil then
		hookPlayerRemovingConn = players.PlayerRemoving:Connect(function(player: any)
			departedPlayers[player] = true
			playerLifecycle[player] = "leaving"
			local t = getTask()
			local deferFn = t.defer or t.spawn
			deferFn(function()
				if playerLifecycle[player] == "leaving" then
					playerLifecycle[player] = nil
				end
			end)
			flushPlayerCleanups(player)
		end)
	end
end

local function dispatchAllExistingPlayers()
	local ok, playersList = pcall(function()
		return getPlayers():GetPlayers()
	end)
	if ok and type(playersList) == "table" then
		for _, player in ipairs(playersList) do
			if playerLifecycle[player] ~= "leaving" then
				if playerLifecycle[player] == nil then
					playerLifecycle[player] = "active"
				end
				dispatchAllPlayerHandlers(player)
			end
		end
	end
end

function RoGrid.onPlayer(handler: (player: any) -> any)
	assert(type(handler) == "function", "RoGrid.onPlayer expects a handler function")
	ensureStandalonePlayerListeners()
	table.insert(playerHandlers, handler)
	playerDispatchedByHandler[handler] = {}

	-- During server boot (before markServerReady), defer existing-player dispatch until all
	-- server modules have registered their endpoints and state so handlers see consistent state.
	if serverInitPendingReady then
		return
	end

	local ok, playersList = pcall(function()
		return getPlayers():GetPlayers()
	end)
	if ok and type(playersList) == "table" then
		for _, player in ipairs(playersList) do
			if playerLifecycle[player] ~= "leaving" then
				if playerLifecycle[player] == nil then
					playerLifecycle[player] = "active"
				end
				dispatchPlayerToHandler(handler, player)
			end
		end
	end
end

local function noopUnregister() end

function RoGrid.onLeave(player: any, resource: any): () -> ()
	if player == RoGrid then
		error(
			"RoGrid.onLeave must be called with a dot (RoGrid.onLeave(player, resource)), not a colon",
			2
		)
	end
	assert(
		player ~= nil and checkInstanceClass(player, "Player"),
		"RoGrid.onLeave expects a Player instance as its first argument"
	)
	assert(
		isCleanable(resource),
		"RoGrid.onLeave expects a function, RBXScriptConnection, StateConnection, Instance, Destroyable object, or thread"
	)
	ensureStandalonePlayerListeners()
	if not isPlayerCurrentlyInGame(player) then
		runCleanableIsolated(resource, string.format("onLeave cleanup for '%s'", tostring(player)))
		return noopUnregister
	end
	local seen = playerCleanupSets[player]
	if seen == nil then
		seen = {}
		playerCleanupSets[player] = seen
	end
	local list = playerCleanups[player]
	if list == nil then
		list = {}
		playerCleanups[player] = list
	end
	if not seen[resource] then
		if #list >= 64 and (#list % 64 == 0) then
			compactPlayerCleanups(player, list, seen)
		end
		seen[resource] = true
		table.insert(list, resource)
	end
	return function()
		local curSeen = playerCleanupSets[player]
		if curSeen == nil or not curSeen[resource] then
			return
		end
		curSeen[resource] = nil
		local curList = playerCleanups[player]
		if curList ~= nil then
			for i = #curList, 1, -1 do
				if curList[i] == resource then
					table.remove(curList, i)
					break
				end
			end
		end
	end
end

local function getStateChunkBytes(): number
	if injectedEnv ~= nil and injectedEnv.stateChunkBytes ~= nil then
		local n = injectedEnv.stateChunkBytes
		if type(n) == "number" and n >= 16 then
			return math.floor(n)
		end
	end
	return STATE_DEFAULT_CHUNK_BYTES
end

local function buildBinaryStateTable(schema: RuntimeSchema): (boolean, { StateSchema }, number, boolean)
	if schema.stateWire ~= "buffer" then
		return false, {}, 0, false
	end
	local list: { StateSchema } = {}
	local globalCount = 0
	local anyRefs = false
	if schema.state ~= nil then
		for _, states in pairs(schema.state) do
			for _, st in pairs(states) do
				if type(st.id) == "number" then
					list[st.id] = st
					globalCount += 1
					if st.hasRefs then
						anyRefs = true
					end
				end
			end
		end
	end
	if schema.publicMap ~= nil then
		for _, states in pairs(schema.publicMap) do
			for _, st in pairs(states) do
				if type(st.id) == "number" then
					list[st.id] = st
					globalCount += 1
					if st.hasRefs then
						anyRefs = true
					end
				end
			end
		end
	end
	if schema.playerState ~= nil then
		for _, states in pairs(schema.playerState) do
			for _, st in pairs(states) do
				if type(st.id) == "number" then
					list[st.id] = st
					if st.hasRefs then
						anyRefs = true
					end
				end
			end
		end
	end
	if schema.savedState ~= nil then
		for _, states in pairs(schema.savedState) do
			for _, st in pairs(states) do
				if type(st.id) == "number" then
					list[st.id] = st
					if st.hasRefs then
						anyRefs = true
					end
				end
			end
		end
	end
	if schema.mirrorState ~= nil then
		for _, states in pairs(schema.mirrorState) do
			for _, st in pairs(states) do
				if type(st.id) == "number" then
					list[st.id] = st
					if st.hasRefs then
						anyRefs = true
					end
				end
			end
		end
	end
	if schema.privateMap ~= nil then
		for _, states in pairs(schema.privateMap) do
			for _, st in pairs(states) do
				if type(st.id) == "number" then
					list[st.id] = st
					if st.hasRefs then
						anyRefs = true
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

local function buildBinaryStateFrames(
	srcBuf: buffer,
	startOff: number,
	payloadLen: number,
	isSnapshot: boolean
): (buffer?, { buffer }?)
	local chunkLimit = getStateChunkBytes()
	if payloadLen <= chunkLimit then
		local out = buffer.create(payloadLen)
		if payloadLen > 0 then
			buffer.copy(out, 0, srcBuf, startOff, payloadLen)
		end
		return out, nil
	end

	stateChunkSeq = (stateChunkSeq % 255) + 1
	local seqId = stateChunkSeq
	local chunkOp = if isSnapshot then STATE_OP_SNAPSHOT_CHUNK else STATE_OP_DELTA_CHUNK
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
		fireClientPacked(remote, player, singleBuf, refs, rc)
		return
	end
	if chunks ~= nil then
		local count = #chunks
		for i = 1, count - 1 do
			remote:FireClient(player, chunks[i])
		end
		fireClientPacked(remote, player, chunks[count], refs, rc)
	end
end

--- Flushes all pending global and per-player state deltas to hydrated clients.
--- Automatically called on Heartbeat and synchronously before any reliable RoGrid event/request send.
local function flushStates()
	if not anyGlobalDirty and not anyPlayerDirty then
		return
	end
	local remote = serverStateRemote
	if remote == nil then
		return
	end

	if serverBinaryStateMode then
		-- 1. Binary global deltas: encode ONCE, broadcast same buffer to all hydrated players
		if anyGlobalDirty then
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
							buf, off = Codec.writeU32Compact(buf, off, id, STATE_MAX_BUFFER_BYTES)
							local ch: boolean
							ch, buf, off, rc =
								(st.writeDelta :: any)(buf, off, refs, rc, prevVal, curVal, STATE_MAX_BUFFER_BYTES)
							if ch then
								changedCount += 1
							else
								off = entryOff
							end
						end
					end
				end
				scratchBuf = buf
				if changedCount == 1 then
					buffer.writeu8(buf, 1, STATE_OP_DELTA_SINGLE)
					singleBuf, chunks = buildBinaryStateFrames(buf, 1, off - 1, false)
				elseif changedCount >= 2 then
					if changedCount < 254 then
						buffer.writeu8(buf, 0, STATE_OP_DELTA_BATCH)
						buffer.writeu8(buf, 1, changedCount)
						singleBuf, chunks = buildBinaryStateFrames(buf, 0, off, false)
					else
						local payLen = off - 2
						buf = Codec.ensure(buf, off, 2, STATE_MAX_BUFFER_BYTES)
						scratchBuf = buf
						if payLen > 0 then
							buffer.copy(buf, 4, buf, 2, payLen)
						end
						buffer.writeu8(buf, 0, STATE_OP_DELTA_BATCH)
						buffer.writeu8(buf, 1, 254)
						buffer.writeu16(buf, 2, changedCount)
						singleBuf, chunks = buildBinaryStateFrames(buf, 0, off + 2, false)
					end
				end
			end)
			Codec.releaseScratch(scratchBuf)
			if not encOk then
				logWarn("[RoGrid] Failed to encode global state delta: " .. tostring(encErr))
			elseif singleBuf ~= nil or chunks ~= nil then
				for player in hydratedPlayers do
					if playerLifecycle[player] ~= "leaving" then
						sendBinaryStateFrames(remote, player, singleBuf, chunks, refs, rc)
					end
				end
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
												buf, off = Codec.writeU32Compact(buf, off, id, STATE_MAX_BUFFER_BYTES)
												buf = Codec.ensure(buf, off, 1, STATE_MAX_BUFFER_BYTES)
												buffer.writeu8(buf, off, MANAGED_DELTA_DETACH)
												off += 1
												changedCount += 1
											elseif managedOp == "attach" and st.writeValue ~= nil then
												buf, off = Codec.writeU32Compact(buf, off, id, STATE_MAX_BUFFER_BYTES)
												buf = Codec.ensure(buf, off, 1, STATE_MAX_BUFFER_BYTES)
												buffer.writeu8(buf, off, MANAGED_DELTA_ATTACH)
												off += 1
												buf, off, rc = (st.writeValue :: any)(
													buf,
													off,
													refs,
													rc,
													curVal,
													STATE_MAX_BUFFER_BYTES
												)
												changedCount += 1
											elseif managedOp == "delta" and st.writeDelta ~= nil then
												local entryOff = off
												buf, off = Codec.writeU32Compact(buf, off, id, STATE_MAX_BUFFER_BYTES)
												buf = Codec.ensure(buf, off, 1, STATE_MAX_BUFFER_BYTES)
												buffer.writeu8(buf, off, MANAGED_DELTA_PATCH)
												off += 1
												local ch: boolean
												ch, buf, off, rc = (st.writeDelta :: any)(
													buf,
													off,
													refs,
													rc,
													prevVal,
													curVal,
													STATE_MAX_BUFFER_BYTES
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
												buf, off = Codec.writeU32Compact(buf, off, id, STATE_MAX_BUFFER_BYTES)
												local ch: boolean
												ch, buf, off, rc = (st.writeDelta :: any)(
													buf,
													off,
													refs,
													rc,
													prevVal,
													curVal,
													STATE_MAX_BUFFER_BYTES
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
							scratchBuf = buf
							if changedCount == 1 then
								buffer.writeu8(buf, 1, STATE_OP_DELTA_SINGLE)
								singleBuf, chunks = buildBinaryStateFrames(buf, 1, off - 1, false)
							elseif changedCount >= 2 then
								if changedCount < 254 then
									buffer.writeu8(buf, 0, STATE_OP_DELTA_BATCH)
									buffer.writeu8(buf, 1, changedCount)
									singleBuf, chunks = buildBinaryStateFrames(buf, 0, off, false)
								else
									local payLen = off - 2
									buf = Codec.ensure(buf, off, 2, STATE_MAX_BUFFER_BYTES)
									scratchBuf = buf
									if payLen > 0 then
										buffer.copy(buf, 4, buf, 2, payLen)
									end
									buffer.writeu8(buf, 0, STATE_OP_DELTA_BATCH)
									buffer.writeu8(buf, 1, 254)
									buffer.writeu16(buf, 2, changedCount)
									singleBuf, chunks = buildBinaryStateFrames(buf, 0, off + 2, false)
								end
							end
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
							logWarn(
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
	-- 1. Flush global states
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

	-- 2. Flush private per-player states (ONLY to each player's own client!)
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

-- ============================================================================
-- Adaptive Reliable Frame-Batcher (`__RoGridReliable`)
-- ============================================================================

local function getOrCreatePlayerBatch(player: any): BatchStream
	local s = serverPlayerBatches[player]
	if s == nil then
		s = createBatchStream()
		serverPlayerBatches[player] = s
	end
	if not serverDirtyPlayerSet[player] then
		serverDirtyPlayerSet[player] = true
		table.insert(serverDirtyPlayers, player)
	end
	return s
end

local function takeBatchStreamBuffer(s: BatchStream): (buffer?, { any }?, number)
	if s.mode ~= 2 or s.off <= 0 then
		resetBatchStream(s)
		return nil, nil, 0
	end
	local used = s.off
	local trimmed = buffer.create(used)
	buffer.copy(trimmed, 0, s.buf, 0, used)
	local refs = s.refs
	local rc = s.rc
	local sendRefs: { any }? = nil
	if rc > 0 and refs ~= nil then
		sendRefs = table.create(rc)
		for i = 1, rc do
			(sendRefs :: { any })[i] = refs[i]
			refs[i] = nil
		end
	end
	s.mode = 0
	if s.cap > BATCH_SCRATCH_SHRINK_THRESHOLD then
		s.buf = buffer.create(BATCH_SCRATCH_INIT)
		s.cap = BATCH_SCRATCH_INIT
	end
	s.off = 0
	s.rc = 0
	s.msgCount = 0
	s.lastEpId = 0
	s.lastHeaderOff = 0
	s.lastPayloadOff = 0
	s.lastRunCount = 0
	s.singleRemote = nil
	s.singleEp = nil
	s.singleArgCount = 0
	s.singleArg1 = nil
	s.singleArgs = nil
	return trimmed, sendRefs, rc
end

local function flushClientSingleStandard(s: BatchStream)
	local remote = s.singleRemote
	local n = s.singleArgCount
	local a1 = s.singleArg1
	local args = s.singleArgs
	s.mode = 0
	s.msgCount = 0
	s.singleRemote = nil
	s.singleEp = nil
	s.singleArgCount = 0
	s.singleArg1 = nil
	s.singleArgs = nil
	if remote == nil then
		return
	end
	if n == 0 then
		remote:FireServer()
	elseif n == 1 then
		remote:FireServer(a1)
	elseif args ~= nil then
		remote:FireServer(table.unpack(args, 1, n))
	end
end

local function flushServerGlobalSingleStandard(s: BatchStream)
	local remote = s.singleRemote
	local n = s.singleArgCount
	local a1 = s.singleArg1
	local args = s.singleArgs
	s.mode = 0
	s.msgCount = 0
	s.singleRemote = nil
	s.singleEp = nil
	s.singleArgCount = 0
	s.singleArg1 = nil
	s.singleArgs = nil
	if remote == nil then
		return
	end
	if n == 0 then
		remote:FireAllClients()
	elseif n == 1 then
		remote:FireAllClients(a1)
	elseif args ~= nil then
		remote:FireAllClients(table.unpack(args, 1, n))
	end
end

local function flushServerPlayerSingleStandard(player: any, s: BatchStream)
	local remote = s.singleRemote
	local n = s.singleArgCount
	local a1 = s.singleArg1
	local args = s.singleArgs
	s.mode = 0
	s.msgCount = 0
	s.singleRemote = nil
	s.singleEp = nil
	s.singleArgCount = 0
	s.singleArg1 = nil
	s.singleArgs = nil
	if remote == nil then
		return
	end
	if n == 0 then
		remote:FireClient(player)
	elseif n == 1 then
		remote:FireClient(player, a1)
	elseif args ~= nil then
		remote:FireClient(player, table.unpack(args, 1, n))
	end
end

local function writeBatchTagSingle(s: BatchStream, epId: number, maxBytes: number): (boolean, number, number)
	local off = s.off
	if epId <= 126 then
		if off + 1 > maxBytes then
			return false, off, off
		end
		if off + 1 > s.cap then
			s.buf = Codec.grow(s.buf, off + 1, maxBytes)
			s.cap = buffer.len(s.buf)
		end
		buffer.writeu8(s.buf, off, epId)
		s.off = off + 1
		return true, off, off + 1
	end
	local idLen = if epId < 254 then 1 elseif epId < 65536 then 3 else 5
	if off + 1 + idLen > maxBytes then
		return false, off, off
	end
	if off + 1 + idLen > s.cap then
		s.buf = Codec.grow(s.buf, off + 1 + idLen, maxBytes)
		s.cap = buffer.len(s.buf)
	end
	buffer.writeu8(s.buf, off, BATCH_TAG_EXT_SINGLE)
	local nb, noff = Codec.writeLen(s.buf, off + 1, epId, maxBytes)
	s.buf = nb
	s.cap = buffer.len(nb)
	s.off = noff
	return true, off, noff
end

local function promoteBatchStreamToBinary(
	s: BatchStream,
	maxBytes: number,
	flushSingleFn: (BatchStream) -> ()
)
	if s.mode ~= 1 then
		return
	end
	local ep = s.singleEp
	local n = s.singleArgCount
	local a1 = s.singleArg1
	local args = s.singleArgs
	if ep == nil or ep.batchId == nil or ep.writeArgs == nil then
		flushSingleFn(s)
		return
	end
	local epId: number = ep.batchId
	local hasRefs = ep.hasRefs == true
	local tagOk, hdrOff, payloadOff = writeBatchTagSingle(s, epId, maxBytes)
	if not tagOk then
		flushSingleFn(s)
		return
	end
	if hasRefs and s.refs == nil then
		s.refs = {}
	end
	local ok: boolean
	local bOrErr: any
	local newOff: number
	local newRc: number
	if n == 0 then
		ok, bOrErr, newOff, newRc = ep.writeArgs(s.buf, s.off, s.refs, 0, maxBytes)
	elseif n == 1 then
		ok, bOrErr, newOff, newRc = ep.writeArgs(s.buf, s.off, s.refs, 0, maxBytes, a1)
	elseif args ~= nil then
		ok, bOrErr, newOff, newRc = ep.writeArgs(s.buf, s.off, s.refs, 0, maxBytes, table.unpack(args, 1, n))
	else
		ok, bOrErr, newOff, newRc = false, "missing args", 0, 0
	end
	if not ok or newRc > BATCH_MAX_REFS_PER_PACKET then
		-- Preserve invalid/oversized standard call by flushing it directly on its native RemoteEvent.
		s.off = 0
		if s.refs ~= nil and newRc > 0 then
			for i = 1, newRc do
				s.refs[i] = nil
			end
		end
		flushSingleFn(s)
		return
	end
	s.buf = bOrErr :: buffer
	s.cap = buffer.len(s.buf)
	s.off = newOff
	s.rc = newRc
	s.mode = 2
	s.msgCount = 1
	s.lastEpId = epId
	s.lastHeaderOff = hdrOff
	s.lastPayloadOff = payloadOff
	s.lastRunCount = 1
	s.singleRemote = nil
	s.singleEp = nil
	s.singleArgCount = 0
	s.singleArg1 = nil
	s.singleArgs = nil
end

local function clearRefsAbove(refs: { any }?, savedRc: number, curRc: number)
	if refs ~= nil and curRc > savedRc then
		for i = savedRc + 1, curRc do
			refs[i] = nil
		end
	end
end

local function appendEncodedToBatch(
	s: BatchStream,
	epId: number,
	hasRefs: boolean,
	writeFn: any,
	maxBytes: number,
	maxMsgs: number,
	flushStreamFn: () -> (),
	flushSingleFn: (BatchStream) -> (),
	...: any
): (boolean, string?, number)
	if s.mode == 1 then
		promoteBatchStreamToBinary(s, maxBytes, flushSingleFn)
	end
	if s.mode == 2 and s.off > 0 and (s.msgCount >= maxMsgs or (hasRefs and s.rc >= BATCH_MAX_REFS_PER_PACKET)) then
		flushStreamFn()
	end

	for attempt = 1, 2 do
		local savedOff = s.off
		local savedRc = s.rc
		local savedLastEpId = s.lastEpId
		local savedLastHeaderOff = s.lastHeaderOff
		local savedLastPayloadOff = s.lastPayloadOff
		local savedLastRunCount = s.lastRunCount
		local upgradedRle = false
		local rleShiftedLen = 0
		local savedTagByte = 0
		local bumpedRle = false

		local canExtend = s.mode == 2
			and savedLastEpId == epId
			and savedLastRunCount >= 1
			and savedLastRunCount < 255
			and (savedLastRunCount > 1 or (savedOff - savedLastPayloadOff) <= BATCH_RLE_MAX_PAYLOAD)

		local headerOk = true
		if canExtend then
			if savedLastRunCount == 1 then
				if savedOff + 1 > maxBytes then
					headerOk = false
				else
					if savedOff + 1 > s.cap then
						s.buf = Codec.grow(s.buf, savedOff + 1, maxBytes)
						s.cap = buffer.len(s.buf)
					end
					rleShiftedLen = savedOff - savedLastPayloadOff
					savedTagByte = buffer.readu8(s.buf, savedLastHeaderOff)
					if rleShiftedLen > 0 then
						buffer.copy(s.buf, savedLastPayloadOff + 1, s.buf, savedLastPayloadOff, rleShiftedLen)
					end
					buffer.writeu8(s.buf, savedLastHeaderOff, if epId <= 126 then epId + 128 else BATCH_TAG_EXT_RLE)
					buffer.writeu8(s.buf, savedLastPayloadOff, 2)
					s.off = savedOff + 1
					s.lastRunCount = 2
					upgradedRle = true
				end
			else
				buffer.writeu8(s.buf, savedLastPayloadOff, savedLastRunCount + 1)
				s.lastRunCount = savedLastRunCount + 1
				bumpedRle = true
			end
		else
			local tagOk, hdrOff, payloadOff = writeBatchTagSingle(s, epId, maxBytes)
			if not tagOk then
				headerOk = false
			else
				s.lastEpId = epId
				s.lastHeaderOff = hdrOff
				s.lastPayloadOff = payloadOff
				s.lastRunCount = 1
			end
		end

		if not headerOk then
			if attempt == 1 and savedOff > 0 then
				s.off = savedOff
				s.lastEpId = savedLastEpId
				s.lastHeaderOff = savedLastHeaderOff
				s.lastPayloadOff = savedLastPayloadOff
				s.lastRunCount = savedLastRunCount
				flushStreamFn()
				continue
			end
			return false, "payload exceeds max packet size", 0
		end

		if hasRefs and s.refs == nil then
			s.refs = {}
		end
		local payloadStart = s.off
		local ok, bOrErr, newOff, newRc = writeFn(s.buf, payloadStart, s.refs, savedRc, maxBytes, ...)
		if ok and newRc <= BATCH_MAX_REFS_PER_PACKET then
			s.buf = bOrErr :: buffer
			s.cap = buffer.len(s.buf)
			s.off = newOff
			s.rc = newRc
			s.mode = 2
			s.msgCount += 1
			return true, nil, newOff - payloadStart
		end

		-- Roll back any buffer/ref/RLE mutations cleanly
		clearRefsAbove(s.refs, savedRc, newRc)
		if upgradedRle then
			if rleShiftedLen > 0 then
				buffer.copy(s.buf, savedLastPayloadOff, s.buf, savedLastPayloadOff + 1, rleShiftedLen)
			end
			buffer.writeu8(s.buf, savedLastHeaderOff, savedTagByte)
		elseif bumpedRle then
			buffer.writeu8(s.buf, savedLastPayloadOff, savedLastRunCount)
		end
		s.off = savedOff
		s.rc = savedRc
		s.lastEpId = savedLastEpId
		s.lastHeaderOff = savedLastHeaderOff
		s.lastPayloadOff = savedLastPayloadOff
		s.lastRunCount = savedLastRunCount

		if attempt == 1 and savedOff > 0 then
			flushStreamFn()
			continue
		end
		return false, if ok then "too many Instance references" else tostring(bOrErr), 0
	end
	return false, "failed to encode batched message", 0
end

local function appendPreEncodedSliceToBatch(
	s: BatchStream,
	epId: number,
	sliceBuf: buffer,
	sliceLen: number,
	sliceRefs: { any }?,
	sliceRc: number,
	maxBytes: number,
	maxMsgs: number,
	flushStreamFn: () -> (),
	flushSingleFn: (BatchStream) -> ()
)
	if s.mode == 1 then
		promoteBatchStreamToBinary(s, maxBytes, flushSingleFn)
	end
	if
		s.mode == 2
		and s.off > 0
		and (
			s.msgCount >= maxMsgs
			or (s.off + sliceLen + 6 > maxBytes)
			or (s.rc + sliceRc > BATCH_MAX_REFS_PER_PACKET)
		)
	then
		flushStreamFn()
	end

	local savedOff = s.off
	local canExtend = s.mode == 2
		and s.lastEpId == epId
		and s.lastRunCount >= 1
		and s.lastRunCount < 255
		and (s.lastRunCount > 1 or (savedOff - s.lastPayloadOff) <= BATCH_RLE_MAX_PAYLOAD)

	if canExtend then
		if s.lastRunCount == 1 then
			local needed = savedOff + 1 + sliceLen
			if needed > s.cap then
				s.buf = Codec.grow(s.buf, needed, maxBytes)
				s.cap = buffer.len(s.buf)
			end
			local p1Len = savedOff - s.lastPayloadOff
			if p1Len > 0 then
				buffer.copy(s.buf, s.lastPayloadOff + 1, s.buf, s.lastPayloadOff, p1Len)
			end
			buffer.writeu8(s.buf, s.lastHeaderOff, if epId <= 126 then epId + 128 else BATCH_TAG_EXT_RLE)
			buffer.writeu8(s.buf, s.lastPayloadOff, 2)
			s.off = savedOff + 1
			s.lastRunCount = 2
		else
			local needed = savedOff + sliceLen
			if needed > s.cap then
				s.buf = Codec.grow(s.buf, needed, maxBytes)
				s.cap = buffer.len(s.buf)
			end
			s.lastRunCount += 1
			buffer.writeu8(s.buf, s.lastPayloadOff, s.lastRunCount)
		end
	else
		local tagOk, hdrOff, payloadOff = writeBatchTagSingle(s, epId, maxBytes)
		if not tagOk then
			flushStreamFn()
			tagOk, hdrOff, payloadOff = writeBatchTagSingle(s, epId, maxBytes)
		end
		s.lastEpId = epId
		s.lastHeaderOff = hdrOff
		s.lastPayloadOff = payloadOff
		s.lastRunCount = 1
		local needed = s.off + sliceLen
		if needed > s.cap then
			s.buf = Codec.grow(s.buf, needed, maxBytes)
			s.cap = buffer.len(s.buf)
		end
	end

	if sliceLen > 0 then
		buffer.copy(s.buf, s.off, sliceBuf, 0, sliceLen)
		s.off += sliceLen
	end
	if sliceRc > 0 and sliceRefs ~= nil then
		if s.refs == nil then
			s.refs = {}
		end
		local dstRefs = s.refs :: { any }
		for i = 1, sliceRc do
			s.rc += 1
			dstRefs[s.rc] = sliceRefs[i]
		end
	end
	s.mode = 2
	s.msgCount += 1
end

local function appendEmbeddedStateToBatch(
	s: BatchStream,
	stateBuf: buffer,
	stateLen: number,
	maxBytes: number,
	flushStreamFn: () -> (),
	flushSingleFn: (BatchStream) -> ()
): boolean
	if stateLen <= 0 then
		return true
	end
	local lenHeader = if stateLen < 254 then 1 elseif stateLen < 65536 then 3 else 5
	local needed = 1 + lenHeader + stateLen
	if needed > maxBytes then
		return false
	end
	if s.mode == 1 then
		promoteBatchStreamToBinary(s, maxBytes, flushSingleFn)
	end
	if s.mode == 2 and s.off > 0 and s.off + needed > maxBytes then
		flushStreamFn()
	end
	if s.off + needed > s.cap then
		s.buf = Codec.grow(s.buf, s.off + needed, maxBytes)
		s.cap = buffer.len(s.buf)
	end
	local off = s.off
	buffer.writeu8(s.buf, off, BATCH_TAG_STATE)
	local nb, noff = Codec.writeLen(s.buf, off + 1, stateLen, maxBytes)
	s.buf = nb
	s.cap = buffer.len(nb)
	buffer.copy(s.buf, noff, stateBuf, 0, stateLen)
	s.off = noff + stateLen
	s.mode = 2
	s.msgCount += 1
	s.lastEpId = 0
	s.lastRunCount = 0
	return true
end

local function resolveClientReliableRemote(): any
	if clientReliableRemote ~= nil then
		return clientReliableRemote
	end
	local root = getReplicatedStorage():WaitForChild(ROOT_FOLDER_NAME)
	local r = root:WaitForChild(RELIABLE_REMOTE_NAME)
	clientReliableRemote = r
	return r
end

local function flushClientBatch()
	if clientBatch.mode == 0 then
		return
	end
	if clientBatch.mode == 1 then
		flushClientSingleStandard(clientBatch)
		return
	end
	local remote = clientReliableRemote or resolveClientReliableRemote()
	local trimmed, sendRefs, rc = takeBatchStreamBuffer(clientBatch)
	if trimmed ~= nil then
		if rc == 0 or sendRefs == nil then
			remote:FireServer(trimmed)
		else
			remote:FireServer(trimmed, table.unpack(sendRefs, 1, rc))
		end
	end
end

local function flushServerGlobalBatch()
	if serverGlobalBatch.mode == 0 then
		return
	end
	if serverGlobalBatch.mode == 1 then
		flushServerGlobalSingleStandard(serverGlobalBatch)
		return
	end
	local remote = serverReliableRemote
	if remote == nil then
		resetBatchStream(serverGlobalBatch)
		return
	end
	local trimmed, sendRefs, rc = takeBatchStreamBuffer(serverGlobalBatch)
	if trimmed ~= nil then
		if rc == 0 or sendRefs == nil then
			remote:FireAllClients(trimmed)
		else
			remote:FireAllClients(trimmed, table.unpack(sendRefs, 1, rc))
		end
	end
end

local function flushServerPlayerBatch(player: any)
	local s = serverPlayerBatches[player]
	if s == nil or s.mode == 0 then
		return
	end
	if s.mode == 1 then
		flushServerPlayerSingleStandard(player, s)
		return
	end
	local remote = serverReliableRemote
	if remote == nil then
		resetBatchStream(s)
		return
	end
	local trimmed, sendRefs, rc = takeBatchStreamBuffer(s)
	if trimmed ~= nil and playerLifecycle[player] ~= "leaving" then
		if rc == 0 or sendRefs == nil then
			remote:FireClient(player, trimmed)
		else
			remote:FireClient(player, trimmed, table.unpack(sendRefs, 1, rc))
		end
	end
end

local function flushActivePlayerBatch()
	if activeFlushPlayer ~= nil then
		flushServerPlayerBatch(activeFlushPlayer)
	end
end

local function flushActivePlayerSingle(st: BatchStream)
	if activeFlushPlayer ~= nil then
		flushServerPlayerSingleStandard(activeFlushPlayer, st)
	end
end

local function writeBatchedReplyOkPayload(
	buf: buffer,
	off: number,
	refs: { any }?,
	rc: number,
	maxB: number
): (boolean, any, number, number)
	local reqId = activeReplyReqId
	local afterHdr: number
	if reqId >= 1 and reqId <= 125 then
		if off + 1 > maxB then
			return false, "reply exceeds max packet size", off, rc
		end
		if off + 1 > buffer.len(buf) then
			buf = Codec.grow(buf, off + 1, maxB)
		end
		buffer.writeu8(buf, off, 128 + reqId)
		afterHdr = off + 1
	elseif reqId < 65536 then
		if off + 4 > maxB then
			return false, "reply exceeds max packet size", off, rc
		end
		if off + 4 > buffer.len(buf) then
			buf = Codec.grow(buf, off + 4, maxB)
		end
		buffer.writeu8(buf, off, 254)
		buffer.writeu16(buf, off + 1, reqId)
		buffer.writeu8(buf, off + 3, 1)
		afterHdr = off + 4
	else
		if off + 6 > maxB then
			return false, "reply exceeds max packet size", off, rc
		end
		if off + 6 > buffer.len(buf) then
			buf = Codec.grow(buf, off + 6, maxB)
		end
		buffer.writeu8(buf, off, 255)
		buffer.writeu32(buf, off + 1, reqId)
		buffer.writeu8(buf, off + 5, 1)
		afterHdr = off + 6
	end
	local writeRet = activeReplyWriteReturn
	if writeRet ~= nil then
		local okR, b2, noff, nrc = writeRet(buf, afterHdr, refs, rc, maxB, activeReplyResult)
		if not okR then
			return false, b2, off, rc
		end
		return true, b2, noff, nrc
	end
	return true, buf, afterHdr, rc
end

local function writeBatchedReplyErrPayload(
	buf: buffer,
	off: number,
	_refs: { any }?,
	rc: number,
	maxB: number
): (boolean, any, number, number)
	local okW, bOrErr, noff = pcall(Codec.writeReplyErrAt, buf, off, activeReplyReqId, activeReplyErrReason, maxB)
	if not okW then
		return false, tostring(bOrErr), off, rc
	end
	return true, bOrErr, noff, rc
end

local function flushServerDirtyPlayers()
	local count = #serverDirtyPlayers
	if count == 0 then
		return
	end
	if count == 1 then
		local p = serverDirtyPlayers[1]
		serverDirtyPlayers[1] = nil
		serverDirtyPlayerSet[p] = nil
		flushServerPlayerBatch(p)
		return
	end
	local list = table.clone(serverDirtyPlayers)
	table.clear(serverDirtyPlayers)
	table.clear(serverDirtyPlayerSet)
	for i = 1, count do
		flushServerPlayerBatch(list[i])
	end
end

local function flushServerReliableBatches()
	-- Global batch ALWAYS flushes before per-player batches to preserve causal FIFO order.
	if serverGlobalBatch.mode ~= 0 then
		flushServerGlobalBatch()
	end
	if #serverDirtyPlayers > 0 then
		flushServerDirtyPlayers()
	end
end

local function flushServerAll()
	-- Note: any state dirtied BEFORE a reliable event/reply was already embedded or flushed by the
	-- event/reply call itself. Any state still dirty here was mutated AFTER queued events, so flushing
	-- reliable batches first and remaining dirty state second preserves 100% causal order in both directions!
	flushServerReliableBatches()
	if anyGlobalDirty or anyPlayerDirty then
		flushStates()
	end
end

--- Embeds dirty global binary state delta directly into `serverGlobalBatch` (tag 0x00) when possible
--- (0 refs and fits within a single packet), or falls back to `flushStates()` strictly beforehand.
local function syncStateBeforeGlobalReliable()
	if not anyGlobalDirty and not anyPlayerDirty then
		return
	end
	if anyPlayerDirty or not serverBinaryStateMode or not serverReliableBatchMode or serverStateRemote == nil then
		flushStates()
		return
	end
	-- Only global binary state is dirty: encode ONCE and embed directly into serverGlobalBatch if 0 refs & single frame.
	anyGlobalDirty = false
	local scratchBuf = Codec.acquireScratch()
	local refs: { any }? = if serverBinaryHasRefs then {} else nil
	local rc = 0
	local singleBuf: buffer? = nil
	local chunks: { buffer }? = nil
	local encOk, encErr = pcall(function()
		local buf = scratchBuf
		local off = 2
		local changedCount = 0
		for id = 1, serverBinaryGlobalCount do
			local st = serverBinaryStatesById[id]
			if st ~= nil and st.key ~= nil and st.writeDelta ~= nil then
				local record = globalStates[st.key]
				if record ~= nil and record._isDirty() then
					local prevVal, curVal = record._consumePair()
					local entryOff = off
					buf, off = Codec.writeU32Compact(buf, off, id, STATE_MAX_BUFFER_BYTES)
					local ch: boolean
					ch, buf, off, rc =
						(st.writeDelta :: any)(buf, off, refs, rc, prevVal, curVal, STATE_MAX_BUFFER_BYTES)
					if ch then
						changedCount += 1
					else
						off = entryOff
					end
				end
			end
		end
		scratchBuf = buf
		if changedCount == 1 then
			buffer.writeu8(buf, 1, STATE_OP_DELTA_SINGLE)
			singleBuf, chunks = buildBinaryStateFrames(buf, 1, off - 1, false)
		elseif changedCount >= 2 then
			if changedCount < 254 then
				buffer.writeu8(buf, 0, STATE_OP_DELTA_BATCH)
				buffer.writeu8(buf, 1, changedCount)
				singleBuf, chunks = buildBinaryStateFrames(buf, 0, off, false)
			else
				local payLen = off - 2
				buf = Codec.ensure(buf, off, 2, STATE_MAX_BUFFER_BYTES)
				scratchBuf = buf
				if payLen > 0 then
					buffer.copy(buf, 4, buf, 2, payLen)
				end
				buffer.writeu8(buf, 0, STATE_OP_DELTA_BATCH)
				buffer.writeu8(buf, 1, 254)
				buffer.writeu16(buf, 2, changedCount)
				singleBuf, chunks = buildBinaryStateFrames(buf, 0, off + 2, false)
			end
		end
	end)
	Codec.releaseScratch(scratchBuf)
	if not encOk then
		logWarn("[RoGrid] Failed to encode global state delta: " .. tostring(encErr))
		return
	end
	if singleBuf ~= nil and chunks == nil and rc == 0 then
		if
			appendEmbeddedStateToBatch(
				serverGlobalBatch,
				singleBuf,
				buffer.len(singleBuf),
				serverMaxPacketBytes,
				flushServerGlobalBatch,
				flushServerGlobalSingleStandard
			)
		then
			return
		end
	end
	if singleBuf ~= nil or chunks ~= nil then
		local stateRem = serverStateRemote
		for player in hydratedPlayers do
			if playerLifecycle[player] ~= "leaving" then
				sendBinaryStateFrames(stateRem, player, singleBuf, chunks, refs, rc)
			end
		end
	end
end

local function onServerHeartbeat()
	if
		not anyGlobalDirty
		and not anyPlayerDirty
		and serverGlobalBatch.mode == 0
		and #serverDirtyPlayers == 0
	then
		return
	end
	flushServerAll()
end

local function onClientHeartbeat()
	if clientBatch.mode == 0 then
		return
	end
	flushClientBatch()
end

--- Synchronously flushes any queued reliable events, request replies, and dirty replicated state.
--- Useful immediately before `player:Kick()` or inside `game:BindToClose()`.
function RoGrid.flush()
	flushServerAll()
	flushClientBatch()
end

function RoGrid.state<T>(initial: T): StateHandle<T>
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
		if validator ~= nil then
			local ok, err = validator(nextState)
			if not ok then
				error(
					string.format(
						"RoGrid: invalid value passed to %s.set(): %s",
						stateLabel,
						tostring(err)
					),
					2
				)
			end
		end
		local prev = current
		current = State.deepFreeze(State.deepClone(nextState))
		dirty = true
		anyGlobalDirty = true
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

		if not ok then
			error(ret, 2)
		end
		if ret ~= nil then
			error(
				"RoGrid: update() mutates the draft in place and must not return a value; use .set() to replace the whole state",
				2
			)
		end
		if validator ~= nil then
			local validOk, validErr = validator(draft)
			if not validOk then
				error(
					string.format(
						"RoGrid: invalid state after %s.update(): %s",
						stateLabel,
						tostring(validErr)
					),
					2
				)
			end
		end

		local prev = current
		current = State.deepFreeze(draft)
		dirty = true
		anyGlobalDirty = true
		if activeInspector ~= nil then
			activeInspector.recordStateMutation("global", stateLabel, nil, prev, current)
		end
	end

	function handle._bind(key: string, validateValue: Validator?)
		stateLabel = key
		validator = validateValue
		if validator ~= nil then
			local ok, err = validator(current)
			if not ok then
				error(
					string.format(
						"RoGrid: initial value for %s failed validation: %s",
						key,
						tostring(err)
					),
					2
				)
			end
		end
		lastSent = current
		dirty = false
		globalStates[key] = handle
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

function RoGrid.playerState<T>(initial: T): PlayerStateHandle<T>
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
		if player == nil or not checkInstanceClass(player, "Player") then
			error(
				string.format(
					"RoGrid: %s.%s expects a Player as its first argument",
					stateLabel,
					methodName
				),
				3
			)
		end
	end

	local function ensureEntry(player: any): PlayerEntry?
		local existing = entries[player]
		if existing ~= nil then
			return existing
		end
		if not isPlayerCurrentlyInGame(player) then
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
		if
			playerLifecycle[player] == "leaving"
			or (entries[player] == nil and not isPlayerCurrentlyInGame(player))
		then
			logWarn(
				string.format(
					"[RoGrid] Ignoring %s.set() for player '%s' who has already left",
					stateLabel,
					tostring(player)
				)
			)
			return
		end

		local entry = ensureEntry(player)
		if entry == nil then
			logWarn(
				string.format(
					"[RoGrid] Ignoring %s.set() for player '%s' who has already left",
					stateLabel,
					tostring(player)
				)
			)
			return
		end
		if entry.inUpdate then
			error("RoGrid: cannot call .set() inside .update()", 2)
		end
		if validator ~= nil then
			local ok, err = validator(nextState)
			if not ok then
				error(
					string.format(
						"RoGrid: invalid value passed to %s.set(): %s",
						stateLabel,
						tostring(err)
					),
					2
				)
			end
		end
		local prev = entry.current
		entry.current = State.deepFreeze(State.deepClone(nextState))
		entry.dirty = true
		anyPlayerDirty = true
		if activeInspector ~= nil then
			activeInspector.recordStateMutation("player", stateLabel, player, prev, entry.current)
		end
	end

	function handle.update(player: any, mutator: (draft: T) -> ())
		assertDotAndPlayer(player, "update")
		assert(type(mutator) == "function", "RoGrid: playerState.update expects a function")
		if
			playerLifecycle[player] == "leaving"
			or (entries[player] == nil and not isPlayerCurrentlyInGame(player))
		then
			logWarn(
				string.format(
					"[RoGrid] Ignoring %s.update() for player '%s' who has already left",
					stateLabel,
					tostring(player)
				)
			)
			return
		end

		local entry = ensureEntry(player)
		if entry == nil then
			logWarn(
				string.format(
					"[RoGrid] Ignoring %s.update() for player '%s' who has already left",
					stateLabel,
					tostring(player)
				)
			)
			return
		end
		if entry.inUpdate then
			error("RoGrid: nested/re-entrant .update() on the same state is not allowed", 2)
		end

		local draft = State.deepClone(entry.current)
		entry.inUpdate = true
		local ok, ret = pcall(State.runSyncNoYield, stateLabel .. ".update", mutator, draft)
		entry.inUpdate = false

		if not ok then
			error(ret, 2)
		end
		if ret ~= nil then
			error(
				"RoGrid: update() mutates the draft in place and must not return a value; use .set() to replace the whole state",
				2
			)
		end
		if validator ~= nil then
			local validOk, validErr = validator(draft)
			if not validOk then
				error(
					string.format(
						"RoGrid: invalid state after %s.update(): %s",
						stateLabel,
						tostring(validErr)
					),
					2
				)
			end
		end

		local prev = entry.current
		entry.current = State.deepFreeze(draft)
		entry.dirty = true
		anyPlayerDirty = true
		if activeInspector ~= nil then
			activeInspector.recordStateMutation("player", stateLabel, player, prev, entry.current)
		end
	end

	function handle._bind(key: string, validateValue: Validator?)
		stateLabel = key
		validator = validateValue
		if validator ~= nil then
			local ok, err = validator(defaultTemplate)
			if not ok then
				error(
					string.format(
						"RoGrid: initial value for %s failed validation: %s",
						key,
						tostring(err)
					),
					2
				)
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
		playerStates[key] = handle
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
	getTask().spawn(function()
		local ok, err = pcall(releaseFn)
		inFlightReleases -= 1
		if not ok then
			logWarn(
				string.format(
					"[RoGrid] Error in %s release(): %s",
					label,
					tostring(err)
				)
			)
		end
	end)
end

local function detachSessionStores(player: any, sessionToken: any, skipFinalize: boolean): boolean
	if not skipFinalize then
		for _, ps in pairs(playerStates) do
			if ps._hasSessionToken ~= nil and ps._hasSessionToken(player, sessionToken) and ps._finalizeForDetach ~= nil then
				ps._finalizeForDetach(player)
			end
		end
	end
	local matched = false
	local pendingReleases: { { fn: () -> (), token: any } } = {}
	for _, ps in pairs(playerStates) do
		if ps._hasSessionToken ~= nil and ps._hasSessionToken(player, sessionToken) and ps._lockForDetach ~= nil then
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

function RoGrid.savedState<T>(defaults: T): SavedStateHandle<T>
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

	local function assertDotAndPlayer(player: any, methodName: string)
		if player == handle then
			error(
				string.format(
					"RoGrid: use savedState.%s(player, ...) with a dot (.), not a colon (:)",
					methodName
				),
				3
			)
		end
		if player == nil or not checkInstanceClass(player, "Player") then
			error(
				string.format(
					"RoGrid: %s.%s expects a Player as its first argument",
					stateLabel,
					methodName
				),
				3
			)
		end
	end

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
			logWarn(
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
				logWarn(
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
				commit = noopUnregister :: any,
				read = nil,
				alive = function()
					return false
				end,
				release = noopUnregister,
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
			anyPlayerDirty = true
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

	function handle.status(player: any): SavedStateStatus
		assertDotAndPlayer(player, "status")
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
		assertDotAndPlayer(player, "canWrite")
		local entry = entries[player]
		if entry == nil or entry.status == "detached" or entry.busy then
			return false
		end
		local aliveOk, isAlive = checkAliveSync(entry.alive)
		return aliveOk and isAlive
	end

	function handle.get(player: any): T
		assertDotAndPlayer(player, "get")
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
		assertDotAndPlayer(player, "attach")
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

		if isPlayerDeparted(player) or not isPlayerCurrentlyInGame(player) then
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

		if isPlayerDeparted(player) then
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
		anyPlayerDirty = true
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
	)
		-- H2: Guard against re-entrant detach() called inside mutator()
		if entries[player] ~= entry or entry.status == "detached" then
			entry.busy = false
			error(
				string.format(
					"RoGrid: %s for player '%s' was detached during write; write discarded",
					stateLabel,
					tostring(player)
				),
				3
			)
		end

		local aliveOk, isAlive, aliveRes = checkAliveSync(entry.alive)
		if entries[player] ~= entry or entry.status == "detached" then
			entry.busy = false
			error(
				string.format(
					"RoGrid: %s for player '%s' was detached during write; write discarded",
					stateLabel,
					tostring(player)
				),
				3
			)
		end
		if not aliveOk or not isAlive then
			entry.busy = false
			detachEntryOrSession(player, entry, true)
			error(
				string.format(
					"RoGrid: refused write to %s for player '%s' because DataStore session is no longer alive (store detached)%s",
					stateLabel,
					tostring(player),
					if not aliveOk then ": " .. tostring(aliveRes) else ""
				),
				3
			)
		end

		if entry.read ~= nil then
			local readOk, backedVal = pcall(State.runSyncNoYield, stateLabel .. ".read", entry.read)
			if entries[player] ~= entry or entry.status == "detached" then
				entry.busy = false
				error(
					string.format(
						"RoGrid: %s for player '%s' was detached during write; write discarded",
						stateLabel,
						tostring(player)
					),
					3
				)
			end
			if not readOk then
				entry.busy = false
				detachEntryOrSession(player, entry, true)
				error(
					string.format(
						"RoGrid: %s binding.read() failed for player '%s' (store detached): %s",
						stateLabel,
						tostring(player),
						tostring(backedVal)
					),
					3
				)
			end
			if backedVal ~= entry.current then
				entry.busy = false
				detachEntryOrSession(player, entry, true)
				error(
					string.format(
						"RoGrid: detected out-of-band mutation of %s for player '%s' (DataStore value diverged from RoGrid snapshot, store detached); mutate only via savedState.set/update",
						stateLabel,
						tostring(player)
					),
					3
				)
			end
		end

		if skipIfEqual and State.deepEqual(entry.current, nextFrozen) then
			entry.busy = false
			return
		end

		local commitOk, commitErr =
			pcall(State.runSyncNoYield, stateLabel .. ".commit", entry.commit, nextFrozen)
		if entries[player] ~= entry or entry.status == "detached" then
			entry.busy = false
			error(
				string.format(
					"RoGrid: %s for player '%s' was detached during commit(); write discarded",
					stateLabel,
					tostring(player)
				),
				3
			)
		end
		if not commitOk then
			entry.busy = false
			detachEntryOrSession(player, entry, true)
			error(
				string.format(
					"RoGrid: commit() failed for %s (player '%s', store detached): %s",
					stateLabel,
					tostring(player),
					tostring(commitErr)
				),
				3
			)
		end

		local prev = entry.current
		entry.current = nextFrozen
		if entry.wireOp ~= "attach" then
			entry.wireOp = "delta"
		end
		anyPlayerDirty = true
		entry.busy = false
		if activeInspector ~= nil then
			pcall(activeInspector.recordStateMutation, "player", stateLabel, player, prev, nextFrozen)
		end
	end

	function handle.set(player: any, nextState: T)
		assertDotAndPlayer(player, "set")
		local entry = entries[player]
		if entry == nil then
			if departedPlayers[player] == true then
				error(
					string.format(
						"RoGrid: cannot write %s for player '%s' after detach() (status: detached)",
						stateLabel,
						tostring(player)
					),
					2
				)
			end
			error(
				string.format(
					"RoGrid: cannot write %s for player '%s' before attach() (status: pending)",
					stateLabel,
					tostring(player)
				),
				2
			)
		end
		if entry.status == "detached" then
			error(
				string.format(
					"RoGrid: cannot write %s for player '%s' after detach() (status: detached)",
					stateLabel,
					tostring(player)
				),
				2
			)
		end
		if entry.busy then
			error(
				string.format(
					"RoGrid: nested/re-entrant write to %s for player '%s' is not allowed",
					stateLabel,
					tostring(player)
				),
				2
			)
		end
		entry.busy = true
		if validator ~= nil then
			local ok, err = validator(nextState)
			if not ok then
				entry.busy = false
				error(
					string.format(
						"RoGrid: invalid value passed to %s.set(): %s",
						stateLabel,
						tostring(err)
					),
					2
				)
			end
		end
		local nextFrozen = State.deepFreeze(State.deepClone(nextState))
		commitValidatedWrite(player, entry, nextFrozen, false)
	end

	function handle.update(player: any, mutator: (draft: T) -> ())
		assertDotAndPlayer(player, "update")
		assert(type(mutator) == "function", "RoGrid: savedState.update expects a function")
		local entry = entries[player]
		if entry == nil then
			if departedPlayers[player] == true then
				error(
					string.format(
						"RoGrid: cannot write %s for player '%s' after detach() (status: detached)",
						stateLabel,
						tostring(player)
					),
					2
				)
			end
			error(
				string.format(
					"RoGrid: cannot write %s for player '%s' before attach() (status: pending)",
					stateLabel,
					tostring(player)
				),
				2
			)
		end
		if entry.status == "detached" then
			error(
				string.format(
					"RoGrid: cannot write %s for player '%s' after detach() (status: detached)",
					stateLabel,
					tostring(player)
				),
				2
			)
		end
		if entry.busy then
			error(
				string.format(
					"RoGrid: nested/re-entrant write to %s for player '%s' is not allowed",
					stateLabel,
					tostring(player)
				),
				2
			)
		end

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
					string.format(
						"RoGrid: invalid state after %s.update(): %s",
						stateLabel,
						tostring(validErr)
					),
					2
				)
			end
		end
		local nextFrozen = State.deepFreeze(draft)
		commitValidatedWrite(player, entry, nextFrozen, true)
	end

	function handle.beforeDetach(player: any, fn: () -> ()): () -> ()
		assertDotAndPlayer(player, "beforeDetach")
		assert(type(fn) == "function", "RoGrid: savedState.beforeDetach expects a function")
		local entry = entries[player]
		if entry ~= nil and entry.status == "detached" then
			return noopUnregister
		end
		if entry ~= nil and entry.finalized then
			logWarn(
				string.format(
					"[RoGrid] Ignoring beforeDetach() registration on %s for player '%s': finalize() already ran",
					stateLabel,
					tostring(player)
				)
			)
			return noopUnregister
		end
		if entry == nil and departedPlayers[player] == true then
			return noopUnregister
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
		assertDotAndPlayer(player, "finalize")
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
		assertDotAndPlayer(player, "detach")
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

	function handle._bind(key: string, validateValue: Validator?, shape: any?)
		stateLabel = key
		validator = validateValue
		reconcileShape = shape
		if validator ~= nil then
			local ok, err = validator(defaultTemplate)
			if not ok then
				error(
					string.format(
						"RoGrid: defaults for %s failed validation: %s",
						key,
						tostring(err)
					),
					2
				)
			end
		end
		bound = true
		playerStates[key] = handle
		if activeInspector ~= nil then
			pcall(activeInspector.markStateDirty)
		end
	end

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

	function handle._dropPlayer(player: any)
		entries[player] = nil
		beforeDetachHooks[player] = nil
	end

	return table.freeze(handle) :: SavedStateHandle<T>
end

function RoGrid.mirrorState<T>(defaults: T): MirrorStateHandle<T>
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

	local defaultTemplate: any = State.deepFreeze(State.deepClone(defaults))
	local entries: { [any]: MirrorEntry } = {}
	local validator: Validator? = nil
	local bound = false
	local stateLabel = "mirrorState"

	local handle: any = {}
	handle.__rogrid_state = true
	handle.kind = "mirrorState" :: "mirrorState"
	handle.managed = true

	local function assertDotAndPlayer(player: any, methodName: string)
		if player == handle then
			error(
				string.format(
					"RoGrid: use mirrorState.%s(player, ...) with a dot (.), not a colon (:)",
					methodName
				),
				3
			)
		end
		if player == nil or not checkInstanceClass(player, "Player") then
			error(
				string.format(
					"RoGrid: %s.%s expects a Player as its first argument",
					stateLabel,
					methodName
				),
				3
			)
		end
	end

	function handle.status(player: any): SavedStateStatus
		assertDotAndPlayer(player, "status")
		local entry = entries[player]
		if entry == nil then
			return if departedPlayers[player] == true then "detached" else "pending"
		end
		return entry.status
	end

	function handle.get(player: any): T
		assertDotAndPlayer(player, "get")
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
		assertDotAndPlayer(player, "sync")
		if not bound then
			error(
				string.format(
					"RoGrid: %s.sync() cannot be called before server startup binds the module",
					stateLabel
				),
				2
			)
		end
		if isPlayerDeparted(player) or not isPlayerCurrentlyInGame(player) then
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
			anyPlayerDirty = true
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
		anyPlayerDirty = true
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
			anyPlayerDirty = true
		else
			entry.wireOp = nil
		end
		if activeInspector ~= nil then
			pcall(activeInspector.markStateDirty)
		end
		return nil, nil
	end

	function handle.detach(player: any)
		assertDotAndPlayer(player, "detach")
		handle._lockForDetach(player)
	end

	function handle._bind(key: string, validateValue: Validator?)
		stateLabel = key
		validator = validateValue
		if validator ~= nil then
			local ok, err = validator(defaultTemplate)
			if not ok then
				error(
					string.format(
						"RoGrid: defaults for %s failed validation: %s",
						key,
						tostring(err)
					),
					2
				)
			end
		end
		bound = true
		playerStates[key] = handle
		if activeInspector ~= nil then
			pcall(activeInspector.markStateDirty)
		end
	end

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

	function handle._dropPlayer(player: any)
		entries[player] = nil
	end

	return table.freeze(handle) :: MirrorStateHandle<T>
end

function RoGrid.detach(player: any)
	if player == RoGrid then
		error("RoGrid: use RoGrid.detach(player) with a dot (.), not a colon (:)", 2)
	end
	if player == nil or not checkInstanceClass(player, "Player") then
		error("RoGrid: RoGrid.detach expects a Player argument", 2)
	end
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

local MAX_SAFE_INT_KEY = 9007199254740992

local function formatIntegerWireKey(n: number): string
	if n == 0 then
		return "0"
	end
	return string.format("%.0f", n)
end

local function isValidIntegerKey(k: any): boolean
	return type(k) == "number" and k * 0 == 0 and k % 1 == 0 and math.abs(k) <= MAX_SAFE_INT_KEY
end

local function getPlayerWireKey(player: any): string
	local ok, uid = pcall(function()
		return player.UserId
	end)
	if not ok or type(uid) ~= "number" or uid * 0 ~= 0 or uid % 1 ~= 0 then
		error("RoGrid: Player instance is missing a valid integer UserId", 3)
	end
	return formatIntegerWireKey(uid)
end

local function encodeMapKey(
	keyKind: MapKeyKind,
	key: any,
	handle: any,
	stateLabel: string,
	methodName: string
): (string, any)
	if key == handle then
		error(
			string.format(
				"RoGrid: use %s.%s(key, ...) with a dot (.), not a colon (:)",
				stateLabel,
				methodName
			),
			3
		)
	end
	if keyKind == "Player" then
		if key == nil or not checkInstanceClass(key, "Player") then
			error(
				string.format(
					"RoGrid: %s.%s expects a Player key as its first argument",
					stateLabel,
					methodName
				),
				3
			)
		end
		return getPlayerWireKey(key), key
	elseif keyKind == "string" then
		if type(key) ~= "string" then
			error(
				string.format(
					"RoGrid: %s.%s expects a string key as its first argument",
					stateLabel,
					methodName
				),
				3
			)
		end
		return key, key
	elseif keyKind == "number" then
		if not isValidIntegerKey(key) then
			error(
				string.format(
					"RoGrid: %s.%s expects a finite integer number key as its first argument",
					stateLabel,
					methodName
				),
				3
			)
		end
		local norm = if key == 0 then 0 else key
		return formatIntegerWireKey(norm), norm
	else
		error("RoGrid: unsupported map keyKind: " .. tostring(keyKind), 3)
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

function RoGrid.publicMap<T>(keyKind: MapKeyKind, defaultRow: T): any
	validateMapConstructorArgs("publicMap", keyKind, defaultRow)

	local defaultTemplate: any = State.deepFreeze(State.deepClone(defaultRow))
	local rowsByWire: { [string]: any } = {}
	local extKeysByWire: { [string]: any } = {}
	local wireByExt: { [any]: string } = {}
	local cachedWireSnap: { [string]: any }? = nil
	local cachedAllSnap: { [any]: any }? = nil
	local lastSent: { [string]: any } = table.freeze({})
	local dirty = false
	local inUpdateByWire: { [string]: boolean } = {}
	local validator: Validator? = nil
	local stateLabel = "publicMap"

	local handle: any = {}
	handle.__rogrid_state = true
	handle.kind = "publicMap" :: "publicMap"
	handle.keyKind = keyKind

	local function buildWireSnapshot(): { [string]: any }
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

	local function invalidateCaches()
		cachedWireSnap = nil
		cachedAllSnap = nil
	end

	local function markMutated(prevWireSnap: { [string]: any }?)
		dirty = true
		anyGlobalDirty = true
		if activeInspector ~= nil then
			activeInspector.recordStateMutation(
				"global",
				stateLabel,
				nil,
				prevWireSnap,
				buildWireSnapshot()
			)
		end
	end

	local function ensurePlayerRow(player: any): (string?, any)
		local existingWk = wireByExt[player]
		if existingWk ~= nil then
			return existingWk, rowsByWire[existingWk]
		end
		if not isPlayerCurrentlyInGame(player) then
			return nil, nil
		end
		local wk = getPlayerWireKey(player)
		local prevOwner = extKeysByWire[wk]
		if prevOwner ~= nil and prevOwner ~= player then
			wireByExt[prevOwner] = nil
		end
		local prevSnap = if activeInspector ~= nil then buildWireSnapshot() else nil
		rowsByWire[wk] = defaultTemplate
		extKeysByWire[wk] = player
		wireByExt[player] = wk
		playerLifecycle[player] = "active"
		invalidateCaches()
		markMutated(prevSnap)
		return wk, defaultTemplate
	end

	function handle.get(key: any): any
		local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "get")
		if keyKind == "Player" then
			local existingWk = wireByExt[normKey]
			if existingWk ~= nil then
				return rowsByWire[existingWk]
			end
			local ensuredWk, ensuredRow = ensurePlayerRow(normKey)
			if ensuredWk == nil then
				error(
					string.format(
						"RoGrid: cannot read %s for player '%s' who has already left",
						stateLabel,
						tostring(normKey)
					),
					2
				)
			end
			return ensuredRow
		end
		return rowsByWire[wk]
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
			local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "add")
			if rowsByWire[wk] ~= nil then
				return
			end
			if inUpdateByWire[wk] then
				error("RoGrid: cannot call .add() inside .update() for the same key", 2)
			end
			local prevSnap = if activeInspector ~= nil then buildWireSnapshot() else nil
			rowsByWire[wk] = defaultTemplate
			extKeysByWire[wk] = normKey
			wireByExt[normKey] = wk
			invalidateCaches()
			markMutated(prevSnap)
		end

		function handle.remove(key: any)
			local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "remove")
			if rowsByWire[wk] == nil then
				return
			end
			if inUpdateByWire[wk] then
				error("RoGrid: cannot call .remove() inside .update() for the same key", 2)
			end
			local prevSnap = if activeInspector ~= nil then buildWireSnapshot() else nil
			rowsByWire[wk] = nil
			extKeysByWire[wk] = nil
			wireByExt[normKey] = nil
			invalidateCaches()
			markMutated(prevSnap)
		end
	end

	function handle.set(key: any, nextRow: T)
		local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "set")
		if keyKind == "Player" then
			if
				playerLifecycle[normKey] == "leaving"
				or (wireByExt[normKey] == nil and not isPlayerCurrentlyInGame(normKey))
			then
				logWarn(
					string.format(
						"[RoGrid] Ignoring %s.set() for player '%s' who has already left",
						stateLabel,
						tostring(normKey)
					)
				)
				return
			end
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
					string.format(
						"RoGrid: invalid value passed to %s.set(): %s",
						stateLabel,
						tostring(err)
					),
					2
				)
			end
		end
		local prevSnap = if activeInspector ~= nil then buildWireSnapshot() else nil
		rowsByWire[wk] = State.deepFreeze(State.deepClone(nextRow))
		extKeysByWire[wk] = normKey
		wireByExt[normKey] = wk
		if keyKind == "Player" then
			playerLifecycle[normKey] = "active"
		end
		invalidateCaches()
		markMutated(prevSnap)
	end

	function handle.update(key: any, mutator: (draft: T) -> ())
		local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "update")
		assert(type(mutator) == "function", "RoGrid: publicMap.update expects a function")
		if keyKind == "Player" then
			if
				playerLifecycle[normKey] == "leaving"
				or (wireByExt[normKey] == nil and not isPlayerCurrentlyInGame(normKey))
			then
				logWarn(
					string.format(
						"[RoGrid] Ignoring %s.update() for player '%s' who has already left",
						stateLabel,
						tostring(normKey)
					)
				)
				return
			end
			local ensuredWk = ensurePlayerRow(normKey)
			if ensuredWk == nil then
				logWarn(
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
			logWarn(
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
					string.format(
						"RoGrid: invalid row after %s.update(): %s",
						stateLabel,
						tostring(validErr)
					),
					2
				)
			end
		end

		local prevSnap = if activeInspector ~= nil then buildWireSnapshot() else nil
		rowsByWire[wk] = State.deepFreeze(draft)
		invalidateCaches()
		markMutated(prevSnap)
	end

	function handle._bind(key: string, validateValue: Validator?)
		stateLabel = key
		validator = validateValue
		if validator ~= nil then
			local ok, err = validator(defaultTemplate)
			if not ok then
				error(
					string.format(
						"RoGrid: default row for %s failed validation: %s",
						key,
						tostring(err)
					),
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
				return getPlayers():GetPlayers()
			end)
			if okP and type(list) == "table" then
				for _, p in ipairs(list) do
					if wireByExt[p] == nil and playerLifecycle[p] ~= "leaving" then
						local wk = getPlayerWireKey(p)
						rowsByWire[wk] = defaultTemplate
						extKeysByWire[wk] = p
						wireByExt[p] = wk
						playerLifecycle[p] = "active"
					end
				end
				invalidateCaches()
			end
		end
		lastSent = buildWireSnapshot()
		dirty = false
		globalStates[key] = handle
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
		local prevSnap = if activeInspector ~= nil then buildWireSnapshot() else nil
		rowsByWire[wk] = nil
		extKeysByWire[wk] = nil
		invalidateCaches()
		markMutated(prevSnap)
	end

	function handle._getSnapshot(): any
		return buildWireSnapshot()
	end

	function handle._peek(): any
		return buildWireSnapshot()
	end

	function handle._isDirty(): boolean
		return dirty
	end

	function handle._consumePatch(): State.StatePatch?
		dirty = false
		local cur = buildWireSnapshot()
		local patch = State.computePatch(lastSent, cur)
		lastSent = cur
		return patch
	end

	function handle._consumePair(): (any, any)
		dirty = false
		local cur = buildWireSnapshot()
		local prev = lastSent
		lastSent = cur
		return prev, cur
	end

	return table.freeze(handle)
end

function RoGrid.privateMap<T>(keyKind: MapKeyKind, defaultRow: T): any
	validateMapConstructorArgs("privateMap", keyKind, defaultRow)

	local defaultTemplate: any = State.deepFreeze(State.deepClone(defaultRow))
	local rowsByWire: { [string]: any } = {}
	local extKeysByWire: { [string]: any } = {}
	local wireByExt: { [any]: string } = {}
	local rowViewers: { [string]: { [any]: boolean } } = {}
	local lastSentByPlayer: { [any]: { [string]: any } } = {}
	local dirtyViewers: { [any]: boolean } = {}
	local cachedAllSnap: { [any]: any }? = nil
	local inUpdateByWire: { [string]: boolean } = {}
	local validator: Validator? = nil
	local stateLabel = "privateMap"

	local handle: any = {}
	handle.__rogrid_state = true
	handle.kind = "privateMap" :: "privateMap"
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

	local function markViewersDirty(wk: string)
		local viewers = rowViewers[wk]
		if viewers == nil then
			return
		end
		for viewer in pairs(viewers) do
			if playerLifecycle[viewer] ~= "leaving" then
				dirtyViewers[viewer] = true
				anyPlayerDirty = true
			end
		end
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

	local function ensurePlayerRow(player: any): (string?, any)
		local existingWk = wireByExt[player]
		if existingWk ~= nil then
			return existingWk, rowsByWire[existingWk]
		end
		if not isPlayerCurrentlyInGame(player) then
			return nil, nil
		end
		local wk = getPlayerWireKey(player)
		local prevOwner = extKeysByWire[wk]
		if prevOwner ~= nil and prevOwner ~= player then
			wireByExt[prevOwner] = nil
		end
		rowsByWire[wk] = defaultTemplate
		extKeysByWire[wk] = player
		wireByExt[player] = wk
		rowViewers[wk] = {}
		playerLifecycle[player] = "active"
		cachedAllSnap = nil
		if activeInspector ~= nil then
			activeInspector.markStateDirty()
		end
		return wk, defaultTemplate
	end

	function handle.get(key: any): any
		local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "get")
		if keyKind == "Player" then
			local existingWk = wireByExt[normKey]
			if existingWk ~= nil then
				return rowsByWire[existingWk]
			end
			local ensuredWk, ensuredRow = ensurePlayerRow(normKey)
			if ensuredWk == nil then
				error(
					string.format(
						"RoGrid: cannot read %s for player '%s' who has already left",
						stateLabel,
						tostring(normKey)
					),
					2
				)
			end
			return ensuredRow
		end
		return rowsByWire[wk]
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
			local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "add")
			if rowsByWire[wk] ~= nil then
				return
			end
			if inUpdateByWire[wk] then
				error("RoGrid: cannot call .add() inside .update() for the same key", 2)
			end
			rowsByWire[wk] = defaultTemplate
			extKeysByWire[wk] = normKey
			wireByExt[normKey] = wk
			rowViewers[wk] = {}
			cachedAllSnap = nil
			if activeInspector ~= nil then
				activeInspector.markStateDirty()
			end
		end

		function handle.remove(key: any)
			local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "remove")
			if rowsByWire[wk] == nil then
				return
			end
			if inUpdateByWire[wk] then
				error("RoGrid: cannot call .remove() inside .update() for the same key", 2)
			end
			local prevViewers = rowViewers[wk]
			local prevByViewer = capturePrevForViewers(prevViewers)
			markViewersDirty(wk)
			rowsByWire[wk] = nil
			extKeysByWire[wk] = nil
			wireByExt[normKey] = nil
			rowViewers[wk] = nil
			cachedAllSnap = nil
			recordInspectorForViewers(prevViewers, prevByViewer)
		end
	end

	function handle.set(key: any, nextRow: T)
		local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "set")
		if keyKind == "Player" then
			if
				playerLifecycle[normKey] == "leaving"
				or (wireByExt[normKey] == nil and not isPlayerCurrentlyInGame(normKey))
			then
				logWarn(
					string.format(
						"[RoGrid] Ignoring %s.set() for player '%s' who has already left",
						stateLabel,
						tostring(normKey)
					)
				)
				return
			end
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
					string.format(
						"RoGrid: invalid value passed to %s.set(): %s",
						stateLabel,
						tostring(err)
					),
					2
				)
			end
		end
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
	end

	function handle.update(key: any, mutator: (draft: T) -> ())
		local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "update")
		assert(type(mutator) == "function", "RoGrid: privateMap.update expects a function")
		if keyKind == "Player" then
			if
				playerLifecycle[normKey] == "leaving"
				or (wireByExt[normKey] == nil and not isPlayerCurrentlyInGame(normKey))
			then
				logWarn(
					string.format(
						"[RoGrid] Ignoring %s.update() for player '%s' who has already left",
						stateLabel,
						tostring(normKey)
					)
				)
				return
			end
			local ensuredWk = ensurePlayerRow(normKey)
			if ensuredWk == nil then
				logWarn(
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
			logWarn(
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
					string.format(
						"RoGrid: invalid row after %s.update(): %s",
						stateLabel,
						tostring(validErr)
					),
					2
				)
			end
		end

		local viewers = rowViewers[wk]
		local prevByViewer = capturePrevForViewers(viewers)
		rowsByWire[wk] = State.deepFreeze(draft)
		cachedAllSnap = nil
		markViewersDirty(wk)
		recordInspectorForViewers(viewers, prevByViewer)
	end

	function handle.setViewers(key: any, players: { any })
		local wk, normKey = encodeMapKey(keyKind, key, handle, stateLabel, "setViewers")
		assert(type(players) == "table", "RoGrid: privateMap.setViewers expects a table of Players")
		if keyKind == "Player" then
			if
				playerLifecycle[normKey] == "leaving"
				or (wireByExt[normKey] == nil and not isPlayerCurrentlyInGame(normKey))
			then
				logWarn(
					string.format(
						"[RoGrid] Ignoring %s.setViewers() for player '%s' who has already left",
						stateLabel,
						tostring(normKey)
					)
				)
				return
			end
			local ensuredWk = ensurePlayerRow(normKey)
			if ensuredWk == nil then
				return
			end
			wk = ensuredWk
		elseif rowsByWire[wk] == nil then
			logWarn(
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
			if p == nil or not checkInstanceClass(p, "Player") then
				error(
					string.format(
						"RoGrid: %s.setViewers() expects an array of Player instances",
						stateLabel
					),
					2
				)
			end
			if isPlayerCurrentlyInGame(p) then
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
				anyPlayerDirty = true
			end
		end
		recordInspectorForViewers(affected, prevByViewer)
	end

	function handle._bind(key: string, validateValue: Validator?)
		stateLabel = key
		validator = validateValue
		if validator ~= nil then
			local ok, err = validator(defaultTemplate)
			if not ok then
				error(
					string.format(
						"RoGrid: default row for %s failed validation: %s",
						key,
						tostring(err)
					),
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
				return getPlayers():GetPlayers()
			end)
			if okP and type(list) == "table" then
				for _, p in ipairs(list) do
					if wireByExt[p] == nil and playerLifecycle[p] ~= "leaving" then
						local wk = getPlayerWireKey(p)
						rowsByWire[wk] = defaultTemplate
						extKeysByWire[wk] = p
						wireByExt[p] = wk
						rowViewers[wk] = {}
						playerLifecycle[p] = "active"
					end
				end
				cachedAllSnap = nil
			end
		end
		playerStates[key] = handle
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
		for p in pairs(hydratedPlayers) do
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

	return table.freeze(handle)
end

local internal = {}

function internal.setEnv(env: RuntimeEnv)
	clearRuntimeState()
	injectedEnv = env
	Validators._setTypeof(env.typeof)
	Codec._setEnv(env.typeof, env.constructors, env.Enum)
end

function internal.resetEnv()
	clearRuntimeState()
	injectedEnv = nil
	Validators._setTypeof(nil)
	Codec._setEnv(nil, nil, nil)
end

function internal.attachInspector(inspectorModule: any, meta: { [string]: any }?): any
	if not isStudioEnv() then
		return nil
	end
	if type(inspectorModule) ~= "table" or type(inspectorModule.create) ~= "function" then
		return nil
	end
	if activeInspector ~= nil then
		pcall(function()
			activeInspector.detach()
		end)
		activeInspector = nil
	end

	local function peekStates(): ({ [string]: any }, { [string]: { { player: any, value: any } } })
		local gOut: { [string]: any } = {}
		for key, gs in pairs(globalStates) do
			gOut[key] = gs._peek()
		end
		local pOut: { [string]: { { player: any, value: any } } } = {}
		for key, ps in pairs(playerStates) do
			pOut[key] = ps._peekAll()
		end
		return gOut, pOut
	end

	local function getHydratedPlayersList(): { { name: string, userId: number, hydratedAt: number } }
		local out: { { name: string, userId: number, hydratedAt: number } } = {}
		for player in pairs(hydratedPlayers) do
			local name = "Player"
			local userId = 0
			local okN, n = pcall(function()
				return player.Name
			end)
			if okN and type(n) == "string" then
				name = n
			end
			local okId, id = pcall(function()
				return player.UserId
			end)
			if okId and type(id) == "number" then
				userId = id
			end
			table.insert(out, {
				name = name,
				userId = userId,
				hydratedAt = hydratedAtByPlayer[player] or 0,
			})
		end
		return out
	end

	local created = inspectorModule.create(meta, {
		clock = getClock,
		typeof = getTypeof,
		ServerStorage = getServerStorage(),
		InstanceNew = createInstance,
		isStudio = isStudioEnv,
		peekStates = peekStates,
		getHydratedPlayers = getHydratedPlayersList,
		getMutationSourceSite = getMutationSourceSite,
		globalStates = globalStates,
		playerStates = playerStates,
		getPlayers = getPlayers,
		getTask = getTask,
		flushStates = internal.flushStates,
	})
	activeInspector = created
	if created ~= nil and created.attachNetRoot ~= nil then
		local rs = getReplicatedStorage()
		local existingRoot = if rs ~= nil then rs:FindFirstChild(ROOT_FOLDER_NAME) else nil
		if existingRoot ~= nil then
			created.attachNetRoot(existingRoot)
		end
	end
	return created
end

function internal.getInspector(): any
	return activeInspector
end

function internal.initServer(
	schema: RuntimeSchema,
	serverTags: { [string]: string }?,
	serverChecks: { [string]: ServerModuleCheckMeta }?
)
	assert(type(schema) == "table", "RoGrid.initServer expects a schema table")
	assert(type(schema.revision) == "string", "RoGrid schema must include a string revision")

	clearRuntimeState()
	serverInitPendingReady = true
	activeTagClasses = serverTags or schema.serverTags
	activeServerChecks = serverChecks
	serverBinaryStateMode, serverBinaryStatesById, serverBinaryGlobalCount, serverBinaryHasRefs =
		buildBinaryStateTable(schema)
	serverReliableBatchMode = schema.reliableBatch == true
	serverMaxPacketBytes = schema.maxPacketBytes or Codec.MAX_RELIABLE_BYTES
	serverMaxBatchMessages = schema.maxBatchMessages or Codec.MAX_BATCH_MESSAGES

	local replicatedStorage = getReplicatedStorage()
	local existing = replicatedStorage:FindFirstChild(ROOT_FOLDER_NAME)
	if existing ~= nil then
		existing:Destroy()
	end

	local root = createInstance("Folder")
	root.Name = ROOT_FOLDER_NAME
	root:SetAttribute("Revision", schema.revision)
	root:SetAttribute("Ready", false)

	local serverFolder = createInstance("Folder")
	serverFolder.Name = SERVER_FOLDER_NAME
	serverFolder.Parent = root

	local clientFolder = createInstance("Folder")
	clientFolder.Name = CLIENT_FOLDER_NAME
	clientFolder.Parent = root

	if activeInspector ~= nil and activeInspector.attachNetRoot ~= nil then
		activeInspector.attachNetRoot(root)
	end

	if schema.server ~= nil then
		for modulePath, endpoints in pairs(schema.server) do
			for endpointName, epSchema in pairs(endpoints) do
				local skipDedicated = serverReliableBatchMode
					and epSchema.batchId ~= nil
					and (epSchema.wire == "buffer" or epSchema.kind == "request")
				if not skipDedicated then
					local className = if epSchema.kind == "unreliable"
						then "UnreliableRemoteEvent"
						else "RemoteEvent"
					local remote = createInstance(className)
					remote.Name = makeRemoteName(modulePath, endpointName)
					remote.Parent = serverFolder
				end
			end
		end
	end

	if schema.client ~= nil then
		for modulePath, endpoints in pairs(schema.client) do
			for endpointName, epSchema in pairs(endpoints) do
				local skipDedicated = serverReliableBatchMode
					and epSchema.batchId ~= nil
					and epSchema.wire == "buffer"
				if not skipDedicated then
					local className = if epSchema.kind == "unreliable"
						then "UnreliableRemoteEvent"
						else "RemoteEvent"
					local remote = createInstance(className)
					remote.Name = makeRemoteName(modulePath, endpointName)
					-- Sink client->server sends on client-bound remotes so exploiters cannot queue payloads
					remote.OnServerEvent:Connect(function() end)
					remote.Parent = clientFolder
				end
			end
		end
	end

	local stateRemote = createInstance("RemoteEvent")
	stateRemote.Name = STATE_REMOTE_NAME
	stateRemote.Parent = root
	serverStateRemote = stateRemote

	if serverReliableBatchMode then
		local reliableRemote = createInstance("RemoteEvent")
		reliableRemote.Name = RELIABLE_REMOTE_NAME
		reliableRemote.Parent = root
		serverReliableRemote = reliableRemote

		local function handleBatchedEventDecoded(
			entry: any,
			player: any,
			prevOff: number,
			okDec: boolean,
			decErr: any,
			newOff: number,
			newRi: number,
			newBudget: number,
			...: any
		): (boolean, number, number, number)
			if not okDec then
				logWarnForPlayer(
					player,
					string.format(
						"[RoGrid] Dropped invalid event '%s' from %s: %s",
						entry.remoteName,
						tostring(player),
						tostring(decErr)
					)
				)
				return false, prevOff, newRi, newBudget
			end
			if activeInspector == nil and entry.fastHandler ~= nil then
				local okCall, errCall = pcall(entry.fastHandler, player, ...)
				if not okCall then
					logWarn(
						string.format(
							"[RoGrid] Error in event handler '%s': %s",
							entry.remoteName,
							sanitizeControlText(safeToString(errCall))
						)
					)
				end
				return true, newOff, newRi, newBudget
			end
			entry.dispatch(player, newOff - prevOff, ...)
			return true, newOff, newRi, newBudget
		end

		local function handleBatchedRequestDecoded(
			entry: any,
			player: any,
			reqId: number,
			prevOff: number,
			isLastInRun: boolean,
			totalLen: number,
			okDec: boolean,
			decErr: any,
			newOff: number,
			newRi: number,
			newBudget: number,
			...: any
		): (boolean, number, number, number)
			if not okDec then
				entry.rejectInvalid(player, reqId, decErr)
				return false, prevOff, newRi, newBudget
			end
			entry.dispatch(player, reqId, newOff - prevOff, isLastInRun and newOff == totalLen, ...)
			return true, newOff, newRi, newBudget
		end

		serverReliableConnection = reliableRemote.OnServerEvent:Connect(function(player: any, rawBuf: any, ...: any)
			if type(rawBuf) ~= "buffer" then
				logWarnForPlayer(player, "[RoGrid] Dropped non-buffer payload on __RoGridReliable from " .. tostring(player))
				return
			end
			local len = buffer.len(rawBuf)
			if len < 1 or len > serverMaxPacketBytes then
				logWarnForPlayer(
					player,
					"[RoGrid] Dropped out-of-range reliable batch payload from " .. tostring(player)
				)
				return
			end
			local rc = select("#", ...)
			if rc > Codec.MAX_REFS then
				logWarnForPlayer(player, "[RoGrid] Dropped reliable batch with too many refs from " .. tostring(player))
				return
			end
			local refs: { any }? = if rc > 0 then table.pack(...) else nil
			local off = 0
			local ri = 0
			local budget = BATCH_ZERO_SIZE_BUDGET
			local msgCount = 0
			local maxMsgs = serverMaxBatchMessages

			while off < len do
				local tag = buffer.readu8(rawBuf, off)
				off += 1
				if tag == BATCH_TAG_STATE or tag == 128 then
					logWarnForPlayer(player, "[RoGrid] Dropped reserved reliable batch tag from " .. tostring(player))
					return
				end
				local epId: number
				local runCount: number
				if tag <= 126 then
					epId = tag
					runCount = 1
				elseif tag == BATCH_TAG_EXT_SINGLE then
					local okId: boolean
					okId, epId, off = Codec.readLenAt(rawBuf, off, len)
					if not okId or epId < 1 then
						logWarnForPlayer(player, "[RoGrid] Dropped malformed extended batch id from " .. tostring(player))
						return
					end
					runCount = 1
				elseif tag >= 129 and tag <= 254 then
					if off >= len then
						logWarnForPlayer(player, "[RoGrid] Dropped truncated RLE reliable batch from " .. tostring(player))
						return
					end
					epId = tag - 128
					runCount = buffer.readu8(rawBuf, off)
					off += 1
					if runCount < 2 then
						logWarnForPlayer(player, "[RoGrid] Dropped invalid RLE count from " .. tostring(player))
						return
					end
				elseif tag == BATCH_TAG_EXT_RLE then
					local okId: boolean
					okId, epId, off = Codec.readLenAt(rawBuf, off, len)
					if not okId or epId < 1 or off >= len then
						logWarnForPlayer(player, "[RoGrid] Dropped malformed extended RLE batch from " .. tostring(player))
						return
					end
					runCount = buffer.readu8(rawBuf, off)
					off += 1
					if runCount < 2 then
						logWarnForPlayer(player, "[RoGrid] Dropped invalid extended RLE count from " .. tostring(player))
						return
					end
				else
					logWarnForPlayer(player, "[RoGrid] Dropped unknown reliable batch tag from " .. tostring(player))
					return
				end

				msgCount += runCount
				if msgCount > maxMsgs then
					logWarnForPlayer(
						player,
						string.format(
							"[RoGrid] Dropped oversized reliable batch (%d > %d messages) from %s",
							msgCount,
							maxMsgs,
							tostring(player)
						)
					)
					return
				end

				local entry = serverBatchById[epId]
				if entry == nil then
					logWarnForPlayer(
						player,
						"[RoGrid] Dropped unknown reliable batch endpoint id " .. tostring(epId) .. " from " .. tostring(player)
					)
					return
				end

				local readArgs = entry.readArgs
				if entry.kind == "request" then
					for msgIdx = 1, runCount do
						local msgStart = off
						local okReq, reqId, afterReqOff = Codec.readU32CompactAt(rawBuf, off, len)
						if not okReq or reqId < 1 then
							logWarnForPlayer(
								player,
								"[RoGrid] Dropped malformed batched request header from " .. tostring(player)
							)
							return
						end
						local okStep: boolean
						okStep, off, ri, budget = handleBatchedRequestDecoded(
							entry,
							player,
							reqId,
							msgStart,
							msgIdx == runCount,
							len,
							readArgs(rawBuf, afterReqOff, len, refs, ri, rc, budget)
						)
						if not okStep then
							return
						end
					end
				else
					for _ = 1, runCount do
						local okStep: boolean
						okStep, off, ri, budget = handleBatchedEventDecoded(
							entry,
							player,
							off,
							readArgs(rawBuf, off, len, refs, ri, rc, budget)
						)
						if not okStep then
							return
						end
					end
				end
			end

			if refs ~= nil and ri < rc then
				for j = ri + 1, rc do
					if refs[j] ~= nil then
						logWarnForPlayer(player, "[RoGrid] Ignored extra trailing Instance ref in reliable batch from " .. tostring(player))
						break
					end
				end
			end
		end)
	end

	root.Parent = replicatedStorage

	-- Handle pull-handshake snapshot requests with per-player rate limiting
	stateServerConnection = stateRemote.OnServerEvent:Connect(function(player: any, msgType: any)
		if msgType ~= "hello" then
			return
		end
		if not isPlayerCurrentlyInGame(player) then
			return
		end

		local now = getClock()
		local rl = helloRateState[player]
		if rl == nil or (now - rl.windowStart) >= HELLO_RATE_WINDOW then
			helloRateState[player] = { count = 1, windowStart = now }
		else
			if rl.count >= HELLO_RATE_MAX then
				logWarnForPlayer(
					player,
					string.format(
						"[RoGrid] Rate-limited repeated state snapshot handshake from %s",
						tostring(player)
					)
				)
				return
			end
			rl.count += 1
		end

		-- Flush any pending global deltas & reliable batches to existing players before adding this joiner,
		-- so the joiner receives a clean snapshot without a duplicate delta on the next flush.
		local snapOk, snapErr = pcall(function()
			flushServerAll()
			if serverBinaryStateMode then
				local scratchBuf = Codec.acquireScratch()
				local refs: { any }? = if serverBinaryHasRefs then {} else nil
				local rc = 0
				local singleBuf: buffer? = nil
				local chunks: { buffer }? = nil
				local encOk, encErr = pcall(function()
					local buf = scratchBuf
					buf = Codec.ensure(buf, 0, 1, STATE_MAX_BUFFER_BYTES)
					buffer.writeu8(buf, 0, STATE_OP_SNAPSHOT)
					local off = 1
					local totalStates = #serverBinaryStatesById
					for id = 1, totalStates do
						local st = serverBinaryStatesById[id]
						if st ~= nil and st.key ~= nil and st.writeValue ~= nil then
							if id <= serverBinaryGlobalCount then
								local gs = globalStates[st.key]
								local val = if gs ~= nil then gs._getSnapshot() else nil
								buf, off, rc =
									(st.writeValue :: any)(buf, off, refs, rc, val, STATE_MAX_BUFFER_BYTES)
							elseif st.managed then
								local ps = playerStates[st.key]
								local hasVal, val = false, nil
								if ps ~= nil and ps._getManagedSnapshotForPlayer ~= nil then
									hasVal, val = ps._getManagedSnapshotForPlayer(player)
								end
								buf = Codec.ensure(buf, off, 1, STATE_MAX_BUFFER_BYTES)
								if hasVal then
									buffer.writeu8(buf, off, 1)
									off += 1
									buf, off, rc = (st.writeValue :: any)(
										buf,
										off,
										refs,
										rc,
										val,
										STATE_MAX_BUFFER_BYTES
									)
								else
									buffer.writeu8(buf, off, 0)
									off += 1
								end
							else
								local ps = playerStates[st.key]
								local val = if ps ~= nil then ps._getSnapshotForPlayer(player) else nil
								buf, off, rc =
									(st.writeValue :: any)(buf, off, refs, rc, val, STATE_MAX_BUFFER_BYTES)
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
				hydratedAtByPlayer[player] = getClock()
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
			hydratedAtByPlayer[player] = getClock()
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
		end)
		if not snapOk then
			logWarn("[RoGrid] Failed to build state snapshot for " .. tostring(player) .. ": " .. tostring(snapErr))
		end
	end)

	-- Batch & replicate state deltas and reliable frames on Heartbeat
	local hb = getHeartbeat()
	if hb ~= nil then
		cachedHasHeartbeat = true
		heartbeatConnection = hb:Connect(onServerHeartbeat)
	end

	local players = getPlayers()
	if players.PlayerAdded ~= nil then
		playerAddedConnection = players.PlayerAdded:Connect(function(player: any)
			if playerLifecycle[player] == nil then
				playerLifecycle[player] = "active"
			end
			for _, gs in pairs(globalStates) do
				if gs._onPlayerAdded ~= nil then
					gs._onPlayerAdded(player)
				end
			end
			for _, ps in pairs(playerStates) do
				if ps._onPlayerAdded ~= nil then
					ps._onPlayerAdded(player)
				end
			end
			if not serverInitPendingReady then
				dispatchAllPlayerHandlers(player)
			end
		end)
	end
	playerRemovingConnection = players.PlayerRemoving:Connect(function(player: any)
		departedPlayers[player] = true
		hydratedPlayers[player] = nil
		hydratedAtByPlayer[player] = nil
		serverPlayerBatches[player] = nil
		serverDirtyPlayerSet[player] = nil
		if activeInspector ~= nil then
			pcall(activeInspector.markStateDirty)
		end
		helloRateState[player] = nil
		warnRateState[player] = nil
		-- Mark leaving immediately so late async writes to ephemeral state warn & no-op, while keeping
		-- `.get(player)` readable and managed `savedState` writable during `RoGrid.onLeave` before deferred detach/drop.
		playerLifecycle[player] = "leaving"
		local t = getTask()
		local deferFn = t.defer or t.spawn
		deferFn(function()
			pcall(RoGrid.detach, player)
			for _, gs in pairs(globalStates) do
				if gs._dropPlayer ~= nil then
					gs._dropPlayer(player)
				end
			end
			for _, ps in pairs(playerStates) do
				ps._dropPlayer(player)
			end
			if playerLifecycle[player] == "leaving" then
				playerLifecycle[player] = nil
			end
			if activeInspector ~= nil then
				pcall(activeInspector.markStateDirty)
			end
		end)
		flushPlayerCleanups(player)
	end)

	local function onBindToClose()
		local seenPlayers: { [any]: boolean } = {}
		local playersToDetach: { any } = {}
		local okList, list = pcall(function()
			return getPlayers():GetPlayers()
		end)
		if okList and type(list) == "table" then
			for _, p in ipairs(list) do
				if not seenPlayers[p] then
					seenPlayers[p] = true
					table.insert(playersToDetach, p)
				end
			end
		end
		for _, ps in pairs(playerStates) do
			if ps._collectTrackedPlayers ~= nil then
				ps._collectTrackedPlayers(seenPlayers, playersToDetach)
			end
		end
		for _, p in ipairs(playersToDetach) do
			-- H1: Run `RoGrid.onLeave` callbacks BEFORE detaching managed stores so final
			-- `savedState.set/update` writes inside `onLeave` commit cleanly on shutdown too.
			pcall(flushPlayerCleanups, p)
			departedPlayers[p] = true
			pcall(RoGrid.detach, p)
		end
		local tSvc = getTask()
		local waitFn = tSvc.wait
		if waitFn ~= nil then
			local deadline = getClock() + 25
			while inFlightReleases > 0 and getClock() < deadline do
				waitFn(0.05)
			end
		end
	end
	activeBindToCloseHandler = onBindToClose
	if injectedEnv ~= nil and injectedEnv.bindToClose ~= nil then
		injectedEnv.bindToClose(onBindToClose)
	elseif not gameBindToCloseRegistered and game ~= nil and type((game :: any).BindToClose) == "function" then
		gameBindToCloseRegistered = true
		pcall(function()
			(game :: any):BindToClose(function()
				if activeBindToCloseHandler ~= nil then
					activeBindToCloseHandler()
				end
			end)
		end)
	end
end

function internal.flushStates()
	flushStates()
end

function internal.flush()
	RoGrid.flush()
end

function internal.registerServerModule(
	modulePath: string,
	moduleTable: { [string]: any },
	schema: RuntimeSchema
)
	local moduleEndpoints = if schema.server ~= nil then schema.server[modulePath] else nil
	local moduleGlobalStates = if schema.state ~= nil then schema.state[modulePath] else nil
	local modulePlayerStates = if schema.playerState ~= nil
		then schema.playerState[modulePath]
		else nil
	local moduleSavedStates = if schema.savedState ~= nil
		then schema.savedState[modulePath]
		else nil
	local moduleMirrorStates = if schema.mirrorState ~= nil
		then schema.mirrorState[modulePath]
		else nil
	local modulePublicMaps = if schema.publicMap ~= nil then schema.publicMap[modulePath] else nil
	local modulePrivateMaps = if schema.privateMap ~= nil then schema.privateMap[modulePath] else nil

	if
		moduleEndpoints == nil
		and moduleGlobalStates == nil
		and modulePlayerStates == nil
		and moduleSavedStates == nil
		and moduleMirrorStates == nil
		and modulePublicMaps == nil
		and modulePrivateMaps == nil
	then
		logWarn(
			string.format("[RoGrid] No server endpoints or state in schema for module '%s'", modulePath)
		)
		return
	end

	-- Bind replicated global states for this module
	if moduleGlobalStates ~= nil then
		for stateName, stSchema in pairs(moduleGlobalStates) do
			local handle = moduleTable[stateName]
			assert(
				type(handle) == "table"
					and handle.__rogrid_state == true
					and handle.kind == "state",
				string.format(
					"RoGrid server state '%s::%s' is missing or not a valid RoGrid.state handle",
					modulePath,
					stateName
				)
			)
			handle._bind(makeRemoteName(modulePath, stateName), stSchema.validateValue)
		end
	end

	-- Bind replicated per-player states for this module
	if modulePlayerStates ~= nil then
		for stateName, stSchema in pairs(modulePlayerStates) do
			local handle = moduleTable[stateName]
			assert(
				type(handle) == "table"
					and handle.__rogrid_state == true
					and handle.kind == "playerState",
				string.format(
					"RoGrid server playerState '%s::%s' is missing or not a valid RoGrid.playerState handle",
					modulePath,
					stateName
				)
			)
			handle._bind(makeRemoteName(modulePath, stateName), stSchema.validateValue)
		end
	end

	-- Bind replicated DataStore-backed saved per-player states for this module
	if moduleSavedStates ~= nil then
		for stateName, stSchema in pairs(moduleSavedStates) do
			local handle = moduleTable[stateName]
			assert(
				type(handle) == "table"
					and handle.__rogrid_state == true
					and handle.kind == "savedState",
				string.format(
					"RoGrid server savedState '%s::%s' is missing or not a valid RoGrid.savedState handle",
					modulePath,
					stateName
				)
			)
			handle._bind(
				makeRemoteName(modulePath, stateName),
				stSchema.validateValue,
				stSchema.reconcileShape
			)
		end
	end

	-- Bind replicated DataStore-mirrored per-player states for this module
	if moduleMirrorStates ~= nil then
		for stateName, stSchema in pairs(moduleMirrorStates) do
			local handle = moduleTable[stateName]
			assert(
				type(handle) == "table"
					and handle.__rogrid_state == true
					and handle.kind == "mirrorState",
				string.format(
					"RoGrid server mirrorState '%s::%s' is missing or not a valid RoGrid.mirrorState handle",
					modulePath,
					stateName
				)
			)
			handle._bind(makeRemoteName(modulePath, stateName), stSchema.validateValue)
		end
	end

	-- Bind replicated public maps for this module
	if modulePublicMaps ~= nil then
		for stateName, stSchema in pairs(modulePublicMaps) do
			local handle = moduleTable[stateName]
			assert(
				type(handle) == "table"
					and handle.__rogrid_state == true
					and handle.kind == "publicMap",
				string.format(
					"RoGrid server publicMap '%s::%s' is missing or not a valid RoGrid.publicMap handle",
					modulePath,
					stateName
				)
			)
			assert(
				stSchema.keyKind == nil or handle.keyKind == stSchema.keyKind,
				string.format(
					"RoGrid server publicMap '%s::%s' keyKind mismatch: schema expects '%s', got '%s'",
					modulePath,
					stateName,
					tostring(stSchema.keyKind),
					tostring(handle.keyKind)
				)
			)
			handle._bind(makeRemoteName(modulePath, stateName), stSchema.validateValue)
		end
	end

	-- Bind replicated private maps for this module
	if modulePrivateMaps ~= nil then
		for stateName, stSchema in pairs(modulePrivateMaps) do
			local handle = moduleTable[stateName]
			assert(
				type(handle) == "table"
					and handle.__rogrid_state == true
					and handle.kind == "privateMap",
				string.format(
					"RoGrid server privateMap '%s::%s' is missing or not a valid RoGrid.privateMap handle",
					modulePath,
					stateName
				)
			)
			assert(
				stSchema.keyKind == nil or handle.keyKind == stSchema.keyKind,
				string.format(
					"RoGrid server privateMap '%s::%s' keyKind mismatch: schema expects '%s', got '%s'",
					modulePath,
					stateName,
					tostring(stSchema.keyKind),
					tostring(handle.keyKind)
				)
			)
			handle._bind(makeRemoteName(modulePath, stateName), stSchema.validateValue)
		end
	end

	if moduleEndpoints == nil then
		return
	end

	local replicatedStorage = getReplicatedStorage()
	local root = replicatedStorage:FindFirstChild(ROOT_FOLDER_NAME)
	assert(root ~= nil, "RoGrid server not initialized; call initServer first")
	local serverFolder = root:FindFirstChild(SERVER_FOLDER_NAME)
	assert(serverFolder ~= nil, "RoGrid server folder missing")

	local t = getTask()
	local moduleCheckMeta = if activeServerChecks ~= nil then activeServerChecks[modulePath] else nil

	local SYNC_CHECK_DONE = table.freeze({})
	local pooledCheckWorker: { co: thread, failedIndex: number }? = nil

	local function createSyncCheckWorker(): { co: thread, failedIndex: number }
		local worker: { co: thread, failedIndex: number }
		local function runOnePass(
			checks: { Check },
			endpointInfo: Endpoint,
			player: any,
			trace: any?,
			checkLabels: { string }?,
			...: any
		): (any, boolean, number, "reject" | "error" | "non-bool", string, string?)
			local failedIndex = 0
			for i = 1, #checks do
				failedIndex = i
				worker.failedIndex = i
				local stepStart = if trace ~= nil then getClock() else 0
				local ok, allowed, reason = pcall(checks[i], player, endpointInfo, ...)
				if not ok then
					local detail = sanitizeControlText(safeToString(allowed))
					if trace ~= nil and activeInspector ~= nil then
						local stepMs = math.max(0, (getClock() - stepStart) * 1000)
						local label = if checkLabels ~= nil and checkLabels[i] ~= nil
							then checkLabels[i]
							else string.format("#%d", i)
						activeInspector.recordCheckStep(trace, i, label, "error", stepMs, detail)
					end
					return SYNC_CHECK_DONE, false, failedIndex, "error", detail, nil
				end
				if type(allowed) ~= "boolean" then
					local gotType = typeof(allowed)
					if trace ~= nil and activeInspector ~= nil then
						local stepMs = math.max(0, (getClock() - stepStart) * 1000)
						local label = if checkLabels ~= nil and checkLabels[i] ~= nil
							then checkLabels[i]
							else string.format("#%d", i)
						activeInspector.recordCheckStep(trace, i, label, "non-bool", stepMs, gotType)
					end
					return SYNC_CHECK_DONE, false, failedIndex, "non-bool", gotType, nil
				end
				if not allowed then
					local rsn = if type(reason) == "string" then reason else nil
					if trace ~= nil and activeInspector ~= nil then
						local stepMs = math.max(0, (getClock() - stepStart) * 1000)
						local label = if checkLabels ~= nil and checkLabels[i] ~= nil
							then checkLabels[i]
							else string.format("#%d", i)
						activeInspector.recordCheckStep(trace, i, label, "reject", stepMs, rsn)
					end
					return SYNC_CHECK_DONE, false, failedIndex, "reject", "", rsn
				end
				if trace ~= nil and activeInspector ~= nil then
					local stepMs = math.max(0, (getClock() - stepStart) * 1000)
					local label = if checkLabels ~= nil and checkLabels[i] ~= nil
						then checkLabels[i]
						else string.format("#%d", i)
					activeInspector.recordCheckStep(trace, i, label, "pass", stepMs, nil)
				end
			end
			return SYNC_CHECK_DONE, true, 0, "reject", "", nil
		end

		local co = coroutine.create(function(...: any)
			local tok, passed, fIdx, fKind, fDetail, fReason = runOnePass(...)
			while true do
				tok, passed, fIdx, fKind, fDetail, fReason =
					runOnePass(coroutine.yield(tok, passed, fIdx, fKind, fDetail, fReason))
			end
		end)
		worker = { co = co, failedIndex = 0 }
		return worker
	end

	local function runChecksSync(
		checks: { Check },
		remoteName: string,
		endpointInfo: Endpoint,
		player: any,
		trace: any?,
		checkLabels: { string }?,
		...: any
	): (boolean, string?, string?)
		local worker = pooledCheckWorker
		if worker ~= nil then
			pooledCheckWorker = nil
		else
			worker = createSyncCheckWorker()
		end
		worker.failedIndex = 0

		local resumeOk, tok, result, failedIndex, failedKind, failedDetail, failedReason =
			coroutine.resume(worker.co, checks, endpointInfo, player, trace, checkLabels, ...)

		if not resumeOk then
			local detail = sanitizeControlText(safeToString(tok))
			logWarnForPlayer(
				player,
				string.format(
					"[RoGrid] Error in check #%d on unreliable endpoint '%s': %s",
					worker.failedIndex,
					remoteName,
					detail
				)
			)
			return false, "error", detail
		end

		if tok ~= SYNC_CHECK_DONE then
			local fIdx = worker.failedIndex
			local cancelFn = (t :: any).cancel
			if type(cancelFn) == "function" then
				pcall(cancelFn, worker.co)
			end
			if trace ~= nil and activeInspector ~= nil then
				local label = if checkLabels ~= nil and checkLabels[fIdx] ~= nil
					then checkLabels[fIdx]
					else string.format("#%d", fIdx)
				activeInspector.recordCheckStep(trace, fIdx, label, "yield", 0, "check yielded")
			end
			logWarnForPlayer(
				player,
				string.format(
					"[RoGrid] Check #%d on unreliable endpoint '%s' must not yield; cache async checks in memory or use RoGrid.event",
					fIdx,
					remoteName
				)
			)
			return false, "error", "check yielded"
		end

		-- Return healthy worker to pool for zero-alloc reuse
		pooledCheckWorker = worker

		if result == true then
			return true, "ok", nil
		end
		if failedKind == "error" then
			logWarnForPlayer(
				player,
				string.format(
					"[RoGrid] Error in check #%d on unreliable endpoint '%s': %s",
					failedIndex,
					remoteName,
					failedDetail
				)
			)
			return false, "error", failedDetail
		elseif failedKind == "non-bool" then
			logWarnForPlayer(
				player,
				string.format(
					"[RoGrid] Check #%d on unreliable endpoint '%s' must return a boolean (got %s)",
					failedIndex,
					remoteName,
					failedDetail
				)
			)
			return false, "error", "check returned non-boolean (" .. failedDetail .. ")"
		end
		return false, "rejected", failedReason
	end

	local function runChecksAsync(
		checks: { Check },
		kind: string,
		remoteName: string,
		endpointInfo: Endpoint,
		player: any,
		trace: any?,
		checkLabels: { string }?,
		...: any
	): ("pass" | "reject" | "error" | "left", string?)
		for i = 1, #checks do
			if not isPlayerCurrentlyInGame(player) then
				return "left", nil
			end
			local stepStart = if trace ~= nil then getClock() else 0
			local ok, allowed, reason = pcall(checks[i], player, endpointInfo, ...)
			if not isPlayerCurrentlyInGame(player) then
				if trace ~= nil and activeInspector ~= nil then
					local stepMs = math.max(0, (getClock() - stepStart) * 1000)
					local label = if checkLabels ~= nil and checkLabels[i] ~= nil
						then checkLabels[i]
						else string.format("#%d", i)
					activeInspector.recordCheckStep(trace, i, label, "left", stepMs, nil)
				end
				return "left", nil
			end
			if not ok then
				local detail = sanitizeControlText(safeToString(allowed))
				if trace ~= nil and activeInspector ~= nil then
					local stepMs = math.max(0, (getClock() - stepStart) * 1000)
					local label = if checkLabels ~= nil and checkLabels[i] ~= nil
						then checkLabels[i]
						else string.format("#%d", i)
					activeInspector.recordCheckStep(trace, i, label, "error", stepMs, detail)
				end
				logWarnForPlayer(
					player,
					string.format(
						"[RoGrid] Error in check #%d on %s '%s': %s",
						i,
						kind,
						remoteName,
						detail
					)
				)
				return "error", detail
			end
			if type(allowed) ~= "boolean" then
				local gotType = typeof(allowed)
				if trace ~= nil and activeInspector ~= nil then
					local stepMs = math.max(0, (getClock() - stepStart) * 1000)
					local label = if checkLabels ~= nil and checkLabels[i] ~= nil
						then checkLabels[i]
						else string.format("#%d", i)
					activeInspector.recordCheckStep(trace, i, label, "non-bool", stepMs, gotType)
				end
				logWarnForPlayer(
					player,
					string.format(
						"[RoGrid] Check #%d on %s '%s' must return a boolean (got %s)",
						i,
						kind,
						remoteName,
						gotType
					)
				)
				return "error", "check returned non-boolean (" .. gotType .. ")"
			end
			if not allowed then
				local rejectReason = if type(reason) == "string" then reason else nil
				if trace ~= nil and activeInspector ~= nil then
					local stepMs = math.max(0, (getClock() - stepStart) * 1000)
					local label = if checkLabels ~= nil and checkLabels[i] ~= nil
						then checkLabels[i]
						else string.format("#%d", i)
					activeInspector.recordCheckStep(trace, i, label, "reject", stepMs, rejectReason)
				end
				return "reject", rejectReason
			end
			if trace ~= nil and activeInspector ~= nil then
				local stepMs = math.max(0, (getClock() - stepStart) * 1000)
				local label = if checkLabels ~= nil and checkLabels[i] ~= nil
					then checkLabels[i]
					else string.format("#%d", i)
				activeInspector.recordCheckStep(trace, i, label, "pass", stepMs, nil)
			end
		end
		if not isPlayerCurrentlyInGame(player) then
			return "left", nil
		end
		return "pass", nil
	end

	for endpointName, epSchema in pairs(moduleEndpoints) do
		local marker = moduleTable[endpointName]
		assert(
			type(marker) == "table"
				and marker.__rogrid_endpoint == true
				and type(marker.handler) == "function",
			string.format(
				"RoGrid server endpoint '%s::%s' is missing or not a valid RoGrid endpoint marker",
				modulePath,
				endpointName
			)
		)
		assert(
			marker.kind == epSchema.kind,
			string.format(
				"RoGrid server endpoint '%s::%s' kind mismatch: schema expects '%s', got '%s'",
				modulePath,
				endpointName,
				tostring(epSchema.kind),
				tostring(marker.kind)
			)
		)

		local remoteName = makeRemoteName(modulePath, endpointName)
		local epBatchId = if serverReliableBatchMode then epSchema.batchId else nil
		local epReplyBatchId = if serverReliableBatchMode then epSchema.replyBatchId else nil
		local skipDedicatedRemote = epBatchId ~= nil
			and (epSchema.wire == "buffer" or epSchema.kind == "request")
		local remote = if not skipDedicatedRemote then serverFolder:FindFirstChild(remoteName) else nil
		if not skipDedicatedRemote then
			assert(remote ~= nil, "RoGrid server remote not found: " .. remoteName)
		end

		local moduleChecks: { Check }? = if marker.source ~= nil
			then moduleChecksBySource[marker.source]
			else nil
		local endpointChecks: { Check }? = marker.checks

		-- Fail closed at server boot if an inline check expression evaluated to nil
		if moduleCheckMeta ~= nil then
			if moduleCheckMeta.hasModuleChecks == true then
				assert(
					moduleChecks ~= nil and #moduleChecks >= 1,
					string.format(
						"RoGrid server module '%s' declared RoGrid.checks(...) but no checks were registered for endpoint '%s'",
						modulePath,
						endpointName
					)
				)
				if moduleCheckMeta.moduleCheckCount ~= nil then
					assert(
						#moduleChecks == moduleCheckMeta.moduleCheckCount,
						string.format(
							"RoGrid server module '%s' expected %d checks in RoGrid.checks(...), got %d (did a check expression evaluate to nil?)",
							modulePath,
							moduleCheckMeta.moduleCheckCount,
							#moduleChecks
						)
					)
				end
			end

			local expectedEndpointChecks = if moduleCheckMeta.endpoints ~= nil
				then moduleCheckMeta.endpoints[endpointName]
				else nil
			if expectedEndpointChecks ~= nil then
				assert(
					endpointChecks ~= nil and #endpointChecks >= 1,
					string.format(
						"RoGrid server endpoint '%s' declared checks but none were registered at runtime (did a check expression evaluate to nil?)",
						remoteName
					)
				)
				if type(expectedEndpointChecks) == "number" then
					assert(
						#endpointChecks == expectedEndpointChecks,
						string.format(
							"RoGrid server endpoint '%s' expected %d checks, got %d (did a check expression evaluate to nil?)",
							remoteName,
							expectedEndpointChecks,
							#endpointChecks
						)
					)
				end
			end
		end

		local combinedChecks: { Check }? = nil
		if moduleChecks ~= nil or endpointChecks ~= nil then
			local list: { Check } = {}
			if moduleChecks ~= nil then
				for _, fn in ipairs(moduleChecks) do
					table.insert(list, fn)
				end
			end
			if endpointChecks ~= nil then
				for _, fn in ipairs(endpointChecks) do
					table.insert(list, fn)
				end
			end
			combinedChecks = table.freeze(list)
		end

		local endpointInfo: Endpoint = table.freeze({
			module = modulePath,
			name = endpointName,
			kind = epSchema.kind,
		})

		local checkLabels: { string }? = if activeInspector ~= nil and combinedChecks ~= nil
			then activeInspector.resolveCheckLabels(
				modulePath,
				endpointName,
				if moduleChecks ~= nil then #moduleChecks else 0,
				combinedChecks
			)
			else nil

		local handler: (...any) -> any = marker.handler
		local isBufferWire = epSchema.wire == "buffer"
		local validateArgs = epSchema.validateArgs
		local isSafeValidator = validateArgs ~= nil and Validators._isSafe(validateArgs)
		local decodeArgs = epSchema.decodeArgs

		local function validateEventArgs(inspector: any, trace: any, player: any, ...: any): boolean
			if validateArgs == nil then
				return true
			end
			local argsOk: boolean
			local argsErr: any
			if isSafeValidator then
				argsOk, argsErr = validateArgs(...)
			else
				local callOk
				callOk, argsOk, argsErr = pcall(validateArgs, ...)
				if not callOk then
					argsOk = false
					argsErr = "validator error"
				end
			end
			if argsOk then
				return true
			end
			local errText = tostring(argsErr)
			logWarnForPlayer(
				player,
				string.format(
					"[RoGrid] Dropped invalid %s '%s' from %s: %s",
					epSchema.kind,
					remoteName,
					tostring(player),
					errText
				)
			)
			if trace ~= nil then
				inspector.finishTrace(trace, "invalid", errText, nil, false)
			end
			return false
		end

		local function callEventHandler(inspector: any, trace: any, player: any, ...: any)
			if inspector ~= nil then
				inspector.enterHandler(remoteName)
			end
			local ok, err = pcall(handler, player, ...)
			if inspector ~= nil then
				inspector.leaveHandler()
			end
			if not ok then
				local errStr = sanitizeControlText(safeToString(err))
				logWarn(
					string.format(
						"[RoGrid] Error in %s handler '%s': %s",
						epSchema.kind,
						remoteName,
						errStr
					)
				)
				if trace ~= nil then
					inspector.finishTrace(trace, "error", errStr, nil, false)
				end
			elseif trace ~= nil then
				inspector.finishTrace(trace, "ok", nil, nil, false)
			end
		end

		local function dispatchBufferEventFast(player: any, ok: boolean, err: any, ...: any)
			if not ok then
				logWarnForPlayer(
					player,
					string.format(
						"[RoGrid] Dropped invalid %s '%s' from %s: %s",
						epSchema.kind,
						remoteName,
						tostring(player),
						tostring(err)
					)
				)
				return
			end
			local callOk, callErr = pcall(handler, player, ...)
			if not callOk then
				logWarn(
					string.format(
						"[RoGrid] Error in %s handler '%s': %s",
						epSchema.kind,
						remoteName,
						sanitizeControlText(safeToString(callErr))
					)
				)
			end
		end

		local function runBurstFastPath(inspector: any, kind: "event" | "unreliable", player: any, ...: any)
			local startedAt = inspector.clock()
			if isBufferWire and decodeArgs ~= nil then
				local firstArg = (select(1, ...))
				local exactBytes: number? = if type(firstArg) == "buffer"
					then buffer.len(firstArg)
					elseif select("#", ...) == 0 then 0
					else nil
				local decPack = table.pack(decodeArgs(...))
				if not decPack[1] then
					local errText = tostring(decPack[2])
					logWarnForPlayer(
						player,
						string.format(
							"[RoGrid] Dropped invalid %s '%s' from %s: %s",
							epSchema.kind,
							remoteName,
							tostring(player),
							errText
						)
					)
					local tFail = inspector.beginTrace(
						"c2s",
						modulePath,
						endpointName,
						kind,
						player,
						table.pack(...),
						remoteName,
						exactBytes
					)
					inspector.finishTrace(tFail, "invalid", errText, nil, false)
					return
				end
				inspector.enterHandler(remoteName)
				local ok, err = pcall(handler, player, table.unpack(decPack, 3, decPack.n))
				inspector.leaveHandler()
				if not ok then
					local errStr = sanitizeControlText(safeToString(err))
					logWarn(string.format("[RoGrid] Error in %s handler '%s': %s", epSchema.kind, remoteName, errStr))
					local tErr = inspector.beginTrace(
						"c2s",
						modulePath,
						endpointName,
						kind,
						player,
						sliceDecodedArgs(decPack),
						remoteName,
						exactBytes
					)
					inspector.finishTrace(tErr, "error", errStr, nil, false)
				elseif not inspector.recordBurstOk(remoteName, kind, startedAt, exactBytes) then
					local tNew = inspector.beginTrace(
						"c2s",
						modulePath,
						endpointName,
						kind,
						player,
						sliceDecodedArgs(decPack),
						remoteName,
						exactBytes
					)
					tNew.startedAt = startedAt
					inspector.finishTrace(tNew, "ok", nil, nil, false)
				end
				return
			end

			if validateArgs ~= nil then
				local callOk, argsOk, argsErr = pcall(validateArgs, ...)
				if not callOk or not argsOk then
					local errText = if callOk then tostring(argsErr) else "validator error"
					logWarnForPlayer(
						player,
						string.format(
							"[RoGrid] Dropped invalid %s '%s' from %s: %s",
							epSchema.kind,
							remoteName,
							tostring(player),
							errText
						)
					)
					local tFail = inspector.beginTrace("c2s", modulePath, endpointName, kind, player, table.pack(...), remoteName)
					inspector.finishTrace(tFail, "invalid", errText, nil, false)
					return
				end
			end
			inspector.enterHandler(remoteName)
			local ok, err = pcall(handler, player, ...)
			inspector.leaveHandler()
			if not ok then
				local errStr = sanitizeControlText(safeToString(err))
				logWarn(string.format("[RoGrid] Error in %s handler '%s': %s", epSchema.kind, remoteName, errStr))
				local tErr = inspector.beginTrace("c2s", modulePath, endpointName, kind, player, table.pack(...), remoteName)
				inspector.finishTrace(tErr, "error", errStr, nil, false)
			elseif not inspector.recordBurstOk(remoteName, kind, startedAt, nil, ...) then
				local tNew = inspector.beginTrace("c2s", modulePath, endpointName, kind, player, table.pack(...), remoteName)
				tNew.startedAt = startedAt
				inspector.finishTrace(tNew, "ok", nil, nil, false)
			end
		end

		if epSchema.kind == "event" then
			if epBatchId ~= nil and epSchema.readArgs ~= nil then
				local dispatchBatchedEvent: (player: any, exactBytes: number, ...any) -> ()
				if combinedChecks == nil then
					dispatchBatchedEvent = function(player: any, exactBytes: number, ...: any)
						local inspector = activeInspector
						if inspector == nil then
							local ok, err = pcall(handler, player, ...)
							if not ok then
								logWarn(
									string.format(
										"[RoGrid] Error in event handler '%s': %s",
										remoteName,
										sanitizeControlText(safeToString(err))
									)
								)
							end
							return
						end
						if inspector.isBurstAggregating(remoteName, "ok") then
							local startedAt = inspector.clock()
							inspector.enterHandler(remoteName)
							local ok, err = pcall(handler, player, ...)
							inspector.leaveHandler()
							if not ok then
								local errStr = sanitizeControlText(safeToString(err))
								logWarn(string.format("[RoGrid] Error in event handler '%s': %s", remoteName, errStr))
								local tErr = inspector.beginTrace(
									"c2s",
									modulePath,
									endpointName,
									"event",
									player,
									table.pack(...),
									remoteName,
									exactBytes
								)
								inspector.finishTrace(tErr, "error", errStr, nil, false)
							elseif not inspector.recordBurstOk(remoteName, "event", startedAt, exactBytes) then
								local tNew = inspector.beginTrace(
									"c2s",
									modulePath,
									endpointName,
									"event",
									player,
									table.pack(...),
									remoteName,
									exactBytes
								)
								tNew.startedAt = startedAt
								inspector.finishTrace(tNew, "ok", nil, nil, false)
							end
							return
						end
						local trace = inspector.beginTrace(
							"c2s",
							modulePath,
							endpointName,
							"event",
							player,
							table.pack(...),
							remoteName,
							exactBytes
						)
						callEventHandler(inspector, trace, player, ...)
					end
				else
					dispatchBatchedEvent = function(player: any, exactBytes: number, ...: any)
						local inspector = activeInspector
						local packed = table.pack(...)
						local trace = if inspector ~= nil
							then inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"event",
								player,
								packed,
								remoteName,
								exactBytes
							)
							else nil
						if not isPlayerCurrentlyInGame(player) then
							if trace ~= nil then
								inspector.finishTrace(trace, "left", "player left", nil, false)
							end
							return
						end
						t.spawn(function()
							local status, detail = runChecksAsync(
								combinedChecks,
								"event",
								remoteName,
								endpointInfo,
								player,
								trace,
								checkLabels,
								table.unpack(packed, 1, packed.n)
							)
							if status ~= "pass" then
								if trace ~= nil then
									local mappedOutcome: "rejected" | "error" | "left" = if status == "reject"
										then "rejected"
										elseif status == "left" then "left"
										else "error"
									inspector.finishTrace(trace, mappedOutcome, detail, nil, false)
								end
								return
							end
							callEventHandler(inspector, trace, player, table.unpack(packed, 1, packed.n))
						end)
					end
				end

				serverBatchById[epBatchId] = {
					kind = "event",
					remoteName = remoteName,
					readArgs = epSchema.readArgs,
					fastHandler = if combinedChecks == nil then handler else nil,
					dispatch = dispatchBatchedEvent,
				}
			end

			if remote == nil then
				-- Purely batched buffer-wire event: no dedicated RemoteEvent needed.
			elseif isBufferWire and decodeArgs ~= nil then
				if combinedChecks == nil then
					remote.OnServerEvent:Connect(function(player: any, ...: any)
						local inspector = activeInspector
						if inspector == nil then
							dispatchBufferEventFast(player, decodeArgs(...))
							return
						end
						if inspector.isBurstAggregating(remoteName, "ok") then
							runBurstFastPath(inspector, "event", player, ...)
							return
						end
						local firstArg = (select(1, ...))
						local exactBytes: number? = if type(firstArg) == "buffer"
							then buffer.len(firstArg)
							elseif select("#", ...) == 0 then 0
							else nil
						local trace = inspector.beginTrace(
							"c2s",
							modulePath,
							endpointName,
							"event",
							player,
							nil,
							remoteName,
							exactBytes
						)
						local decPack = table.pack(decodeArgs(...))
						if not decPack[1] then
							local errText = tostring(decPack[2])
							logWarnForPlayer(
								player,
								string.format(
									"[RoGrid] Dropped invalid event '%s' from %s: %s",
									remoteName,
									tostring(player),
									errText
								)
							)
							trace.packedArgs = table.pack(...)
							inspector.finishTrace(trace, "invalid", errText, nil, false)
							return
						end
						trace.packedArgs = sliceDecodedArgs(decPack)
						callEventHandler(inspector, trace, player, table.unpack(decPack, 3, decPack.n))
					end)
				else
					remote.OnServerEvent:Connect(function(player: any, ...: any)
						local inspector = activeInspector
						local trace: any = nil
						if inspector ~= nil then
							local firstArg = (select(1, ...))
							local exactBytes: number? = if type(firstArg) == "buffer"
								then buffer.len(firstArg)
								elseif select("#", ...) == 0 then 0
								else nil
							trace = inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"event",
								player,
								nil,
								remoteName,
								exactBytes
							)
						end
						local decPack = table.pack(decodeArgs(...))
						if not decPack[1] then
							local errText = tostring(decPack[2])
							logWarnForPlayer(
								player,
								string.format(
									"[RoGrid] Dropped invalid event '%s' from %s: %s",
									remoteName,
									tostring(player),
									errText
								)
							)
							if trace ~= nil then
								trace.packedArgs = table.pack(...)
								inspector.finishTrace(trace, "invalid", errText, nil, false)
							end
							return
						end
						local decodedPacked = sliceDecodedArgs(decPack)
						if trace ~= nil then
							trace.packedArgs = decodedPacked
						end
						if not isPlayerCurrentlyInGame(player) then
							if trace ~= nil then
								inspector.finishTrace(trace, "left", "player left", nil, false)
							end
							return
						end
						t.spawn(function()
							local status, detail = runChecksAsync(
								combinedChecks,
								"event",
								remoteName,
								endpointInfo,
								player,
								trace,
								checkLabels,
								table.unpack(decodedPacked, 1, decodedPacked.n)
							)
							if status ~= "pass" then
								if trace ~= nil then
									local mappedOutcome: "rejected" | "error" | "left" = if status == "reject"
										then "rejected"
										elseif status == "left" then "left"
										else "error"
									inspector.finishTrace(trace, mappedOutcome, detail, nil, false)
								end
								return
							end
							callEventHandler(inspector, trace, player, table.unpack(decodedPacked, 1, decodedPacked.n))
						end)
					end)
				end
			elseif combinedChecks == nil then
				remote.OnServerEvent:Connect(function(player: any, ...: any)
					local inspector = activeInspector
					if inspector == nil then
						if validateArgs ~= nil then
							local argsOk: boolean
							local argsErr: any
							if isSafeValidator then
								argsOk, argsErr = validateArgs(...)
							else
								local callOk
								callOk, argsOk, argsErr = pcall(validateArgs, ...)
								if not callOk then
									argsOk = false
									argsErr = "validator error"
								end
							end
							if not argsOk then
								logWarnForPlayer(
									player,
									string.format(
										"[RoGrid] Dropped invalid event '%s' from %s: %s",
										remoteName,
										tostring(player),
										tostring(argsErr)
									)
								)
								return
							end
						end
						local ok, err = pcall(handler, player, ...)
						if not ok then
							logWarn(
								string.format(
									"[RoGrid] Error in event handler '%s': %s",
									remoteName,
									sanitizeControlText(safeToString(err))
								)
							)
						end
						return
					end
					if inspector.isBurstAggregating(remoteName, "ok") then
						runBurstFastPath(inspector, "event", player, ...)
						return
					end
					local trace = inspector.beginTrace(
						"c2s",
						modulePath,
						endpointName,
						"event",
						player,
						table.pack(...),
						remoteName
					)
					if not validateEventArgs(inspector, trace, player, ...) then
						return
					end
					callEventHandler(inspector, trace, player, ...)
				end)
			else
				remote.OnServerEvent:Connect(function(player: any, ...: any)
					local inspector = activeInspector
					local packedArgs: any = nil
					local trace: any = nil
					if inspector ~= nil then
						packedArgs = table.pack(...)
						trace = inspector.beginTrace(
							"c2s",
							modulePath,
							endpointName,
							"event",
							player,
							packedArgs,
							remoteName
						)
					end
					if not validateEventArgs(inspector, trace, player, ...) then
						return
					end
					if not isPlayerCurrentlyInGame(player) then
						if trace ~= nil then
							inspector.finishTrace(trace, "left", "player left", nil, false)
						end
						return
					end
					if packedArgs == nil then
						packedArgs = table.pack(...)
					end
					t.spawn(function()
						local status, detail = runChecksAsync(
							combinedChecks,
							"event",
							remoteName,
							endpointInfo,
							player,
							trace,
							checkLabels,
							table.unpack(packedArgs, 1, packedArgs.n)
						)
						if status ~= "pass" then
							if trace ~= nil then
								local mappedOutcome: "rejected" | "error" | "left" = if status == "reject"
									then "rejected"
									elseif status == "left" then "left"
									else "error"
								inspector.finishTrace(trace, mappedOutcome, detail, nil, false)
							end
							return
						end
						callEventHandler(inspector, trace, player, table.unpack(packedArgs, 1, packedArgs.n))
					end)
				end)
			end
		elseif epSchema.kind == "unreliable" then
			if isBufferWire and decodeArgs ~= nil then
				if combinedChecks == nil then
					remote.OnServerEvent:Connect(function(player: any, ...: any)
						local inspector = activeInspector
						if inspector == nil then
							dispatchBufferEventFast(player, decodeArgs(...))
							return
						end
						if inspector.isBurstAggregating(remoteName, "ok") then
							runBurstFastPath(inspector, "unreliable", player, ...)
							return
						end
						local firstArg = (select(1, ...))
						local exactBytes: number? = if type(firstArg) == "buffer"
							then buffer.len(firstArg)
							elseif select("#", ...) == 0 then 0
							else nil
						local trace = inspector.beginTrace(
							"c2s",
							modulePath,
							endpointName,
							"unreliable",
							player,
							nil,
							remoteName,
							exactBytes
						)
						local decPack = table.pack(decodeArgs(...))
						if not decPack[1] then
							local errText = tostring(decPack[2])
							logWarnForPlayer(
								player,
								string.format(
									"[RoGrid] Dropped invalid unreliable '%s' from %s: %s",
									remoteName,
									tostring(player),
									errText
								)
							)
							trace.packedArgs = table.pack(...)
							inspector.finishTrace(trace, "invalid", errText, nil, false)
							return
						end
						trace.packedArgs = sliceDecodedArgs(decPack)
						callEventHandler(inspector, trace, player, table.unpack(decPack, 3, decPack.n))
					end)
				else
					remote.OnServerEvent:Connect(function(player: any, ...: any)
						local inspector = activeInspector
						local trace: any = nil
						if inspector ~= nil then
							local firstArg = (select(1, ...))
							local exactBytes: number? = if type(firstArg) == "buffer"
								then buffer.len(firstArg)
								elseif select("#", ...) == 0 then 0
								else nil
							trace = inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"unreliable",
								player,
								nil,
								remoteName,
								exactBytes
							)
						end
						local decPack = table.pack(decodeArgs(...))
						if not decPack[1] then
							local errText = tostring(decPack[2])
							logWarnForPlayer(
								player,
								string.format(
									"[RoGrid] Dropped invalid unreliable '%s' from %s: %s",
									remoteName,
									tostring(player),
									errText
								)
							)
							if trace ~= nil then
								trace.packedArgs = table.pack(...)
								inspector.finishTrace(trace, "invalid", errText, nil, false)
							end
							return
						end
						if trace ~= nil then
							trace.packedArgs = sliceDecodedArgs(decPack)
						end
						if not isPlayerCurrentlyInGame(player) then
							if trace ~= nil then
								inspector.finishTrace(trace, "left", "player left", nil, false)
							end
							return
						end
						local allowed, checkOutcome, checkDetail = runChecksSync(
							combinedChecks,
							remoteName,
							endpointInfo,
							player,
							trace,
							checkLabels,
							table.unpack(decPack, 3, decPack.n)
						)
						if not allowed then
							if trace ~= nil then
								inspector.finishTrace(
									trace,
									if checkOutcome == "rejected" then "rejected" else "error",
									checkDetail,
									nil,
									false
								)
							end
							return
						end
						callEventHandler(inspector, trace, player, table.unpack(decPack, 3, decPack.n))
					end)
				end
			elseif combinedChecks == nil then
				remote.OnServerEvent:Connect(function(player: any, ...: any)
					local inspector = activeInspector
					if inspector == nil then
						if validateArgs ~= nil then
							local argsOk: boolean
							local argsErr: any
							if isSafeValidator then
								argsOk, argsErr = validateArgs(...)
							else
								local callOk
								callOk, argsOk, argsErr = pcall(validateArgs, ...)
								if not callOk then
									argsOk = false
									argsErr = "validator error"
								end
							end
							if not argsOk then
								logWarnForPlayer(
									player,
									string.format(
										"[RoGrid] Dropped invalid unreliable '%s' from %s: %s",
										remoteName,
										tostring(player),
										tostring(argsErr)
									)
								)
								return
							end
						end
						local ok, err = pcall(handler, player, ...)
						if not ok then
							logWarn(
								string.format(
									"[RoGrid] Error in unreliable handler '%s': %s",
									remoteName,
									sanitizeControlText(safeToString(err))
								)
							)
						end
						return
					end
					if inspector.isBurstAggregating(remoteName, "ok") then
						runBurstFastPath(inspector, "unreliable", player, ...)
						return
					end
					local trace = inspector.beginTrace(
						"c2s",
						modulePath,
						endpointName,
						"unreliable",
						player,
						table.pack(...),
						remoteName
					)
					if not validateEventArgs(inspector, trace, player, ...) then
						return
					end
					callEventHandler(inspector, trace, player, ...)
				end)
			else
				remote.OnServerEvent:Connect(function(player: any, ...: any)
					local inspector = activeInspector
					local trace = if inspector ~= nil
						then inspector.beginTrace(
							"c2s",
							modulePath,
							endpointName,
							"unreliable",
							player,
							table.pack(...),
							remoteName
						)
						else nil
					if not validateEventArgs(inspector, trace, player, ...) then
						return
					end
					if not isPlayerCurrentlyInGame(player) then
						if trace ~= nil then
							inspector.finishTrace(trace, "left", "player left", nil, false)
						end
						return
					end
					local allowed, checkOutcome, checkDetail =
						runChecksSync(combinedChecks, remoteName, endpointInfo, player, trace, checkLabels, ...)
					if not allowed then
						if trace ~= nil then
							inspector.finishTrace(
								trace,
								if checkOutcome == "rejected" then "rejected" else "error",
								checkDetail,
								nil,
								false
							)
						end
						return
					end
					callEventHandler(inspector, trace, player, ...)
				end)
			end
		elseif epSchema.kind == "request" then
			local validateReturn = epSchema.validateReturn
			local encodeReturn = epSchema.encodeReturn
			local encodeReplyOk = epSchema.encodeReplyOk
			local maxReqBytes = epSchema.maxBytes or Codec.MAX_RELIABLE_BYTES

			if epBatchId ~= nil and epReplyBatchId ~= nil and epSchema.readArgs ~= nil then
				local writeReturn = epSchema.writeReturn
				local returnHasRefs = epSchema.returnHasRefs == true
				local replyId = epReplyBatchId

				local function queueReplyErr(player: any, requestId: number, reason: string)
					if playerLifecycle[player] == "leaving" then
						return
					end
					local s = getOrCreatePlayerBatch(player)
					local prevFlushPlayer = activeFlushPlayer
					local prevReqId = activeReplyReqId
					local prevErrReason = activeReplyErrReason
					activeFlushPlayer = player
					activeReplyReqId = requestId
					activeReplyErrReason = reason
					appendEncodedToBatch(
						s,
						replyId,
						false,
						writeBatchedReplyErrPayload,
						serverMaxPacketBytes,
						BATCH_SERVER_MAX_MSGS,
						flushActivePlayerBatch,
						flushActivePlayerSingle
					)
					activeFlushPlayer = prevFlushPlayer
					activeReplyReqId = prevReqId
					activeReplyErrReason = prevErrReason
				end

				local function queueReplyOk(player: any, requestId: number, result: any): (boolean, string?)
					if playerLifecycle[player] == "leaving" then
						return true, nil
					end
					if anyGlobalDirty or anyPlayerDirty then
						if anyPlayerDirty then
							flushStates()
						else
							syncStateBeforeGlobalReliable()
						end
					end
					local s = getOrCreatePlayerBatch(player)
					local prevFlushPlayer = activeFlushPlayer
					local prevReqId = activeReplyReqId
					local prevResult = activeReplyResult
					local prevWriteRet = activeReplyWriteReturn
					activeFlushPlayer = player
					activeReplyReqId = requestId
					activeReplyResult = result
					activeReplyWriteReturn = writeReturn
					local okApp, errApp = appendEncodedToBatch(
						s,
						replyId,
						returnHasRefs,
						writeBatchedReplyOkPayload,
						serverMaxPacketBytes,
						BATCH_SERVER_MAX_MSGS,
						flushActivePlayerBatch,
						flushActivePlayerSingle
					)
					activeFlushPlayer = prevFlushPlayer
					activeReplyReqId = prevReqId
					activeReplyResult = prevResult
					activeReplyWriteReturn = prevWriteRet
					return okApp, errApp
				end

				local function runBatchedRequest(
					player: any,
					requestId: number,
					inspector: any,
					trace: any,
					...: any
				)
					if combinedChecks ~= nil then
						local status, rejectReason = runChecksAsync(
							combinedChecks,
							"request",
							remoteName,
							endpointInfo,
							player,
							trace,
							checkLabels,
							...
						)
						if status ~= "pass" then
							if status == "reject" then
								local safeReason = sanitizeRejectReason(rejectReason)
								queueReplyErr(player, requestId, safeReason)
								if trace ~= nil then
									inspector.finishTrace(trace, "rejected", safeReason, safeReason, true)
								end
							elseif status == "error" then
								queueReplyErr(player, requestId, "Internal server error")
								if trace ~= nil then
									inspector.finishTrace(
										trace,
										"error",
										rejectReason or "check error",
										"Internal server error",
										true
									)
								end
							elseif trace ~= nil then
								inspector.finishTrace(trace, "left", "player left", nil, false)
							end
							return
						end
					end

					if inspector ~= nil then
						inspector.enterHandler(remoteName)
					end
					local ok, result = pcall(handler, player, ...)
					if inspector ~= nil then
						inspector.leaveHandler()
					end

					if combinedChecks ~= nil and not isPlayerCurrentlyInGame(player) then
						if trace ~= nil then
							inspector.finishTrace(trace, "left", "player left", nil, false)
						end
						return
					end

					if not ok then
						local errStr = sanitizeControlText(safeToString(result))
						logWarn(
							string.format("[RoGrid] Error in request handler '%s': %s", remoteName, errStr)
						)
						queueReplyErr(player, requestId, "Internal server error")
						if trace ~= nil then
							inspector.finishTrace(trace, "error", errStr, "Internal server error", true)
						end
						return
					end

					local okSend, sendErr = queueReplyOk(player, requestId, result)
					if not okSend then
						local errStr = tostring(sendErr)
						logWarn(
							string.format(
								"[RoGrid] Invalid return value from request handler '%s': %s",
								remoteName,
								errStr
							)
						)
						queueReplyErr(player, requestId, "Internal server error")
						if trace ~= nil then
							inspector.finishTrace(
								trace,
								"error",
								"invalid return: " .. errStr,
								"Internal server error",
								true
							)
						end
						return
					end

					if trace ~= nil then
						inspector.finishTrace(trace, "ok", nil, result, true)
					end
				end

				serverBatchById[epBatchId] = {
					kind = "request",
					remoteName = remoteName,
					readArgs = epSchema.readArgs,
					rejectInvalid = function(player: any, reqId: number, decErr: any)
						local errText = tostring(decErr)
						logWarnForPlayer(
							player,
							string.format(
								"[RoGrid] Rejected invalid request args for '%s' from %s: %s",
								remoteName,
								tostring(player),
								errText
							)
						)
						queueReplyErr(player, reqId, "Invalid request arguments")
						local inspector = activeInspector
						if inspector ~= nil then
							local trace = inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"request",
								player,
								nil,
								remoteName
							)
							inspector.finishTrace(trace, "invalid", errText, "Invalid request arguments", true)
						end
					end,
					dispatch = function(
						player: any,
						reqId: number,
						exactBytes: number,
						isLastInBatch: boolean,
						...: any
					)
						local inspector = activeInspector
						local trace = if inspector ~= nil
							then inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"request",
								player,
								table.pack(...),
								remoteName,
								exactBytes
							)
							else nil
						if combinedChecks ~= nil and not isPlayerCurrentlyInGame(player) then
							if trace ~= nil then
								inspector.finishTrace(trace, "left", "player left", nil, false)
							end
							return
						end
						if isLastInBatch then
							runBatchedRequest(player, reqId, inspector, trace, ...)
						else
							t.spawn(runBatchedRequest, player, reqId, inspector, trace, ...)
						end
					end,
				}
			elseif isBufferWire then
				local readRequestHeader = Codec.readRequestHeader
				local encodeReplyErr = Codec.encodeReplyErr
				local codecEncodeReplyOk = Codec.encodeReplyOk

				local function runBufferRequest(
					player: any,
					requestId: number,
					inspector: any,
					trace: any,
					...: any
				)
					if combinedChecks ~= nil then
						local status, rejectReason = runChecksAsync(
							combinedChecks,
							"request",
							remoteName,
							endpointInfo,
							player,
							trace,
							checkLabels,
							...
						)
						if status ~= "pass" then
							if status == "reject" then
								local safeReason = sanitizeRejectReason(rejectReason)
								remote:FireClient(player, encodeReplyErr(requestId, safeReason))
								if trace ~= nil then
									inspector.finishTrace(trace, "rejected", safeReason, safeReason, true)
								end
							elseif status == "error" then
								remote:FireClient(player, encodeReplyErr(requestId, "Internal server error"))
								if trace ~= nil then
									inspector.finishTrace(
										trace,
										"error",
										rejectReason or "check error",
										"Internal server error",
										true
									)
								end
							elseif trace ~= nil then
								inspector.finishTrace(trace, "left", "player left", nil, false)
							end
							return
						end
					end

					if inspector ~= nil then
						inspector.enterHandler(remoteName)
					end
					local ok, result = pcall(handler, player, ...)
					if inspector ~= nil then
						inspector.leaveHandler()
					end

					if combinedChecks ~= nil and not isPlayerCurrentlyInGame(player) then
						if trace ~= nil then
							inspector.finishTrace(trace, "left", "player left", nil, false)
						end
						return
					end

					if not ok then
						local errStr = sanitizeControlText(safeToString(result))
						logWarn(
							string.format(
								"[RoGrid] Error in request handler '%s': %s",
								remoteName,
								errStr
							)
						)
						remote:FireClient(player, encodeReplyErr(requestId, "Internal server error"))
						if trace ~= nil then
							inspector.finishTrace(trace, "error", errStr, "Internal server error", true)
						end
						return
					end

					local replyBuf: buffer
					local retRefs: { any }? = nil
					local retRefCount: number? = 0
					if encodeReplyOk ~= nil then
						local encOk, bufOrErr, refs, rc = encodeReplyOk(requestId, result)
						if not encOk then
							local errStr = tostring(bufOrErr)
							logWarn(
								string.format(
									"[RoGrid] Invalid return value from request handler '%s': %s",
									remoteName,
									errStr
								)
							)
							remote:FireClient(player, encodeReplyErr(requestId, "Internal server error"))
							if trace ~= nil then
								inspector.finishTrace(
									trace,
									"error",
									"invalid return: " .. errStr,
									"Internal server error",
									true
								)
							end
							return
						end
						replyBuf = bufOrErr :: buffer
						retRefs = refs
						retRefCount = rc
					else
						local retBuf: buffer? = nil
						if encodeReturn ~= nil then
							local encOk, bufOrErr, refs, rc = encodeReturn(result)
							if not encOk then
								local errStr = tostring(bufOrErr)
								logWarn(
									string.format(
										"[RoGrid] Invalid return value from request handler '%s': %s",
										remoteName,
										errStr
									)
								)
								remote:FireClient(player, encodeReplyErr(requestId, "Internal server error"))
								if trace ~= nil then
									inspector.finishTrace(
										trace,
										"error",
										"invalid return: " .. errStr,
										"Internal server error",
										true
									)
								end
								return
							end
							retBuf = bufOrErr
							retRefs = refs
							retRefCount = rc
						end

						local envOk, envOrErr = pcall(codecEncodeReplyOk, requestId, retBuf, maxReqBytes)
						if not envOk then
							logWarn(
								string.format(
									"[RoGrid] Reply envelope error for request '%s': %s",
									remoteName,
									tostring(envOrErr)
								)
							)
							remote:FireClient(player, encodeReplyErr(requestId, "Internal server error"))
							if trace ~= nil then
								inspector.finishTrace(
									trace,
									"error",
									tostring(envOrErr),
									"Internal server error",
									true
								)
							end
							return
						end
						replyBuf = envOrErr :: buffer
					end

					if anyGlobalDirty or anyPlayerDirty then
						flushStates()
					end
					if retRefCount == nil or retRefCount == 0 or retRefs == nil then
						remote:FireClient(player, replyBuf)
					else
						fireClientPacked(remote, player, replyBuf, retRefs, retRefCount)
					end
					if trace ~= nil then
						inspector.finishTrace(trace, "ok", nil, result, true)
					end
				end

				if decodeArgs ~= nil then
					local function dispatchBufferReq(
						player: any,
						requestId: number,
						inspector: any,
						trace: any,
						rawPack: any,
						decOk: boolean,
						decErr: any,
						...: any
					)
						if not decOk then
							local errText = tostring(decErr)
							logWarnForPlayer(
								player,
								string.format(
									"[RoGrid] Rejected invalid request args for '%s' from %s: %s",
									remoteName,
									tostring(player),
									errText
								)
							)
							remote:FireClient(player, encodeReplyErr(requestId, "Invalid request arguments"))
							if trace ~= nil then
								trace.packedArgs = rawPack
								inspector.finishTrace(trace, "invalid", errText, "Invalid request arguments", true)
							end
							return
						end
						if trace ~= nil then
							trace.packedArgs = table.pack(...)
						end
						if combinedChecks ~= nil and not isPlayerCurrentlyInGame(player) then
							if trace ~= nil then
								inspector.finishTrace(trace, "left", "player left", nil, false)
							end
							return
						end
						t.spawn(runBufferRequest, player, requestId, inspector, trace, ...)
					end

					remote.OnServerEvent:Connect(function(player: any, rawBuf: any, ...: any)
						local inspector = activeInspector
						local hOk, requestId, startOff = readRequestHeader(rawBuf, maxReqBytes)
						if not hOk then
							logWarnForPlayer(
								player,
								string.format(
									"[RoGrid] Dropped request '%s' from %s: invalid request header",
									remoteName,
									tostring(player)
								)
							)
							if inspector ~= nil then
								local exactBytes: number? = if type(rawBuf) == "buffer"
									then buffer.len(rawBuf)
									else nil
								local rawPack = if rawBuf == nil and select("#", ...) == 0
									then EMPTY_PACKED
									else table.pack(rawBuf, ...)
								local tDrop = inspector.beginTrace(
									"c2s",
									modulePath,
									endpointName,
									"request",
									player,
									rawPack,
									remoteName,
									exactBytes
								)
								inspector.finishTrace(tDrop, "invalid", "invalid request header", nil, false)
							end
							return
						end

						local trace: any = nil
						local rawPack: any = nil
						if inspector ~= nil then
							local exactBytes: number? = buffer.len(rawBuf)
							rawPack = table.pack(rawBuf, ...)
							trace = inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"request",
								player,
								nil,
								remoteName,
								exactBytes
							)
						end

						dispatchBufferReq(
							player,
							requestId,
							inspector,
							trace,
							rawPack,
							decodeArgs(rawBuf, startOff, ...)
						)
					end)
				else
					remote.OnServerEvent:Connect(function(player: any, rawBuf: any, ...: any)
						local inspector = activeInspector
						local hOk, requestId = readRequestHeader(rawBuf, maxReqBytes)
						if not hOk then
							logWarnForPlayer(
								player,
								string.format(
									"[RoGrid] Dropped request '%s' from %s: invalid request header",
									remoteName,
									tostring(player)
								)
							)
							if inspector ~= nil then
								local exactBytes: number? = if type(rawBuf) == "buffer"
									then buffer.len(rawBuf)
									else nil
								local rawPack = if rawBuf == nil and select("#", ...) == 0
									then EMPTY_PACKED
									else table.pack(rawBuf, ...)
								local tDrop = inspector.beginTrace(
									"c2s",
									modulePath,
									endpointName,
									"request",
									player,
									rawPack,
									remoteName,
									exactBytes
								)
								inspector.finishTrace(tDrop, "invalid", "invalid request header", nil, false)
							end
							return
						end

						local trace: any = nil
						if inspector ~= nil then
							local exactBytes: number? = buffer.len(rawBuf)
							trace = inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"request",
								player,
								EMPTY_PACKED,
								remoteName,
								exactBytes
							)
						end

						if combinedChecks ~= nil and not isPlayerCurrentlyInGame(player) then
							if trace ~= nil then
								inspector.finishTrace(trace, "left", "player left", nil, false)
							end
							return
						end

						t.spawn(runBufferRequest, player, requestId, inspector, trace)
					end)
				end
			else
				local function runStandardRequest(
					player: any,
					requestId: number,
					inspector: any,
					trace: any,
					...: any
				)
					if combinedChecks ~= nil then
						local status, rejectReason = runChecksAsync(
							combinedChecks,
							"request",
							remoteName,
							endpointInfo,
							player,
							trace,
							checkLabels,
							...
						)
						if status ~= "pass" then
							if status == "reject" then
								local safeReason = sanitizeRejectReason(rejectReason)
								remote:FireClient(player, requestId, false, safeReason)
								if trace ~= nil then
									inspector.finishTrace(trace, "rejected", safeReason, safeReason, true)
								end
							elseif status == "error" then
								remote:FireClient(player, requestId, false, "Internal server error")
								if trace ~= nil then
									inspector.finishTrace(
										trace,
										"error",
										rejectReason or "check error",
										"Internal server error",
										true
									)
								end
							elseif trace ~= nil then
								inspector.finishTrace(trace, "left", "player left", nil, false)
							end
							return
						end
					end

					if inspector ~= nil then
						inspector.enterHandler(remoteName)
					end
					local ok, result = pcall(handler, player, ...)
					if inspector ~= nil then
						inspector.leaveHandler()
					end

					if combinedChecks ~= nil and not isPlayerCurrentlyInGame(player) then
						if trace ~= nil then
							inspector.finishTrace(trace, "left", "player left", nil, false)
						end
						return
					end

					if not ok then
						local errStr = sanitizeControlText(safeToString(result))
						logWarn(
							string.format(
								"[RoGrid] Error in request handler '%s': %s",
								remoteName,
								errStr
							)
						)
						remote:FireClient(player, requestId, false, "Internal server error")
						if trace ~= nil then
							inspector.finishTrace(trace, "error", errStr, "Internal server error", true)
						end
						return
					end

					if validateReturn ~= nil then
						local retOk, retErr = validateReturn(result)
						if not retOk then
							local errStr = tostring(retErr)
							logWarn(
								string.format(
									"[RoGrid] Invalid return value from request handler '%s': %s",
									remoteName,
									errStr
								)
							)
							remote:FireClient(player, requestId, false, "Internal server error")
							if trace ~= nil then
								inspector.finishTrace(
									trace,
									"error",
									"invalid return: " .. errStr,
									"Internal server error",
									true
								)
							end
							return
						end
					end

					if anyGlobalDirty or anyPlayerDirty then
						flushStates()
					end
					remote:FireClient(player, requestId, true, result)
					if trace ~= nil then
						inspector.finishTrace(trace, "ok", nil, result, true)
					end
				end

				local function dispatchStandardReq(
					player: any,
					requestId: number,
					inspector: any,
					...: any
				)
					local trace = if inspector ~= nil
						then inspector.beginTrace(
							"c2s",
							modulePath,
							endpointName,
							"request",
							player,
							table.pack(...),
							remoteName
						)
						else nil

					if validateArgs ~= nil then
						local callOk: boolean
						local argsOk: any
						local argsErr: any
						if isSafeValidator then
							callOk = true
							argsOk, argsErr = validateArgs(...)
						else
							callOk, argsOk, argsErr = pcall(validateArgs, ...)
						end
						if not callOk or not argsOk then
							local errText = if callOk then tostring(argsErr) else "validator error"
							logWarnForPlayer(
								player,
								string.format(
									"[RoGrid] Rejected invalid request args for '%s' from %s: %s",
									remoteName,
									tostring(player),
									errText
								)
							)
							remote:FireClient(player, requestId, false, "Invalid request arguments")
							if trace ~= nil then
								inspector.finishTrace(trace, "invalid", errText, "Invalid request arguments", true)
							end
							return
						end
					end

					if combinedChecks ~= nil and not isPlayerCurrentlyInGame(player) then
						if trace ~= nil then
							inspector.finishTrace(trace, "left", "player left", nil, false)
						end
						return
					end

					t.spawn(runStandardRequest, player, requestId, inspector, trace, ...)
				end

				remote.OnServerEvent:Connect(function(player: any, ...: any)
					local inspector = activeInspector
					local argCount = select("#", ...)
					if argCount < 1 then
						logWarnForPlayer(
							player,
							string.format(
								"[RoGrid] Dropped request '%s' from %s: missing requestId",
								remoteName,
								tostring(player)
							)
						)
						if inspector ~= nil then
							local tDrop = inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"request",
								player,
								nil,
								remoteName
							)
							inspector.finishTrace(tDrop, "invalid", "missing requestId", nil, false)
						end
						return
					end

					local requestId = (select(1, ...))
					if
						type(requestId) ~= "number"
						or requestId * 0 ~= 0
						or requestId < 1
						or requestId % 1 ~= 0
					then
						logWarnForPlayer(
							player,
							string.format(
								"[RoGrid] Dropped request '%s' from %s: invalid requestId",
								remoteName,
								tostring(player)
							)
						)
						if inspector ~= nil then
							local tDrop = inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"request",
								player,
								nil,
								remoteName
							)
							inspector.finishTrace(tDrop, "invalid", "invalid requestId", nil, false)
						end
						return
					end

					dispatchStandardReq(player, requestId, inspector, select(2, ...))
				end)
			end
		else
			error("Unsupported RoGrid server endpoint kind: " .. tostring(epSchema.kind), 2)
		end

		if activeInspector ~= nil and activeInspector.registerServerEndpoint ~= nil then
			activeInspector.registerServerEndpoint({
				remoteName = remoteName,
				modulePath = modulePath,
				endpointName = endpointName,
				epSchema = epSchema,
				handler = handler,
				combinedChecks = combinedChecks,
				endpointInfo = endpointInfo,
				checkLabels = checkLabels,
				runChecksAsync = runChecksAsync,
			})
		end
	end
end

function internal.markServerReady()
	local replicatedStorage = getReplicatedStorage()
	local root = replicatedStorage:FindFirstChild(ROOT_FOLDER_NAME)
	assert(root ~= nil, "RoGrid server not initialized; call initServer first")
	root:SetAttribute("Ready", true)
	serverInitPendingReady = false
	dispatchAllExistingPlayers()
end

function internal.initClient(schema: RuntimeSchema)
	assert(type(schema) == "table", "RoGrid.initClient expects a schema table")
	assert(type(schema.revision) == "string", "RoGrid schema must include a string revision")

	local replicatedStorage = getReplicatedStorage()
	local root = replicatedStorage:WaitForChild(ROOT_FOLDER_NAME)

	if root:GetAttribute("Ready") ~= true then
		local running = coroutine.running()
		local readySignal = root:GetAttributeChangedSignal("Ready")
		local conn: any = nil
		conn = readySignal:Connect(function()
			if root:GetAttribute("Ready") == true then
				if conn ~= nil then
					conn:Disconnect()
					conn = nil
				end
				if coroutine.status(running) == "suspended" then
					getTask().spawn(running)
				end
			end
		end)
		if root:GetAttribute("Ready") ~= true then
			coroutine.yield()
		elseif conn ~= nil then
			conn:Disconnect()
		end
	end

	local serverRevision = root:GetAttribute("Revision")
	if serverRevision ~= schema.revision then
		error(
			string.format(
				"RoGrid schema revision mismatch: server has '%s', client expected '%s'",
				tostring(serverRevision),
				tostring(schema.revision)
			),
			2
		)
	end
	activeTagClasses = schema.clientTags

	-- Wire up Adaptive Reliable Frame-Batcher on client BEFORE early return for stateless projects
	clientReliableBatchMode = schema.reliableBatch == true
	clientMaxPacketBytes = schema.maxPacketBytes or Codec.MAX_RELIABLE_BYTES
	clientMaxBatchMessages = schema.maxBatchMessages or Codec.MAX_BATCH_MESSAGES
	if clientReliableBatchMode then
		local reliableRemote = root:WaitForChild(RELIABLE_REMOTE_NAME)
		clientReliableRemote = reliableRemote

		-- Register reply decoders for all batched server requests
		if schema.server ~= nil then
			for modulePath, endpoints in pairs(schema.server) do
				for endpointName, epSchema in pairs(endpoints) do
					if epSchema.kind == "request" and epSchema.replyBatchId ~= nil then
						local rid = epSchema.replyBatchId
						clientBatchById[rid] = {
							kind = "reply",
							remoteName = makeRemoteName(modulePath, endpointName),
							readReturn = epSchema.readReturn,
							state = getOrCreateBatchedRequestState(rid),
						}
					end
				end
			end
		end

		if clientReliableConnection ~= nil then
			pcall(function()
				clientReliableConnection:Disconnect()
			end)
			clientReliableConnection = nil
		end

		local function handleBatchedClientEventDecoded(
			entry: any,
			prevOff: number,
			okDec: boolean,
			decErr: any,
			newOff: number,
			newRi: number,
			newBudget: number,
			...: any
		): (boolean, number, number, number)
			if not okDec then
				logWarn(
					string.format(
						"[RoGrid] Dropped invalid client event '%s': %s",
						entry.remoteName,
						tostring(decErr)
					)
				)
				return false, prevOff, newRi, newBudget
			end
			local okCall, errCall = pcall(entry.handler, ...)
			if not okCall then
				logWarn(
					string.format(
						"[RoGrid] Error in client event handler '%s': %s",
						entry.remoteName,
						tostring(errCall)
					)
				)
			end
			return true, newOff, newRi, newBudget
		end

		local function handleBatchedReplyDecoded(
			entry: any,
			reqId: number,
			prevOff: number,
			okDec: boolean,
			decErr: any,
			newOff: number,
			newRi: number,
			newBudget: number,
			val: any
		): (boolean, number, number, number)
			if not okDec then
				logWarn(
					string.format(
						"[RoGrid] Invalid reply payload for request '%s': %s",
						entry.remoteName,
						tostring(decErr)
					)
				)
				resolvePendingRequest(entry.state, reqId, false, "Invalid reply payload from server")
				return false, prevOff, newRi, newBudget
			end
			resolvePendingRequest(entry.state, reqId, true, val)
			return true, newOff, newRi, newBudget
		end

		clientReliableConnection = reliableRemote.OnClientEvent:Connect(function(rawBuf: any, ...: any)
			if type(rawBuf) ~= "buffer" then
				return
			end
			local len = buffer.len(rawBuf)
			if len < 1 then
				return
			end
			local rc = select("#", ...)
			local refs: { any }? = if rc > 0 then table.pack(...) else nil
			local off = 0
			local ri = 0
			local budget = BATCH_ZERO_SIZE_BUDGET

			while off < len do
				local tag = buffer.readu8(rawBuf, off)
				off += 1
				if tag == BATCH_TAG_STATE then
					local okLen, stateLen, afterLen = Codec.readLenAt(rawBuf, off, len)
					if not okLen or afterLen + stateLen > len then
						logWarn("[RoGrid] Truncated embedded state delta in __RoGridReliable")
						return
					end
					if applyEmbeddedBinaryState ~= nil then
						local okSt, newRi =
							applyEmbeddedBinaryState(rawBuf, afterLen, afterLen + stateLen, refs, ri, rc)
						if not okSt then
							return
						end
						ri = newRi
					end
					off = afterLen + stateLen
					continue
				end

				local epId: number
				local runCount: number
				if tag <= 126 then
					epId = tag
					runCount = 1
				elseif tag == BATCH_TAG_EXT_SINGLE then
					local okId: boolean
					okId, epId, off = Codec.readLenAt(rawBuf, off, len)
					if not okId or epId < 1 then
						logWarn("[RoGrid] Malformed extended S->C batch id")
						return
					end
					runCount = 1
				elseif tag >= 129 and tag <= 254 then
					if off >= len then
						logWarn("[RoGrid] Truncated RLE S->C reliable batch")
						return
					end
					epId = tag - 128
					runCount = buffer.readu8(rawBuf, off)
					off += 1
					if runCount < 2 then
						logWarn("[RoGrid] Invalid RLE count in S->C reliable batch")
						return
					end
				elseif tag == BATCH_TAG_EXT_RLE then
					local okId: boolean
					okId, epId, off = Codec.readLenAt(rawBuf, off, len)
					if not okId or epId < 1 or off >= len then
						logWarn("[RoGrid] Malformed extended RLE S->C batch")
						return
					end
					runCount = buffer.readu8(rawBuf, off)
					off += 1
					if runCount < 2 then
						logWarn("[RoGrid] Invalid extended RLE count in S->C batch")
						return
					end
				else
					logWarn("[RoGrid] Unknown S->C reliable batch tag " .. tostring(tag))
					return
				end

				local entry = clientBatchById[epId]
				if entry == nil then
					logWarn("[RoGrid] Unknown S->C reliable batch endpoint id " .. tostring(epId))
					return
				end

				if entry.kind == "reply" then
					local readRet = entry.readReturn
					for _ = 1, runCount do
						local okH, reqId, isOk, afterHdr, errReason =
							Codec.readReplyHeaderAt(rawBuf, off, len)
						if not okH then
							logWarn("[RoGrid] Malformed batched reply header for " .. entry.remoteName)
							return
						end
						if isOk then
							if readRet ~= nil then
								local okStep: boolean
								okStep, off, ri, budget = handleBatchedReplyDecoded(
									entry,
									reqId,
									off,
									readRet(rawBuf, afterHdr, len, refs, ri, rc, budget)
								)
								if not okStep then
									return
								end
							else
								off = afterHdr
								resolvePendingRequest(entry.state, reqId, true, nil)
							end
						else
							off = afterHdr
							resolvePendingRequest(entry.state, reqId, false, errReason or "Internal server error")
						end
					end
				else
					local readArgs = entry.readArgs
					for _ = 1, runCount do
						local okStep: boolean
						okStep, off, ri, budget = handleBatchedClientEventDecoded(
							entry,
							off,
							readArgs(rawBuf, off, len, refs, ri, rc, budget)
						)
						if not okStep then
							return
						end
					end
				end
			end
		end)

		if clientHeartbeatConnection ~= nil then
			pcall(function()
				clientHeartbeatConnection:Disconnect()
			end)
			clientHeartbeatConnection = nil
		end
		local hb = getHeartbeat()
		if hb ~= nil then
			cachedHasHeartbeat = true
			clientHeartbeatConnection = hb:Connect(onClientHeartbeat)
		end
	end

	-- Hydrate replicated state via pull handshake on __RoGridState before any client code runs
	local hasAnyState = false
	if schema.state ~= nil then
		for _ in pairs(schema.state) do
			hasAnyState = true
			break
		end
	end
	if not hasAnyState and schema.playerState ~= nil then
		for _ in pairs(schema.playerState) do
			hasAnyState = true
			break
		end
	end
	if not hasAnyState and schema.savedState ~= nil then
		for _ in pairs(schema.savedState) do
			hasAnyState = true
			break
		end
	end
	if not hasAnyState and schema.mirrorState ~= nil then
		for _ in pairs(schema.mirrorState) do
			hasAnyState = true
			break
		end
	end
	if not hasAnyState and schema.publicMap ~= nil then
		for _ in pairs(schema.publicMap) do
			hasAnyState = true
			break
		end
	end
	if not hasAnyState and schema.privateMap ~= nil then
		for _ in pairs(schema.privateMap) do
			hasAnyState = true
			break
		end
	end

	if not hasAnyState then
		clientHydrated = true
		return
	end

	local stateRemote = root:WaitForChild(STATE_REMOTE_NAME)
	if stateClientConnection ~= nil then
		pcall(function()
			stateClientConnection:Disconnect()
		end)
		stateClientConnection = nil
	end

	local function notifyWatchers(storeKey: string, nextVal: any, prevVal: any)
		local mapView = clientMapViews[storeKey]
		if mapView ~= nil and mapView.onWireUpdate ~= nil then
			mapView.onWireUpdate(nextVal)
		end
		local list = clientWatchers[storeKey]
		if list == nil then
			return
		end
		local snapshotList = table.clone(list)
		local t = getTask()
		for _, cb in ipairs(snapshotList) do
			t.spawn(function()
				local ok, err = xpcall(function()
					cb(nextVal, prevVal)
				end, captureTraceback)
				if not ok then
					logWarn(
						string.format(
							"[RoGrid] Error in state watcher for '%s': %s",
							storeKey,
							tostring(err)
						)
					)
				end
			end)
		end
	end

	local function wakeManagedWaiters(key: string)
		local waiters = clientManagedWaiters[key]
		if waiters == nil then
			return
		end
		clientManagedWaiters[key] = nil
		local tWait = getTask()
		for _, waiter in ipairs(waiters) do
			if coroutine.status(waiter) == "suspended" then
				tWait.spawn(waiter)
			end
		end
	end

	local isBinaryState, clientStatesById, clientGlobalCount = buildBinaryStateTable(schema)
	if isBinaryState then
		local totalStates = #clientStatesById
		local pendingSnapId: number? = nil
		local pendingSnapBuf: buffer? = nil
		local pendingSnapTotal = 0
		local pendingSnapOff = 0
		local pendingDeltaId: number? = nil
		local pendingDeltaBuf: buffer? = nil
		local pendingDeltaTotal = 0
		local pendingDeltaOff = 0

		local function applyBinarySnapshot(buf: buffer, startOff: number, len: number, refs: { any }?, rc: number)
			local ok, err = pcall(function()
				local off = startOff
				local ri = 0
				local budget = STATE_DECODE_BUDGET
				local alreadyHydrated = clientHydrated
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
							if alreadyHydrated and not State.deepEqual(prevVal, frozen) then
								notifyWatchers("global:" .. st.key, frozen, prevVal)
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
								wakeManagedWaiters(st.key)
								if (not wasReady) or (alreadyHydrated and not State.deepEqual(prevVal, frozen)) then
									notifyWatchers("player:" .. st.key, frozen, prevVal)
								end
							elseif present == 0 then
								clientManagedReady[st.key] = false
								clientPlayerStore[st.key] = nil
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
							if alreadyHydrated and not State.deepEqual(prevVal, frozen) then
								notifyWatchers("player:" .. st.key, frozen, prevVal)
							end
						end
					end
				end
				if off ~= len then
					error("trailing bytes in state snapshot", 0)
				end
				if not clientHydrated then
					clientHydrated = true
					local waiters = table.clone(clientHydrationWaiters)
					table.clear(clientHydrationWaiters)
					local tWait = getTask()
					for _, waiter in ipairs(waiters) do
						if coroutine.status(waiter) == "suspended" then
							tWait.spawn(waiter)
						end
					end
				end
			end)
			if not ok then
				logWarn("[RoGrid] Failed to decode binary state snapshot: " .. tostring(err))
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
				if op == STATE_OP_DELTA_SINGLE then
					count = 1
				elseif op == STATE_OP_DELTA_BATCH then
					count, off = Codec.readLen(buf, off)
				else
					error("invalid state delta opcode", 0)
				end
				local ri = 0
				local budget = STATE_DECODE_BUDGET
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
						if subOp == MANAGED_DELTA_DETACH then
							clientManagedReady[st.key] = false
							clientPlayerStore[st.key] = nil
						elseif subOp == MANAGED_DELTA_ATTACH then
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
							wakeManagedWaiters(st.key)
							notifyWatchers("player:" .. st.key, frozen, prevVal)
						elseif subOp == MANAGED_DELTA_PATCH then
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
				logWarn("[RoGrid] Failed to apply binary state delta: " .. tostring(err))
			end
		end

		applyEmbeddedBinaryState = function(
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

			if op == STATE_OP_SNAPSHOT then
				pendingSnapBuf = nil
				pendingSnapId = nil
				pendingSnapTotal = 0
				pendingSnapOff = 0
				applyBinarySnapshot(rawBuf, 1, len, refs, rc)
			elseif op == STATE_OP_DELTA_SINGLE or op == STATE_OP_DELTA_BATCH then
				applyBinaryDelta(rawBuf, 0, len, refs, rc)
			elseif op == STATE_OP_SNAPSHOT_CHUNK then
				if len < 10 then
					return
				end
				local snapId = buffer.readu8(rawBuf, 1)
				local totalBytes = buffer.readu32(rawBuf, 2)
				local chunkOff = buffer.readu32(rawBuf, 6)
				local sliceLen = len - 10
				if totalBytes < 1 or totalBytes > STATE_MAX_BUFFER_BYTES or chunkOff + sliceLen > totalBytes then
					return
				end
				if chunkOff == 0 then
					pendingSnapId = snapId
					pendingSnapTotal = totalBytes
					pendingSnapOff = 0
					pendingSnapBuf = buffer.create(totalBytes)
				elseif pendingSnapBuf == nil or pendingSnapId ~= snapId or pendingSnapOff ~= chunkOff or pendingSnapTotal ~= totalBytes then
					return
				end
				buffer.copy(pendingSnapBuf :: buffer, chunkOff, rawBuf, 10, sliceLen)
				pendingSnapOff += sliceLen
				if pendingSnapOff == pendingSnapTotal then
					local fullBuf = pendingSnapBuf :: buffer
					local fullLen = pendingSnapTotal
					pendingSnapBuf = nil
					pendingSnapId = nil
					pendingSnapTotal = 0
					pendingSnapOff = 0
					if buffer.readu8(fullBuf, 0) == STATE_OP_SNAPSHOT then
						applyBinarySnapshot(fullBuf, 1, fullLen, refs, rc)
					end
				end
			elseif op == STATE_OP_DELTA_CHUNK then
				if not clientHydrated or len < 10 then
					return
				end
				local deltaId = buffer.readu8(rawBuf, 1)
				local totalBytes = buffer.readu32(rawBuf, 2)
				local chunkOff = buffer.readu32(rawBuf, 6)
				local sliceLen = len - 10
				if totalBytes < 1 or totalBytes > STATE_MAX_BUFFER_BYTES or chunkOff + sliceLen > totalBytes then
					return
				end
				if chunkOff == 0 then
					pendingDeltaId = deltaId
					pendingDeltaTotal = totalBytes
					pendingDeltaOff = 0
					pendingDeltaBuf = buffer.create(totalBytes)
				elseif pendingDeltaBuf == nil or pendingDeltaId ~= deltaId or pendingDeltaOff ~= chunkOff or pendingDeltaTotal ~= totalBytes then
					return
				end
				buffer.copy(pendingDeltaBuf :: buffer, chunkOff, rawBuf, 10, sliceLen)
				pendingDeltaOff += sliceLen
				if pendingDeltaOff == pendingDeltaTotal then
					local fullBuf = pendingDeltaBuf :: buffer
					local fullLen = pendingDeltaTotal
					pendingDeltaBuf = nil
					pendingDeltaId = nil
					pendingDeltaTotal = 0
					pendingDeltaOff = 0
					applyBinaryDelta(fullBuf, 0, fullLen, refs, rc)
				end
			end
		end)
	else
		stateClientConnection = stateRemote.OnClientEvent:Connect(function(msgType: any, payload: any)
			if msgType == "snapshot" and type(payload) == "table" then
				local alreadyHydrated = clientHydrated
				if type(payload.global) == "table" then
					for key, val in pairs(payload.global) do
						local prevVal = clientGlobalStore[key]
						local frozen = State.deepFreeze(State.deepClone(val))
						clientGlobalStore[key] = frozen
						if alreadyHydrated and not State.deepEqual(prevVal, frozen) then
							notifyWatchers("global:" .. key, frozen, prevVal)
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
							wakeManagedWaiters(key)
						end
						if (isManaged and not wasReady) or (alreadyHydrated and not State.deepEqual(prevVal, frozen)) then
							notifyWatchers("player:" .. key, frozen, prevVal)
						end
					end
				end
				if managedReadyMap ~= nil then
					for key, isReady in pairs(managedReadyMap) do
						if isReady == false then
							clientManagedReady[key] = false
							clientPlayerStore[key] = nil
						end
					end
				end
				if not clientHydrated then
					clientHydrated = true
					local waiters = table.clone(clientHydrationWaiters)
					table.clear(clientHydrationWaiters)
					local t = getTask()
					for _, waiter in ipairs(waiters) do
						if coroutine.status(waiter) == "suspended" then
							t.spawn(waiter)
						end
					end
				end
			elseif msgType == "delta" and type(payload) == "table" then
				-- Strictly ignore deltas arriving before initial snapshot hydration
				if not clientHydrated then
					return
				end
				for _, entry in ipairs(payload) do
					if type(entry) == "table" and type(entry.key) == "string" then
						if entry.managedOp == "detach" then
							clientManagedReady[entry.key] = false
							clientPlayerStore[entry.key] = nil
						elseif entry.managedOp == "attach" then
							local wasReady = clientManagedReady[entry.key] == true
							local prevVal = if wasReady then clientPlayerStore[entry.key] else nil
							local nextVal = State.deepFreeze(State.deepClone(entry.value))
							clientPlayerStore[entry.key] = nextVal
							clientManagedReady[entry.key] = true
							wakeManagedWaiters(entry.key)
							notifyWatchers("player:" .. entry.key, nextVal, prevVal)
						elseif entry.managedOp == "delta" and not clientManagedReady[entry.key] then
							logWarn(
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
	local t = getTask()
	local running = coroutine.running()
	local warnThread: thread? = t.delay(HYDRATION_WARN_TIMEOUT, function()
		if not clientHydrated then
			logWarn(
				"[RoGrid] Infinite yield possible waiting for initial replicated state snapshot from server"
			)
		end
	end)

	stateRemote:FireServer("hello")

	if not clientHydrated then
		local retryThread: thread? = t.spawn(function()
			while not clientHydrated do
				if t.wait ~= nil then
					t.wait(HYDRATION_RETRY_INTERVAL)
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

function internal.registerClientModule(
	modulePath: string,
	moduleTable: { [string]: any },
	schema: RuntimeSchema
)
	local moduleEndpoints = if schema.client ~= nil then schema.client[modulePath] else nil
	if moduleEndpoints == nil then
		logWarn(string.format("[RoGrid] No client endpoints in schema for module '%s'", modulePath))
		return
	end

	local replicatedStorage = getReplicatedStorage()
	local root = replicatedStorage:WaitForChild(ROOT_FOLDER_NAME)
	local clientFolder = root:WaitForChild(CLIENT_FOLDER_NAME)

	for endpointName, epSchema in pairs(moduleEndpoints) do
		local marker = moduleTable[endpointName]
		assert(
			type(marker) == "table"
				and marker.__rogrid_endpoint == true
				and type(marker.handler) == "function",
			string.format(
				"RoGrid client endpoint '%s::%s' is missing or not a valid RoGrid endpoint marker",
				modulePath,
				endpointName
			)
		)
		assert(
			marker.kind == epSchema.kind,
			string.format(
				"RoGrid client endpoint '%s::%s' kind mismatch: schema expects '%s', got '%s'",
				modulePath,
				endpointName,
				tostring(epSchema.kind),
				tostring(marker.kind)
			)
		)
		assert(
			marker.checks == nil,
			string.format(
				"RoGrid client endpoint '%s::%s' cannot declare server checks",
				modulePath,
				endpointName
			)
		)

		local remoteName = makeRemoteName(modulePath, endpointName)
		local handler: (...any) -> () = marker.handler
		local isBufferWire = epSchema.wire == "buffer"
		local validateArgs = epSchema.validateArgs
		local decodeArgs = epSchema.decodeArgs
		local epKind = epSchema.kind
		local epBatchId = if clientReliableBatchMode then epSchema.batchId else nil

		if epBatchId ~= nil and epSchema.readArgs ~= nil then
			clientBatchById[epBatchId] = {
				kind = "event",
				remoteName = remoteName,
				readArgs = epSchema.readArgs,
				handler = handler,
			}
		end

		if epBatchId ~= nil and isBufferWire then
			continue
		end

		local remote = clientFolder:WaitForChild(remoteName)

		if isBufferWire and decodeArgs ~= nil then
			local function dispatchClientDecoded(decOk: boolean, decErr: any, ...: any)
				if not decOk then
					logWarn(
						string.format(
							"[RoGrid] Dropped invalid client %s '%s': %s",
							epKind,
							remoteName,
							tostring(decErr)
						)
					)
					return
				end
				local ok, err = pcall(handler, ...)
				if not ok then
					logWarn(
						string.format(
							"[RoGrid] Error in client %s handler '%s': %s",
							epKind,
							remoteName,
							tostring(err)
						)
					)
				end
			end

			remote.OnClientEvent:Connect(function(...: any)
				dispatchClientDecoded(decodeArgs(...))
			end)
		elseif validateArgs ~= nil then
			remote.OnClientEvent:Connect(function(...: any)
				local argsOk, argsErr = validateArgs(...)
				if not argsOk then
					logWarn(
						string.format(
							"[RoGrid] Dropped invalid client %s '%s': %s",
							epKind,
							remoteName,
							tostring(argsErr)
						)
					)
					return
				end

				local ok, err = pcall(handler, ...)
				if not ok then
					logWarn(
						string.format(
							"[RoGrid] Error in client %s handler '%s': %s",
							epKind,
							remoteName,
							tostring(err)
						)
					)
				end
			end)
		else
			remote.OnClientEvent:Connect(function(...: any)
				local ok, err = pcall(handler, ...)
				if not ok then
					logWarn(
						string.format(
							"[RoGrid] Error in client %s handler '%s': %s",
							epKind,
							remoteName,
							tostring(err)
						)
					)
				end
			end)
		end
	end
end

function internal.createServerEventProxy(
	modulePath: string,
	endpointName: string,
	kind: EventKind,
	epSchema: ServerEndpointSchema?
): ServerEventProxy
	assert(
		kind == "event" or kind == "unreliable",
		"createServerEventProxy kind must be 'event' or 'unreliable'"
	)
	local remoteName = makeRemoteName(modulePath, endpointName)
	local isBufferWire = epSchema ~= nil and epSchema.wire == "buffer"
	local encodeArgs = if isBufferWire then (epSchema :: any).encodeArgs else nil
	local batchId = if kind == "event" and epSchema ~= nil then epSchema.batchId else nil
	local batchWriteArgs = if batchId ~= nil and epSchema ~= nil then epSchema.writeArgs else nil
	local batchHasRefs = if epSchema ~= nil then epSchema.hasRefs == true else false
	local staticSize = if epSchema ~= nil then epSchema.staticSize else nil
	local checkUnreliableSize = kind == "unreliable"
		and (staticSize == nil or staticSize >= Codec.UNRELIABLE_SEND_WARN_BYTES)
	local cachedRemote: any = nil
	local cachedGen = -1

	local function resolveRemote(): any
		if cachedRemote ~= nil and cachedGen == envGeneration then
			return cachedRemote
		end
		local root = getReplicatedStorage():WaitForChild(ROOT_FOLDER_NAME)
		local serverFolder = root:WaitForChild(SERVER_FOLDER_NAME)
		local r = serverFolder:WaitForChild(remoteName)
		cachedRemote = r
		cachedGen = envGeneration
		if injectedEnv == nil then
			pcall(function()
				r.Destroying:Once(function()
					if cachedRemote == r then
						cachedRemote = nil
					end
				end)
			end)
		end
		return r
	end

	if batchId ~= nil and batchWriteArgs ~= nil then
		local epId: number = batchId
		local writeFn = batchWriteArgs
		if not isBufferWire then
			-- Adaptive N=1 native fast path for `standard`-wire reliable events; promotes to binary RLE batch on N>=2!
			return table.freeze({
				fire = function(...: any)
					if clientBatch.mode == 0 then
						local remote = if cachedRemote ~= nil and cachedGen == envGeneration
							then cachedRemote
							else resolveRemote()
						local n = select("#", ...)
						clientBatch.mode = 1
						clientBatch.singleRemote = remote
						clientBatch.singleEp = epSchema
						clientBatch.singleArgCount = n
						if n == 1 then
							local a1 = ...
							clientBatch.singleArg1 = a1
							clientBatch.singleArgs = nil
						elseif n > 1 then
							clientBatch.singleArg1 = nil
							clientBatch.singleArgs = table.pack(...)
						else
							clientBatch.singleArg1 = nil
							clientBatch.singleArgs = nil
						end
						clientBatch.msgCount = 1
						if not cachedHasHeartbeat then
							flushClientBatch()
						end
						return
					end
					local ok, err = appendEncodedToBatch(
						clientBatch,
						epId,
						batchHasRefs,
						writeFn,
						clientMaxPacketBytes,
						clientMaxBatchMessages,
						flushClientBatch,
						flushClientSingleStandard,
						...
					)
					if not ok then
						error(
							string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)),
							2
						)
					end
					if not cachedHasHeartbeat then
						flushClientBatch()
					end
				end,
			})
		end

		return table.freeze({
			fire = function(...: any)
				local s = clientBatch
				if
					not batchHasRefs
					and s.mode == 2
					and s.lastEpId == epId
					and s.lastRunCount >= 2
					and s.lastRunCount < 255
					and s.msgCount < clientMaxBatchMessages
				then
					local okFast, bOrErr, newOff = writeFn(s.buf, s.off, nil, 0, clientMaxPacketBytes, ...)
					if okFast then
						s.buf = bOrErr :: buffer
						s.cap = buffer.len(s.buf)
						s.off = newOff
						s.msgCount += 1
						local nextRun = s.lastRunCount + 1
						s.lastRunCount = nextRun
						buffer.writeu8(s.buf, s.lastPayloadOff, nextRun)
						return
					end
				end
				local ok, err = appendEncodedToBatch(
					s,
					epId,
					batchHasRefs,
					writeFn,
					clientMaxPacketBytes,
					clientMaxBatchMessages,
					flushClientBatch,
					flushClientSingleStandard,
					...
				)
				if not ok then
					error(
						string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)),
						2
					)
				end
				if not cachedHasHeartbeat then
					flushClientBatch()
				end
			end,
		})
	end

	if encodeArgs ~= nil then
		return table.freeze({
			fire = function(...: any)
				local ok, bufOrErr, refs, refCount = encodeArgs(...)
				if not ok then
					error(
						string.format(
							"RoGrid: failed to encode '%s': %s",
							remoteName,
							tostring(bufOrErr)
						),
						2
					)
				end
				if checkUnreliableSize then
					warnUnreliableSize(remoteName, bufOrErr)
				end
				local remote = if cachedRemote ~= nil and cachedGen == envGeneration
					then cachedRemote
					else resolveRemote()
				if bufOrErr == nil then
					remote:FireServer()
				elseif refCount == nil or refCount == 0 or refs == nil then
					remote:FireServer(bufOrErr)
				else
					remote:FireServer(bufOrErr, table.unpack(refs, 1, refCount))
				end
			end,
		})
	end

	return table.freeze({
		fire = function(...: any)
			local remote = if cachedRemote ~= nil and cachedGen == envGeneration
				then cachedRemote
				else resolveRemote()
			remote:FireServer(...)
		end,
	})
end

function internal.createServerRequestProxy(
	modulePath: string,
	endpointName: string,
	epSchema: ServerEndpointSchema?
): ServerRequestProxy
	local remoteName = makeRemoteName(modulePath, endpointName)
	local isBufferWire = epSchema ~= nil and epSchema.wire == "buffer"
	local batchId = if epSchema ~= nil then epSchema.batchId else nil
	local replyBatchId = if epSchema ~= nil then epSchema.replyBatchId else nil
	local batchWriteArgs = if batchId ~= nil and epSchema ~= nil then epSchema.writeArgs else nil
	local batchHasRefs = if epSchema ~= nil then epSchema.hasRefs == true else false
	local encodeArgs = if isBufferWire then (epSchema :: any).encodeArgs else nil
	local encodeRequest = if isBufferWire then (epSchema :: any).encodeRequest else nil
	local maxReqBytes = if epSchema ~= nil and epSchema.maxBytes ~= nil
		then epSchema.maxBytes
		else Codec.MAX_RELIABLE_BYTES
	local cachedRemote: any = nil
	local cachedState: RequestRemoteState? = nil
	local cachedGen = -1

	if batchId ~= nil and replyBatchId ~= nil and batchWriteArgs ~= nil then
		local epId: number = batchId
		local rId: number = replyBatchId
		local writeFn = batchWriteArgs
		local curReqId = 0

		local function writeReqPayload(
			buf: buffer,
			off: number,
			refs: { any }?,
			rc: number,
			maxB: number,
			...: any
		): (boolean, any, number, number)
			local id = curReqId
			local afterId: number
			if id < 254 then
				if off + 1 > maxB then
					return false, "request exceeds max packet size", off, rc
				end
				if off + 1 > buffer.len(buf) then
					buf = Codec.grow(buf, off + 1, maxB)
				end
				buffer.writeu8(buf, off, id)
				afterId = off + 1
			elseif id < 65536 then
				if off + 3 > maxB then
					return false, "request exceeds max packet size", off, rc
				end
				if off + 3 > buffer.len(buf) then
					buf = Codec.grow(buf, off + 3, maxB)
				end
				buffer.writeu8(buf, off, 254)
				buffer.writeu16(buf, off + 1, id)
				afterId = off + 3
			else
				if off + 5 > maxB then
					return false, "request exceeds max packet size", off, rc
				end
				if off + 5 > buffer.len(buf) then
					buf = Codec.grow(buf, off + 5, maxB)
				end
				buffer.writeu8(buf, off, 255)
				buffer.writeu32(buf, off + 1, id)
				afterId = off + 5
			end
			return writeFn(buf, afterId, refs, rc, maxB, ...)
		end

		local function invokeBatched(timeoutSeconds: number?, ...: any): any
			local state: RequestRemoteState
			if cachedState ~= nil and cachedGen == envGeneration then
				state = cachedState
			else
				state = getOrCreateBatchedRequestState(rId)
				cachedState = state
				cachedGen = envGeneration
			end

			local requestId = allocRequestId(state)
			curReqId = requestId
			local okEnc, encErr = appendEncodedToBatch(
				clientBatch,
				epId,
				batchHasRefs,
				writeReqPayload,
				maxReqBytes,
				clientMaxBatchMessages,
				flushClientBatch,
				flushClientSingleStandard,
				...
			)
			if not okEnc then
				error(
					string.format("RoGrid: failed to encode request '%s': %s", remoteName, tostring(encErr)),
					3
				)
			end

			state.pendingThreads[requestId] = coroutine.running()
			if timeoutSeconds ~= nil then
				local t = getTask()
				state.pendingTimeouts[requestId] = t.delay(timeoutSeconds, function()
					state.pendingTimeouts[requestId] = nil
					resolvePendingRequest(state, requestId, false, "RoGrid request timed out")
				end)
			end

			if not cachedHasHeartbeat then
				flushClientBatch()
			end

			local ok: boolean
			local payload: any
			if state.syncDone[requestId] then
				ok = state.syncOk[requestId]
				payload = state.syncPayload[requestId]
				state.syncDone[requestId] = nil
				state.syncOk[requestId] = nil
				state.syncPayload[requestId] = nil
			else
				ok, payload = coroutine.yield()
			end

			if not ok then
				error(payload, 3)
			end
			return payload
		end

		return table.freeze({
			invoke = function(...: any): any
				return invokeBatched(nil, ...)
			end,
			invokeWithTimeout = function(timeout: number, ...: any): any
				if type(timeout) ~= "number" or timeout * 0 ~= 0 or timeout <= 0 then
					error("invokeWithTimeout expects a positive finite timeout in seconds", 2)
				end
				return invokeBatched(timeout, ...)
			end,
		})
	end

	local function resolveRemoteAndState(): (any, RequestRemoteState)
		if cachedRemote ~= nil and cachedState ~= nil and cachedGen == envGeneration then
			return cachedRemote, cachedState
		end
		local root = getReplicatedStorage():WaitForChild(ROOT_FOLDER_NAME)
		local serverFolder = root:WaitForChild(SERVER_FOLDER_NAME)
		local r = serverFolder:WaitForChild(remoteName)
		local st = getOrCreateRequestState(r, epSchema)
		cachedRemote = r
		cachedState = st
		cachedGen = envGeneration
		if injectedEnv == nil then
			pcall(function()
				r.Destroying:Once(function()
					if cachedRemote == r then
						cachedRemote = nil
						cachedState = nil
					end
				end)
			end)
		end
		return r, st
	end

	local invokeInternal: (timeoutSeconds: number?, ...any) -> any
	if isBufferWire then
		local codecEncodeRequestEnvelope = Codec.encodeRequestEnvelope
		invokeInternal = function(timeoutSeconds: number?, ...: any): any
			local remote: any
			local state: RequestRemoteState
			if cachedRemote ~= nil and cachedState ~= nil and cachedGen == envGeneration then
				remote = cachedRemote
				state = cachedState
			else
				remote, state = resolveRemoteAndState()
			end

			local requestId = allocRequestId(state)
			local envBuf: buffer
			local encRefs: { any }? = nil
			local encRefCount: number? = 0

			if encodeRequest ~= nil then
				local okEnc, bufOrErr, refs, rc = encodeRequest(requestId, ...)
				if not okEnc then
					error(
						string.format(
							"RoGrid: failed to encode request '%s': %s",
							remoteName,
							tostring(bufOrErr)
						),
						3
					)
				end
				envBuf = bufOrErr :: buffer
				encRefs = refs
				encRefCount = rc
			else
				local encBuf: buffer? = nil
				if encodeArgs ~= nil then
					local okEnc, bufOrErr, refs, rc = encodeArgs(...)
					if not okEnc then
						error(
							string.format(
								"RoGrid: failed to encode request '%s': %s",
								remoteName,
								tostring(bufOrErr)
							),
							3
						)
					end
					encBuf = bufOrErr
					encRefs = refs
					encRefCount = rc
				end
				local envOk, envOrErr = pcall(codecEncodeRequestEnvelope, requestId, encBuf, maxReqBytes)
				if not envOk then
					error(
						string.format(
							"RoGrid: failed to encode request '%s': %s",
							remoteName,
							tostring(envOrErr)
						),
						3
					)
				end
				envBuf = envOrErr :: buffer
			end

			state.pendingThreads[requestId] = coroutine.running()

			if timeoutSeconds ~= nil then
				local t = getTask()
				state.pendingTimeouts[requestId] = t.delay(timeoutSeconds, function()
					state.pendingTimeouts[requestId] = nil
					resolvePendingRequest(state, requestId, false, "RoGrid request timed out")
				end)
			end

			if encRefCount == nil or encRefCount == 0 or encRefs == nil then
				remote:FireServer(envBuf)
			else
				remote:FireServer(envBuf, table.unpack(encRefs, 1, encRefCount))
			end

			local ok: boolean
			local payload: any
			if state.syncDone[requestId] then
				ok = state.syncOk[requestId]
				payload = state.syncPayload[requestId]
				state.syncDone[requestId] = nil
				state.syncOk[requestId] = nil
				state.syncPayload[requestId] = nil
			else
				ok, payload = coroutine.yield()
			end

			if not ok then
				error(payload, 3)
			end
			return payload
		end
	else
		invokeInternal = function(timeoutSeconds: number?, ...: any): any
			local remote: any
			local state: RequestRemoteState
			if cachedRemote ~= nil and cachedState ~= nil and cachedGen == envGeneration then
				remote = cachedRemote
				state = cachedState
			else
				remote, state = resolveRemoteAndState()
			end

			local requestId = allocRequestId(state)
			state.pendingThreads[requestId] = coroutine.running()

			if timeoutSeconds ~= nil then
				local t = getTask()
				state.pendingTimeouts[requestId] = t.delay(timeoutSeconds, function()
					state.pendingTimeouts[requestId] = nil
					resolvePendingRequest(state, requestId, false, "RoGrid request timed out")
				end)
			end

			remote:FireServer(requestId, ...)

			local ok: boolean
			local payload: any
			if state.syncDone[requestId] then
				ok = state.syncOk[requestId]
				payload = state.syncPayload[requestId]
				state.syncDone[requestId] = nil
				state.syncOk[requestId] = nil
				state.syncPayload[requestId] = nil
			else
				ok, payload = coroutine.yield()
			end

			if not ok then
				error(payload, 3)
			end
			return payload
		end
	end

	return table.freeze({
		invoke = function(...: any): any
			return invokeInternal(nil, ...)
		end,
		invokeWithTimeout = function(timeout: number, ...: any): any
			if
				type(timeout) ~= "number"
				or timeout * 0 ~= 0
				or timeout <= 0
			then
				error("invokeWithTimeout expects a positive finite timeout in seconds", 2)
			end
			return invokeInternal(timeout, ...)
		end,
	})
end

function internal.createClientEventProxy(
	modulePath: string,
	endpointName: string,
	kind: EventKind,
	epSchema: ClientEndpointSchema?
): ClientEventProxy
	assert(
		kind == "event" or kind == "unreliable",
		"createClientEventProxy kind must be 'event' or 'unreliable'"
	)
	local remoteName = makeRemoteName(modulePath, endpointName)
	local isBufferWire = epSchema ~= nil and epSchema.wire == "buffer"
	local encodeArgs = if isBufferWire then (epSchema :: any).encodeArgs else nil
	local staticSize = if epSchema ~= nil then epSchema.staticSize else nil
	local checkUnreliableSize = kind == "unreliable"
		and (staticSize == nil or staticSize >= Codec.UNRELIABLE_SEND_WARN_BYTES)
	local isReliable = kind == "event"
	local batchId = if isReliable and epSchema ~= nil then epSchema.batchId else nil
	local batchWriteArgs = if batchId ~= nil and epSchema ~= nil then epSchema.writeArgs else nil
	local batchHasRefs = if epSchema ~= nil then epSchema.hasRefs == true else false
	local cachedRemote: any = nil
	local cachedGen = -1

	local function resolveRemote(): any
		if cachedRemote ~= nil and cachedGen == envGeneration then
			return cachedRemote
		end
		local root = getReplicatedStorage():FindFirstChild(ROOT_FOLDER_NAME)
		assert(root ~= nil, "RoGrid server not initialized: __RoGridNet not found")
		local clientFolder = root:FindFirstChild(CLIENT_FOLDER_NAME)
		assert(clientFolder ~= nil, "RoGrid server not initialized: __RoGridNet.Client not found")
		local remote = clientFolder:FindFirstChild(remoteName)
		assert(remote ~= nil, "RoGrid client remote not found: " .. remoteName)
		cachedRemote = remote
		cachedGen = envGeneration
		if injectedEnv == nil then
			pcall(function()
				remote.Destroying:Once(function()
					if cachedRemote == remote then
						cachedRemote = nil
					end
				end)
			end)
		end
		return remote
	end

	if batchId ~= nil and batchWriteArgs ~= nil then
		local epId: number = batchId
		local writeFn = batchWriteArgs
		return table.freeze({
			fire = function(player: any, ...: any)
				if anyGlobalDirty or anyPlayerDirty then
					if anyPlayerDirty then
						flushStates()
					else
						syncStateBeforeGlobalReliable()
					end
				end
				local s = getOrCreatePlayerBatch(player)
				local exactBytes: number? = nil
				if not isBufferWire and s.mode == 0 then
					local remote = if cachedRemote ~= nil and cachedGen == envGeneration
						then cachedRemote
						else resolveRemote()
					local n = select("#", ...)
					s.mode = 1
					s.singleRemote = remote
					s.singleEp = epSchema
					s.singleArgCount = n
					if n == 1 then
						local a1 = ...
						s.singleArg1 = a1
						s.singleArgs = nil
					elseif n > 1 then
						s.singleArg1 = nil
						s.singleArgs = table.pack(...)
					else
						s.singleArg1 = nil
						s.singleArgs = nil
					end
					s.msgCount = 1
				else
					local prevFlushPlayer = activeFlushPlayer
					activeFlushPlayer = player
					local ok, err, writtenBytes = appendEncodedToBatch(
						s,
						epId,
						batchHasRefs,
						writeFn,
						serverMaxPacketBytes,
						BATCH_SERVER_MAX_MSGS,
						flushActivePlayerBatch,
						flushActivePlayerSingle,
						...
					)
					activeFlushPlayer = prevFlushPlayer
					if not ok then
						error(
							string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)),
							2
						)
					end
					exactBytes = writtenBytes
				end
				local inspector = activeInspector
				if inspector ~= nil then
					if not inspector.recordBurstOk(remoteName, kind, nil, exactBytes, ...) then
						inspector.recordS2C(
							modulePath,
							endpointName,
							kind,
							"fire",
							player,
							table.pack(...),
							remoteName,
							exactBytes
						)
					end
				end
				if not cachedHasHeartbeat then
					flushServerAll()
				end
			end,
			fireAll = function(...: any)
				if
					#serverDirtyPlayers == 0
					and not anyGlobalDirty
					and not anyPlayerDirty
					and activeInspector == nil
					and not batchHasRefs
				then
					local s = serverGlobalBatch
					if
						s.mode == 2
						and s.lastEpId == epId
						and s.lastRunCount >= 2
						and s.lastRunCount < 255
						and s.msgCount < BATCH_SERVER_MAX_MSGS
					then
						local okFast, bOrErr, newOff =
							writeFn(s.buf, s.off, nil, 0, serverMaxPacketBytes, ...)
						if okFast then
							s.buf = bOrErr :: buffer
							s.cap = buffer.len(s.buf)
							s.off = newOff
							s.msgCount += 1
							local nextRun = s.lastRunCount + 1
							s.lastRunCount = nextRun
							buffer.writeu8(s.buf, s.lastPayloadOff, nextRun)
							return
						end
					end
				end
				-- Causal FIFO fence: if per-player writes are already queued, flush them before a new global broadcast.
				if #serverDirtyPlayers > 0 then
					flushServerReliableBatches()
				end
				if anyGlobalDirty or anyPlayerDirty then
					syncStateBeforeGlobalReliable()
				end
				local exactBytes: number? = nil
				if not isBufferWire and serverGlobalBatch.mode == 0 then
					local remote = if cachedRemote ~= nil and cachedGen == envGeneration
						then cachedRemote
						else resolveRemote()
					local n = select("#", ...)
					serverGlobalBatch.mode = 1
					serverGlobalBatch.singleRemote = remote
					serverGlobalBatch.singleEp = epSchema
					serverGlobalBatch.singleArgCount = n
					if n == 1 then
						local a1 = ...
						serverGlobalBatch.singleArg1 = a1
						serverGlobalBatch.singleArgs = nil
					elseif n > 1 then
						serverGlobalBatch.singleArg1 = nil
						serverGlobalBatch.singleArgs = table.pack(...)
					else
						serverGlobalBatch.singleArg1 = nil
						serverGlobalBatch.singleArgs = nil
					end
					serverGlobalBatch.msgCount = 1
				else
					local ok, err, writtenBytes = appendEncodedToBatch(
						serverGlobalBatch,
						epId,
						batchHasRefs,
						writeFn,
						serverMaxPacketBytes,
						BATCH_SERVER_MAX_MSGS,
						flushServerGlobalBatch,
						flushServerGlobalSingleStandard,
						...
					)
					if not ok then
						error(
							string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)),
							2
						)
					end
					exactBytes = writtenBytes
				end
				local inspector = activeInspector
				if inspector ~= nil then
					if not inspector.recordBurstOk(remoteName, kind, nil, exactBytes, ...) then
						local count = 0
						pcall(function()
							count = #getPlayers():GetPlayers()
						end)
						inspector.recordS2C(
							modulePath,
							endpointName,
							kind,
							string.format("All (%d)", count),
							nil,
							table.pack(...),
							remoteName,
							exactBytes
						)
					end
				end
				if not cachedHasHeartbeat then
					flushServerAll()
				end
			end,
			fireExcept = function(excludedPlayer: any, ...: any)
				if anyGlobalDirty or anyPlayerDirty then
					if anyPlayerDirty then
						flushStates()
					else
						syncStateBeforeGlobalReliable()
					end
				end
				local scratch = Codec.acquireScratch()
				local refs: { any }? = if batchHasRefs then {} else nil
				local okEnc, bOrErr, sliceLen, sliceRc =
					writeFn(scratch, 0, refs, 0, serverMaxPacketBytes, ...)
				if not okEnc then
					Codec.releaseScratch(scratch)
					error(
						string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(bOrErr)),
						2
					)
				end
				local encodedBuf = bOrErr :: buffer
				local players = getPlayers():GetPlayers()
				local sentCount = 0
				local prevFlushPlayer = activeFlushPlayer
				for i = 1, #players do
					local player = players[i]
					if player ~= excludedPlayer then
						sentCount += 1
						local s = getOrCreatePlayerBatch(player)
						activeFlushPlayer = player
						appendPreEncodedSliceToBatch(
							s,
							epId,
							encodedBuf,
							sliceLen,
							refs,
							sliceRc,
							serverMaxPacketBytes,
							BATCH_SERVER_MAX_MSGS,
							flushActivePlayerBatch,
							flushActivePlayerSingle
						)
					end
				end
				activeFlushPlayer = prevFlushPlayer
				Codec.releaseScratch(encodedBuf)
				local inspector = activeInspector
				if inspector ~= nil then
					if not inspector.recordBurstOk(remoteName, kind, nil, sliceLen) then
						inspector.recordS2C(
							modulePath,
							endpointName,
							kind,
							string.format("Except (%d)", sentCount),
							nil,
							table.pack(...),
							remoteName,
							sliceLen
						)
					end
				end
				if not cachedHasHeartbeat then
					flushServerAll()
				end
			end,
			fireList = function(players: { any }, ...: any)
				if anyGlobalDirty or anyPlayerDirty then
					if anyPlayerDirty then
						flushStates()
					else
						syncStateBeforeGlobalReliable()
					end
				end
				local scratch = Codec.acquireScratch()
				local refs: { any }? = if batchHasRefs then {} else nil
				local okEnc, bOrErr, sliceLen, sliceRc =
					writeFn(scratch, 0, refs, 0, serverMaxPacketBytes, ...)
				if not okEnc then
					Codec.releaseScratch(scratch)
					error(
						string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(bOrErr)),
						2
					)
				end
				local encodedBuf = bOrErr :: buffer
				local prevFlushPlayer = activeFlushPlayer
				for i = 1, #players do
					local player = players[i]
					local s = getOrCreatePlayerBatch(player)
					activeFlushPlayer = player
					appendPreEncodedSliceToBatch(
						s,
						epId,
						encodedBuf,
						sliceLen,
						refs,
						sliceRc,
						serverMaxPacketBytes,
						BATCH_SERVER_MAX_MSGS,
						flushActivePlayerBatch,
						flushActivePlayerSingle
					)
				end
				activeFlushPlayer = prevFlushPlayer
				Codec.releaseScratch(encodedBuf)
				local inspector = activeInspector
				if inspector ~= nil then
					if not inspector.recordBurstOk(remoteName, kind, nil, sliceLen) then
						inspector.recordS2C(
							modulePath,
							endpointName,
							kind,
							string.format("List (%d)", #players),
							nil,
							table.pack(...),
							remoteName,
							sliceLen
						)
					end
				end
				if not cachedHasHeartbeat then
					flushServerAll()
				end
			end,
		})
	end

	if encodeArgs ~= nil then
		local function encodeS2COrThrow(...: any): (buffer?, { any }?, number?)
			local ok, bufOrErr, refs, refCount = encodeArgs(...)
			if not ok then
				error(
					string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(bufOrErr)),
					3
				)
			end
			if checkUnreliableSize then
				warnUnreliableSize(remoteName, bufOrErr)
			end
			return bufOrErr, refs, refCount
		end

		return table.freeze({
			fire = function(player: any, ...: any)
				local buf, refs, refCount = encodeS2COrThrow(...)
				if isReliable and (anyGlobalDirty or anyPlayerDirty) then
					flushStates()
				end
				local inspector = activeInspector
				if inspector ~= nil then
					local exactBytes = if buf ~= nil then buffer.len(buf) else 0
					if not inspector.recordBurstOk(remoteName, kind, nil, exactBytes) then
						inspector.recordS2C(
							modulePath,
							endpointName,
							kind,
							"fire",
							player,
							table.pack(...),
							remoteName,
							exactBytes
						)
					end
				end
				local remote = if cachedRemote ~= nil and cachedGen == envGeneration
					then cachedRemote
					else resolveRemote()
				if buf == nil then
					remote:FireClient(player)
				elseif refCount == nil or refCount == 0 or refs == nil then
					remote:FireClient(player, buf)
				else
					remote:FireClient(player, buf, table.unpack(refs, 1, refCount))
				end
			end,
			fireAll = function(...: any)
				local buf, refs, refCount = encodeS2COrThrow(...)
				if isReliable and (anyGlobalDirty or anyPlayerDirty) then
					flushStates()
				end
				local inspector = activeInspector
				if inspector ~= nil then
					local exactBytes = if buf ~= nil then buffer.len(buf) else 0
					if not inspector.recordBurstOk(remoteName, kind, nil, exactBytes) then
						local count = 0
						pcall(function()
							count = #getPlayers():GetPlayers()
						end)
						inspector.recordS2C(
							modulePath,
							endpointName,
							kind,
							string.format("All (%d)", count),
							nil,
							table.pack(...),
							remoteName,
							exactBytes
						)
					end
				end
				local remote = if cachedRemote ~= nil and cachedGen == envGeneration
					then cachedRemote
					else resolveRemote()
				if buf == nil then
					remote:FireAllClients()
				elseif refCount == nil or refCount == 0 or refs == nil then
					remote:FireAllClients(buf)
				else
					remote:FireAllClients(buf, table.unpack(refs, 1, refCount))
				end
			end,
			fireExcept = function(excludedPlayer: any, ...: any)
				local buf, refs, refCount = encodeS2COrThrow(...)
				if isReliable and (anyGlobalDirty or anyPlayerDirty) then
					flushStates()
				end
				local remote = if cachedRemote ~= nil and cachedGen == envGeneration
					then cachedRemote
					else resolveRemote()
				local players = getPlayers():GetPlayers()
				local sentCount = 0
				for i = 1, #players do
					local player = players[i]
					if player ~= excludedPlayer then
						sentCount += 1
						fireClientPacked(remote, player, buf, refs, refCount)
					end
				end
				local inspector = activeInspector
				if inspector ~= nil then
					local exactBytes = if buf ~= nil then buffer.len(buf) else 0
					if not inspector.recordBurstOk(remoteName, kind, nil, exactBytes) then
						inspector.recordS2C(
							modulePath,
							endpointName,
							kind,
							string.format("Except (%d)", sentCount),
							nil,
							table.pack(...),
							remoteName,
							exactBytes
						)
					end
				end
			end,
			fireList = function(players: { any }, ...: any)
				local buf, refs, refCount = encodeS2COrThrow(...)
				if isReliable and (anyGlobalDirty or anyPlayerDirty) then
					flushStates()
				end
				local remote = if cachedRemote ~= nil and cachedGen == envGeneration
					then cachedRemote
					else resolveRemote()
				for i = 1, #players do
					fireClientPacked(remote, players[i], buf, refs, refCount)
				end
				local inspector = activeInspector
				if inspector ~= nil then
					local exactBytes = if buf ~= nil then buffer.len(buf) else 0
					if not inspector.recordBurstOk(remoteName, kind, nil, exactBytes) then
						inspector.recordS2C(
							modulePath,
							endpointName,
							kind,
							string.format("List (%d)", #players),
							nil,
							table.pack(...),
							remoteName,
							exactBytes
						)
					end
				end
			end,
		})
	end

	return table.freeze({
		fire = function(player: any, ...: any)
			if isReliable and (anyGlobalDirty or anyPlayerDirty) then
				flushStates()
			end
			local inspector = activeInspector
			if inspector ~= nil then
				if not inspector.recordBurstOk(remoteName, kind, nil, nil, ...) then
					inspector.recordS2C(modulePath, endpointName, kind, "fire", player, table.pack(...), remoteName)
				end
			end
			local remote = if cachedRemote ~= nil and cachedGen == envGeneration
				then cachedRemote
				else resolveRemote()
			remote:FireClient(player, ...)
		end,
		fireAll = function(...: any)
			if isReliable and (anyGlobalDirty or anyPlayerDirty) then
				flushStates()
			end
			local inspector = activeInspector
			if inspector ~= nil then
				if not inspector.recordBurstOk(remoteName, kind, nil, nil, ...) then
					local count = 0
					pcall(function()
						count = #getPlayers():GetPlayers()
					end)
					inspector.recordS2C(
						modulePath,
						endpointName,
						kind,
						string.format("All (%d)", count),
						nil,
						table.pack(...),
						remoteName
					)
				end
			end
			local remote = if cachedRemote ~= nil and cachedGen == envGeneration
				then cachedRemote
				else resolveRemote()
			remote:FireAllClients(...)
		end,
		fireExcept = function(excludedPlayer: any, ...: any)
			if isReliable and (anyGlobalDirty or anyPlayerDirty) then
				flushStates()
			end
			local remote = if cachedRemote ~= nil and cachedGen == envGeneration
				then cachedRemote
				else resolveRemote()
			local players = getPlayers():GetPlayers()
			local sentCount = 0
			for i = 1, #players do
				local player = players[i]
				if player ~= excludedPlayer then
					sentCount += 1
					remote:FireClient(player, ...)
				end
			end
			local inspector = activeInspector
			if inspector ~= nil then
				if not inspector.recordBurstOk(remoteName, kind, nil, nil, ...) then
					inspector.recordS2C(
						modulePath,
						endpointName,
						kind,
						string.format("Except (%d)", sentCount),
						nil,
						table.pack(...),
						remoteName
					)
				end
			end
		end,
		fireList = function(players: { any }, ...: any)
			if isReliable and (anyGlobalDirty or anyPlayerDirty) then
				flushStates()
			end
			local remote = if cachedRemote ~= nil and cachedGen == envGeneration
				then cachedRemote
				else resolveRemote()
			for i = 1, #players do
				remote:FireClient(players[i], ...)
			end
			local inspector = activeInspector
			if inspector ~= nil then
				if not inspector.recordBurstOk(remoteName, kind, nil, nil, ...) then
					inspector.recordS2C(
						modulePath,
						endpointName,
						kind,
						string.format("List (%d)", #players),
						nil,
						table.pack(...),
						remoteName
					)
				end
			end
		end,
	})
end

local function waitForClientHydration()
	if clientHydrated then
		return
	end
	local t = getTask()
	local running = coroutine.running()
	local warnThread: thread? = t.delay(HYDRATION_WARN_TIMEOUT, function()
		if not clientHydrated then
			logWarn(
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

local function createClientStateProxy(
	scope: "global" | "player",
	modulePath: string,
	stateName: string
): ClientStateProxy<any>
	local key = makeRemoteName(modulePath, stateName)
	local watchKey = scope .. ":" .. key
	local store = if scope == "player" then clientPlayerStore else clientGlobalStore

	return table.freeze({
		get = function(): any
			waitForClientHydration()
			return store[key]
		end,
		watch = function(fn: (value: any, previous: any?) -> ()): StateConnection
			assert(type(fn) == "function", "RoGrid: state.watch expects a callback function")
			waitForClientHydration()

			local list = clientWatchers[watchKey]
			if list == nil then
				list = {}
				clientWatchers[watchKey] = list
			end
			table.insert(list, fn)

			-- Fire immediately once with `(currentValue, nil)`
			local currentValue = store[key]
			local ok, err = xpcall(function()
				fn(currentValue, nil)
			end, captureTraceback)
			if not ok then
				logWarn(
					string.format(
						"[RoGrid] Error in initial state watcher for '%s': %s",
						watchKey,
						tostring(err)
					)
				)
			end

			local disconnected = false
			return table.freeze({
				Disconnect = function(_self: any)
					if disconnected then
						return
					end
					disconnected = true
					local currentList = clientWatchers[watchKey]
					if currentList ~= nil then
						local idx = table.find(currentList, fn)
						if idx ~= nil then
							table.remove(currentList, idx)
						end
					end
				end,
			})
		end,
	})
end

function internal.createGlobalStateProxy(
	modulePath: string,
	stateName: string
): ClientStateProxy<any>
	return createClientStateProxy("global", modulePath, stateName)
end

function internal.createPlayerStateProxy(
	modulePath: string,
	stateName: string
): ClientStateProxy<any>
	return createClientStateProxy("player", modulePath, stateName)
end

local function waitForManagedStateReady(key: string)
	waitForClientHydration()
	if clientManagedReady[key] then
		return
	end
	local t = getTask()
	local running = coroutine.running()
	local warnThread: thread? = t.delay(HYDRATION_WARN_TIMEOUT, function()
		if not clientManagedReady[key] then
			logWarn(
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

function internal.createManagedStateProxy(
	modulePath: string,
	stateName: string
): ClientManagedStateProxy<any>
	local key = makeRemoteName(modulePath, stateName)
	local watchKey = "player:" .. key
	local proxy: any = {}

	function proxy.isReady(): boolean
		return clientHydrated and clientManagedReady[key] == true
	end

	function proxy.get(): any
		waitForManagedStateReady(key)
		return clientPlayerStore[key]
	end

	function proxy.watch(fn: (value: any, previous: any?) -> ()): StateConnection
		if (fn :: any) == proxy then
			error(
				string.format("RoGrid: use %s.watch(fn) with a dot (.), not a colon (:)", key),
				2
			)
		end
		assert(type(fn) == "function", "RoGrid: state.watch expects a callback function")

		local list = clientWatchers[watchKey]
		if list == nil then
			list = {}
			clientWatchers[watchKey] = list
		end
		table.insert(list, fn)

		if clientHydrated and clientManagedReady[key] == true then
			local currentValue = clientPlayerStore[key]
			local ok, err = xpcall(function()
				fn(currentValue, nil)
			end, captureTraceback)
			if not ok then
				logWarn(
					string.format(
						"[RoGrid] Error in initial state watcher for '%s': %s",
						watchKey,
						tostring(err)
					)
				)
			end
		end

		local disconnected = false
		return table.freeze({
			Disconnect = function(_self: any)
				if disconnected then
					return
				end
				disconnected = true
				local currentList = clientWatchers[watchKey]
				if currentList ~= nil then
					local idx = table.find(currentList, fn)
					if idx ~= nil then
						table.remove(currentList, idx)
					end
				end
			end,
		})
	end

	return table.freeze(proxy) :: ClientManagedStateProxy<any>
end

local function findPlayerByWireKey(wireKey: string): any
	local ok, list = pcall(function()
		return getPlayers():GetPlayers()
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

local function getOrCreateClientMapView(
	scope: "global" | "player",
	key: string,
	keyKind: MapKeyKind
): any
	local watchKey = scope .. ":" .. key
	local existing = clientMapViews[watchKey]
	if existing ~= nil then
		return existing
	end

	local store = if scope == "player" then clientPlayerStore else clientGlobalStore
	local rows: { [any]: any } = {}
	local resolvedPlayers: { [string]: any } = {}
	local pendingByWireKey: { [string]: any } = {}
	local keyWatchers: { [any]: { (value: any, previous: any?) -> () } } = {}
	local allWatchers: { (key: any, value: any, previous: any?) -> () } = {}
	local cachedAll: { [any]: any }? = nil
	local lastRaw: { [string]: any } = {}
	local synced = false
	local addedConn: any = nil

	local function spawnCallback(label: string, fn: (...any) -> (), ...: any)
		local args = table.pack(...)
		getTask().spawn(function()
			local ok, err = xpcall(function()
				fn(table.unpack(args, 1, args.n))
			end, captureTraceback)
			if not ok then
				logWarn(string.format("[RoGrid] Error in map watcher for '%s': %s", label, tostring(err)))
			end
		end)
	end

	local function fireNotifications(
		changes: { { key: any, nextVal: any, prevVal: any } }
	)
		for _, ch in ipairs(changes) do
			local kList = keyWatchers[ch.key]
			if kList ~= nil then
				local snap = table.clone(kList)
				for _, cb in ipairs(snap) do
					spawnCallback(watchKey, cb, ch.nextVal, ch.prevVal)
				end
			end
			if #allWatchers > 0 then
				local snap = table.clone(allWatchers)
				for _, cb in ipairs(snap) do
					spawnCallback(watchKey, cb, ch.key, ch.nextVal, ch.prevVal)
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
						-- Preserve previous row identity across repeat snapshots; do not fire spurious watcher bursts.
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

	local function ensureSynced()
		waitForClientHydration()
		if synced then
			return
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
			local okP, players = pcall(getPlayers)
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
	end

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

	local view = {
		rows = rows,
		keyWatchers = keyWatchers,
		allWatchers = allWatchers,
		ensureSynced = ensureSynced,
		getAllFrozen = getAllFrozen,
		onWireUpdate = onWireUpdate,
		cleanup = function()
			if addedConn ~= nil then
				pcall(function()
					addedConn:Disconnect()
				end)
				addedConn = nil
			end
		end,
	}
	clientMapViews[watchKey] = view
	return view
end

local function createClientMapProxy(
	scope: "global" | "player",
	modulePath: string,
	stateName: string,
	keyKind: MapKeyKind
): ClientMapProxy<any, any>
	local key = makeRemoteName(modulePath, stateName)
	local watchKey = scope .. ":" .. key
	local proxy: any = {}

	local function normalizeClientKey(k: any, methodName: string): any
		local _, normKey = encodeMapKey(keyKind, k, proxy, key, methodName)
		return normKey
	end

	function proxy.get(k: any): any
		local normKey = normalizeClientKey(k, "get")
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
		local normKey = normalizeClientKey(k, "watch")
		assert(type(fn) == "function", "RoGrid: map.watch expects a callback function")
		local view = getOrCreateClientMapView(scope, key, keyKind)
		view.ensureSynced()

		local list = view.keyWatchers[normKey]
		if list == nil then
			list = {}
			view.keyWatchers[normKey] = list
		end
		table.insert(list, fn)

		local currentVal = view.rows[normKey]
		local ok, err = pcall(fn, currentVal, nil)
		if not ok then
			logWarn(
				string.format(
					"[RoGrid] Error in initial map watcher for '%s': %s",
					watchKey,
					tostring(err)
				)
			)
		end

		local disconnected = false
		return table.freeze({
			Disconnect = function(_self: any)
				if disconnected then
					return
				end
				disconnected = true
				local currentList = view.keyWatchers[normKey]
				if currentList ~= nil then
					local idx = table.find(currentList, fn)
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
		view.ensureSynced()

		table.insert(view.allWatchers, fn)

		local snap = view.getAllFrozen()
		for extKey, row in pairs(snap) do
			local ok, err = pcall(fn, extKey, row, nil)
			if not ok then
				logWarn(
					string.format(
						"[RoGrid] Error in initial map watchAll for '%s': %s",
						watchKey,
						tostring(err)
					)
				)
			end
		end

		local disconnected = false
		return table.freeze({
			Disconnect = function(_self: any)
				if disconnected then
					return
				end
				disconnected = true
				local idx = table.find(view.allWatchers, fn)
				if idx ~= nil then
					table.remove(view.allWatchers, idx)
				end
			end,
		})
	end

	return table.freeze(proxy) :: ClientMapProxy<any, any>
end

function internal.createPublicMapProxy(
	modulePath: string,
	stateName: string,
	keyKind: MapKeyKind
): ClientMapProxy<any, any>
	return createClientMapProxy("global", modulePath, stateName, keyKind)
end

function internal.createPrivateMapProxy(
	modulePath: string,
	stateName: string,
	keyKind: MapKeyKind
): ClientMapProxy<any, any>
	return createClientMapProxy("player", modulePath, stateName, keyKind)
end

RoGrid._internal = table.freeze(internal)

return table.freeze(RoGrid)
