--!strict
--!optimize 2

local Types = require("./Types")
local Codec = require("./Codec")
local Env = require("./Env")
local Lifecycle = require("./Lifecycle")
local StateWire = require("./StateWire")
local Maps = require("./Maps")
local Batch = require("./Batch")

Env.registerRuntimeSource(if type(debug) == "table" and type((debug :: any).info) == "function" then (debug :: any).info(1, "s") else nil)

type EventKind = Types.EventKind
type MapKeyKind = Types.MapKeyKind
type RuntimeSchema = Types.RuntimeSchema
type ServerEndpointSchema = Types.ServerEndpointSchema
type ServerEventProxy = Types.ServerEventProxy
type ServerRequestProxy = Types.ServerRequestProxy
type StateConnection = Types.StateConnection
type ClientStateProxy<T> = Types.ClientStateProxy<T>
type ClientManagedStateProxy<T> = Types.ClientManagedStateProxy<T>
type ClientMapProxy<K, T> = Types.ClientMapProxy<K, T>
type RequestRemoteState = Batch.RequestRemoteState

local Client = {}

local MAX_PRE_REGISTER_QUEUE = 256

local clientReliableConnection: any = nil

Env.onReset(function()
	Env.disconnect(clientReliableConnection)
	clientReliableConnection = nil
end)

function Client.initClient(schema: RuntimeSchema)
	assert(type(schema) == "table", "RoGrid.initClient expects a schema table")
	assert(type(schema.revision) == "string", "RoGrid schema must include a string revision")

	local root = Env.getReplicatedStorage():WaitForChild(Env.ROOT_FOLDER_NAME)

	if root:GetAttribute("Ready") ~= true then
		local running = coroutine.running()
		local readySignal = root:GetAttributeChangedSignal("Ready")
		local conn: any = nil
		conn = readySignal:Connect(function()
			if root:GetAttribute("Ready") == true then
				Env.disconnect(conn)
				conn = nil
				if coroutine.status(running) == "suspended" then
					Env.getTask().spawn(running)
				end
			end
		end)
		if root:GetAttribute("Ready") ~= true then
			coroutine.yield()
		else
			Env.disconnect(conn)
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
	Lifecycle.setActiveTagClasses(schema.clientTags)

	local reliableBatchEnabled = schema.reliableBatch == true
	local reliableRemote: any = nil
	if reliableBatchEnabled then
		reliableRemote = root:WaitForChild(Env.RELIABLE_REMOTE_NAME)
	end
	Batch.configureClient(
		reliableBatchEnabled,
		schema.maxPacketBytes,
		schema.maxBatchMessages,
		reliableRemote
	)

	if reliableRemote ~= nil then
		local clientBatchById = Batch.clientBatchById

		-- Register reply decoders for all batched server requests
		if schema.server ~= nil then
			for modulePath, endpoints in pairs(schema.server) do
				for endpointName, epSchema in pairs(endpoints) do
					if epSchema.kind == "request" and epSchema.replyBatchId ~= nil then
						local rid = epSchema.replyBatchId
						clientBatchById[rid] = {
							kind = "reply",
							remoteName = Env.makeRemoteName(modulePath, endpointName),
							readReturn = epSchema.readReturn,
							state = Batch.getOrCreateBatchedRequestState(rid),
						}
					end
				end
			end
		end

		-- Pre-register batched S->C event decoders so frames arriving before
		-- registerClientModule (e.g. PlayerAdded fires flushed while initClient
		-- awaits initial state hydration) decode cleanly without dropping the
		-- rest of the frame, and buffer until the module handler attaches.
		if schema.client ~= nil then
			for modulePath, endpoints in pairs(schema.client) do
				for endpointName, epSchema in pairs(endpoints) do
					if epSchema.batchId ~= nil and epSchema.readArgs ~= nil then
						clientBatchById[epSchema.batchId] = {
							kind = "event",
							remoteName = Env.makeRemoteName(modulePath, endpointName),
							readArgs = epSchema.readArgs,
							handler = nil,
							queued = {},
						}
					end
				end
			end
		end

		Env.disconnect(clientReliableConnection)
		clientReliableConnection = nil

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
				Env.logWarn(
					string.format(
						"[RoGrid] Dropped invalid client event '%s': %s",
						entry.remoteName,
						tostring(decErr)
					)
				)
				return false, prevOff, newRi, newBudget
			end
			if entry.handler == nil then
				local q = entry.queued
				if q == nil then
					q = {}
					entry.queued = q
				end
				if #q < MAX_PRE_REGISTER_QUEUE then
					table.insert(q, table.pack(...))
				else
					Env.logWarn(
						string.format(
							"[RoGrid] Dropped queued client event '%s': pre-registration queue full (%d)",
							entry.remoteName,
							MAX_PRE_REGISTER_QUEUE
						)
					)
				end
				return true, newOff, newRi, newBudget
			end
			local okCall, errCall = pcall(entry.handler, ...)
			if not okCall then
				Env.logWarn(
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
				Env.logWarn(
					string.format(
						"[RoGrid] Invalid reply payload for request '%s': %s",
						entry.remoteName,
						tostring(decErr)
					)
				)
				Batch.resolvePendingRequest(entry.state, reqId, false, "Invalid reply payload from server")
				return false, prevOff, newRi, newBudget
			end
			Batch.resolvePendingRequest(entry.state, reqId, true, val)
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
			local budget = Batch.ZERO_SIZE_BUDGET

			while off < len do
				local tag = buffer.readu8(rawBuf, off)
				off += 1
				if tag == Batch.TAG_STATE then
					local okLen, stateLen, afterLen = Codec.readLenAt(rawBuf, off, len)
					if not okLen or afterLen + stateLen > len then
						Env.logWarn("[RoGrid] Truncated embedded state delta in __RoGridReliable")
						return
					end
					local okSt, newRi =
						StateWire.applyEmbeddedBinaryState(rawBuf, afterLen, afterLen + stateLen, refs, ri, rc)
					if not okSt then
						return
					end
					ri = newRi
					off = afterLen + stateLen
					continue
				end

				local okTag, epId, runCount, nextOff, tagErr = Batch.readTag(rawBuf, tag, off, len)
				if not okTag then
					Env.logWarn("[RoGrid] S->C reliable batch error: " .. tostring(tagErr))
					return
				end
				off = nextOff

				local entry = clientBatchById[epId]
				if entry == nil then
					Env.logWarn("[RoGrid] Unknown S->C reliable batch endpoint id " .. tostring(epId))
					return
				end

				if entry.kind == "reply" then
					local readRet = entry.readReturn
					for _ = 1, runCount do
						local okH, reqId, isOk, afterHdr, errReason =
							Codec.readReplyHeaderAt(rawBuf, off, len)
						if not okH then
							Env.logWarn("[RoGrid] Malformed batched reply header for " .. entry.remoteName)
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
								Batch.resolvePendingRequest(entry.state, reqId, true, nil)
							end
						else
							off = afterHdr
							Batch.resolvePendingRequest(entry.state, reqId, false, errReason or "Internal server error")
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

		Batch.connectClientHeartbeat()
	end

	StateWire.initClientState(schema, root)
end

function Client.registerClientModule(
	modulePath: string,
	moduleTable: { [string]: any },
	schema: RuntimeSchema
)
	local moduleEndpoints = if schema.client ~= nil then schema.client[modulePath] else nil
	if moduleEndpoints == nil then
		Env.logWarn(string.format("[RoGrid] No client endpoints in schema for module '%s'", modulePath))
		return
	end

	local root = Env.getReplicatedStorage():WaitForChild(Env.ROOT_FOLDER_NAME)
	local clientFolder = root:WaitForChild(Env.CLIENT_FOLDER_NAME)
	local batchMode = Batch.isClientBatchMode()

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

		local remoteName = Env.makeRemoteName(modulePath, endpointName)
		local handler: (...any) -> () = marker.handler
		local isBufferWire = epSchema.wire == "buffer"
		local validateArgs = epSchema.validateArgs
		local decodeArgs = epSchema.decodeArgs
		local epKind = epSchema.kind
		local epBatchId = if batchMode then epSchema.batchId else nil

		if epBatchId ~= nil and epSchema.readArgs ~= nil then
			local existing = Batch.clientBatchById[epBatchId]
			local queued = if existing ~= nil then existing.queued else nil
			Batch.clientBatchById[epBatchId] = {
				kind = "event",
				remoteName = remoteName,
				readArgs = epSchema.readArgs,
				handler = handler,
				queued = nil,
			}
			if queued ~= nil and #queued > 0 then
				local function runQueued(packed: { [number]: any, n: number })
					local okCall, errCall = pcall(handler, table.unpack(packed, 1, packed.n))
					if not okCall then
						Env.logWarn(
							string.format(
								"[RoGrid] Error in client event handler '%s': %s",
								remoteName,
								tostring(errCall)
							)
						)
					end
				end
				local spawn = Env.getTask().spawn
				for i = 1, #queued do
					spawn(runQueued, queued[i])
				end
			end
			continue
		end

		local remote = clientFolder:WaitForChild(remoteName)

		local function callClientHandler(...: any)
			local ok, err = pcall(handler, ...)
			if not ok then
				Env.logWarn(
					string.format(
						"[RoGrid] Error in client %s handler '%s': %s",
						epKind,
						remoteName,
						tostring(err)
					)
				)
			end
		end

		if isBufferWire and decodeArgs ~= nil then
			local function dispatchClientDecoded(decOk: boolean, decErr: any, ...: any)
				if not decOk then
					Env.logWarn(
						string.format(
							"[RoGrid] Dropped invalid client %s '%s': %s",
							epKind,
							remoteName,
							tostring(decErr)
						)
					)
					return
				end
				callClientHandler(...)
			end
			remote.OnClientEvent:Connect(function(...: any)
				dispatchClientDecoded(decodeArgs(...))
			end)
		elseif validateArgs ~= nil then
			remote.OnClientEvent:Connect(function(...: any)
				local argsOk, argsErr = validateArgs(...)
				if not argsOk then
					Env.logWarn(
						string.format(
							"[RoGrid] Dropped invalid client %s '%s': %s",
							epKind,
							remoteName,
							tostring(argsErr)
						)
					)
					return
				end
				callClientHandler(...)
			end)
		else
			remote.OnClientEvent:Connect(callClientHandler)
		end
	end
end

-- Client -> Server event & request proxies

function Client.createServerEventProxy(
	modulePath: string,
	endpointName: string,
	kind: EventKind,
	epSchema: ServerEndpointSchema?
): ServerEventProxy
	assert(
		kind == "event" or kind == "unreliable",
		"createServerEventProxy kind must be 'event' or 'unreliable'"
	)
	local remoteName = Env.makeRemoteName(modulePath, endpointName)
	local isBufferWire = epSchema ~= nil and epSchema.wire == "buffer"
	local encodeArgs = if isBufferWire then (epSchema :: any).encodeArgs else nil
	local batchId = if kind == "event" and epSchema ~= nil then epSchema.batchId else nil
	local batchWriteArgs = if batchId ~= nil and epSchema ~= nil then epSchema.writeArgs else nil
	local batchHasRefs = if epSchema ~= nil then epSchema.hasRefs == true else false
	local staticSize = if epSchema ~= nil then epSchema.staticSize else nil
	local checkUnreliableSize = kind == "unreliable"
		and (staticSize == nil or staticSize >= Codec.UNRELIABLE_SEND_WARN_BYTES)

	if batchId ~= nil and batchWriteArgs ~= nil then
		local epId: number = batchId
		local writeFn = batchWriteArgs
		return table.freeze({
			fire = function(...: any)
				local ok, err = Batch.queueClientEncoded(epId, batchHasRefs, writeFn, ...)
				if not ok then
					error(string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)), 2)
				end
				Batch.flushClientIfNoHeartbeat()
			end,
		})
	end

	local resolveRemote = Env.createRemoteResolver(Env.SERVER_FOLDER_NAME, remoteName, true)

	if encodeArgs ~= nil then
		return table.freeze({
			fire = function(...: any)
				local ok, bufOrErr, refs, refCount = encodeArgs(...)
				if not ok then
					error(string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(bufOrErr)), 2)
				end
				if checkUnreliableSize then
					Env.warnUnreliableSize(remoteName, bufOrErr)
				end
				local remote = resolveRemote()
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
			resolveRemote():FireServer(...)
		end,
	})
end

local function registerPendingRequest(
	state: RequestRemoteState,
	requestId: number,
	timeoutSeconds: number?
)
	state.pendingThreads[requestId] = coroutine.running()
	if timeoutSeconds ~= nil then
		local t = Env.getTask()
		state.pendingTimeouts[requestId] = t.delay(timeoutSeconds, function()
			state.pendingTimeouts[requestId] = nil
			Batch.resolvePendingRequest(state, requestId, false, "RoGrid request timed out")
		end)
	end
end

local function awaitRequestReply(state: RequestRemoteState, requestId: number): any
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
		error(payload, 4)
	end
	return payload
end

function Client.createServerRequestProxy(
	modulePath: string,
	endpointName: string,
	epSchema: ServerEndpointSchema?
): ServerRequestProxy
	local remoteName = Env.makeRemoteName(modulePath, endpointName)
	local isBufferWire = epSchema ~= nil and epSchema.wire == "buffer"
	local batchId = if epSchema ~= nil then epSchema.batchId else nil
	local replyBatchId = if epSchema ~= nil then epSchema.replyBatchId else nil
	local batchWriteArgs = if batchId ~= nil and epSchema ~= nil then epSchema.writeArgs else nil
	local batchHasRefs = if epSchema ~= nil then epSchema.hasRefs == true else false
	local encodeArgs = if isBufferWire then (epSchema :: any).encodeArgs else nil
	local encodeRequest = if isBufferWire then (epSchema :: any).encodeRequest else nil
	local maxReqBytes: number? = if epSchema ~= nil then epSchema.maxBytes else nil

	local invokeInternal: (timeoutSeconds: number?, ...any) -> any

	if batchId ~= nil and replyBatchId ~= nil and batchWriteArgs ~= nil then
		local epId: number = batchId
		local rId: number = replyBatchId
		local writeFn = batchWriteArgs
		local cachedState: RequestRemoteState? = nil
		local cachedGen = -1

		invokeInternal = function(timeoutSeconds: number?, ...: any): any
			local gen = Env.getEnvGeneration()
			local state: RequestRemoteState
			if cachedState ~= nil and cachedGen == gen then
				state = cachedState
			else
				state = Batch.getOrCreateBatchedRequestState(rId)
				cachedState = state
				cachedGen = gen
			end

			local requestId = Batch.allocRequestId(state)
			local okEnc, encErr =
				Batch.queueClientRequest(epId, batchHasRefs, maxReqBytes, requestId, writeFn, ...)
			if not okEnc then
				error(
					string.format("RoGrid: failed to encode request '%s': %s", remoteName, tostring(encErr)),
					3
				)
			end

			registerPendingRequest(state, requestId, timeoutSeconds)
			Batch.flushClientIfNoHeartbeat()
			return awaitRequestReply(state, requestId)
		end
	else
		local cachedState: RequestRemoteState? = nil
		local cachedGen = -1
		local resolveRemote = Env.createRemoteResolver(Env.SERVER_FOLDER_NAME, remoteName, true, function()
			cachedState = nil
		end)

		local function resolveRemoteAndState(): (any, RequestRemoteState)
			local remote = resolveRemote()
			local gen = Env.getEnvGeneration()
			if cachedState ~= nil and cachedGen == gen then
				return remote, cachedState
			end
			local st = Batch.getOrCreateRequestState(remote, epSchema)
			cachedState = st
			cachedGen = gen
			return remote, st
		end

		if isBufferWire then
			local codecEncodeRequestEnvelope = Codec.encodeRequestEnvelope
			invokeInternal = function(timeoutSeconds: number?, ...: any): any
				local remote, state = resolveRemoteAndState()
				local requestId = Batch.allocRequestId(state)
				local envBuf: buffer
				local encRefs: { any }? = nil
				local encRefCount: number? = 0

				if encodeRequest ~= nil then
					local okEnc, bufOrErr, refs, rc = encodeRequest(requestId, ...)
					if not okEnc then
						error(
							string.format("RoGrid: failed to encode request '%s': %s", remoteName, tostring(bufOrErr)),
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
								string.format("RoGrid: failed to encode request '%s': %s", remoteName, tostring(bufOrErr)),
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
							string.format("RoGrid: failed to encode request '%s': %s", remoteName, tostring(envOrErr)),
							3
						)
					end
					envBuf = envOrErr :: buffer
				end

				registerPendingRequest(state, requestId, timeoutSeconds)
				if encRefCount == nil or encRefCount == 0 or encRefs == nil then
					remote:FireServer(envBuf)
				else
					remote:FireServer(envBuf, table.unpack(encRefs, 1, encRefCount))
				end
				return awaitRequestReply(state, requestId)
			end
		else
			invokeInternal = function(timeoutSeconds: number?, ...: any): any
				local remote, state = resolveRemoteAndState()
				local requestId = Batch.allocRequestId(state)
				registerPendingRequest(state, requestId, timeoutSeconds)
				remote:FireServer(requestId, ...)
				return awaitRequestReply(state, requestId)
			end
		end
	end

	return table.freeze({
		invoke = function(...: any): any
			return invokeInternal(nil, ...)
		end,
		invokeWithTimeout = function(timeout: number, ...: any): any
			if type(timeout) ~= "number" or timeout * 0 ~= 0 or timeout <= 0 then
				error("invokeWithTimeout expects a positive finite timeout in seconds", 2)
			end
			return invokeInternal(timeout, ...)
		end,
	})
end

-- Client read-only state proxies

local function createClientStateProxy(
	scope: "global" | "player",
	modulePath: string,
	stateName: string
): ClientStateProxy<any>
	local key = Env.makeRemoteName(modulePath, stateName)
	local watchKey = scope .. ":" .. key
	local store = if scope == "player" then StateWire.clientPlayerStore else StateWire.clientGlobalStore
	local proxy: any = {}

	function proxy.isReady(maybeSelf: any): boolean
		if maybeSelf == proxy then
			error(string.format("RoGrid: use %s.isReady() with a dot (.), not a colon (:)", key), 2)
		end
		return StateWire.isClientHydrated()
	end

	function proxy.peek(maybeSelf: any): any
		if maybeSelf == proxy then
			error(string.format("RoGrid: use %s.peek() with a dot (.), not a colon (:)", key), 2)
		end
		if not StateWire.isClientHydrated() then
			return nil
		end
		return store[key]
	end

	function proxy.get(): any
		StateWire.waitForClientHydration()
		return store[key]
	end

	function proxy.watch(fn: (value: any, previous: any?) -> ()): StateConnection
		if (fn :: any) == proxy then
			error(string.format("RoGrid: use %s.watch(fn) with a dot (.), not a colon (:)", key), 2)
		end
		assert(type(fn) == "function", "RoGrid: state.watch expects a callback function")

		local entry, conn = StateWire.addWatcher(watchKey, fn)
		if StateWire.isClientHydrated() then
			Env.getTask().spawn(StateWire.runWatcher, entry, watchKey, store[key], nil)
		end
		return conn
	end

	function proxy.subscribe(fn: (value: any, ready: boolean) -> ()): StateConnection
		if (fn :: any) == proxy then
			error(string.format("RoGrid: use %s.subscribe(fn) with a dot (.), not a colon (:)", key), 2)
		end
		assert(type(fn) == "function", "RoGrid: state.subscribe expects a callback function")
		return StateWire.addSubscriber(watchKey, fn)
	end

	return table.freeze(proxy) :: ClientStateProxy<any>
end

function Client.createGlobalStateProxy(modulePath: string, stateName: string): ClientStateProxy<any>
	return createClientStateProxy("global", modulePath, stateName)
end

function Client.createPlayerStateProxy(modulePath: string, stateName: string): ClientStateProxy<any>
	return createClientStateProxy("player", modulePath, stateName)
end

function Client.createManagedStateProxy(
	modulePath: string,
	stateName: string
): ClientManagedStateProxy<any>
	local key = Env.makeRemoteName(modulePath, stateName)
	local watchKey = "player:" .. key
	local proxy: any = {}

	function proxy.isReady(maybeSelf: any): boolean
		if maybeSelf == proxy then
			error(string.format("RoGrid: use %s.isReady() with a dot (.), not a colon (:)", key), 2)
		end
		return StateWire.isClientHydrated() and StateWire.clientManagedReady[key] == true
	end

	function proxy.peek(maybeSelf: any): any
		if maybeSelf == proxy then
			error(string.format("RoGrid: use %s.peek() with a dot (.), not a colon (:)", key), 2)
		end
		if not (StateWire.isClientHydrated() and StateWire.clientManagedReady[key] == true) then
			return nil
		end
		return StateWire.clientPlayerStore[key]
	end

	function proxy.get(): any
		StateWire.waitForManagedStateReady(key)
		return StateWire.clientPlayerStore[key]
	end

	function proxy.watch(fn: (value: any, previous: any?) -> ()): StateConnection
		if (fn :: any) == proxy then
			error(string.format("RoGrid: use %s.watch(fn) with a dot (.), not a colon (:)", key), 2)
		end
		assert(type(fn) == "function", "RoGrid: state.watch expects a callback function")

		local entry, conn = StateWire.addWatcher(watchKey, fn)
		if StateWire.isClientHydrated() and StateWire.clientManagedReady[key] == true then
			Env.getTask().spawn(StateWire.runWatcher, entry, watchKey, StateWire.clientPlayerStore[key], nil)
		end
		return conn
	end

	function proxy.subscribe(fn: (value: any, ready: boolean) -> ()): StateConnection
		if (fn :: any) == proxy then
			error(string.format("RoGrid: use %s.subscribe(fn) with a dot (.), not a colon (:)", key), 2)
		end
		assert(type(fn) == "function", "RoGrid: state.subscribe expects a callback function")
		return StateWire.addSubscriber(watchKey, fn)
	end

	return table.freeze(proxy) :: ClientManagedStateProxy<any>
end

function Client.createPublicMapProxy(
	modulePath: string,
	stateName: string,
	keyKind: MapKeyKind
): ClientMapProxy<any, any>
	return Maps.createClientMapProxy("global", modulePath, stateName, keyKind)
end

function Client.createPrivateMapProxy(
	modulePath: string,
	stateName: string,
	keyKind: MapKeyKind
): ClientMapProxy<any, any>
	return Maps.createClientMapProxy("player", modulePath, stateName, keyKind)
end

return table.freeze(Client)
