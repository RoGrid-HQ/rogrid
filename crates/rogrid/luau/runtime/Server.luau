--!strict
--!optimize 2

local Types = require("./Types")
local Codec = require("./Codec")
local Env = require("./Env")
local Lifecycle = require("./Lifecycle")
local StateWire = require("./StateWire")
local SavedState = require("./SavedState")
local Batch = require("./Batch")

Env.registerRuntimeSource(if type(debug) == "table" and type((debug :: any).info) == "function" then (debug :: any).info(1, "s") else nil)

type Check = Types.Check
type Endpoint = Types.Endpoint
type EndpointKind = Types.EndpointKind
type EventKind = Types.EventKind
type EndpointOptions = Types.EndpointOptions
type EventMarker<T> = Types.EventMarker<T>
type UnreliableMarker<T> = Types.UnreliableMarker<T>
type RequestMarker<T> = Types.RequestMarker<T>
type ServerModuleCheckMeta = Types.ServerModuleCheckMeta
type RuntimeSchema = Types.RuntimeSchema
type StateSchema = Types.StateSchema
type ClientEndpointSchema = Types.ClientEndpointSchema
type ClientEventProxy = Types.ClientEventProxy

local ENDPOINT_METATABLE = table.freeze({
	__call = function(self: any, ...: any)
		return self.handler(...)
	end,
})

local Server = {}

local playerAddedConnection: any = nil
local playerRemovingConnection: any = nil
local stateServerConnection: any = nil
local serverReliableConnection: any = nil
local activeServerChecks: { [string]: ServerModuleCheckMeta }? = nil
local moduleChecksBySource: { [string]: { Check } } = {}
local activeBindToCloseHandler: (() -> ())? = nil
local gameBindToCloseRegistered = false
local activeInspector: any = nil

Env.onInspector(function(inst: any)
	activeInspector = inst
end)

Env.onReset(function()
	Env.disconnect(playerAddedConnection)
	playerAddedConnection = nil
	Env.disconnect(playerRemovingConnection)
	playerRemovingConnection = nil
	Env.disconnect(stateServerConnection)
	stateServerConnection = nil
	Env.disconnect(serverReliableConnection)
	serverReliableConnection = nil
	activeServerChecks = nil
	table.clear(moduleChecksBySource)
	activeBindToCloseHandler = nil
end)

-- Check & endpoint marker constructors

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

local function makeEndpointMarker(kind: EndpointKind, handler: any, options: EndpointOptions?): any
	local callerLabel = "RoGrid." .. kind
	assert(type(handler) == "function", callerLabel .. " expects a handler function")
	local checks, frozenOptions = validateEndpointOptions(options, callerLabel)
	return table.freeze(setmetatable({
		__rogrid_endpoint = true,
		kind = kind,
		handler = handler,
		options = frozenOptions,
		checks = checks,
		source = Env.getCallerSource(),
	}, ENDPOINT_METATABLE))
end

function Server.checks(list: { Check })
	local validated = validateCheckList(list, "RoGrid.checks")
	local src = Env.getCallerSource()
	assert(src ~= nil, "RoGrid.checks could not resolve caller module source")
	assert(
		moduleChecksBySource[src] == nil,
		"RoGrid.checks(...) can only be called once per module"
	)
	moduleChecksBySource[src] = validated
end

function Server.event<T>(handler: T, options: EndpointOptions?): EventMarker<T>
	return makeEndpointMarker("event", handler, options) :: EventMarker<T>
end

function Server.unreliable<T>(handler: T, options: EndpointOptions?): UnreliableMarker<T>
	return makeEndpointMarker("unreliable", handler, options) :: UnreliableMarker<T>
end

function Server.request<T>(handler: T, options: EndpointOptions?): RequestMarker<T>
	return makeEndpointMarker("request", handler, options) :: RequestMarker<T>
end

-- Dev-only Inspector attachment

function Server.attachInspector(inspectorModule: any, meta: { [string]: any }?): any
	if not Env.isStudioEnv() then
		return nil
	end
	if type(inspectorModule) ~= "table" or type(inspectorModule.create) ~= "function" then
		return nil
	end
	Env.detachInspector()

	local function peekStates(): ({ [string]: any }, { [string]: { { player: any, value: any } } })
		local gOut: { [string]: any } = {}
		for key, gs in pairs(StateWire.globalStates) do
			gOut[key] = gs._peek()
		end
		local pOut: { [string]: { { player: any, value: any } } } = {}
		for key, ps in pairs(StateWire.playerStates) do
			pOut[key] = ps._peekAll()
		end
		return gOut, pOut
	end

	local function getHydratedPlayersList(): { { name: string, userId: number, hydratedAt: number } }
		local out: { { name: string, userId: number, hydratedAt: number } } = {}
		for player in pairs(StateWire.hydratedPlayers) do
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
				hydratedAt = StateWire.hydratedAtByPlayer[player] or 0,
			})
		end
		return out
	end

	local created = inspectorModule.create(meta, {
		clock = Env.getClock,
		typeof = Env.getTypeof,
		ServerStorage = Env.getServerStorage(),
		InstanceNew = Env.createInstance,
		isStudio = Env.isStudioEnv,
		peekStates = peekStates,
		getHydratedPlayers = getHydratedPlayersList,
		getMutationSourceSite = Env.getMutationSourceSite,
		globalStates = StateWire.globalStates,
		playerStates = StateWire.playerStates,
		getPlayers = Env.getPlayers,
		getTask = Env.getTask,
		flushStates = StateWire.flushStates,
	})
	Env.setInspector(created)
	if created ~= nil and created.attachNetRoot ~= nil then
		local rs = Env.getReplicatedStorage()
		local existingRoot = if rs ~= nil then rs:FindFirstChild(Env.ROOT_FOLDER_NAME) else nil
		if existingRoot ~= nil then
			created.attachNetRoot(existingRoot)
		end
	end
	return created
end

-- Server startup & reliable batch dispatch

function Server.initServer(
	schema: RuntimeSchema,
	serverTags: { [string]: string }?,
	serverChecks: { [string]: ServerModuleCheckMeta }?
)
	assert(type(schema) == "table", "RoGrid.initServer expects a schema table")
	assert(type(schema.revision) == "string", "RoGrid schema must include a string revision")

	Env.clearRuntimeState()
	Lifecycle.setServerInitPendingReady(true)
	Lifecycle.setActiveTagClasses(serverTags or schema.serverTags)
	activeServerChecks = serverChecks
	local reliableBatchEnabled = schema.reliableBatch == true

	local replicatedStorage = Env.getReplicatedStorage()
	local existing = replicatedStorage:FindFirstChild(Env.ROOT_FOLDER_NAME)
	if existing ~= nil then
		existing:Destroy()
	end

	local root = Env.createInstance("Folder")
	root.Name = Env.ROOT_FOLDER_NAME
	root:SetAttribute("Revision", schema.revision)
	root:SetAttribute("Ready", false)

	local serverFolder = Env.createInstance("Folder")
	serverFolder.Name = Env.SERVER_FOLDER_NAME
	serverFolder.Parent = root

	local clientFolder = Env.createInstance("Folder")
	clientFolder.Name = Env.CLIENT_FOLDER_NAME
	clientFolder.Parent = root

	if activeInspector ~= nil and activeInspector.attachNetRoot ~= nil then
		activeInspector.attachNetRoot(root)
	end

	if schema.server ~= nil then
		for modulePath, endpoints in pairs(schema.server) do
			for endpointName, epSchema in pairs(endpoints) do
				local isBatched = reliableBatchEnabled
					and epSchema.batchId ~= nil
					and epSchema.readArgs ~= nil
					and (epSchema.kind ~= "request" or epSchema.replyBatchId ~= nil)
				if not isBatched then
					local className = if epSchema.kind == "unreliable"
						then "UnreliableRemoteEvent"
						else "RemoteEvent"
					local remote = Env.createInstance(className)
					remote.Name = Env.makeRemoteName(modulePath, endpointName)
					remote.Parent = serverFolder
				end
			end
		end
	end

	if schema.client ~= nil then
		for modulePath, endpoints in pairs(schema.client) do
			for endpointName, epSchema in pairs(endpoints) do
				local isBatched = reliableBatchEnabled
					and epSchema.batchId ~= nil
					and epSchema.readArgs ~= nil
					and (epSchema.kind ~= "request" or epSchema.replyBatchId ~= nil)
				if not isBatched then
					local className = if epSchema.kind == "unreliable"
						then "UnreliableRemoteEvent"
						else "RemoteEvent"
					local remote = Env.createInstance(className)
					remote.Name = Env.makeRemoteName(modulePath, endpointName)
					-- Sink client->server sends on client-bound remotes so exploiters cannot queue payloads
					remote.OnServerEvent:Connect(Env.noop)
					remote.Parent = clientFolder
				end
			end
		end
	end

	local stateRemote = Env.createInstance("RemoteEvent")
	stateRemote.Name = Env.STATE_REMOTE_NAME
	stateRemote.Parent = root
	StateWire.initServerState(schema, stateRemote)

	local reliableRemote: any = nil
	if reliableBatchEnabled then
		reliableRemote = Env.createInstance("RemoteEvent")
		reliableRemote.Name = Env.RELIABLE_REMOTE_NAME
		reliableRemote.Parent = root
	end
	Batch.configureServer(
		reliableBatchEnabled,
		schema.maxPacketBytes,
		schema.maxBatchMessages,
		reliableRemote
	)

	if reliableRemote ~= nil then
		local serverBatchById = Batch.serverBatchById
		local maxPacketBytes = Batch.getServerMaxPacketBytes()
		local maxMsgs = Batch.getServerMaxBatchMessages()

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
				Env.warnPlayer(
					player,
					"[RoGrid] Dropped invalid event '%s' from %s: %s",
					entry.remoteName,
					tostring(player),
					tostring(decErr)
				)
				return false, prevOff, newRi, newBudget
			end
			if activeInspector == nil and entry.fastHandler ~= nil then
				local okCall, errCall = pcall(entry.fastHandler, player, ...)
				if not okCall then
					Env.logWarn(
						string.format(
							"[RoGrid] Error in event handler '%s': %s",
							entry.remoteName,
							Env.sanitizeControlText(Env.safeToString(errCall))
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
			entry.dispatch(player, reqId, newOff - prevOff, ...)
			return true, newOff, newRi, newBudget
		end

		serverReliableConnection = reliableRemote.OnServerEvent:Connect(function(player: any, rawBuf: any, ...: any)
			if type(rawBuf) ~= "buffer" then
				Env.warnPlayer(player, "[RoGrid] Dropped non-buffer payload on __RoGridReliable from %s", tostring(player))
				return
			end
			local len = buffer.len(rawBuf)
			if len < 1 or len > maxPacketBytes then
				Env.warnPlayer(player, "[RoGrid] Dropped out-of-range reliable batch payload from %s", tostring(player))
				return
			end
			local rc = select("#", ...)
			if rc > Codec.MAX_REFS then
				Env.warnPlayer(player, "[RoGrid] Dropped reliable batch with too many refs from %s", tostring(player))
				return
			end
			local refs: { any }? = if rc > 0 then table.pack(...) else nil
			local off = 0
			local ri = 0
			local budget = Batch.ZERO_SIZE_BUDGET
			local msgCount = 0

			while off < len do
				local tag = buffer.readu8(rawBuf, off)
				off += 1
				if tag == Batch.TAG_STATE or tag == 128 then
					Env.warnPlayer(player, "[RoGrid] Dropped reserved reliable batch tag from %s", tostring(player))
					return
				end
				local okTag, epId, runCount, nextOff, tagErr = Batch.readTag(rawBuf, tag, off, len)
				if not okTag then
					Env.warnPlayer(player, "[RoGrid] Dropped %s from %s", tagErr or "invalid batch tag", tostring(player))
					return
				end
				off = nextOff

				msgCount += runCount
				if msgCount > maxMsgs then
					Env.warnPlayer(
						player,
						"[RoGrid] Dropped oversized reliable batch (%d > %d messages) from %s",
						msgCount,
						maxMsgs,
						tostring(player)
					)
					return
				end

				local entry = serverBatchById[epId]
				if entry == nil then
					Env.warnPlayer(
						player,
						"[RoGrid] Dropped unknown reliable batch endpoint id %s from %s",
						tostring(epId),
						tostring(player)
					)
					return
				end

				local readArgs = entry.readArgs
				if entry.kind == "request" then
					for _ = 1, runCount do
						local msgStart = off
						local okReq, reqId, afterReqOff = Codec.readU32CompactAt(rawBuf, off, len)
						if not okReq or reqId < 1 then
							Env.warnPlayer(player, "[RoGrid] Dropped malformed batched request header from %s", tostring(player))
							return
						end
						local okStep: boolean
						okStep, off, ri, budget = handleBatchedRequestDecoded(
							entry,
							player,
							reqId,
							msgStart,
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
						Env.warnPlayer(player, "[RoGrid] Ignored extra trailing Instance ref in reliable batch from %s", tostring(player))
						break
					end
				end
			end
		end)
	end

	root.Parent = replicatedStorage

	-- Pull-handshake snapshot requests with per-player rate limiting
	stateServerConnection = stateRemote.OnServerEvent:Connect(function(player: any, msgType: any)
		if msgType ~= "hello" or not Lifecycle.isPlayerCurrentlyInGame(player) then
			return
		end
		if not Env.checkHelloRate(player) then
			return
		end
		local snapOk, snapErr = pcall(function()
			Batch.flushServerAll()
			StateWire.sendSnapshotToPlayer(player)
		end)
		if not snapOk then
			Env.logWarn("[RoGrid] Failed to build state snapshot for " .. tostring(player) .. ": " .. tostring(snapErr))
		end
	end)

	Batch.connectServerHeartbeat()

	local players = Env.getPlayers()
	local playerLifecycle = Lifecycle.playerLifecycle
	if players.PlayerAdded ~= nil then
		playerAddedConnection = players.PlayerAdded:Connect(function(player: any)
			if playerLifecycle[player] == nil then
				playerLifecycle[player] = "active"
			end
			for _, gs in pairs(StateWire.globalStates) do
				if gs._onPlayerAdded ~= nil then
					gs._onPlayerAdded(player)
				end
			end
			for _, ps in pairs(StateWire.playerStates) do
				if ps._onPlayerAdded ~= nil then
					ps._onPlayerAdded(player)
				end
			end
			if not Lifecycle.isServerInitPendingReady() then
				Lifecycle.dispatchAllPlayerHandlers(player)
			end
		end)
	end

	Lifecycle.setServerOwnsPlayerListeners(true)
	playerRemovingConnection = players.PlayerRemoving:Connect(function(player: any)
		Lifecycle.departedPlayers[player] = true
		StateWire.dropHydratedPlayer(player)
		Batch.dropPlayer(player)
		if activeInspector ~= nil then
			pcall(activeInspector.markStateDirty)
		end
		Env.clearPlayerRateLimits(player)
		-- Mark leaving immediately so late async writes to ephemeral state warn & no-op, while keeping
		-- `.get(player)` readable and managed `savedState` writable during `RoGrid.onLeave` before deferred detach/drop.
		playerLifecycle[player] = "leaving"
		local t = Env.getTask()
		local deferFn = t.defer or t.spawn
		deferFn(function()
			pcall(SavedState.detach, player)
			for _, gs in pairs(StateWire.globalStates) do
				if gs._dropPlayer ~= nil then
					gs._dropPlayer(player)
				end
			end
			for _, ps in pairs(StateWire.playerStates) do
				ps._dropPlayer(player)
			end
			if playerLifecycle[player] == "leaving" then
				playerLifecycle[player] = nil
			end
			if activeInspector ~= nil then
				pcall(activeInspector.markStateDirty)
			end
		end)
		Lifecycle.flushPlayerCleanups(player)
	end)

	local function onBindToClose()
		Env.setClosing(true)
		local seenPlayers: { [any]: boolean } = {}
		local playersToDetach: { any } = {}
		local okList, list = pcall(function()
			return Env.getPlayers():GetPlayers()
		end)
		if okList and type(list) == "table" then
			for _, p in ipairs(list) do
				if not seenPlayers[p] then
					seenPlayers[p] = true
					table.insert(playersToDetach, p)
				end
			end
		end
		for _, ps in pairs(StateWire.playerStates) do
			if ps._collectTrackedPlayers ~= nil then
				ps._collectTrackedPlayers(seenPlayers, playersToDetach)
			end
		end
		for _, p in ipairs(playersToDetach) do
			pcall(Lifecycle.flushPlayerCleanups, p)
			Lifecycle.departedPlayers[p] = true
			pcall(SavedState.detach, p)
		end
		local tSvc = Env.getTask()
		local waitFn = tSvc.wait
		if waitFn ~= nil then
			local deadline = Env.getClock() + 25
			while SavedState.getInFlightReleases() > 0 and Env.getClock() < deadline do
				waitFn(0.05)
			end
		end
	end

	activeBindToCloseHandler = onBindToClose
	local env = Env.getEnv()
	if env ~= nil and env.bindToClose ~= nil then
		env.bindToClose(onBindToClose)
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

-- Server check runners

local function recordCheckStep(
	trace: any?,
	checkLabels: { string }?,
	index: number,
	outcome: string,
	stepStart: number?,
	detail: string?
)
	if trace ~= nil and activeInspector ~= nil then
		local stepMs = if stepStart ~= nil then math.max(0, (Env.getClock() - stepStart) * 1000) else 0
		local label = if checkLabels ~= nil and checkLabels[index] ~= nil
			then checkLabels[index]
			else string.format("#%d", index)
		activeInspector.recordCheckStep(trace, index, label, outcome, stepMs, detail)
	end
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
	local failedIndex = 0
	local co = coroutine.create(function(...: any): (boolean, number, string, string, string?)
		for i = 1, #checks do
			failedIndex = i
			local stepStart = if trace ~= nil then Env.getClock() else 0
			local ok, allowed, reason = pcall(checks[i], player, endpointInfo, ...)
			if not ok then
				local detail = Env.sanitizeControlText(Env.safeToString(allowed))
				recordCheckStep(trace, checkLabels, i, "error", stepStart, detail)
				return false, i, "error", detail, nil
			end
			if type(allowed) ~= "boolean" then
				local gotType = typeof(allowed)
				recordCheckStep(trace, checkLabels, i, "non-bool", stepStart, gotType)
				return false, i, "non-bool", gotType, nil
			end
			if not allowed then
				local rsn = if type(reason) == "string" then reason else nil
				recordCheckStep(trace, checkLabels, i, "reject", stepStart, rsn)
				return false, i, "reject", "", rsn
			end
			recordCheckStep(trace, checkLabels, i, "pass", stepStart, nil)
		end
		return true, 0, "ok", "", nil
	end)

	local resumeOk, result, fIdx, fKind, fDetail, fReason = coroutine.resume(co, ...)
	if not resumeOk then
		pcall(coroutine.close, co)
		local detail = Env.sanitizeControlText(Env.safeToString(result))
		Env.warnPlayer(
			player,
			"[RoGrid] Error in check #%d on unreliable endpoint '%s': %s",
			failedIndex,
			remoteName,
			detail
		)
		return false, "error", detail
	end

	if coroutine.status(co) ~= "dead" then
		local cancelFn = (Env.getTask() :: any).cancel
		if type(cancelFn) == "function" then
			pcall(cancelFn, co)
		end
		pcall(coroutine.close, co)
		recordCheckStep(trace, checkLabels, failedIndex, "yield", nil, "check yielded")
		Env.warnPlayer(
			player,
			"[RoGrid] Check #%d on unreliable endpoint '%s' must not yield; cache async checks in memory or use RoGrid.event",
			failedIndex,
			remoteName
		)
		return false, "error", "check yielded"
	end

	if result == true then
		return true, "ok", nil
	end
	if fKind == "error" then
		Env.warnPlayer(
			player,
			"[RoGrid] Error in check #%d on unreliable endpoint '%s': %s",
			fIdx,
			remoteName,
			fDetail
		)
		return false, "error", fDetail
	elseif fKind == "non-bool" then
		Env.warnPlayer(
			player,
			"[RoGrid] Check #%d on unreliable endpoint '%s' must return a boolean (got %s)",
			fIdx,
			remoteName,
			fDetail
		)
		return false, "error", "check returned non-boolean (" .. fDetail .. ")"
	end
	return false, "rejected", fReason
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
		if not Lifecycle.isPlayerCurrentlyInGame(player) then
			return "left", nil
		end
		local stepStart = if trace ~= nil then Env.getClock() else 0
		local ok, allowed, reason = pcall(checks[i], player, endpointInfo, ...)
		if not Lifecycle.isPlayerCurrentlyInGame(player) then
			recordCheckStep(trace, checkLabels, i, "left", stepStart, nil)
			return "left", nil
		end
		if not ok then
			local detail = Env.sanitizeControlText(Env.safeToString(allowed))
			recordCheckStep(trace, checkLabels, i, "error", stepStart, detail)
			Env.warnPlayer(
				player,
				"[RoGrid] Error in check #%d on %s '%s': %s",
				i,
				kind,
				remoteName,
				detail
			)
			return "error", detail
		end
		if type(allowed) ~= "boolean" then
			local gotType = typeof(allowed)
			recordCheckStep(trace, checkLabels, i, "non-bool", stepStart, gotType)
			Env.warnPlayer(
				player,
				"[RoGrid] Check #%d on %s '%s' must return a boolean (got %s)",
				i,
				kind,
				remoteName,
				gotType
			)
			return "error", "check returned non-boolean (" .. gotType .. ")"
		end
		if not allowed then
			local rejectReason = if type(reason) == "string" then reason else nil
			recordCheckStep(trace, checkLabels, i, "reject", stepStart, rejectReason)
			return "reject", rejectReason
		end
		recordCheckStep(trace, checkLabels, i, "pass", stepStart, nil)
	end
	if not Lifecycle.isPlayerCurrentlyInGame(player) then
		return "left", nil
	end
	return "pass", nil
end

local STATE_BIND_GROUPS = {
	{ field = "state", kind = "state", checkKeyKind = false, passShape = false },
	{ field = "playerState", kind = "playerState", checkKeyKind = false, passShape = false },
	{ field = "savedState", kind = "savedState", checkKeyKind = false, passShape = true },
	{ field = "mirrorState", kind = "mirrorState", checkKeyKind = false, passShape = false },
	{ field = "publicMap", kind = "publicMap", checkKeyKind = true, passShape = false },
	{ field = "privateMap", kind = "privateMap", checkKeyKind = true, passShape = false },
}

function Server.registerServerModule(
	modulePath: string,
	moduleTable: { [string]: any },
	schema: RuntimeSchema
)
	local moduleEndpoints = if schema.server ~= nil then schema.server[modulePath] else nil
	local hasAnyModuleState = false
	for _, grp in ipairs(STATE_BIND_GROUPS) do
		local bucket = (schema :: any)[grp.field]
		local group: { [string]: StateSchema }? = if bucket ~= nil then bucket[modulePath] else nil
		if group ~= nil then
			hasAnyModuleState = true
			for stateName, stSchema in pairs(group) do
				local handle = moduleTable[stateName]
				assert(
					type(handle) == "table"
						and handle.__rogrid_state == true
						and handle.kind == grp.kind,
					string.format(
						"RoGrid server %s '%s::%s' is missing or not a valid RoGrid.%s handle",
						grp.kind,
						modulePath,
						stateName,
						grp.kind
					)
				)
				if grp.checkKeyKind then
					assert(
						stSchema.keyKind == nil or handle.keyKind == stSchema.keyKind,
						string.format(
							"RoGrid server %s '%s::%s' keyKind mismatch: schema expects '%s', got '%s'",
							grp.kind,
							modulePath,
							stateName,
							tostring(stSchema.keyKind),
							tostring(handle.keyKind)
						)
					)
				end
				if grp.passShape then
					handle._bind(
						Env.makeRemoteName(modulePath, stateName),
						stSchema.validateValue,
						stSchema.reconcileShape
					)
				else
					handle._bind(Env.makeRemoteName(modulePath, stateName), stSchema.validateValue)
				end
			end
		end
	end

	if moduleEndpoints == nil then
		if not hasAnyModuleState then
			Env.logWarn(
				string.format("[RoGrid] No server endpoints or state in schema for module '%s'", modulePath)
			)
		end
		return
	end

	local root = Env.getReplicatedStorage():FindFirstChild(Env.ROOT_FOLDER_NAME)
	assert(root ~= nil, "RoGrid server not initialized; call initServer first")
	local serverFolder = root:FindFirstChild(Env.SERVER_FOLDER_NAME)
	assert(serverFolder ~= nil, "RoGrid server folder missing")

	local t = Env.getTask()
	local moduleCheckMeta = if activeServerChecks ~= nil then activeServerChecks[modulePath] else nil
	local batchMode = Batch.isServerBatchMode()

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

		local remoteName = Env.makeRemoteName(modulePath, endpointName)
		local epKind = epSchema.kind
		local epBatchId = if batchMode then epSchema.batchId else nil
		local epReplyBatchId = if batchMode then epSchema.replyBatchId else nil
		local isBatched = epBatchId ~= nil
			and epSchema.readArgs ~= nil
			and (epKind ~= "request" or epReplyBatchId ~= nil)
		local remote = if not isBatched then serverFolder:FindFirstChild(remoteName) else nil
		if not isBatched then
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
			kind = epKind,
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
		local decodeArgs = epSchema.decodeArgs

		if epKind == "event" or epKind == "unreliable" then
			local function callEventHandler(inspector: any, trace: any, player: any, ...: any)
				if inspector ~= nil then
					inspector.enterHandler(remoteName)
				end
				local ok, err = pcall(handler, player, ...)
				if inspector ~= nil then
					inspector.leaveHandler()
				end
				if not ok then
					local errStr = Env.sanitizeControlText(Env.safeToString(err))
					Env.logWarn(string.format("[RoGrid] Error in %s handler '%s': %s", epKind, remoteName, errStr))
					if trace ~= nil then
						inspector.finishTrace(trace, "error", errStr, nil, false)
					end
				elseif trace ~= nil then
					inspector.finishTrace(trace, "ok", nil, nil, false)
				end
			end

			local function dispatchEvent(inspector: any, trace: any, player: any, ...: any)
				if combinedChecks == nil then
					callEventHandler(inspector, trace, player, ...)
					return
				end
				if not Lifecycle.isPlayerCurrentlyInGame(player) then
					if trace ~= nil then
						inspector.finishTrace(trace, "left", "player left", nil, false)
					end
					return
				end
				if epKind == "unreliable" then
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
				else
					local packed = table.pack(...)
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

			if isBatched then
				Batch.serverBatchById[epBatchId :: number] = {
					kind = "event",
					remoteName = remoteName,
					readArgs = epSchema.readArgs,
					fastHandler = if combinedChecks == nil then handler else nil,
					dispatch = function(player: any, exactBytes: number, ...: any)
						local inspector = activeInspector
						local trace = if inspector ~= nil
							then inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"event",
								player,
								table.pack(...),
								remoteName,
								exactBytes
							)
							else nil
						dispatchEvent(inspector, trace, player, ...)
					end,
				}
			elseif isBufferWire and decodeArgs ~= nil then
				local function dispatchBufferFast(player: any, ok: boolean, err: any, ...: any)
					if not ok then
						Env.warnPlayer(
							player,
							"[RoGrid] Dropped invalid %s '%s' from %s: %s",
							epKind,
							remoteName,
							tostring(player),
							tostring(err)
						)
						return
					end
					dispatchEvent(nil, nil, player, ...)
				end

				remote.OnServerEvent:Connect(function(player: any, ...: any)
					local inspector = activeInspector
					if inspector == nil then
						dispatchBufferFast(player, decodeArgs(...))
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
						epKind,
						player,
						nil,
						remoteName,
						exactBytes
					)
					local decPack = table.pack(decodeArgs(...))
					if not decPack[1] then
						local errText = tostring(decPack[2])
						Env.warnPlayer(
							player,
							"[RoGrid] Dropped invalid %s '%s' from %s: %s",
							epKind,
							remoteName,
							tostring(player),
							errText
						)
						trace.packedArgs = table.pack(...)
						inspector.finishTrace(trace, "invalid", errText, nil, false)
						return
					end
					trace.packedArgs = Env.sliceDecodedArgs(decPack)
					dispatchEvent(inspector, trace, player, table.unpack(decPack, 3, decPack.n))
				end)
			else
				remote.OnServerEvent:Connect(function(player: any, ...: any)
					local inspector = activeInspector
					local trace = if inspector ~= nil
						then inspector.beginTrace(
							"c2s",
							modulePath,
							endpointName,
							epKind,
							player,
							table.pack(...),
							remoteName
						)
						else nil
					if validateArgs ~= nil then
						local callOk, argsOk, argsErr = pcall(validateArgs, ...)
						if not callOk or not argsOk then
							local errText = if callOk then tostring(argsErr) else "validator error"
							Env.warnPlayer(
								player,
								"[RoGrid] Dropped invalid %s '%s' from %s: %s",
								epKind,
								remoteName,
								tostring(player),
								errText
							)
							if trace ~= nil then
								inspector.finishTrace(trace, "invalid", errText, nil, false)
							end
							return
						end
					end
					dispatchEvent(inspector, trace, player, ...)
				end)
			end
		elseif epKind == "request" then
			local validateReturn = epSchema.validateReturn
			local encodeReturn = epSchema.encodeReturn
			local encodeReplyOk = epSchema.encodeReplyOk
			local maxReqBytes = epSchema.maxBytes or Codec.MAX_RELIABLE_BYTES

			local sendOk: (player: any, requestId: number, result: any) -> (boolean, string?, boolean?)
			local sendErr: (player: any, requestId: number, reason: string) -> ()

			if isBatched and epReplyBatchId ~= nil then
				local writeReturn = epSchema.writeReturn
				local returnHasRefs = epSchema.returnHasRefs == true
				local replyId = epReplyBatchId

				sendErr = function(player: any, requestId: number, reason: string)
					Batch.queueReplyErr(player, replyId, requestId, reason)
					Batch.flushServerIfNoHeartbeat()
				end
				sendOk = function(player: any, requestId: number, result: any): (boolean, string?, boolean?)
					local okSend, errSend =
						Batch.queueReplyOk(player, replyId, returnHasRefs, writeReturn, requestId, result)
					if okSend then
						Batch.flushServerIfNoHeartbeat()
					end
					return okSend, errSend, false
				end
			elseif isBufferWire then
				local encodeReplyErr = Codec.encodeReplyErr
				local codecEncodeReplyOk = Codec.encodeReplyOk

				sendErr = function(player: any, requestId: number, reason: string)
					remote:FireClient(player, encodeReplyErr(requestId, reason))
				end
				sendOk = function(player: any, requestId: number, result: any): (boolean, string?, boolean?)
					local replyBuf: buffer
					local retRefs: { any }? = nil
					local retRefCount: number? = 0
					if encodeReplyOk ~= nil then
						local encOk, bufOrErr, refs, rc = encodeReplyOk(requestId, result)
						if not encOk then
							return false, tostring(bufOrErr), false
						end
						replyBuf = bufOrErr :: buffer
						retRefs = refs
						retRefCount = rc
					else
						local retBuf: buffer? = nil
						if encodeReturn ~= nil then
							local encOk, bufOrErr, refs, rc = encodeReturn(result)
							if not encOk then
								return false, tostring(bufOrErr), false
							end
							retBuf = bufOrErr
							retRefs = refs
							retRefCount = rc
						end
						local envOk, envOrErr = pcall(codecEncodeReplyOk, requestId, retBuf, maxReqBytes)
						if not envOk then
							return false, tostring(envOrErr), true
						end
						replyBuf = envOrErr :: buffer
					end
					if StateWire.isAnyDirty() then
						StateWire.flushStates()
					end
					if retRefCount == nil or retRefCount == 0 or retRefs == nil then
						remote:FireClient(player, replyBuf)
					else
						Env.fireClientPacked(remote, player, replyBuf, retRefs, retRefCount)
					end
					return true, nil, false
				end
			else
				sendErr = function(player: any, requestId: number, reason: string)
					remote:FireClient(player, requestId, false, reason)
				end
				sendOk = function(player: any, requestId: number, result: any): (boolean, string?, boolean?)
					if validateReturn ~= nil then
						local retOk, retErr = validateReturn(result)
						if not retOk then
							return false, tostring(retErr), false
						end
					end
					if StateWire.isAnyDirty() then
						StateWire.flushStates()
					end
					remote:FireClient(player, requestId, true, result)
					return true, nil, false
				end
			end

			local function runRequest(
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
							local safeReason = Env.sanitizeRejectReason(rejectReason)
							sendErr(player, requestId, safeReason)
							if trace ~= nil then
								inspector.finishTrace(trace, "rejected", safeReason, safeReason, true)
							end
						elseif status == "error" then
							sendErr(player, requestId, "Internal server error")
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

				if combinedChecks ~= nil and not Lifecycle.isPlayerCurrentlyInGame(player) then
					if trace ~= nil then
						inspector.finishTrace(trace, "left", "player left", nil, false)
					end
					return
				end

				if not ok then
					local errStr = Env.sanitizeControlText(Env.safeToString(result))
					Env.logWarn(string.format("[RoGrid] Error in request handler '%s': %s", remoteName, errStr))
					sendErr(player, requestId, "Internal server error")
					if trace ~= nil then
						inspector.finishTrace(trace, "error", errStr, "Internal server error", true)
					end
					return
				end

				local okSend, errStr, isEnvelopeErr = sendOk(player, requestId, result)
				if not okSend then
					local msg = tostring(errStr)
					if isEnvelopeErr then
						Env.logWarn(
							string.format("[RoGrid] Reply envelope error for request '%s': %s", remoteName, msg)
						)
					else
						Env.logWarn(
							string.format("[RoGrid] Invalid return value from request handler '%s': %s", remoteName, msg)
						)
					end
					sendErr(player, requestId, "Internal server error")
					if trace ~= nil then
						inspector.finishTrace(
							trace,
							"error",
							if isEnvelopeErr then msg else "invalid return: " .. msg,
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

			local function dropInvalidRequest(
				player: any,
				inspector: any,
				reason: string,
				rawPack: any,
				exactBytes: number?
			)
				Env.warnPlayer(
					player,
					"[RoGrid] Dropped request '%s' from %s: %s",
					remoteName,
					tostring(player),
					reason
				)
				if inspector ~= nil then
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
					inspector.finishTrace(tDrop, "invalid", reason, nil, false)
				end
			end

			local function rejectBadRequestArgs(
				player: any,
				requestId: number,
				inspector: any,
				trace: any,
				errText: string,
				rawPack: any
			)
				Env.warnPlayer(
					player,
					"[RoGrid] Rejected invalid request args for '%s' from %s: %s",
					remoteName,
					tostring(player),
					errText
				)
				sendErr(player, requestId, "Invalid request arguments")
				if trace ~= nil then
					if rawPack ~= nil then
						trace.packedArgs = rawPack
					end
					inspector.finishTrace(trace, "invalid", errText, "Invalid request arguments", true)
				end
			end

			local function spawnCheckedRequest(
				player: any,
				requestId: number,
				inspector: any,
				trace: any,
				...: any
			)
				if combinedChecks ~= nil and not Lifecycle.isPlayerCurrentlyInGame(player) then
					if trace ~= nil then
						inspector.finishTrace(trace, "left", "player left", nil, false)
					end
					return
				end
				t.spawn(runRequest, player, requestId, inspector, trace, ...)
			end

			if isBatched and epReplyBatchId ~= nil then
				Batch.serverBatchById[epBatchId :: number] = {
					kind = "request",
					remoteName = remoteName,
					readArgs = epSchema.readArgs,
					rejectInvalid = function(player: any, reqId: number, decErr: any)
						local inspector = activeInspector
						local trace = if inspector ~= nil
							then inspector.beginTrace(
								"c2s",
								modulePath,
								endpointName,
								"request",
								player,
								nil,
								remoteName
							)
							else nil
						rejectBadRequestArgs(player, reqId, inspector, trace, tostring(decErr), nil)
					end,
					dispatch = function(player: any, reqId: number, exactBytes: number, ...: any)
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
						spawnCheckedRequest(player, reqId, inspector, trace, ...)
					end,
				}
			elseif isBufferWire then
				local readRequestHeader = Codec.readRequestHeader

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
						rejectBadRequestArgs(player, requestId, inspector, trace, tostring(decErr), rawPack)
						return
					end
					if trace ~= nil then
						trace.packedArgs = table.pack(...)
					end
					spawnCheckedRequest(player, requestId, inspector, trace, ...)
				end

				remote.OnServerEvent:Connect(function(player: any, rawBuf: any, ...: any)
					local inspector = activeInspector
					local hOk, requestId, startOff = readRequestHeader(rawBuf, maxReqBytes)
					if not hOk then
						local exactBytes: number? = if type(rawBuf) == "buffer" then buffer.len(rawBuf) else nil
						local rawPack = if inspector == nil
							then nil
							elseif rawBuf == nil and select("#", ...) == 0 then Env.EMPTY_PACKED
							else table.pack(rawBuf, ...)
						dropInvalidRequest(player, inspector, "invalid request header", rawPack, exactBytes)
						return
					end
					local trace: any = nil
					local rawPack: any = nil
					if inspector ~= nil then
						local exactBytes: number? = buffer.len(rawBuf)
						rawPack = if decodeArgs ~= nil then table.pack(rawBuf, ...) else nil
						trace = inspector.beginTrace(
							"c2s",
							modulePath,
							endpointName,
							"request",
							player,
							if decodeArgs == nil then Env.EMPTY_PACKED else nil,
							remoteName,
							exactBytes
						)
					end
					if decodeArgs ~= nil then
						dispatchBufferReq(
							player,
							requestId,
							inspector,
							trace,
							rawPack,
							decodeArgs(rawBuf, startOff, ...)
						)
					else
						spawnCheckedRequest(player, requestId, inspector, trace)
					end
				end)
			else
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
						local callOk, argsOk, argsErr = pcall(validateArgs, ...)
						if not callOk or not argsOk then
							local errText = if callOk then tostring(argsErr) else "validator error"
							rejectBadRequestArgs(player, requestId, inspector, trace, errText, nil)
							return
						end
					end
					spawnCheckedRequest(player, requestId, inspector, trace, ...)
				end

				remote.OnServerEvent:Connect(function(player: any, ...: any)
					local inspector = activeInspector
					if select("#", ...) < 1 then
						dropInvalidRequest(player, inspector, "missing requestId", nil, nil)
						return
					end
					local requestId = (select(1, ...))
					if
						type(requestId) ~= "number"
						or requestId * 0 ~= 0
						or requestId < 1
						or requestId % 1 ~= 0
					then
						dropInvalidRequest(player, inspector, "invalid requestId", nil, nil)
						return
					end
					dispatchStandardReq(player, requestId, inspector, select(2, ...))
				end)
			end
		else
			error("Unsupported RoGrid server endpoint kind: " .. tostring(epKind), 2)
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

function Server.markServerReady()
	local root = Env.getReplicatedStorage():FindFirstChild(Env.ROOT_FOLDER_NAME)
	assert(root ~= nil, "RoGrid server not initialized; call initServer first")
	root:SetAttribute("Ready", true)
	Lifecycle.setServerInitPendingReady(false)
	Lifecycle.dispatchAllExistingPlayers()
end

-- Server -> Client event proxy

function Server.createClientEventProxy(
	modulePath: string,
	endpointName: string,
	kind: EventKind,
	epSchema: ClientEndpointSchema?
): ClientEventProxy
	assert(
		kind == "event" or kind == "unreliable",
		"createClientEventProxy kind must be 'event' or 'unreliable'"
	)
	local remoteName = Env.makeRemoteName(modulePath, endpointName)
	local isBufferWire = epSchema ~= nil and epSchema.wire == "buffer"
	local encodeArgs = if isBufferWire then (epSchema :: any).encodeArgs else nil
	local staticSize = if epSchema ~= nil then epSchema.staticSize else nil
	local checkUnreliableSize = kind == "unreliable"
		and (staticSize == nil or staticSize >= Codec.UNRELIABLE_SEND_WARN_BYTES)
	local isReliable = kind == "event"
	local batchId = if isReliable and epSchema ~= nil then epSchema.batchId else nil
	local batchWriteArgs = if batchId ~= nil and epSchema ~= nil then epSchema.writeArgs else nil
	local batchHasRefs = if epSchema ~= nil then epSchema.hasRefs == true else false

	local function recordS2C(targetLabel: string, player: any, exactBytes: number?, ...: any)
		local inspector = activeInspector
		if inspector ~= nil then
			inspector.recordS2C(
				modulePath,
				endpointName,
				kind,
				targetLabel,
				player,
				table.pack(...),
				remoteName,
				exactBytes
			)
		end
	end

	local function getAllLabel(): string
		local count = 0
		pcall(function()
			count = #Env.getPlayers():GetPlayers()
		end)
		return string.format("All (%d)", count)
	end

	if batchId ~= nil and batchWriteArgs ~= nil then
		local epId: number = batchId
		local writeFn = batchWriteArgs
		return table.freeze({
			fire = function(player: any, ...: any)
				local ok, err, writtenBytes =
					Batch.queuePlayerEncoded(player, epId, batchHasRefs, writeFn, ...)
				if not ok then
					error(string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)), 2)
				end
				recordS2C("fire", player, writtenBytes, ...)
				Batch.flushServerIfNoHeartbeat()
			end,
			fireAll = function(...: any)
				local ok, err, writtenBytes =
					Batch.queueGlobalEncoded(epId, batchHasRefs, writeFn, ...)
				if not ok then
					error(string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)), 2)
				end
				if activeInspector ~= nil then
					recordS2C(getAllLabel(), nil, writtenBytes, ...)
				end
				Batch.flushServerIfNoHeartbeat()
			end,
			fireExcept = function(excludedPlayer: any, ...: any)
				local players = Env.getPlayers():GetPlayers()
				local ok, err, sliceLen, sentCount =
					Batch.queuePlayersPreEncoded(players, excludedPlayer, epId, batchHasRefs, writeFn, ...)
				if not ok then
					error(string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)), 2)
				end
				if activeInspector ~= nil then
					recordS2C(string.format("Except (%d)", sentCount), nil, sliceLen, ...)
				end
				Batch.flushServerIfNoHeartbeat()
			end,
			fireList = function(players: { any }, ...: any)
				local ok, err, sliceLen =
					Batch.queuePlayersPreEncoded(players, nil, epId, batchHasRefs, writeFn, ...)
				if not ok then
					error(string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)), 2)
				end
				if activeInspector ~= nil then
					recordS2C(string.format("List (%d)", #players), nil, sliceLen, ...)
				end
				Batch.flushServerIfNoHeartbeat()
			end,
		})
	end

	local resolveRemote = Env.createRemoteResolver(Env.CLIENT_FOLDER_NAME, remoteName, false)

	if encodeArgs ~= nil then
		local function encodeS2COrThrow(...: any): (buffer?, { any }?, number?)
			local ok, bufOrErr, refs, refCount = encodeArgs(...)
			if not ok then
				error(string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(bufOrErr)), 3)
			end
			if checkUnreliableSize then
				Env.warnUnreliableSize(remoteName, bufOrErr)
			end
			return bufOrErr, refs, refCount
		end

		return table.freeze({
			fire = function(player: any, ...: any)
				local buf, refs, refCount = encodeS2COrThrow(...)
				if isReliable and StateWire.isAnyDirty() then
					StateWire.flushStates()
				end
				if activeInspector ~= nil then
					recordS2C("fire", player, if buf ~= nil then buffer.len(buf) else 0, ...)
				end
				Env.fireClientPacked(resolveRemote(), player, buf, refs, refCount)
			end,
			fireAll = function(...: any)
				local buf, refs, refCount = encodeS2COrThrow(...)
				if isReliable and StateWire.isAnyDirty() then
					StateWire.flushStates()
				end
				if activeInspector ~= nil then
					recordS2C(getAllLabel(), nil, if buf ~= nil then buffer.len(buf) else 0, ...)
				end
				local remote = resolveRemote()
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
				if isReliable and StateWire.isAnyDirty() then
					StateWire.flushStates()
				end
				local remote = resolveRemote()
				local players = Env.getPlayers():GetPlayers()
				local sentCount = 0
				for i = 1, #players do
					local player = players[i]
					if player ~= excludedPlayer then
						sentCount += 1
						Env.fireClientPacked(remote, player, buf, refs, refCount)
					end
				end
				if activeInspector ~= nil then
					recordS2C(
						string.format("Except (%d)", sentCount),
						nil,
						if buf ~= nil then buffer.len(buf) else 0,
						...
					)
				end
			end,
			fireList = function(players: { any }, ...: any)
				local buf, refs, refCount = encodeS2COrThrow(...)
				if isReliable and StateWire.isAnyDirty() then
					StateWire.flushStates()
				end
				local remote = resolveRemote()
				for i = 1, #players do
					Env.fireClientPacked(remote, players[i], buf, refs, refCount)
				end
				if activeInspector ~= nil then
					recordS2C(
						string.format("List (%d)", #players),
						nil,
						if buf ~= nil then buffer.len(buf) else 0,
						...
					)
				end
			end,
		})
	end

	return table.freeze({
		fire = function(player: any, ...: any)
			if isReliable and StateWire.isAnyDirty() then
				StateWire.flushStates()
			end
			recordS2C("fire", player, nil, ...)
			resolveRemote():FireClient(player, ...)
		end,
		fireAll = function(...: any)
			if isReliable and StateWire.isAnyDirty() then
				StateWire.flushStates()
			end
			if activeInspector ~= nil then
				recordS2C(getAllLabel(), nil, nil, ...)
			end
			resolveRemote():FireAllClients(...)
		end,
		fireExcept = function(excludedPlayer: any, ...: any)
			if isReliable and StateWire.isAnyDirty() then
				StateWire.flushStates()
			end
			local remote = resolveRemote()
			local players = Env.getPlayers():GetPlayers()
			local sentCount = 0
			for i = 1, #players do
				local player = players[i]
				if player ~= excludedPlayer then
					sentCount += 1
					remote:FireClient(player, ...)
				end
			end
			if activeInspector ~= nil then
				recordS2C(string.format("Except (%d)", sentCount), nil, nil, ...)
			end
		end,
		fireList = function(players: { any }, ...: any)
			if isReliable and StateWire.isAnyDirty() then
				StateWire.flushStates()
			end
			local remote = resolveRemote()
			for i = 1, #players do
				remote:FireClient(players[i], ...)
			end
			if activeInspector ~= nil then
				recordS2C(string.format("List (%d)", #players), nil, nil, ...)
			end
		end,
	})
end

return table.freeze(Server)
