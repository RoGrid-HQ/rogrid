--!strict
-- RoGrid Studio Companion Plugin
-- Connects Roblox Studio to `rogrid dev` for live Workspace/DataModel sourcemap sync,
-- CollectionService tag autocomplete, and Studio Output streaming.

local CollectionService = game:GetService("CollectionService")
local HttpService = game:GetService("HttpService")
local LogService = game:GetService("LogService")
local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")
local ServerScriptService = game:GetService("ServerScriptService")
local ServerStorage = game:GetService("ServerStorage")
local TweenService = game:GetService("TweenService")

local DEFAULT_HOST = "127.0.0.1"
local DEFAULT_PORT = 34873
local MAX_WORLD_DEPTH = 64
local MAX_WORLD_NODES = 25000
local MAX_NAME_WATCHERS = 4000
local WORLD_DEBOUNCE_SECONDS = 0.25
local LOG_FLUSH_INTERVAL_SECONDS = 0.10
local TELEMETRY_FLUSH_INTERVAL_SECONDS = 0.25
local TELEMETRY_HEARTBEAT_SECONDS = 5
local INSPECTOR_BINDABLE_NAME = "__RoGridInspector"
local CLIENT_LOGS_REMOTE_NAME = "__RoGridDevClientLogs"
local MAX_LOG_QUEUE = 200
local MAX_LOG_BATCH = 50
local SYNC_TICK_SECONDS = 1
local AUTO_RECONNECT_SECONDS = 2

local SETTING_HOST = "RoGrid_CompanionHost"
local SETTING_PORT = "RoGrid_CompanionPort"
local SETTING_AUTO_CONNECT = "RoGrid_AutoConnect"
local SETTING_STREAM_OUTPUT = "RoGrid_StreamOutput"
local SETTING_ACTIVE = "RoGrid_CompanionActive"

local TOOLBAR_ICON = "rbxasset://textures/StudioSharedUI/grid@2x.png"

local SYNCED_SERVICES = {
	"Workspace",
	"StarterGui",
	"ServerStorage",
	"Lighting",
	"SoundService",
	"ReplicatedFirst",
	"ReplicatedStorage",
}

local TAG_SERVICES = {
	"Workspace",
	"ReplicatedStorage",
	"ReplicatedFirst",
	"ServerStorage",
	"ServerScriptService",
	"StarterGui",
	"StarterPack",
	"StarterPlayer",
	"Lighting",
	"SoundService",
	"Teams",
	"TextChatService",
	"MaterialService",
	"Chat",
}

local TAG_SERVICE_SET: { [string]: boolean } = {}
for _, serviceName in TAG_SERVICES do
	TAG_SERVICE_SET[serviceName] = true
end

local SKIPPED_SERVICE_CHILDREN: { [string]: { [string]: boolean } } = {
	ReplicatedStorage = { RoGrid = true, __RoGridNet = true },
	ReplicatedFirst = { RoGrid = true },
	ServerScriptService = { RoGrid = true },
}

local function isSkippedStarterPlayerDescendant(starterPlayer: Instance, inst: Instance): boolean
	local sps = starterPlayer:FindFirstChild("StarterPlayerScripts")
	if sps == nil then
		return false
	end
	local rogrid = sps:FindFirstChild("RoGrid")
	if rogrid == nil then
		return false
	end
	return inst == rogrid or inst:IsDescendantOf(rogrid)
end

type PingInfo = {
	projectName: string,
	place: string?,
	multiPlace: boolean,
	allowedPlaceIds: { number },
	blockedPlaceIds: { number },
	knownPlaces: { [string]: string },
}

type WorldNodePayload = {
	name: string,
	className: string,
	children: { WorldNodePayload }?,
}

type LogEntryPayload = {
	message: string,
	level: string,
}

--------------------------------------------------------------------------------
-- Networking & helpers
--------------------------------------------------------------------------------

local function parsePort(raw: any): number
	local n = tonumber(raw)
	if type(n) == "number" and n >= 1 and n <= 65535 and n == math.floor(n) then
		return n
	end
	return DEFAULT_PORT
end

local function sanitizeHost(raw: any): string
	if type(raw) ~= "string" then
		return DEFAULT_HOST
	end
	local host = raw:gsub("%s+", ""):gsub("^[hH][tT][tT][pP][sS]?://", ""):gsub("^/+", "")
	host = (host:match("^[^/]*") or ""):lower()
	host = host:match("^([^:]+):%d*$") or host
	if host == "" or #host > 253 or not host:match("^[%w%.%-_]+$") then
		return DEFAULT_HOST
	end
	return host
end

local function isLoopbackHost(host: string): boolean
	return host == "localhost" or host == "127.0.0.1"
end

local function baseUrl(host: string, port: number): string
	local target = if host == "localhost" then "127.0.0.1" else host
	return `http://{target}:{port}`
end

local function mapMessageType(messageType: Enum.MessageType): string
	if messageType == Enum.MessageType.MessageError then
		return "error"
	elseif messageType == Enum.MessageType.MessageWarning then
		return "warning"
	elseif messageType == Enum.MessageType.MessageInfo then
		return "info"
	end
	return "output"
end

local function isSkippedServiceDescendant(service: Instance, skipSet: { [string]: boolean }, inst: Instance): boolean
	local current: Instance? = inst
	while current and current ~= service do
		if current.Parent == service then
			return skipSet[current.Name] == true
		end
		current = current.Parent
	end
	return false
end

local function checkGameTagInstance(inst: Instance, cache: { [Instance]: boolean }): boolean
	local chain: { Instance } = {}
	local current: Instance? = inst
	local result = false
	while current ~= nil do
		local hit: boolean? = cache[current]
		if hit ~= nil then
			result = hit
			break
		end
		if current == game then
			break
		end
		table.insert(chain, current)
		local parent = current.Parent
		if parent == nil then
			break
		end
		if parent == game then
			result = TAG_SERVICE_SET[current.ClassName] == true
			break
		end
		local grandParent = parent.Parent
		if grandParent == game then
			local skipSet = SKIPPED_SERVICE_CHILDREN[parent.ClassName]
			if skipSet ~= nil and skipSet[current.Name] then
				break
			end
		elseif
			grandParent ~= nil
			and current.Name == "RoGrid"
			and parent.Name == "StarterPlayerScripts"
			and grandParent.ClassName == "StarterPlayer"
			and grandParent.Parent == game
		then
			break
		end
		current = parent
	end
	for _, node in chain do
		cache[node] = result
	end
	return result
end

local JSON_HEADERS: { [string]: string | Secret } = { ["Content-Type"] = "application/json" }

local function postRawJsonWithResponse(url: string, encoded: string): (boolean, any, number?)
	local reqOk, res = pcall(function()
		return HttpService:RequestAsync({
			Url = url,
			Method = "POST",
			Headers = JSON_HEADERS,
			Body = encoded,
		})
	end)
	if not reqOk then
		return false, nil, nil
	end
	if not res.Success then
		return false, nil, res.StatusCode
	end
	local decOk, data = pcall(HttpService.JSONDecode, HttpService, res.Body or "")
	return true, if decOk then data else nil, res.StatusCode
end

local function postJsonWithResponse(url: string, payload: any): (boolean, any, number?)
	local encodeOk, encoded = pcall(HttpService.JSONEncode, HttpService, payload)
	if not encodeOk then
		return false, nil, 400
	end
	return postRawJsonWithResponse(url, encoded)
end

local function isTransientPostError(statusCode: number?): boolean
	return statusCode == nil or statusCode >= 500
end

local function postJsonWithStatus(url: string, payload: any): (boolean, number?)
	local ok, _data, statusCode = postJsonWithResponse(url, payload)
	return ok, statusCode
end

local function postJson(url: string, payload: any): boolean
	local ok = postJsonWithResponse(url, payload)
	return ok
end

local MAX_LOG_BATCH_RETRIES = 3

local activeMaxWorldNodes = MAX_WORLD_NODES
local activeSyncedServices: { string } = SYNCED_SERVICES

local function getRoGridFolderAttribute(attrName: string): any
	local ok, val = pcall(function()
		local rogridFolder = ServerScriptService:FindFirstChild("RoGrid")
		return if rogridFolder ~= nil then rogridFolder:GetAttribute(attrName) else nil
	end)
	return if ok then val else nil
end

local function getSyncedPlaceAttribute(): string?
	local attr = getRoGridFolderAttribute("RoGridPlace")
	return if type(attr) == "string" and attr ~= "" then attr else nil
end

local function getSyncedCompanionPortAttribute(): number?
	local attr = getRoGridFolderAttribute("RoGridCompanionPort")
	if type(attr) == "number" and attr >= 1 and attr <= 65535 and attr == math.floor(attr) then
		return attr
	end
	return nil
end

local function filterNumberArray(raw: any): { number }
	local out: { number } = {}
	if type(raw) == "table" then
		for _, v in ipairs(raw) do
			if type(v) == "number" then
				table.insert(out, v)
			end
		end
	end
	return out
end

local function numberArrayContains(arr: { number }, needle: number): boolean
	for _, v in ipairs(arr) do
		if v == needle then
			return true
		end
	end
	return false
end

local function checkPlaceMismatch(info: PingInfo): string?
	local currentPlaceId = game.PlaceId
	if currentPlaceId ~= 0 and numberArrayContains(info.blockedPlaceIds, currentPlaceId) then
		local otherName = info.knownPlaces[tostring(currentPlaceId)]
		if otherName ~= nil then
			return `This Studio window is '{otherName}' (PlaceId {currentPlaceId}), but rogrid dev is serving '{info.place or info.projectName}'.`
		end
		return `PlaceId {currentPlaceId} belongs to another place; rogrid dev is serving '{info.place or info.projectName}'.`
	end
	if #info.allowedPlaceIds > 0 and not numberArrayContains(info.allowedPlaceIds, currentPlaceId) then
		if currentPlaceId == 0 then
			return `Local unsaved file (PlaceId 0) is not allowed for '{info.place or info.projectName}'; pass --allow-local to rogrid dev.`
		end
		return `PlaceId {currentPlaceId} is not allowed for '{info.place or info.projectName}'.`
	end
	if info.multiPlace and info.place ~= nil then
		local syncedPlace = getSyncedPlaceAttribute()
		if syncedPlace ~= nil and syncedPlace ~= info.place then
			return `Studio has synced scripts for '{syncedPlace}', but companion is serving '{info.place}'.`
		end
	end
	return nil
end

local function pingServer(host: string, port: number): (boolean, PingInfo?)
	local reqOk, res = pcall(function()
		return HttpService:RequestAsync({
			Url = `{baseUrl(host, port)}/v1/ping`,
			Method = "GET",
		})
	end)
	if not reqOk or not res.Success or not res.Body then
		return false, nil
	end
	local decodeOk, data = pcall(HttpService.JSONDecode, HttpService, res.Body)
	if not decodeOk or type(data) ~= "table" or data.ok ~= true then
		return false, nil
	end
	if type(data.worldMaxNodes) == "number" and data.worldMaxNodes >= 100 then
		activeMaxWorldNodes = math.floor(data.worldMaxNodes)
	else
		activeMaxWorldNodes = MAX_WORLD_NODES
	end
	if type(data.syncedServices) == "table" and #data.syncedServices > 0 then
		local list: { string } = {}
		for _, svc in data.syncedServices do
			if type(svc) == "string" and svc ~= "" then
				table.insert(list, svc)
			end
		end
		activeSyncedServices = if #list > 0 then list else SYNCED_SERVICES
	else
		activeSyncedServices = SYNCED_SERVICES
	end
	local allowed = filterNumberArray(data.allowedPlaceIds)
	local blocked = filterNumberArray(data.blockedPlaceIds)
	local known: { [string]: string } = {}
	if type(data.knownPlaces) == "table" then
		for k, v in pairs(data.knownPlaces) do
			if type(k) == "string" and type(v) == "string" then
				known[k] = v
			end
		end
	end
	local info: PingInfo = {
		projectName = if type(data.projectName) == "string" then data.projectName else "RoGrid",
		place = if type(data.place) == "string" and data.place ~= "" then data.place else nil,
		multiPlace = data.multiPlace == true,
		allowedPlaceIds = allowed,
		blockedPlaceIds = blocked,
		knownPlaces = known,
	}
	return true, info
end

-- O(1) bounded FIFO log queue shared between Edit/Client log streamer and Server telemetry bridge.
local function createLogQueue()
	local buf: { LogEntryPayload } = table.create(MAX_LOG_QUEUE)
	local head = 1
	local count = 0
	local messageConn: RBXScriptConnection? = nil
	local active = false

	local function enqueueEntry(entry: LogEntryPayload)
		if count >= MAX_LOG_QUEUE then
			buf[head] = entry
			head = if head >= MAX_LOG_QUEUE then 1 else head + 1
		else
			local tail = head + count
			if tail > MAX_LOG_QUEUE then
				tail -= MAX_LOG_QUEUE
			end
			buf[tail] = entry
			count += 1
		end
	end

	local function push(message: string, messageType: Enum.MessageType)
		if not active then
			return
		end
		enqueueEntry({ message = message, level = mapMessageType(messageType) })
	end

	local function restoreBatch(batch: { LogEntryPayload })
		if not active then
			return
		end
		-- Prepend failed oldest entries back at the head in reverse order so chronological
		-- ordering is preserved ahead of logs captured during the failed send.
		for i = #batch, 1, -1 do
			if count >= MAX_LOG_QUEUE then
				break
			end
			head = if head <= 1 then MAX_LOG_QUEUE else head - 1
			buf[head] = batch[i]
			count += 1
		end
	end

	local function takeBatch(): { LogEntryPayload }?
		if count == 0 then
			return nil
		end
		local n = math.min(count, MAX_LOG_BATCH)
		local batch = table.create(n) :: { LogEntryPayload }
		for i = 1, n do
			batch[i] = buf[head]
			buf[head] = nil :: any
			head = if head >= MAX_LOG_QUEUE then 1 else head + 1
		end
		count -= n
		if count == 0 then
			head = 1
		end
		return batch
	end

	local function connect(seedHistory: boolean?)
		if active then
			return
		end
		active = true
		if seedHistory == true then
			local okHist, history = pcall(LogService.GetLogHistory, LogService)
			if okHist and type(history) == "table" then
				local startIdx = math.max(1, #history - MAX_LOG_QUEUE + 1)
				for i = startIdx, #history do
					local item = history[i]
					if type(item) == "table" and type(item.message) == "string" then
						local msgType = item.messageType
						local lvl = if msgType ~= nil then mapMessageType(msgType) else "output"
						enqueueEntry({ message = item.message, level = lvl })
					end
				end
			end
		end
		messageConn = LogService.MessageOut:Connect(push)
	end

	local function disconnect()
		active = false
		if messageConn then
			messageConn:Disconnect()
			messageConn = nil
		end
		table.clear(buf)
		head = 1
		count = 0
	end

	return {
		connect = connect,
		disconnect = disconnect,
		takeBatch = takeBatch,
		restoreBatch = restoreBatch,
	}
end

local function createLogStreamer(getBaseUrl: () -> string, isActive: () -> boolean, dm: string)
	local logQueue = createLogQueue()
	local flushing = false
	local running = false
	local generation = 0

	local function flushNow()
		if flushing or not isActive() then
			return
		end
		local batch = logQueue.takeBatch()
		if batch == nil then
			return
		end
		flushing = true
		postJson(`{getBaseUrl()}/v1/logs`, {
			dm = dm,
			place = getSyncedPlaceAttribute(),
			placeId = game.PlaceId,
			entries = batch,
		})
		flushing = false
	end

	local function start()
		if running then
			return
		end
		running = true
		generation += 1
		local gen = generation
		logQueue.connect()
		task.spawn(function()
			-- Flush any early buffered logs right away before waiting the first interval.
			flushNow()
			while running and gen == generation do
				task.wait(LOG_FLUSH_INTERVAL_SECONDS)
				if running and gen == generation then
					flushNow()
				end
			end
		end)
	end

	local function stop()
		running = false
		logQueue.disconnect()
	end

	return { start = start, stop = stop }
end

-- Play Solo / Run mode:
-- Server DataModel merges Studio logs + live RoGrid Inspector telemetry into batched `POST /v1/telemetry` (<=4 Hz).
-- Client DataModel only streams client Studio logs when output streaming is enabled.
if RunService:IsRunning() then
	if plugin:GetSetting(SETTING_ACTIVE) ~= true then
		return
	end
	local streamLogs = plugin:GetSetting(SETTING_STREAM_OUTPUT) ~= false
	local isServerDm = RunService:IsServer()
	if not isServerDm and not streamLogs then
		return
	end

	local host = sanitizeHost(plugin:GetSetting(SETTING_HOST))
	local port = parsePort(plugin:GetSetting(SETTING_PORT))
	local url = baseUrl(host, port)
	local running = true

	if not isServerDm then
		-- Client DataModel: Roblox Studio blocks HttpService:RequestAsync from client contexts,
		-- so buffer client LogService history + MessageOut immediately and forward batches to the
		-- dev-only Server RoGridInspector RemoteEvent (`__RoGridNet.__RoGridDevClientLogs`).
		local clientQueue = createLogQueue()
		clientQueue.connect(true)
		plugin.Unloading:Connect(function()
			running = false
			clientQueue.disconnect()
		end)
		task.spawn(function()
			local netRoot = ReplicatedStorage:WaitForChild("__RoGridNet", 15)
			local logsRemote: Instance? = if netRoot ~= nil
				then netRoot:WaitForChild(CLIENT_LOGS_REMOTE_NAME, 15)
				else nil
			if not running then
				return
			end
			if logsRemote ~= nil and logsRemote:IsA("RemoteEvent") then
				local fireRetries = 0
				while running and logsRemote.Parent ~= nil do
					local batch = clientQueue.takeBatch()
					if batch ~= nil then
						local okFire = pcall(function()
							(logsRemote :: RemoteEvent):FireServer(batch)
						end)
						if okFire then
							fireRetries = 0
						elseif running and fireRetries < MAX_LOG_BATCH_RETRIES then
							fireRetries += 1
							clientQueue.restoreBatch(batch)
						else
							fireRetries = 0
						end
					end
					task.wait(LOG_FLUSH_INTERVAL_SECONDS)
				end
				return
			end
			-- Fallback if running without RoGridInspector (e.g., standalone Studio place)
			while running do
				if pingServer(host, port) then
					local postRetries = 0
					while running do
						local batch = clientQueue.takeBatch()
						if batch ~= nil then
							local okPost, statusCode = postJsonWithStatus(`{url}/v1/logs`, {
								dm = "client",
								place = getSyncedPlaceAttribute(),
								placeId = game.PlaceId,
								entries = batch,
							})
							if okPost then
								postRetries = 0
							elseif
								running
								and isTransientPostError(statusCode)
								and postRetries < MAX_LOG_BATCH_RETRIES
							then
								postRetries += 1
								clientQueue.restoreBatch(batch)
							else
								postRetries = 0
							end
						end
						task.wait(LOG_FLUSH_INTERVAL_SECONDS)
					end
					return
				end
				task.wait(1.5)
			end
		end)
		return
	end

	-- Server DataModel: unified batched telemetry + log bridge (<=4 Hz, single in-flight request)
	local logQueue = createLogQueue()
	local childAddedConn: RBXScriptConnection? = nil
	local inspectorBindable: BindableFunction? = nil
	local lastAckSeq = 0
	local lastSessionId: string? = nil
	local lastProjectName: string? = nil
	local lastPlaceName: string? = getSyncedPlaceAttribute()
	local failedLogRetries = 0
	local lastBuildId: number? = nil
	local lastRevision: string? = nil
	local activePollKey: string? = nil
	local metadataLoaded = false
	local lastPostClock = 0
	local flushing = false
	local connected = false
	local commandPollerStarted = false

	local function updateMetadataFields(res: any)
		if type(res.sessionId) == "string" then
			lastSessionId = res.sessionId
		end
		if type(res.projectName) == "string" then
			lastProjectName = res.projectName
		end
		if type(res.place) == "string" and res.place ~= "" then
			lastPlaceName = res.place
		end
		if type(res.buildId) == "number" then
			lastBuildId = res.buildId
		end
		if type(res.revision) == "string" then
			lastRevision = res.revision
		end
	end

	local function refreshMetadataFromBindable()
		local bf = inspectorBindable
		if bf == nil or bf.Parent == nil then
			return
		end
		local okPing, pingRes = pcall(function()
			return (bf :: BindableFunction):Invoke("ping")
		end)
		if okPing and type(pingRes) == "table" then
			metadataLoaded = true
			updateMetadataFields(pingRes)
			-- Prefer the per-place companionPort stamped into SERVER_INSPECTOR_META so two
			-- Studio windows running Play Solo never clobber each other via global plugin settings.
			if isLoopbackHost(host) and type(pingRes.companionPort) == "number" then
				local metaPort = parsePort(pingRes.companionPort)
				if metaPort ~= port then
					port = metaPort
					url = baseUrl(host, port)
					connected = false
				end
			end
			if type(pingRes.pollKey) == "string" and pingRes.pollKey ~= "" then
				activePollKey = pingRes.pollKey
			end
		end
	end

	local function attachBindable(inst: Instance?)
		if inst ~= nil and inst.Name == INSPECTOR_BINDABLE_NAME and inst:IsA("BindableFunction") then
			inspectorBindable = inst
		end
	end

	attachBindable(ServerStorage:FindFirstChild(INSPECTOR_BINDABLE_NAME))
	childAddedConn = ServerStorage.ChildAdded:Connect(function(child: Instance)
		attachBindable(child)
	end)

	if streamLogs then
		logQueue.connect(true)
	end

	local function flushTelemetry(sessionEnd: boolean)
		if flushing or not connected then
			return
		end
		flushing = true

		local drained: any = nil
		local bf = inspectorBindable
		if bf ~= nil and bf.Parent == nil then
			inspectorBindable = nil
			bf = nil
		end
		if bf == nil then
			attachBindable(ServerStorage:FindFirstChild(INSPECTOR_BINDABLE_NAME))
			bf = inspectorBindable
		end
		if bf ~= nil then
			local ok, res = pcall(function()
				return bf:Invoke("drain", lastAckSeq)
			end)
			if ok and type(res) == "table" then
				drained = res
				updateMetadataFields(res)
			end
		end

		local logs = logQueue.takeBatch()
		local hasEvents = drained ~= nil and type(drained.events) == "table" and #drained.events > 0
		local hasMutations = drained ~= nil and type(drained.mutations) == "table" and #drained.mutations > 0
		local hasClientLogs = drained ~= nil and type(drained.clientLogs) == "table" and #drained.clientLogs > 0
		local hasStates = drained ~= nil and drained.states ~= nil
		local hasLogs = logs ~= nil and #logs > 0

		local nowClock = os.clock()
		local needsHeartbeat = lastSessionId ~= nil
			and (lastPostClock == 0 or (nowClock - lastPostClock) >= TELEMETRY_HEARTBEAT_SECONDS)

		if hasEvents or hasMutations or hasClientLogs or hasStates or hasLogs or sessionEnd or needsHeartbeat or (drained ~= nil and lastAckSeq == 0) then
			local payload: { [string]: any } = {
				dm = "server",
				sessionId = if drained ~= nil then drained.sessionId else lastSessionId,
				projectName = if drained ~= nil then drained.projectName else lastProjectName,
				place = if drained ~= nil and drained.place ~= nil then drained.place else lastPlaceName,
				placeId = game.PlaceId,
				buildId = if drained ~= nil then drained.buildId else lastBuildId,
				revision = if drained ~= nil then drained.revision else lastRevision,
				sessionEnd = sessionEnd,
			}
			if drained ~= nil then
				payload.dropped = drained.dropped
				payload.events = drained.events
				payload.mutations = drained.mutations
				payload.clientLogs = drained.clientLogs
				payload.states = drained.states
			end
			if logs ~= nil then
				payload.logs = logs
			end
			local okPost, statusCode = postJsonWithStatus(`{url}/v1/telemetry`, payload)
			if okPost then
				failedLogRetries = 0
				lastPostClock = os.clock()
				if drained ~= nil and type(drained.latestSeq) == "number" then
					if drained.latestSeq > lastAckSeq then
						lastAckSeq = drained.latestSeq
					elseif lastAckSeq == 0 then
						lastAckSeq = 0.5 -- mark initial empty session handshake acknowledged
					end
				end
			elseif statusCode == 409 then
				connected = false
				failedLogRetries = 0
			elseif logs ~= nil then
				if running and isTransientPostError(statusCode) and failedLogRetries < MAX_LOG_BATCH_RETRIES then
					failedLogRetries += 1
					logQueue.restoreBatch(logs)
				else
					failedLogRetries = 0
				end
			end
		end

		flushing = false
	end

	plugin.Unloading:Connect(function()
		running = false
		logQueue.disconnect()
		if childAddedConn then
			childAddedConn:Disconnect()
			childAddedConn = nil
		end
		if connected and lastSessionId ~= nil then
			pcall(flushTelemetry, true)
		end
	end)

	local function postCommandResult(pollKey: string, cmdId: string, ok: boolean, result: any, err: any)
		postJson(`{url}/v1/commands/result`, {
			pollKey = pollKey,
			place = lastPlaceName,
			placeId = game.PlaceId,
			id = cmdId,
			ok = ok,
			result = result,
			error = err,
		})
	end

	local function executeQueuedCommand(bf: BindableFunction, pollKey: string, cmd: any)
		local cmdId = if type(cmd) == "table" and type(cmd.id) == "string" then cmd.id else nil
		if cmdId == nil then
			return
		end
		local encOk, cmdJson = pcall(HttpService.JSONEncode, HttpService, cmd)
		if not encOk then
			postCommandResult(pollKey, cmdId, false, nil, "plugin failed to encode command JSON")
			return
		end
		local invOk, rawResp = pcall(function()
			return bf:Invoke("exec", cmdJson)
		end)
		local resp: any = nil
		if invOk and type(rawResp) == "string" then
			local decOk, decoded = pcall(HttpService.JSONDecode, HttpService, rawResp)
			if decOk and type(decoded) == "table" then
				resp = decoded
			end
		elseif invOk and type(rawResp) == "table" then
			resp = rawResp
		end
		if type(resp) == "table" then
			postCommandResult(pollKey, cmdId, resp.ok == true, resp.result, resp.error)
		else
			postCommandResult(
				pollKey,
				cmdId,
				false,
				nil,
				if invOk then "malformed response from RoGridInspector" else tostring(rawResp)
			)
		end
	end

	local function ensureCommandPoller()
		if commandPollerStarted or activePollKey == nil or not isLoopbackHost(host) then
			return
		end
		commandPollerStarted = true
		task.spawn(function()
			while running do
				if not connected or activePollKey == nil or inspectorBindable == nil or inspectorBindable.Parent == nil then
					task.wait(0.25)
					continue
				end
				local pollKey = activePollKey
				local bf = inspectorBindable
				local ok, data, statusCode = postJsonWithResponse(`{url}/v1/commands`, {
					pollKey = pollKey,
					sessionId = lastSessionId or "",
					projectName = lastProjectName or "",
					place = lastPlaceName,
					placeId = game.PlaceId,
					buildId = lastBuildId or 0,
					revision = lastRevision or "",
					waitMs = 2500,
				})
				if not running then
					break
				end
				if ok and type(data) == "table" and type(data.commands) == "table" and #data.commands > 0 then
					for _, cmd in ipairs(data.commands) do
						task.spawn(function()
							executeQueuedCommand(bf, pollKey, cmd)
							if running and connected then
								flushTelemetry(false)
							end
						end)
					end
				elseif statusCode == 409 then
					connected = false
					task.wait(1.5)
				elseif not ok then
					task.wait(0.5)
				end
			end
		end)
	end

	task.spawn(function()
		while running do
			if not metadataLoaded and inspectorBindable ~= nil and inspectorBindable.Parent ~= nil then
				refreshMetadataFromBindable()
			end
			if isLoopbackHost(host) and not connected then
				local attrPort = getSyncedCompanionPortAttribute()
				if attrPort ~= nil and attrPort ~= port then
					port = attrPort
					url = baseUrl(host, port)
				end
			end
			if not connected then
				local pingOk, pingInfo = pingServer(host, port)
				if pingOk and pingInfo ~= nil then
					local mismatch = checkPlaceMismatch(pingInfo)
					if mismatch == nil and pingInfo.multiPlace and pingInfo.place ~= nil and lastPlaceName ~= nil and lastPlaceName ~= pingInfo.place then
						mismatch = `Play Solo is running '{lastPlaceName}', but companion is serving '{pingInfo.place}'.`
					end
					if mismatch == nil then
						connected = true
						if activePollKey ~= nil then
							ensureCommandPoller()
						end
					else
						task.wait(1.5)
						continue
					end
				else
					task.wait(1.5)
					continue
				end
			elseif activePollKey ~= nil then
				ensureCommandPoller()
			end
			flushTelemetry(false)
			task.wait(TELEMETRY_FLUSH_INTERVAL_SECONDS)
		end
	end)
	return
end

--------------------------------------------------------------------------------
-- Edit mode state
--------------------------------------------------------------------------------

local currentHost = sanitizeHost(plugin:GetSetting(SETTING_HOST))
local savedPort = parsePort(plugin:GetSetting(SETTING_PORT))
local syncedAttrPort = if isLoopbackHost(currentHost) then getSyncedCompanionPortAttribute() else nil
local currentPort = syncedAttrPort or savedPort
local savedAuto = plugin:GetSetting(SETTING_AUTO_CONNECT)
local autoConnect = if type(savedAuto) == "boolean" then savedAuto else true
local streamOutput = plugin:GetSetting(SETTING_STREAM_OUTPUT) ~= false

local connectionState: "disconnected" | "connecting" | "connected" = "disconnected"
local connectFailed = false
local failedHost = currentHost
local failedPort = currentPort
local connectAttempt = 0
local manualDisconnect = false
local unloading = false

local activeHost = currentHost
local activePort = currentPort
local connectedProject: string? = nil
local connectedPlace: string? = nil
local connectedMultiPlace = false
local mismatchReason: string? = nil

local worldConnections: { RBXScriptConnection } = {}
local nameWatchers: { [Instance]: RBXScriptConnection } = {}
local nameWatcherCount = 0
local worldSyncGeneration = 0
local worldSyncTimer: thread? = nil
local lastWorldJson: string? = nil

local lastNodeCount: number? = nil
local lastTagCount: number? = nil
local lastSyncAt: number? = nil
local syncInFlight = false
local syncPending = false
local syncForcePending = false
local tickerGeneration = 0
local settingsOpen = false

local logStreamer = createLogStreamer(function()
	return baseUrl(activeHost, activePort)
end, function()
	return connectionState == "connected" and streamOutput
end, "edit")

--------------------------------------------------------------------------------
-- Studio Companion
--------------------------------------------------------------------------------

local C = {
	panel = Color3.fromHex("25272D"),
	line = Color3.fromHex("383B43"),
	text = Color3.fromHex("F2F3F5"),
	muted = Color3.fromHex("BCBFCA"),
	input = Color3.fromHex("191B20"),
	border = Color3.fromHex("454852"),
	button = Color3.fromHex("32353D"),
	primary = Color3.fromHex("335FFF"),
	focus = Color3.fromHex("88ACFF"),
	positive = Color3.fromHex("39D596"),
	negative = Color3.fromHex("FF8994"),
	white = Color3.new(1, 1, 1),
}
local regular = Font.fromEnum(Enum.Font.BuilderSans)
local medium = Font.fromEnum(Enum.Font.BuilderSansMedium)
local heading = Font.new(regular.Family, Enum.FontWeight.SemiBold)
local mono = Font.fromEnum(Enum.Font.RobotoMono)
local offset = UDim2.fromOffset

local toolbar = plugin:CreateToolbar("RoGrid")
local toggleButton = toolbar:CreateButton("RoGridCompanion", "Toggle RoGrid Live Companion panel", TOOLBAR_ICON, "RoGrid")
toggleButton.ClickableWhenViewportHidden = true

local widget = plugin:CreateDockWidgetPluginGuiAsync(
	"RoGridCompanionWidget",
	-- The floating frame uses 2 px horizontally and 24 px for Studio’s title bar.
	DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Float, false, false, 382, 224, 300, 166)
)
widget.Title = "RoGrid"
widget.ZIndexBehavior = Enum.ZIndexBehavior.Sibling

local function make(className: string, parent: Instance, props: { [string]: any }): any
	local inst = Instance.new(className)
	for key, value in props do
		(inst :: any)[key] = value
	end
	inst.Parent = parent
	return inst
end

local function panel(parent: Instance, name: string, color: Color3?): Frame
	return make("Frame", parent, {
		Name = name, BorderSizePixel = 0, BackgroundTransparency = if color then 0 else 1,
		BackgroundColor3 = color or C.panel, Size = UDim2.fromScale(1, 1),
	})
end

local function round(gui: GuiObject, radius: number)
	make("UICorner", gui, { CornerRadius = UDim.new(0, radius) })
end

local function outline(gui: GuiObject, color: Color3): UIStroke
	return make("UIStroke", gui, { Color = color, ApplyStrokeMode = Enum.ApplyStrokeMode.Border })
end

local function label(parent: Instance, text: string, size: number, color: Color3, font: Font?): TextLabel
	return make("TextLabel", parent, {
		BackgroundTransparency = 1, Text = text, TextSize = size, TextColor3 = color,
		FontFace = font or regular, TextXAlignment = Enum.TextXAlignment.Left,
		TextTruncate = Enum.TextTruncate.AtEnd, Size = UDim2.fromScale(1, 1),
	})
end

local function button(parent: Instance, name: string, color: Color3?): TextButton
	return make("TextButton", parent, {
		Name = name, Text = "", BorderSizePixel = 0, BackgroundColor3 = color or C.panel,
		BackgroundTransparency = if color then 0 else 1, Size = UDim2.fromScale(1, 1),
	})
end

-- The Paper glyphs are small, square alpha masks (one hexadecimal digit per pixel).
-- Share a single local sprite sheet so the installed plugin works without asset uploads.
local masks: { [string]: string } = {
	gear = "000000033300000000000008fff8000000000003e717e300000003edfa101afde30000bb640000046bb0005f20006960002f5004f400cebec004f4000ab06e101e60ba00008b09b000b80b80000ab06e101e60ba0004f400cebec004f4005f20006860002f5000bb640000046bb00003edfa101afde300000003e717e3000000000008fff800000000000003330000000",
	back = "000000000000000000000000000000000000002000000000000005f20000000000005f60000000000005f60000000000005f60000000000005fd99999999994005fd999999999940005f6000000000000005f6000000000000005f6000000000000005f200000000000000200000000000000000000000000000000000000000",
	plug = "000000000000000000a2002a00000000e4004e00000000e4004e0000008efeeeefe80000aa444444aa0000a80000008a0000980000008900006d000000d600001d900009d1000002dd88dd2000000016cc6100000000009900000000000022000000",
	sync = "0000000100000009307cffd710000c6cd6225cd2000cfb1000009d000cfee200000d60024440000007b000000000000140041000000000000b70000004442006d000002eefc000d9000001bfc0002dc5226dc6c000017dffc6039000000010000000",
	check = "000000000000000000000000000000000100000000004e5000000004ea000380004ea00003ea04ea0000004ebea000000004ea000000000010000000000000000000000000000000",
	alert = "000000000000000000016aba6100000004ee989ee4000004f8000018f40001e8001d1008e1006e0002f2001e600a90002f20009a00b80002f20008b00a9000050000aa006e100050001e6001e8001c1008d10004f8100018f4000004ee989ed4000000016ab9610000000000000000000",
	loading = "000000000000000000028cd20000000007ffca1000000007fb200000000002fb0000000000008f2000000000000cc0000000001200da000000000ad00cc000000000cc008f200000002f8002fb0000000bf20007fb20002bf7000007ffcacff7000000028cdc820000000000000000000",
	cube = "000000030000000000004cfc4000000003bf717eb3000019f9dc4018f9100af8007eb308fa00abdc4019fddba00a717ea4ae717a00a70019f91007a00a70001f10007a00a70001f10007a00ab2001f1002ba0019f811f118f9100003be8f8eb3000000004cfc400000000000030000000",
	clock = "0000000000000000000059a95000000003dd878dd3000003e700b007e30000d7001f1007d0005d0001f1000d500980001f10009900a70001ea2007a0098000029f6099005d000000220d5000d700000007d00003e7000007e3000003dd979dd30000000059a9500000000000000000000",
	tag = "00000000000000006aaaaa400000000ab7778e50000000a700004e5000000a7045005e500000a70450005e50000a800000005e50004e500000005e50005e50000002e700004e500002d80000004e5002d8000000004e52d800000000005ee800000000000057000000000000000000000",
	terminal = "00000000000000000000000000000000500000000000000ca00000000000001ca00000000000001ca00000000000001ca00000000000003f5000000000001ca000000000001ca000000000001da001555540000ca0004ccccb00005000000000000000000000000000000000000000000",
}
local spriteSize = Vector2.new(20, 220)
local sheet = game:GetService("AssetService"):CreateEditableImage({ Size = spriteSize })
local glyphs: { [string]: { size: number, origin: Vector2 } } = {}
do
	local pixels = buffer.create(spriteSize.X * spriteSize.Y * 4)
	local top = 1
	for name, mask in masks do
		local size = math.sqrt(#mask)
		glyphs[name] = { size = size, origin = Vector2.new(1, top) }
		for i = 0, #mask - 1 do
			local alpha = (tonumber(mask:sub(i + 1, i + 1), 16) or 0) * 17
			local index = (top + math.floor(i / size)) * spriteSize.X + 1 + i % size
			buffer.writeu32(pixels, index * 4, 0xFFFFFF + alpha * 0x1000000)
		end
		top += 20
	end
	sheet:WritePixelsBuffer(Vector2.zero, spriteSize, pixels)
end

local function setGlyph(image: ImageLabel, name: string, color: Color3)
	local glyph = glyphs[name]
	image.ImageColor3 = color
	image.ImageRectOffset = glyph.origin
	image.ImageRectSize = Vector2.new(glyph.size, glyph.size)
	image.Size = offset(glyph.size, glyph.size)
end

local function icon(parent: Instance, name: string, color: Color3, x: number): ImageLabel
	local image: ImageLabel = make("ImageLabel", parent, {
		Name = name, BackgroundTransparency = 1, ImageContent = Content.fromObject(sheet),
		AnchorPoint = Vector2.new(0, 0.5), Position = UDim2.new(0, x, 0.5, 0),
	})
	setGlyph(image, name, color)
	return image
end

local scroller: ScrollingFrame = make("ScrollingFrame", widget, {
	Name = "Root", Size = UDim2.fromScale(1, 1), BackgroundColor3 = C.panel, BorderSizePixel = 0,
	ScrollBarThickness = 4, ScrollBarImageColor3 = C.muted, CanvasSize = UDim2.new(),
})
local page = panel(scroller, "Companion")
local header = panel(page, "Header")
local body = panel(page, "Body")
local footer = panel(page, "Actions")
local headerRule = panel(header, "Divider", C.line)
headerRule.Position = UDim2.new(0, 0, 1, -1)
headerRule.Size = UDim2.new(1, 0, 0, 1)
panel(footer, "Divider", C.line).Size = UDim2.new(1, 0, 0, 1)

local statusDot = panel(header, "Status", C.positive)
statusDot.Size = offset(8, 8)
statusDot.Position = UDim2.new(0, 14, 0.5, -4)
round(statusDot, 4)
local statusIcon = icon(header, "loading", C.focus, 14)
local spin = TweenService:Create(statusIcon, TweenInfo.new(1, Enum.EasingStyle.Linear, Enum.EasingDirection.In, -1), { Rotation = 360 })
local title = label(header, "", 17, C.text, heading)
title.RichText = true
local address = label(header, "", 13, C.muted, mono)
address.TextXAlignment = Enum.TextXAlignment.Right
address.Position = UDim2.new(1, -145, 0, 0)
address.Size = UDim2.new(0, 105, 1, 0)
local settingsButton = button(header, "Settings")
settingsButton.Size = UDim2.new(0, 32, 1, 0)
settingsButton.Position = UDim2.new(1, -38, 0, 0)
icon(settingsButton, "gear", C.muted, 7)
local backButton = button(header, "Back")
backButton.Size = UDim2.new(0, 108, 1, 0)
icon(backButton, "back", C.text, 14)

local form = panel(body, "Connection")
local function input(name: string, value: string, x: UDim, width: UDim)
	local field = panel(form, name)
	field.Position = UDim2.new(x, UDim.new())
	field.Size = UDim2.new(width, UDim.new(1, 0))
	local caption = label(field, name, 15, C.muted, medium)
	caption.Size = UDim2.new(1, 0, 0, 16)
	local box: TextBox = make("TextBox", field, {
		Name = name, Text = value, ClearTextOnFocus = false, TextSize = 14, FontFace = mono,
		BackgroundColor3 = C.input, TextColor3 = C.text, TextXAlignment = Enum.TextXAlignment.Left,
		BorderSizePixel = 0, Position = offset(1, 22), Size = UDim2.new(1, -2, 0, 26),
	})
	round(box, 4)
	make("UIPadding", box, { PaddingLeft = UDim.new(0, 8), PaddingRight = UDim.new(0, 8) })
	return { root = field, box = box, stroke = outline(box, C.border) }
end

local hostField = input("Host", currentHost, UDim.new(0, 14), UDim.new(1, -140))
local portField = input("Port", tostring(currentPort), UDim.new(1, -116), UDim.new(0, 102))
local hint = panel(form, "Hint")
local hintIcon = icon(hint, "terminal", C.muted, 14)
local hintText = label(hint, "", 15, C.muted)
hintText.Position = offset(36, 0)
hintText.Size = UDim2.new(1, -50, 1, 0)

local function checkbox(parent: TextButton, left: boolean?)
	local box = panel(parent, "Checkbox", C.primary)
	box.Size = offset(14, 14)
	box.Position = if left then UDim2.new(0, 14, 0.5, -7) else UDim2.new(1, -28, 0.5, -7)
	round(box, 3)
	local edge = outline(box, Color3.fromHex("828797"))
	edge.BorderStrokePosition = Enum.BorderStrokePosition.Inner
	local tick = icon(box, "check", C.white, 1)
	return function(on: boolean)
		box.BackgroundTransparency = if on then 0 else 1
		tick.Visible = on
		edge.Enabled = not on
	end
end

local AUTO = "Auto-connect"
local OUTPUT = "Stream Output to terminal"
local preferences = panel(body, "Preferences")
local function preference(name: string, description: string, y: number)
	local row = button(preferences, name)
	row.Position = UDim2.fromScale(0, y)
	row.Size = UDim2.fromScale(1, 0.5)
	local caption = label(row, name, 16, C.text, medium)
	caption.Position = UDim2.new(0, 14, 0.5, -18)
	caption.Size = UDim2.new(1, -52, 0, 18)
	local help = label(row, description, 15, C.muted)
	help.Position = UDim2.new(0, 14, 0.5, 2)
	help.Size = UDim2.new(1, -52, 0, 16)
	return row, checkbox(row)
end
local autoSetting, showAutoSetting = preference(AUTO, "Reconnect when the local server starts.", 0)
local outputSetting, showOutputSetting = preference(OUTPUT, "Send Studio logs to rogrid dev.", 0.5)

local overview = panel(body, "Overview")
local function property(name: string, glyph: string)
	local row = panel(overview, name)
	icon(row, glyph, C.muted, 14)
	local key = label(row, name, 15, C.text)
	key.Position = offset(37, 0)
	key.Size = UDim2.new(0, 82, 1, 0)
	local value = label(row, "", 15, C.muted)
	value.TextXAlignment = Enum.TextXAlignment.Right
	value.Position = offset(120, 0)
	value.Size = UDim2.new(1, -134, 1, 0)
	return row, value
end
local workspaceRow, instances = property("Workspace", "cube")
local tagRow, tags = property("Tags", "tag")
local syncRow, lastSync = property("Last sync", "clock")
local outputRow = button(overview, OUTPUT)
icon(outputRow, "terminal", C.muted, 14)
label(outputRow, OUTPUT, 15, C.text).Position = offset(37, 0)
local showOutput = checkbox(outputRow)

local autoRow = button(footer, AUTO)
autoRow.Size = UDim2.new(0, 135, 1, 0)
label(autoRow, AUTO, 15, C.text).Position = offset(36, 0)
local showAuto = checkbox(autoRow, true)

local secondary = button(footer, "Secondary", C.button)
round(secondary, 5)
outline(secondary, C.border)
local secondaryText = label(secondary, "", 15, C.text, medium)
secondaryText.TextXAlignment = Enum.TextXAlignment.Center
local primary = button(footer, "Primary", C.primary)
round(primary, 5)
local primaryIcon = icon(primary, "plug", C.white, 16)
local primaryText = label(primary, "", 15, C.white, medium)
primaryText.TextXAlignment = Enum.TextXAlignment.Center

local function formatCount(n: number?): string
	if n == nil then
		return "—"
	end
	local formatted = tostring(math.floor(n)):reverse():gsub("(%d%d%d)", "%1,"):reverse()
	return if formatted:sub(1, 1) == "," then formatted:sub(2) else formatted
end

local compact = false
local function updateStats()
	local nodes = formatCount(lastNodeCount) .. (if lastNodeCount == 1 then " instance" else " instances")
	tags.Text = formatCount(lastTagCount)
	instances.Text = if compact then nodes else nodes .. " · " .. tags.Text .. (if lastTagCount == 1 then " tag" else " tags")
	local elapsed = math.floor(os.clock() - (lastSyncAt or os.clock()))
	if not lastSyncAt then
		lastSync.Text = if syncInFlight then "Syncing…" else "–"
	elseif elapsed < 2 then
		lastSync.Text = "Just now"
	elseif elapsed < 60 then
		lastSync.Text = tostring(elapsed) .. "s ago"
	elseif elapsed < 3600 then
		lastSync.Text = tostring(math.floor(elapsed / 60)) .. "m ago"
	else
		lastSync.Text = tostring(math.floor(elapsed / 3600)) .. "h ago"
	end
end

local function band(row: GuiObject, y: number, height: number)
	row.Position = offset(0, y)
	row.Size = UDim2.new(1, 0, 0, height)
end

-- Keep all three bands in one layout pass, including the first frame after a resize.
local function applyState()
	if unloading then
		return
	end
	local connected = connectionState == "connected"
	local connecting = connectionState == "connecting"
	local failed = connectionState == "disconnected" and connectFailed
	local viewport = scroller.AbsoluteSize
	local width = math.clamp(viewport.X, 300, 420)
	local height = math.clamp(viewport.Y, 166, 200)
	compact = height < 174
	local headerH = if compact then 36 else 42
	local footerH = if compact then 46 else 54
	local bodyH = height - headerH - footerH
	page.Position = offset(math.max(0, math.floor((viewport.X - width) / 2)), math.max(0, math.floor((viewport.Y - height) / 2)))
	page.Size = offset(width, height)
	scroller.CanvasSize = offset(width, height)
	band(header, 0, headerH)
	band(body, headerH, bodyH)
	band(footer, height - footerH, footerH)
	preferences.Visible = settingsOpen
	overview.Visible = not settingsOpen and connected
	form.Visible = not settingsOpen and not connected

	settingsButton.Visible = not settingsOpen
	backButton.Visible = settingsOpen
	address.Visible = overview.Visible and not compact and width >= 340
	address.Text = activeHost .. ":" .. tostring(activePort)
	statusDot.Visible = not settingsOpen and not connecting and not failed
	statusDot.BackgroundColor3 = if connected then C.positive else Color3.fromHex("959BA8")
	statusIcon.Visible = not settingsOpen and (connecting or failed)
	if connecting and not settingsOpen then
		setGlyph(statusIcon, "loading", C.focus)
		if spin.PlaybackState ~= Enum.PlaybackState.Playing then
			spin:Play()
		end
	else
		spin:Cancel()
		statusIcon.Rotation = 0
		setGlyph(statusIcon, "alert", C.negative)
	end

	local left = if settingsOpen then 39 elseif statusDot.Visible then 31 else 38
	title.Position = offset(left, 0)
	title.Size = UDim2.new(1, -left - (if address.Visible then 149 else 44), 1, 0)
	if settingsOpen then
		title.Text = "Settings"
	elseif connected then
		local rawLabel = if connectedMultiPlace and connectedPlace ~= nil
			then `{connectedProject or "RoGrid"} [{connectedPlace}]`
			else (connectedProject or "RoGrid")
		local project = rawLabel:gsub("&", "&amp;"):gsub("<", "&lt;"):gsub(">", "&gt;")
		title.Text = project .. '<font size="14" color="#BCBFCA"> · Connected</font>'
	elseif connecting then
		title.Text = "Connecting…"
	else
		title.Text = if mismatchReason ~= nil
			then "Wrong place"
			elseif failed then "Connection failed"
			else "Disconnected"
	end

	local hintH = math.min(32, bodyH - 54)
	for _, field in { hostField, portField } do
		field.root.Position = UDim2.new(field.root.Position.X, UDim.new(0, math.floor((bodyH - hintH - 49) / 2)))
		field.box.TextEditable = not connecting
		field.box.TextColor3 = if connecting then C.muted else C.text
		field.stroke.Color = if connecting then C.line elseif field.box:IsFocused() then C.focus else C.border
	end
	band(hint, bodyH - hintH, hintH)
	hintText.TextColor3 = if failed then C.negative else C.muted
	setGlyph(hintIcon, if failed then "alert" elseif connecting then "sync" else "terminal", hintText.TextColor3)
	if mismatchReason ~= nil then
		hintText.Text = mismatchReason
	elseif failed then
		hintText.Text = if isLoopbackHost(failedHost)
			then "No server on port " .. failedPort .. ". Check rogrid dev."
			else "No server at " .. failedHost .. ":" .. failedPort .. ". Check rogrid dev."
	elseif connecting then
		hintText.Text = "Looking for rogrid dev on this computer…"
	else
		hintText.Text = "Start rogrid dev in your project to connect."
	end

	local edgeH = math.round(bodyH * (if compact then 1 / 3 else 36 / 104))
	band(workspaceRow, 0, edgeH)
	band(tagRow, edgeH, bodyH - 2 * edgeH)
	band(syncRow, if compact then bodyH - edgeH else edgeH, if compact then edgeH else bodyH - 2 * edgeH)
	band(outputRow, bodyH - edgeH, edgeH)
	tagRow.Visible = compact
	outputRow.Visible = not compact
	updateStats()
	showAuto(autoConnect)
	showAutoSetting(autoConnect)
	showOutput(streamOutput)
	showOutputSetting(streamOutput)

	autoRow.Visible = form.Visible
	secondary.Visible = not settingsOpen and (connecting or connected)
	secondaryText.Text = if connected then "Disconnect" else "Cancel"
	secondary.Position = UDim2.new(1, if connected then -219 else -109, 0.5, -13)
	secondary.Size = offset(94, 26)
	primary.Visible = settingsOpen or not connecting
	local primaryW = if settingsOpen then 76 elseif connected then 102 else 100
	primary.Position = UDim2.new(1, -14 - primaryW, 0.5, -14)
	primary.Size = offset(primaryW, 28)
	primaryIcon.Visible = not settingsOpen
	setGlyph(primaryIcon, if connected or failed then "sync" else "plug", C.white)
	primaryIcon.Position = UDim2.new(0, if connected then 12 else 16, 0.5, 0)
	primaryText.Position = offset(if settingsOpen then 0 else 10, 0)
	primaryText.Text = if settingsOpen then "Done"
		elseif connected then (if syncInFlight then "Syncing…" else "Sync now")
		elseif failed then "Try again"
		else "Connect"
end

--------------------------------------------------------------------------------
-- World sync & connection lifecycle
--------------------------------------------------------------------------------

local function buildWorldSnapshot(): ({ services: { WorldNodePayload }, tags: { string } }, number)
	local nodeCount = 0
	local tagSet: { [string]: boolean } = {}

	local allTagsOk, allTags = pcall(CollectionService.GetAllTags, CollectionService)
	if allTagsOk and type(allTags) == "table" then
		local instanceAllowed: { [Instance]: boolean } = {}
		for _, tag in allTags do
			if type(tag) == "string" and tag ~= "" then
				local taggedOk, tagged = pcall(CollectionService.GetTagged, CollectionService, tag)
				if taggedOk and type(tagged) == "table" then
					for _, inst in tagged do
						local allowed: boolean? = instanceAllowed[inst]
						if allowed == nil then
							local checkOk, isGame = pcall(checkGameTagInstance, inst, instanceAllowed)
							local resolved = checkOk and isGame == true
							instanceAllowed[inst] = resolved
							allowed = resolved
						end
						if allowed then
							tagSet[tag] = true
							break
						end
					end
				end
			end
		end
	end

	local maxNodes = activeMaxWorldNodes
	local function visitInstance(
		inst: Instance,
		depth: number,
		skipSet: { [string]: boolean }?,
		collectTags: boolean
	): WorldNodePayload?
		if depth > MAX_WORLD_DEPTH or nodeCount >= maxNodes then
			return nil
		end
		nodeCount += 1

		if collectTags and not allTagsOk then
			local ok, instTags = pcall(CollectionService.GetTags, CollectionService, inst)
			if ok and type(instTags) == "table" then
				for _, tag in instTags do
					if type(tag) == "string" and tag ~= "" then
						tagSet[tag] = true
					end
				end
			end
		end

		local childrenOut: { WorldNodePayload }? = nil
		if depth < MAX_WORLD_DEPTH and nodeCount < maxNodes then
			for _, child in inst:GetChildren() do
				if skipSet ~= nil and skipSet[child.Name] then
					continue
				end
				if inst.Name == "StarterPlayerScripts" and child.Name == "RoGrid" then
					continue
				end
				if nodeCount >= maxNodes then
					break
				end
				local childNode = visitInstance(child, depth + 1, nil, collectTags)
				if childNode then
					if childrenOut == nil then
						childrenOut = {}
					end
					table.insert(childrenOut :: { WorldNodePayload }, childNode)
				end
			end
		end

		return { name = inst.Name, className = inst.ClassName, children = childrenOut }
	end

	local servicesOut: { WorldNodePayload } = {}
	for _, serviceName in activeSyncedServices do
		local okService, service = pcall(game.FindService, game, serviceName)
		if okService and service then
			local node = visitInstance(
				service,
				1,
				SKIPPED_SERVICE_CHILDREN[serviceName],
				TAG_SERVICE_SET[serviceName] == true
			)
			if node then
				table.insert(servicesOut, node)
			end
		end
	end

	local tagsOut: { string } = {}
	for tag in tagSet do
		table.insert(tagsOut, tag)
	end
	table.sort(tagsOut)

	return {
		services = servicesOut,
		tags = tagsOut,
		place = getSyncedPlaceAttribute() or connectedPlace,
		placeId = game.PlaceId,
	}, nodeCount
end

local function clearWorldConnections()
	for _, conn in worldConnections do
		conn:Disconnect()
	end
	table.clear(worldConnections)
	for _, conn in nameWatchers do
		conn:Disconnect()
	end
	table.clear(nameWatchers)
	nameWatcherCount = 0
end

local function resetTelemetry()
	lastNodeCount = nil
	lastTagCount = nil
	lastSyncAt = nil
	lastWorldJson = nil
	syncInFlight = false
	syncPending = false
	syncForcePending = false
end

local function applyStreaming()
	if connectionState == "connected" and streamOutput and not unloading then
		logStreamer.start()
	else
		logStreamer.stop()
	end
end

local function disconnect(markFailed: boolean?, keepSharedActive: boolean?)
	connectAttempt += 1
	connectionState = "disconnected"
	connectFailed = markFailed == true
	if connectFailed then
		failedHost, failedPort = activeHost, activePort
	end
	connectedProject = nil
	connectedPlace = nil
	connectedMultiPlace = false
	if not markFailed then
		mismatchReason = nil
	end
	worldSyncGeneration += 1
	if worldSyncTimer ~= nil then
		pcall(task.cancel, worldSyncTimer)
		worldSyncTimer = nil
	end
	tickerGeneration += 1
	clearWorldConnections()
	logStreamer.stop()
	activeMaxWorldNodes = MAX_WORLD_NODES
	activeSyncedServices = SYNCED_SERVICES
	if not keepSharedActive then
		plugin:SetSetting(SETTING_ACTIVE, false)
	end
	resetTelemetry()
	applyState()
end

-- Coalesces overlapping sync requests and cleanly drops connection if `rogrid dev` has stopped.
local function pushWorldSnapshot(force: boolean?)
	if connectionState ~= "connected" then
		return
	end
	if syncInFlight then
		syncPending = true
		if force then
			syncForcePending = true
		end
		return
	end

	syncInFlight = true
	applyState()

	local forceCurrent = force == true
	repeat
		syncPending = false
		local shouldForce = forceCurrent or syncForcePending
		syncForcePending = false
		forceCurrent = false
		local snapshot, nodeCount = buildWorldSnapshot()
		local encodeOk, encoded = pcall(HttpService.JSONEncode, HttpService, snapshot)
		if encodeOk and not shouldForce and encoded == lastWorldJson then
			local alive, pingInfo = pingServer(activeHost, activePort)
			if connectionState ~= "connected" or unloading then
				break
			end
			if not alive or pingInfo == nil then
				disconnect(true)
				return
			end
			local mismatch = checkPlaceMismatch(pingInfo)
			if mismatch ~= nil then
				mismatchReason = mismatch
				disconnect(true, true)
				return
			end
			if pingInfo.projectName == connectedProject and pingInfo.place == connectedPlace then
				continue
			end
			connectedProject = pingInfo.projectName
			connectedPlace = pingInfo.place
			connectedMultiPlace = pingInfo.multiPlace
		end
		local ok, _data, statusCode: number? = false, nil, nil
		if encodeOk then
			ok, _data, statusCode = postRawJsonWithResponse(`{baseUrl(activeHost, activePort)}/v1/world`, encoded)
		end
		if connectionState ~= "connected" or unloading then
			break
		end
		if ok then
			lastWorldJson = encoded
			lastNodeCount = nodeCount
			lastTagCount = #snapshot.tags
			lastSyncAt = os.clock()
		elseif statusCode == 409 then
			mismatchReason = "Place mismatch rejected by rogrid dev (check --place and plugin port)."
			disconnect(true, true)
			return
		else
			local alive, pingInfo = pingServer(activeHost, activePort)
			if not alive and connectionState == "connected" then
				disconnect(true)
				return
			end
			if alive and pingInfo ~= nil then
				local mismatch = checkPlaceMismatch(pingInfo)
				if mismatch ~= nil then
					mismatchReason = mismatch
					disconnect(true, true)
					return
				end
			end
		end
	until not syncPending or connectionState ~= "connected" or unloading

	syncInFlight = false
	applyState()
end

local function scheduleWorldSync()
	if connectionState ~= "connected" then
		return
	end
	worldSyncGeneration += 1
	local gen = worldSyncGeneration
	if worldSyncTimer ~= nil then
		pcall(task.cancel, worldSyncTimer)
	end
	worldSyncTimer = task.delay(WORLD_DEBOUNCE_SECONDS, function()
		worldSyncTimer = nil
		if connectionState == "connected" and gen == worldSyncGeneration then
			pushWorldSnapshot()
		end
	end)
end

local function watchInstanceName(inst: Instance)
	if nameWatchers[inst] or nameWatcherCount >= MAX_NAME_WATCHERS then
		return
	end
	nameWatcherCount += 1
	nameWatchers[inst] = inst:GetPropertyChangedSignal("Name"):Connect(scheduleWorldSync)
end

local function unwatchInstanceName(inst: Instance)
	local conn = nameWatchers[inst]
	if conn then
		conn:Disconnect()
		nameWatchers[inst] = nil
		nameWatcherCount -= 1
	end
end

local function watchTreeBounded(parent: Instance, skipSet: { [string]: boolean }?)
	for _, child in parent:GetChildren() do
		if nameWatcherCount >= MAX_NAME_WATCHERS then
			return
		end
		if skipSet ~= nil and skipSet[child.Name] then
			continue
		end
		if parent.Name == "StarterPlayerScripts" and child.Name == "RoGrid" then
			continue
		end
		watchInstanceName(child)
		if nameWatcherCount < MAX_NAME_WATCHERS then
			watchTreeBounded(child, nil)
		end
	end
end

local function attachWorldWatchers()
	clearWorldConnections()

	for _, serviceName in activeSyncedServices do
		local okService, service = pcall(game.FindService, game, serviceName)
		if okService and service then
			local skipSet = SKIPPED_SERVICE_CHILDREN[serviceName]
			local isStarterPlayer = serviceName == "StarterPlayer"
			local function isSkipped(descendant: Instance): boolean
				return (skipSet ~= nil and isSkippedServiceDescendant(service, skipSet, descendant))
					or (isStarterPlayer and isSkippedStarterPlayerDescendant(service, descendant))
			end
			if nameWatcherCount < MAX_NAME_WATCHERS then
				watchTreeBounded(service, skipSet)
			end

			table.insert(
				worldConnections,
				service.DescendantAdded:Connect(function(descendant: Instance)
					if isSkipped(descendant) then
						return
					end
					watchInstanceName(descendant)
					scheduleWorldSync()
				end)
			)
			table.insert(
				worldConnections,
				service.DescendantRemoving:Connect(function(descendant: Instance)
					unwatchInstanceName(descendant)
					if not isSkipped(descendant) then
						scheduleWorldSync()
					end
				end)
			)
		end
	end

	for _, signalName in { "TagAdded", "TagRemoved" } do
		local ok, conn = pcall(function()
			return (CollectionService :: any)[signalName]:Connect(scheduleWorldSync)
		end)
		if ok and typeof(conn) == "RBXScriptConnection" then
			table.insert(worldConnections, conn)
		end
	end
end

local function startSyncTicker()
	tickerGeneration += 1
	local gen = tickerGeneration
	task.spawn(function()
		while not unloading and gen == tickerGeneration and connectionState == "connected" do
			task.wait(SYNC_TICK_SECONDS)
			if not unloading and gen == tickerGeneration and connectionState == "connected" then
				updateStats()
			end
		end
	end)
end

local function commitHost(raw: string): boolean
	local host = sanitizeHost(raw)
	local changed = host ~= currentHost
	currentHost = host
	hostField.box.Text = host
	plugin:SetSetting(SETTING_HOST, host)
	return changed
end

local function commitPort(raw: string): boolean
	local port = parsePort(raw)
	local changed = port ~= currentPort
	currentPort = port
	portField.box.Text = tostring(port)
	plugin:SetSetting(SETTING_PORT, port)
	return changed
end

local function connect(
	silent: boolean,
	preVerifiedInfo: PingInfo?,
	preVerifiedHost: string?,
	preVerifiedPort: number?
)
	if connectionState == "connecting" or unloading then
		return
	end
	commitHost(hostField.box.Text)
	commitPort(portField.box.Text)

	connectAttempt += 1
	local attempt = connectAttempt
	local host, port = currentHost, currentPort
	connectionState = "connecting"
	connectFailed = false
	mismatchReason = nil
	applyState()

	local ok: boolean
	local pingInfo: PingInfo?
	if preVerifiedInfo ~= nil and preVerifiedHost == host and preVerifiedPort == port then
		ok, pingInfo = true, preVerifiedInfo
	else
		ok, pingInfo = pingServer(host, port)
		-- Cancel and disconnect both invalidate the attempt while the ping yields.
		if attempt ~= connectAttempt or unloading then
			return
		end
	end

	local function failConnect(markFailed: boolean, mismatch: string?, clearActive: boolean)
		connectionState = "disconnected"
		connectFailed = markFailed
		mismatchReason = mismatch
		failedHost, failedPort = host, port
		connectedProject = nil
		connectedPlace = nil
		connectedMultiPlace = false
		if clearActive then
			plugin:SetSetting(SETTING_ACTIVE, false)
		end
		resetTelemetry()
		applyState()
	end

	if not ok or pingInfo == nil then
		failConnect(not silent, nil, true)
		return
	end

	local mismatch = checkPlaceMismatch(pingInfo)
	if mismatch ~= nil then
		failConnect(true, mismatch, false)
		return
	end

	connectionState = "connected"
	connectFailed = false
	mismatchReason = nil
	activeHost, activePort = host, port
	connectedProject = pingInfo.projectName
	connectedPlace = pingInfo.place
	connectedMultiPlace = pingInfo.multiPlace
	plugin:SetSetting(SETTING_ACTIVE, true)
	attachWorldWatchers()
	applyStreaming()
	startSyncTicker()
	applyState()
	task.spawn(pushWorldSnapshot, true)
end

local function cancelConnect()
	if connectionState ~= "connecting" then
		return
	end
	connectAttempt += 1
	connectionState = "disconnected"
	connectFailed = false
	applyState()
end

local function setSettingsOpen(open: boolean)
	settingsOpen = open
	for _, field in { hostField, portField } do
		if field.box:IsFocused() then
			field.box:ReleaseFocus()
		end
	end
	applyState()
end

local function handlePrimaryClick()
	if settingsOpen then
		setSettingsOpen(false)
	elseif connectionState == "connected" then
		task.spawn(pushWorldSnapshot, true)
	elseif connectionState == "disconnected" then
		manualDisconnect = false
		task.spawn(connect, false)
	end
end

local function handleSecondaryClick()
	if connectionState == "connecting" then
		manualDisconnect = true
		cancelConnect()
	elseif connectionState == "connected" then
		manualDisconnect = true
		disconnect(false)
	end
end

local function setStreamOutput(on: boolean)
	streamOutput = on
	plugin:SetSetting(SETTING_STREAM_OUTPUT, on)
	applyStreaming()
	applyState()
end

local function toggleAutoConnect()
	autoConnect = not autoConnect
	if autoConnect then
		manualDisconnect = false
	end
	plugin:SetSetting(SETTING_AUTO_CONNECT, autoConnect)
	applyState()
end

local function startAutoReconnectLoop()
	local function canAutoReconnect(): boolean
		return not unloading
			and autoConnect
			and not manualDisconnect
			and connectionState == "disconnected"
			and not hostField.box:IsFocused()
			and not portField.box:IsFocused()
	end
	task.spawn(function()
		while not unloading do
			task.wait(AUTO_RECONNECT_SECONDS)
			if not canAutoReconnect() or not isLoopbackHost(currentHost) then
				continue
			end
			local pingedHost, pingedPort = currentHost, currentPort
			local ok, pingInfo = pingServer(pingedHost, pingedPort)
			if
				ok
				and pingInfo ~= nil
				and canAutoReconnect()
				and currentHost == pingedHost
				and currentPort == pingedPort
				and checkPlaceMismatch(pingInfo) == nil
			then
				connect(true, pingInfo, pingedHost, pingedPort)
			end
		end
	end)
end

--------------------------------------------------------------------------------
-- Event wiring
--------------------------------------------------------------------------------

scroller:GetPropertyChangedSignal("AbsoluteSize"):Connect(applyState)
settingsButton.MouseButton1Click:Connect(function()
	setSettingsOpen(true)
end)
backButton.MouseButton1Click:Connect(function()
	setSettingsOpen(false)
end)
primary.MouseButton1Click:Connect(handlePrimaryClick)
secondary.MouseButton1Click:Connect(handleSecondaryClick)
autoRow.MouseButton1Click:Connect(toggleAutoConnect)
autoSetting.MouseButton1Click:Connect(toggleAutoConnect)
for _, control in { outputRow, outputSetting } do
	control.MouseButton1Click:Connect(function()
		setStreamOutput(not streamOutput)
	end)
end

toggleButton.Click:Connect(function()
	widget.Enabled = not widget.Enabled
end)
widget:GetPropertyChangedSignal("Enabled"):Connect(function()
	toggleButton:SetActive(widget.Enabled)
end)

local function bindInputField(field: typeof(hostField), commit: (string) -> boolean)
	field.box.Focused:Connect(function()
		if connectionState ~= "disconnected" or settingsOpen then
			field.box:ReleaseFocus()
			return
		end
		field.stroke.Color = C.focus
	end)
	field.box.FocusLost:Connect(function(enterPressed: boolean)
		local changed = commit(field.box.Text)
		if connectionState == "disconnected" and changed then
			connectFailed = false
		end
		applyState()
		if enterPressed and not settingsOpen and connectionState == "disconnected" then
			manualDisconnect = false
			task.spawn(connect, false)
		end
	end)
end

bindInputField(hostField, commitHost)
bindInputField(portField, commitPort)

plugin.Unloading:Connect(function()
	unloading = true
	spin:Cancel()
	disconnect(false)
	widget:Destroy()
	sheet:Destroy()
end)

toggleButton:SetActive(widget.Enabled)
applyState()
if autoConnect and isLoopbackHost(currentHost) then
	task.defer(connect, true)
end
startAutoReconnectLoop()
