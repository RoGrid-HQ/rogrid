--!strict
-- RoGrid Studio Companion Plugin
-- Connects Roblox Studio to `rogrid dev` for live Workspace/DataModel sourcemap sync,
-- CollectionService tag autocomplete, and Studio Output streaming.

local CollectionService = game:GetService("CollectionService")
local HttpService = game:GetService("HttpService")
local LogService = game:GetService("LogService")
local ReplicatedFirst = game:GetService("ReplicatedFirst")
local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")
local ServerStorage = game:GetService("ServerStorage")
local TweenService = game:GetService("TweenService")

local DEFAULT_HOST = "localhost"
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
local ICON_GEAR = "rbxasset://textures/ui/Settings/MenuBarIcons/GameSettingsTab@2x.png"
local ICON_BACK = "rbxasset://textures/ui/MenuBar/arrow_left.png"

local SYNCED_SERVICES = {
	"Workspace",
	"StarterGui",
	"ServerStorage",
	"Lighting",
	"SoundService",
	"ReplicatedFirst",
	"ReplicatedStorage",
}

local SKIPPED_REPLICATED_STORAGE_CHILDREN: { [string]: boolean } = {
	RoGrid = true,
	Shared = true,
	Net = true,
	__RoGridNet = true,
}

local SKIPPED_REPLICATED_FIRST_CHILDREN: { [string]: boolean } = {
	First = true,
	RoGrid = true,
	RoGridFirst = true,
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

local function postRawJsonWithResponse(url: string, encoded: string): (boolean, any, number?)
	local reqOk, res = pcall(HttpService.RequestAsync, HttpService, {
		Url = url,
		Method = "POST",
		Headers = { ["Content-Type"] = "application/json" },
		Body = encoded,
	})
	if not reqOk then
		return false, nil, nil
	end
	if not res.Success then
		return false, nil, res.StatusCode
	end
	local decOk, data = pcall(HttpService.JSONDecode, HttpService, res.Body)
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

local function pingServer(host: string, port: number): (boolean, string?)
	local reqOk, res = pcall(HttpService.RequestAsync, HttpService, {
		Url = `{baseUrl(host, port)}/v1/ping`,
		Method = "GET",
	})
	if not reqOk or not res.Success then
		return false, nil
	end
	local decodeOk, data = pcall(HttpService.JSONDecode, HttpService, res.Body)
	if not decodeOk or type(data) ~= "table" or data.ok ~= true then
		return false, nil
	end
	if type(data.worldMaxNodes) == "number" and data.worldMaxNodes >= 100 then
		activeMaxWorldNodes = math.floor(data.worldMaxNodes)
	end
	if type(data.syncedServices) == "table" and #data.syncedServices > 0 then
		local list: { string } = {}
		for _, svc in data.syncedServices do
			if type(svc) == "string" and svc ~= "" then
				table.insert(list, svc)
			end
		end
		if #list > 0 then
			activeSyncedServices = list
		end
	end
	local projectName = if type(data.projectName) == "string" then data.projectName else "RoGrid"
	return true, projectName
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
		postJson(`{getBaseUrl()}/v1/logs`, { dm = dm, entries = batch })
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
							local okPost, statusCode =
								postJsonWithStatus(`{url}/v1/logs`, { dm = "client", entries = batch })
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
	local failedLogRetries = 0
	local lastBuildId: number? = nil
	local lastRevision: string? = nil
	local activePollKey: string? = nil
	local lastPostClock = 0
	local flushing = false
	local connected = false
	local commandPollerStarted = false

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
				if type(res.sessionId) == "string" then
					lastSessionId = res.sessionId
				end
				if type(res.projectName) == "string" then
					lastProjectName = res.projectName
				end
				if type(res.buildId) == "number" then
					lastBuildId = res.buildId
				end
				if type(res.revision) == "string" then
					lastRevision = res.revision
				end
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

	local function executeQueuedCommand(bf: BindableFunction, pollKey: string, cmd: any)
		local cmdId = if type(cmd) == "table" and type(cmd.id) == "string" then cmd.id else nil
		if cmdId == nil then
			return
		end
		local encOk, cmdJson = pcall(HttpService.JSONEncode, HttpService, cmd)
		if not encOk then
			postJson(`{url}/v1/commands/result`, {
				pollKey = pollKey,
				id = cmdId,
				ok = false,
				error = "plugin failed to encode command JSON",
			})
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
			postJson(`{url}/v1/commands/result`, {
				pollKey = pollKey,
				id = cmdId,
				ok = resp.ok == true,
				result = resp.result,
				error = resp.error,
			})
		else
			postJson(`{url}/v1/commands/result`, {
				pollKey = pollKey,
				id = cmdId,
				ok = false,
				error = if invOk then "malformed response from RoGridInspector" else tostring(rawResp),
			})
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
				local ok, data = postJsonWithResponse(`{url}/v1/commands`, {
					pollKey = pollKey,
					sessionId = lastSessionId or "",
					projectName = lastProjectName or "",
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
				elseif not ok then
					task.wait(0.5)
				end
			end
		end)
	end

	task.spawn(function()
		while running do
			if not connected then
				if pingServer(host, port) then
					connected = true
				else
					task.wait(1.5)
					continue
				end
			end
			if activePollKey == nil and inspectorBindable ~= nil and inspectorBindable.Parent ~= nil then
				local okPing, pingRes = pcall(function()
					return (inspectorBindable :: BindableFunction):Invoke("ping")
				end)
				if okPing and type(pingRes) == "table" then
					if type(pingRes.sessionId) == "string" then
						lastSessionId = pingRes.sessionId
					end
					if type(pingRes.projectName) == "string" then
						lastProjectName = pingRes.projectName
					end
					if type(pingRes.buildId) == "number" then
						lastBuildId = pingRes.buildId
					end
					if type(pingRes.revision) == "string" then
						lastRevision = pingRes.revision
					end
					if type(pingRes.pollKey) == "string" and pingRes.pollKey ~= "" then
						activePollKey = pingRes.pollKey
						ensureCommandPoller()
					end
				end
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
local currentPort = parsePort(plugin:GetSetting(SETTING_PORT))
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
-- Studio-native theme & fonts
--------------------------------------------------------------------------------

type ThemePalette = {
	bg: Color3,
	inputBg: Color3,
	inputBorder: Color3,
	btnBg: Color3,
	btnHover: Color3,
	btnPress: Color3,
	btnBorder: Color3,
	primary: Color3,
	primaryHover: Color3,
	primaryPress: Color3,
	primaryText: Color3,
	text: Color3,
	subText: Color3,
	muted: Color3,
	scrollBar: Color3,
	green: Color3,
	amber: Color3,
	red: Color3,
}

local function readStudioTheme(): ThemePalette
	local ok, theme = pcall(function()
		return settings().Studio.Theme
	end)
	local function pick(color: Enum.StudioStyleGuideColor, mod: Enum.StudioStyleGuideModifier?, fallback: Color3): Color3
		if ok and theme then
			local cOk, res = pcall(function()
				return if mod then theme:GetColor(color, mod) else theme:GetColor(color)
			end)
			if cOk and typeof(res) == "Color3" then
				return res
			end
		end
		return fallback
	end

	local M = Enum.StudioStyleGuideModifier
	local G = Enum.StudioStyleGuideColor
	return {
		bg = pick(G.MainBackground, M.Default, Color3.fromHex("#1F2127")),
		inputBg = pick(G.InputFieldBackground, M.Default, Color3.fromHex("#252830")),
		inputBorder = pick(G.InputFieldBorder, M.Default, Color3.fromHex("#373B45")),
		btnBg = pick(G.Button, M.Default, Color3.fromHex("#2B2E37")),
		btnHover = pick(G.Button, M.Hover, Color3.fromHex("#343844")),
		btnPress = pick(G.Button, M.Pressed, Color3.fromHex("#23262E")),
		btnBorder = pick(G.ButtonBorder, M.Default, Color3.fromHex("#3D424F")),
		primary = pick(G.DialogMainButton, M.Default, Color3.fromHex("#335FFF")),
		primaryHover = pick(G.DialogMainButton, M.Hover, Color3.fromHex("#476FFF")),
		primaryPress = pick(G.DialogMainButton, M.Pressed, Color3.fromHex("#294FD9")),
		primaryText = pick(G.DialogMainButtonText, M.Default, Color3.fromHex("#FFFFFF")),
		text = pick(G.MainText, M.Default, Color3.fromHex("#ECEEF2")),
		subText = pick(G.SubText, M.Default, Color3.fromHex("#A5AAB5")),
		muted = pick(G.DimmedText, M.Default, Color3.fromHex("#7E8492")),
		scrollBar = pick(G.ScrollBar, M.Default, Color3.fromHex("#525866")),
		green = Color3.fromHex("#34D399"),
		amber = Color3.fromHex("#F5A623"),
		red = Color3.fromHex("#F05252"),
	}
end

local C = readStudioTheme()

local function resolveFontFamily(enumName: string, fallback: Enum.Font): string
	local ok, family = pcall(function()
		return Font.fromEnum((Enum.Font :: any)[enumName]).Family
	end)
	return if ok and type(family) == "string" and family ~= "" then family else Font.fromEnum(fallback).Family
end

local SANS_FAMILY = resolveFontFamily("BuilderSans", Enum.Font.Gotham)
local MONO_FAMILY = resolveFontFamily("RobotoMono", Enum.Font.Code)

local FONT_REGULAR = Font.new(SANS_FAMILY, Enum.FontWeight.Regular)
local FONT_MEDIUM = Font.new(SANS_FAMILY, Enum.FontWeight.Medium)
local FONT_BOLD = Font.new(SANS_FAMILY, Enum.FontWeight.Bold)
local FONT_MONO_MEDIUM = Font.new(MONO_FAMILY, Enum.FontWeight.Medium)

local HEADER_H = 32
local INPUT_H = 44
local BUTTON_H = 40
local STREAM_H = 32
local SETTINGS_ROW_H = 38
local ERROR_H = 20
local SUBTITLE_H = 20
local PORT_W = 96
local RADIUS = 8
local MIN_PAGE_W = 300
local MAX_PAGE_W = 420
local MIN_FLOAT_H = 166

local TWEEN_FAST = TweenInfo.new(0.12, Enum.EasingStyle.Quad, Enum.EasingDirection.Out)
local TWEEN_SMOOTH = TweenInfo.new(0.18, Enum.EasingStyle.Quint, Enum.EasingDirection.Out)

--------------------------------------------------------------------------------
-- UI helpers
--------------------------------------------------------------------------------

local function make(className: string, props: { [string]: any }): any
	local inst = Instance.new(className)
	for key, value in props do
		if key ~= "Parent" then
			(inst :: any)[key] = value
		end
	end
	if props.Parent then
		inst.Parent = props.Parent
	end
	return inst
end

local function makeFrame(props: { [string]: any }): Frame
	props.BorderSizePixel = 0
	if props.BackgroundColor3 == nil and props.BackgroundTransparency == nil then
		props.BackgroundTransparency = 1
	end
	return make("Frame", props)
end

local function addCorner(parent: Instance, radius: number)
	make("UICorner", { CornerRadius = UDim.new(0, radius), Parent = parent })
end

local function addStroke(parent: Instance, color: Color3): UIStroke
	return make("UIStroke", {
		Color = color,
		Thickness = 1,
		ApplyStrokeMode = Enum.ApplyStrokeMode.Border,
		Parent = parent,
	})
end

local function addRow(parent: Instance, gap: number, align: Enum.HorizontalAlignment?): UIListLayout
	return make("UIListLayout", {
		FillDirection = Enum.FillDirection.Horizontal,
		Padding = UDim.new(0, gap),
		SortOrder = Enum.SortOrder.LayoutOrder,
		VerticalAlignment = Enum.VerticalAlignment.Center,
		HorizontalAlignment = align or Enum.HorizontalAlignment.Left,
		Parent = parent,
	})
end

local function addColumn(parent: Instance, gap: number): UIListLayout
	return make("UIListLayout", {
		FillDirection = Enum.FillDirection.Vertical,
		Padding = UDim.new(0, gap),
		SortOrder = Enum.SortOrder.LayoutOrder,
		HorizontalAlignment = Enum.HorizontalAlignment.Center,
		Parent = parent,
	})
end

local function addFill(parent: Instance): UIFlexItem
	return make("UIFlexItem", { FlexMode = Enum.UIFlexMode.Fill, Parent = parent })
end

local function makeLabel(props: { [string]: any }): TextLabel
	local merged: { [string]: any } = {
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		FontFace = FONT_REGULAR,
		TextSize = 15,
		TextColor3 = C.text,
		TextXAlignment = Enum.TextXAlignment.Left,
		TextYAlignment = Enum.TextYAlignment.Center,
	}
	for k, v in props do
		merged[k] = v
	end
	return make("TextLabel", merged)
end

local function setProps(inst: Instance, props: { [string]: any }, animate: boolean, info: TweenInfo?)
	if animate then
		TweenService:Create(inst, info or TWEEN_FAST, props):Play()
	else
		for k, v in props do
			(inst :: any)[k] = v
		end
	end
end

-- Toggle switch
type Toggle = { track: Frame, thumb: Frame }
local THUMB_OFF = UDim2.new(0, 2, 0.5, 0)
local THUMB_ON = UDim2.new(0, 18, 0.5, 0)

local function makeToggle(parent: Instance, layoutOrder: number): Toggle
	local track = makeFrame({
		Name = "Toggle",
		Size = UDim2.fromOffset(38, 22),
		BackgroundColor3 = C.primary,
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(track, 11)
	local thumb = makeFrame({
		Name = "Thumb",
		AnchorPoint = Vector2.new(0, 0.5),
		Position = THUMB_ON,
		Size = UDim2.fromOffset(18, 18),
		BackgroundColor3 = C.primaryText,
		Parent = track,
	})
	addCorner(thumb, 9)
	return { track = track, thumb = thumb }
end

local function styleToggle(toggle: Toggle, on: boolean, animate: boolean)
	setProps(toggle.track, { BackgroundColor3 = if on then C.primary else C.btnBorder }, animate, TWEEN_SMOOTH)
	setProps(toggle.thumb, {
		Position = if on then THUMB_ON else THUMB_OFF,
		BackgroundColor3 = if on then C.primaryText else C.subText,
	}, animate, TWEEN_SMOOTH)
end

-- Input field box
type InputField = {
	frame: Frame,
	stroke: UIStroke,
	box: TextBox,
	focused: boolean,
	hovered: boolean,
}

local function styleInputField(field: InputField, editable: boolean, animate: boolean)
	local borderColor = if editable and field.focused
		then C.primary
		elseif editable and field.hovered then C.btnBorder
		else C.inputBorder
	setProps(field.stroke, { Color = borderColor }, animate)
	field.box.TextEditable = editable
	field.box.TextColor3 = if editable then C.text else C.muted
	if not editable and field.box:IsFocused() then
		field.box:ReleaseFocus()
	end
end

local function makeInputField(
	parent: Instance,
	name: string,
	placeholder: string,
	initialText: string,
	align: Enum.TextXAlignment,
	layoutOrder: number
): InputField
	local frame = makeFrame({
		Name = name,
		Size = UDim2.fromScale(0, 1),
		BackgroundColor3 = C.inputBg,
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(frame, RADIUS)
	local stroke = addStroke(frame, C.inputBorder)

	local padX = if align == Enum.TextXAlignment.Center then 8 else 14
	local box: TextBox = make("TextBox", {
		Position = UDim2.fromOffset(padX, 0),
		Size = UDim2.new(1, -padX * 2, 1, 0),
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		ClearTextOnFocus = false,
		ClipsDescendants = true,
		FontFace = FONT_MONO_MEDIUM,
		TextSize = 20,
		TextColor3 = C.text,
		PlaceholderColor3 = C.muted,
		PlaceholderText = placeholder,
		Text = initialText,
		TextXAlignment = align,
		TextYAlignment = Enum.TextYAlignment.Center,
		Parent = frame,
	})

	local field: InputField = {
		frame = frame,
		stroke = stroke,
		box = box,
		focused = false,
		hovered = false,
	}
	frame.MouseEnter:Connect(function()
		field.hovered = true
		styleInputField(field, field.box.TextEditable, true)
	end)
	frame.MouseLeave:Connect(function()
		field.hovered = false
		styleInputField(field, field.box.TextEditable, true)
	end)
	return field
end

-- Action button
type ActionButton = {
	root: TextButton,
	stroke: UIStroke?,
	primary: boolean,
	hovered: boolean,
	pressed: boolean,
}

local function styleButton(btn: ActionButton, animate: boolean)
	if btn.primary then
		local fill = if btn.pressed then C.primaryPress elseif btn.hovered then C.primaryHover else C.primary
		setProps(btn.root, { BackgroundColor3 = fill }, animate)
		btn.root.TextColor3 = C.primaryText
	else
		local fill = if btn.pressed then C.btnPress elseif btn.hovered then C.btnHover else C.btnBg
		setProps(btn.root, { BackgroundColor3 = fill }, animate)
		if btn.stroke then
			setProps(btn.stroke, { Color = C.btnBorder }, animate)
		end
		btn.root.TextColor3 = C.text
	end
end

local function makeActionButton(parent: Instance, name: string, primary: boolean, layoutOrder: number, onClick: () -> ()): ActionButton
	local root: TextButton = make("TextButton", {
		Name = name,
		Size = UDim2.fromScale(0, 1),
		AutoButtonColor = false,
		BorderSizePixel = 0,
		BackgroundColor3 = if primary then C.primary else C.btnBg,
		FontFace = if primary then FONT_BOLD else FONT_MEDIUM,
		TextSize = 18,
		TextColor3 = if primary then C.primaryText else C.text,
		Text = "",
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(root, RADIUS)
	addFill(root)
	local stroke = if primary then nil else addStroke(root, C.btnBorder)

	local btn: ActionButton = {
		root = root,
		stroke = stroke,
		primary = primary,
		hovered = false,
		pressed = false,
	}
	root.MouseEnter:Connect(function()
		btn.hovered = true
		styleButton(btn, true)
	end)
	root.MouseLeave:Connect(function()
		btn.hovered = false
		btn.pressed = false
		styleButton(btn, true)
	end)
	root.MouseButton1Down:Connect(function()
		btn.pressed = true
		styleButton(btn, true)
	end)
	root.MouseButton1Up:Connect(function()
		btn.pressed = false
		styleButton(btn, true)
	end)
	root.MouseButton1Click:Connect(onClick)
	return btn
end

type IconButton = { root: ImageButton, img: ImageLabel, hovered: boolean }

local function makeIconButton(parent: Instance, name: string, image: string, iconSize: number, layoutOrder: number, onClick: () -> ()): IconButton
	local root: ImageButton = make("ImageButton", {
		Name = name,
		Size = UDim2.fromOffset(HEADER_H, HEADER_H),
		AutoButtonColor = false,
		BorderSizePixel = 0,
		BackgroundColor3 = C.btnHover,
		BackgroundTransparency = 1,
		Image = "",
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(root, RADIUS)
	local img: ImageLabel = make("ImageLabel", {
		AnchorPoint = Vector2.new(0.5, 0.5),
		Position = UDim2.fromScale(0.5, 0.5),
		Size = UDim2.fromOffset(iconSize, iconSize),
		BackgroundTransparency = 1,
		Image = image,
		ImageColor3 = C.subText,
		ScaleType = Enum.ScaleType.Fit,
		Parent = root,
	})
	local btn: IconButton = { root = root, img = img, hovered = false }
	root.MouseEnter:Connect(function()
		btn.hovered = true
		setProps(root, { BackgroundTransparency = 0, BackgroundColor3 = C.btnHover }, true)
		setProps(img, { ImageColor3 = C.text }, true)
	end)
	root.MouseLeave:Connect(function()
		btn.hovered = false
		setProps(root, { BackgroundTransparency = 1 }, true)
		setProps(img, { ImageColor3 = C.subText }, true)
	end)
	root.MouseButton1Click:Connect(onClick)
	return btn
end

type ToggleRow = { button: TextButton, label: TextLabel, toggle: Toggle }

local function makeToggleRow(parent: Instance, name: string, text: string, height: number, layoutOrder: number, onClick: () -> ()): ToggleRow
	local button: TextButton = make("TextButton", {
		Name = name,
		Size = UDim2.new(1, 0, 0, height),
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		AutoButtonColor = false,
		Text = "",
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addRow(button, 10)
	local label = makeLabel({
		Size = UDim2.fromOffset(0, 24),
		FontFace = FONT_MEDIUM,
		TextSize = 18,
		TextColor3 = C.text,
		Text = text,
		TextTruncate = Enum.TextTruncate.AtEnd,
		LayoutOrder = 1,
		Parent = button,
	})
	addFill(label)
	local toggle = makeToggle(button, 2)
	button.MouseButton1Click:Connect(onClick)
	return { button = button, label = label, toggle = toggle }
end

--------------------------------------------------------------------------------
-- Toolbar, DockWidget & Layout
--------------------------------------------------------------------------------

local toolbar = plugin:CreateToolbar("RoGrid")
local toggleButton = toolbar:CreateButton("RoGridCompanion", "Toggle RoGrid Live Companion panel", TOOLBAR_ICON, "RoGrid")
toggleButton.ClickableWhenViewportHidden = true

local widget = plugin:CreateDockWidgetPluginGui(
	"RoGridCompanionWidget",
	DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Float, false, false, 380, 200, MIN_PAGE_W, MIN_FLOAT_H)
)
widget.Title = "RoGrid"
widget.ZIndexBehavior = Enum.ZIndexBehavior.Sibling

local scroller: ScrollingFrame = make("ScrollingFrame", {
	Name = "Root",
	Size = UDim2.fromScale(1, 1),
	BackgroundColor3 = C.bg,
	BorderSizePixel = 0,
	CanvasSize = UDim2.new(),
	ScrollingDirection = Enum.ScrollingDirection.Y,
	ScrollBarThickness = 5,
	ScrollBarImageColor3 = C.scrollBar,
	VerticalScrollBarInset = Enum.ScrollBarInset.None,
	ElasticBehavior = Enum.ElasticBehavior.Never,
	Parent = widget,
})

local page = makeFrame({ Name = "Page", Size = UDim2.new(1, 0, 0, MIN_FLOAT_H), Parent = scroller })
local pagePad: UIPadding = make("UIPadding", {
	PaddingTop = UDim.new(0, 14),
	PaddingRight = UDim.new(0, 20),
	PaddingBottom = UDim.new(0, 14),
	PaddingLeft = UDim.new(0, 20),
	Parent = page,
})
local pageLayout = addColumn(page, 12)

-- Forward declarations for callbacks referenced while constructing UI
local setSettingsOpen: (boolean) -> ()
local handlePrimaryClick: () -> ()
local handleSecondaryClick: () -> ()
local setStreamOutput: (boolean) -> ()
local toggleAutoConnect: () -> ()

-- Main Header block (title row + optional connected stats line directly beneath)
local headerBlock = makeFrame({
	Name = "HeaderBlock",
	Size = UDim2.new(1, 0, 0, HEADER_H),
	LayoutOrder = 1,
	Parent = page,
})
addColumn(headerBlock, 2)

local headerRow = makeFrame({
	Name = "HeaderRow",
	Size = UDim2.new(1, 0, 0, HEADER_H),
	LayoutOrder = 1,
	Parent = headerBlock,
})
addRow(headerRow, 10)

local statusDot = makeFrame({
	Name = "StatusDot",
	Size = UDim2.fromOffset(10, 10),
	BackgroundColor3 = C.green,
	Visible = false,
	LayoutOrder = 1,
	Parent = headerRow,
})
addCorner(statusDot, 5)

local titleLabel = makeLabel({
	Size = UDim2.fromOffset(0, 26),
	FontFace = FONT_BOLD,
	TextSize = 22,
	Text = "RoGrid",
	TextTruncate = Enum.TextTruncate.AtEnd,
	LayoutOrder = 2,
	Parent = headerRow,
})
addFill(titleLabel)

local settingsBtn = makeIconButton(headerRow, "Settings", ICON_GEAR, 20, 3, function()
	setSettingsOpen(true)
end)

local statsLine = makeLabel({
	Name = "StatsLine",
	Size = UDim2.new(1, 0, 0, SUBTITLE_H),
	FontFace = FONT_REGULAR,
	TextSize = 15,
	TextColor3 = C.subText,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Visible = false,
	LayoutOrder = 2,
	Parent = headerBlock,
})
make("UIPadding", { PaddingLeft = UDim.new(0, 20), Parent = statsLine })

-- Settings Header: flush-left clickable [< Settings]
local settingsHeader: TextButton = make("TextButton", {
	Name = "SettingsHeader",
	Size = UDim2.new(1, 0, 0, HEADER_H),
	BackgroundTransparency = 1,
	BorderSizePixel = 0,
	AutoButtonColor = false,
	Text = "",
	Visible = false,
	LayoutOrder = 1,
	Parent = page,
})
addRow(settingsHeader, 8)
local backIcon: ImageLabel = make("ImageLabel", {
	Size = UDim2.fromOffset(18, 18),
	BackgroundTransparency = 1,
	Image = ICON_BACK,
	ImageColor3 = C.subText,
	ScaleType = Enum.ScaleType.Fit,
	LayoutOrder = 1,
	Parent = settingsHeader,
})
local settingsTitle = makeLabel({
	Size = UDim2.fromOffset(0, 26),
	FontFace = FONT_BOLD,
	TextSize = 22,
	Text = "Settings",
	LayoutOrder = 2,
	Parent = settingsHeader,
})
addFill(settingsTitle)
local settingsHeaderHovered = false
settingsHeader.MouseEnter:Connect(function()
	settingsHeaderHovered = true
	setProps(backIcon, { ImageColor3 = C.text }, true)
end)
settingsHeader.MouseLeave:Connect(function()
	settingsHeaderHovered = false
	setProps(backIcon, { ImageColor3 = C.subText }, true)
end)
settingsHeader.MouseButton1Click:Connect(function()
	setSettingsOpen(false)
end)

-- Address inputs row (Offline / Connecting / Error): [ localhost ]  [ 34873 ]
local addressRow = makeFrame({
	Name = "AddressRow",
	Size = UDim2.new(1, 0, 0, INPUT_H),
	LayoutOrder = 2,
	Parent = page,
})
addRow(addressRow, 8)

local hostField = makeInputField(addressRow, "Host", DEFAULT_HOST, currentHost, Enum.TextXAlignment.Left, 1)
addFill(hostField.frame)

local portField = makeInputField(addressRow, "Port", tostring(DEFAULT_PORT), tostring(currentPort), Enum.TextXAlignment.Center, 2)
portField.frame.Size = UDim2.new(0, PORT_W, 1, 0)

-- Error line (shown only after a failed connection attempt)
local errorLabel = makeLabel({
	Name = "ErrorLabel",
	Size = UDim2.new(1, 0, 0, ERROR_H),
	FontFace = FONT_MEDIUM,
	TextSize = 15,
	TextColor3 = C.red,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Visible = false,
	LayoutOrder = 3,
	Parent = page,
})

-- Connected Stream Output row
local streamRow = makeToggleRow(page, "StreamRow", "Stream Output to terminal", STREAM_H, 3, function()
	setStreamOutput(not streamOutput)
end)
streamRow.button.Visible = false

-- Settings rows
local settingsList = makeFrame({
	Name = "SettingsList",
	Size = UDim2.new(1, 0, 0, SETTINGS_ROW_H * 2 + 8),
	Visible = false,
	LayoutOrder = 2,
	Parent = page,
})
addColumn(settingsList, 8)

local autoRow = makeToggleRow(settingsList, "AutoConnect", "Auto-connect", SETTINGS_ROW_H, 1, function()
	toggleAutoConnect()
end)
local settingsStreamRow = makeToggleRow(settingsList, "StreamOutput", "Stream Output to terminal", SETTINGS_ROW_H, 2, function()
	setStreamOutput(not streamOutput)
end)

-- Action buttons row
local actions = makeFrame({
	Name = "Actions",
	Size = UDim2.new(1, 0, 0, BUTTON_H),
	LayoutOrder = 4,
	Parent = page,
})
addRow(actions, 10)

local secondaryButton = makeActionButton(actions, "Secondary", false, 1, function()
	handleSecondaryClick()
end)
local primaryButton = makeActionButton(actions, "Primary", true, 2, function()
	handlePrimaryClick()
end)

--------------------------------------------------------------------------------
-- State -> visuals & responsive centering
--------------------------------------------------------------------------------

local dotPulse: Tween? = nil
local showStreamRow = true
local applyState: (boolean) -> ()

local function formatCount(n: number?): string
	if n == nil then
		return "—"
	end
	local formatted = tostring(math.floor(n)):reverse():gsub("(%d%d%d)", "%1,"):reverse()
	return if formatted:sub(1, 1) == "," then formatted:sub(2) else formatted
end

local function formatStatsSummary(): string
	local instances = if syncInFlight and lastNodeCount == nil then "…" else formatCount(lastNodeCount)
	local tags = if syncInFlight and lastTagCount == nil then "…" else formatCount(lastTagCount)
	local synced = "syncing…"
	if lastSyncAt ~= nil then
		local elapsed = math.max(0, os.clock() - (lastSyncAt :: number))
		if elapsed < 2 then
			synced = "synced just now"
		elseif elapsed < 60 then
			synced = `synced {math.floor(elapsed)}s ago`
		elseif elapsed < 3600 then
			synced = `synced {math.floor(elapsed / 60)}m ago`
		else
			synced = `synced {math.floor(elapsed / 3600)}h ago`
		end
	end
	return `{instances} instances · {tags} tags · {synced}`
end

local function canEditAddress(): boolean
	return connectionState ~= "connecting"
end

local function setDotState(visible: boolean, color: Color3, pulse: boolean, animate: boolean)
	statusDot.Visible = visible
	if visible then
		setProps(statusDot, { BackgroundColor3 = color }, animate)
	end
	if visible and pulse then
		if dotPulse == nil then
			statusDot.BackgroundTransparency = 0
			local tween = TweenService:Create(
				statusDot,
				TweenInfo.new(0.7, Enum.EasingStyle.Sine, Enum.EasingDirection.InOut, -1, true),
				{ BackgroundTransparency = 0.6 }
			)
			dotPulse = tween
			tween:Play()
		end
	else
		if dotPulse then
			dotPulse:Cancel()
			dotPulse = nil
		end
		statusDot.BackgroundTransparency = 0
	end
end

local function applyThemeColors()
	C = readStudioTheme()
	scroller.BackgroundColor3 = C.bg
	scroller.ScrollBarImageColor3 = C.scrollBar
	titleLabel.TextColor3 = C.text
	settingsTitle.TextColor3 = C.text
	statsLine.TextColor3 = C.subText
	errorLabel.TextColor3 = C.red
	for _, field in { hostField, portField } do
		field.frame.BackgroundColor3 = C.inputBg
		field.box.PlaceholderColor3 = C.muted
	end
	for _, row in { streamRow, autoRow, settingsStreamRow } do
		row.label.TextColor3 = C.text
	end
	settingsBtn.root.BackgroundColor3 = C.btnHover
	settingsBtn.img.ImageColor3 = if settingsBtn.hovered then C.text else C.subText
	backIcon.ImageColor3 = if settingsHeaderHovered then C.text else C.subText
	applyState(false)
end

local function computeNaturalHeight(withStreamRow: boolean): number
	local padY = 14 * 2
	local gap = 12
	if settingsOpen then
		return padY + HEADER_H + gap + (SETTINGS_ROW_H * 2 + 8)
	elseif connectionState == "connected" then
		local h = padY + (HEADER_H + 2 + SUBTITLE_H) + gap + BUTTON_H
		return if withStreamRow then h + STREAM_H + gap else h
	end
	local h = padY + HEADER_H + gap + INPUT_H + gap + BUTTON_H
	if connectFailed then
		h += ERROR_H + gap
	end
	return h
end

local function layoutPage()
	local viewportW = scroller.AbsoluteSize.X
	local viewportH = scroller.AbsoluteSize.Y
	if viewportW <= 0 or viewportH <= 0 then
		page.Position = UDim2.new()
		page.Size = UDim2.new(1, 0, 0, MIN_FLOAT_H)
		scroller.CanvasSize = UDim2.new()
		return
	end

	local nextStream = connectionState == "connected" and viewportH >= 174
	local streamChanged = nextStream ~= showStreamRow
	showStreamRow = nextStream

	local padX = if viewportW < 340 then 14 else 20
	pagePad.PaddingLeft = UDim.new(0, padX)
	pagePad.PaddingRight = UDim.new(0, padX)
	pageLayout.Padding = UDim.new(0, 12)

	local pageW = math.min(viewportW, MAX_PAGE_W)
	local pageH = computeNaturalHeight(showStreamRow)
	local offsetX = math.max(0, math.floor((viewportW - pageW) * 0.5))
	local offsetY = math.max(0, math.floor((viewportH - pageH) * 0.5))
	page.Position = UDim2.fromOffset(offsetX, offsetY)
	page.Size = UDim2.fromOffset(pageW, pageH)
	scroller.CanvasSize = UDim2.fromOffset(0, if viewportH < pageH then pageH else 0)
	if streamChanged then
		applyState(false)
	end
end

applyState = function(animate: boolean)
	local connected = connectionState == "connected"
	local connecting = connectionState == "connecting"
	local failed = connectionState == "disconnected" and connectFailed

	headerBlock.Visible = not settingsOpen
	headerBlock.Size = UDim2.new(1, 0, 0, if connected then HEADER_H + 2 + SUBTITLE_H else HEADER_H)
	settingsHeader.Visible = settingsOpen
	addressRow.Visible = not settingsOpen and not connected
	errorLabel.Visible = not settingsOpen and failed
	statsLine.Visible = not settingsOpen and connected
	streamRow.button.Visible = not settingsOpen and connected and showStreamRow
	settingsList.Visible = settingsOpen
	actions.Visible = not settingsOpen

	if connected then
		titleLabel.Text = connectedProject or "RoGrid"
		setDotState(true, C.green, false, animate)
		statsLine.Text = formatStatsSummary()
	elseif connecting then
		titleLabel.Text = "Connecting…"
		setDotState(true, C.amber, true, animate)
	else
		titleLabel.Text = "RoGrid"
		setDotState(false, C.green, false, animate)
	end

	if failed then
		errorLabel.Text = if failedHost == DEFAULT_HOST
			then `No server on port {failedPort}`
			else `No server at {failedHost}:{failedPort}`
	end

	local editable = canEditAddress()
	styleInputField(hostField, editable, animate)
	styleInputField(portField, editable, animate)

	styleToggle(streamRow.toggle, streamOutput, animate)
	styleToggle(settingsStreamRow.toggle, streamOutput, animate)
	styleToggle(autoRow.toggle, autoConnect, animate)

	secondaryButton.root.Visible = not settingsOpen and (connected or connecting)
	primaryButton.root.Visible = settingsOpen or not connecting
	secondaryButton.root.Text = if connected then "Disconnect" else "Cancel"
	if settingsOpen then
		primaryButton.root.Text = "Done"
	elseif connected then
		primaryButton.root.Text = if syncInFlight then "Syncing…" else "Sync now"
	elseif failed then
		primaryButton.root.Text = "Try again"
	else
		primaryButton.root.Text = "Connect"
	end
	styleButton(primaryButton, animate)
	styleButton(secondaryButton, animate)
end

--------------------------------------------------------------------------------
-- World sync & connection lifecycle
--------------------------------------------------------------------------------

local function buildWorldSnapshot(): ({ services: { WorldNodePayload }, tags: { string } }, number)
	local nodeCount = 0
	local tagSet: { [string]: boolean } = {}

	local allTagsOk, allTags = pcall(CollectionService.GetAllTags, CollectionService)
	if allTagsOk and type(allTags) == "table" then
		for _, tag in allTags do
			if type(tag) == "string" and tag ~= "" then
				tagSet[tag] = true
			end
		end
	end

	local maxNodes = activeMaxWorldNodes
	local function visitInstance(inst: Instance, depth: number, skipSet: { [string]: boolean }?): WorldNodePayload?
		if depth > MAX_WORLD_DEPTH or nodeCount >= maxNodes then
			return nil
		end
		nodeCount += 1

		if not allTagsOk then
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
				if nodeCount >= maxNodes then
					break
				end
				local childNode = visitInstance(child, depth + 1, nil)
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
		local service = game:FindService(serviceName)
		if service then
			local skipSet: { [string]: boolean }? = if serviceName == "ReplicatedStorage"
				then SKIPPED_REPLICATED_STORAGE_CHILDREN
				elseif serviceName == "ReplicatedFirst" then SKIPPED_REPLICATED_FIRST_CHILDREN
				else nil
			local node = visitInstance(service, 1, skipSet)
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

	return { services = servicesOut, tags = tagsOut }, nodeCount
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

local function disconnect(markFailed: boolean?)
	connectAttempt += 1
	connectionState = "disconnected"
	connectFailed = markFailed == true
	if connectFailed then
		failedHost, failedPort = activeHost, activePort
	end
	connectedProject = nil
	worldSyncGeneration += 1
	if worldSyncTimer ~= nil then
		pcall(task.cancel, worldSyncTimer)
		worldSyncTimer = nil
	end
	tickerGeneration += 1
	clearWorldConnections()
	logStreamer.stop()
	plugin:SetSetting(SETTING_ACTIVE, false)
	resetTelemetry()
	layoutPage()
	applyState(true)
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
	applyState(true)

	local forceCurrent = force == true
	repeat
		syncPending = false
		local shouldForce = forceCurrent or syncForcePending
		syncForcePending = false
		forceCurrent = false
		local snapshot, nodeCount = buildWorldSnapshot()
		local encodeOk, encoded = pcall(HttpService.JSONEncode, HttpService, snapshot)
		if encodeOk and not shouldForce and encoded == lastWorldJson then
			local alive, projectName = pingServer(activeHost, activePort)
			if connectionState ~= "connected" or unloading then
				break
			end
			if not alive then
				disconnect(true)
				return
			end
			if projectName == connectedProject then
				continue
			end
			connectedProject = projectName
		end
		local ok = if encodeOk
			then (postRawJsonWithResponse(`{baseUrl(activeHost, activePort)}/v1/world`, encoded))
			else false
		if connectionState ~= "connected" or unloading then
			break
		end
		if ok then
			lastWorldJson = encoded
			lastNodeCount = nodeCount
			lastTagCount = #snapshot.tags
			lastSyncAt = os.clock()
		else
			local alive = pingServer(activeHost, activePort)
			if not alive and connectionState == "connected" then
				disconnect(true)
				return
			end
		end
	until not syncPending or connectionState ~= "connected" or unloading

	syncInFlight = false
	applyState(true)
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
	if nameWatchers[inst] ~= nil or nameWatcherCount >= MAX_NAME_WATCHERS then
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
		watchInstanceName(child)
		if nameWatcherCount < MAX_NAME_WATCHERS then
			watchTreeBounded(child, nil)
		end
	end
end

local function attachWorldWatchers()
	clearWorldConnections()

	for _, serviceName in activeSyncedServices do
		local service = game:FindService(serviceName)
		if service then
			local skipSet: { [string]: boolean }? = if serviceName == "ReplicatedStorage"
				then SKIPPED_REPLICATED_STORAGE_CHILDREN
				elseif serviceName == "ReplicatedFirst" then SKIPPED_REPLICATED_FIRST_CHILDREN
				else nil
			local skipService: Instance? = if serviceName == "ReplicatedStorage"
				then ReplicatedStorage
				elseif serviceName == "ReplicatedFirst" then ReplicatedFirst
				else nil
			if nameWatcherCount < MAX_NAME_WATCHERS then
				watchTreeBounded(service, skipSet)
			end

			table.insert(
				worldConnections,
				service.DescendantAdded:Connect(function(descendant: Instance)
					if
						skipSet ~= nil
						and skipService ~= nil
						and isSkippedServiceDescendant(skipService, skipSet, descendant)
					then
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
					if
						not (
							skipSet ~= nil
							and skipService ~= nil
							and isSkippedServiceDescendant(skipService, skipSet, descendant)
						)
					then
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
				statsLine.Text = formatStatsSummary()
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
	preVerifiedProject: string?,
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
	layoutPage()
	applyState(true)

	local ok, projectName
	if preVerifiedProject ~= nil and preVerifiedHost == host and preVerifiedPort == port then
		ok, projectName = true, preVerifiedProject
	else
		ok, projectName = pingServer(host, port)
		if attempt ~= connectAttempt or connectionState ~= "connecting" or unloading then
			return
		end
	end

	if not ok then
		connectionState = "disconnected"
		connectFailed = not silent
		failedHost, failedPort = host, port
		connectedProject = nil
		plugin:SetSetting(SETTING_ACTIVE, false)
		resetTelemetry()
		layoutPage()
		applyState(true)
		return
	end

	connectionState = "connected"
	connectFailed = false
	activeHost, activePort = host, port
	connectedProject = projectName
	plugin:SetSetting(SETTING_ACTIVE, true)
	attachWorldWatchers()
	applyStreaming()
	startSyncTicker()
	layoutPage()
	applyState(true)
	task.spawn(pushWorldSnapshot, true)
end

local function cancelConnect()
	if connectionState ~= "connecting" then
		return
	end
	connectAttempt += 1
	connectionState = "disconnected"
	connectFailed = false
	layoutPage()
	applyState(true)
end

setSettingsOpen = function(open: boolean)
	settingsOpen = open
	for _, field in { hostField, portField } do
		if field.box:IsFocused() then
			field.box:ReleaseFocus()
		end
	end
	layoutPage()
	applyState(true)
end

handlePrimaryClick = function()
	if settingsOpen then
		setSettingsOpen(false)
	elseif connectionState == "connected" then
		task.spawn(pushWorldSnapshot, true)
	elseif connectionState == "disconnected" then
		manualDisconnect = false
		task.spawn(connect, false)
	end
end

handleSecondaryClick = function()
	if connectionState == "connecting" then
		manualDisconnect = true
		cancelConnect()
	elseif connectionState == "connected" then
		manualDisconnect = true
		disconnect(false)
	end
end

setStreamOutput = function(on: boolean)
	streamOutput = on
	plugin:SetSetting(SETTING_STREAM_OUTPUT, on)
	applyStreaming()
	applyState(true)
end

toggleAutoConnect = function()
	autoConnect = not autoConnect
	if autoConnect then
		manualDisconnect = false
	end
	plugin:SetSetting(SETTING_AUTO_CONNECT, autoConnect)
	applyState(true)
end

local function startAutoReconnectLoop()
	task.spawn(function()
		while not unloading do
			task.wait(AUTO_RECONNECT_SECONDS)
			if
				unloading
				or not autoConnect
				or manualDisconnect
				or not isLoopbackHost(currentHost)
				or connectionState ~= "disconnected"
				or hostField.box:IsFocused()
				or portField.box:IsFocused()
			then
				continue
			end
			local pingedHost, pingedPort = currentHost, currentPort
			local ok, projectName = pingServer(pingedHost, pingedPort)
			if
				ok
				and not unloading
				and autoConnect
				and not manualDisconnect
				and connectionState == "disconnected"
				and not hostField.box:IsFocused()
				and not portField.box:IsFocused()
				and currentHost == pingedHost
				and currentPort == pingedPort
			then
				connect(true, projectName or "RoGrid", pingedHost, pingedPort)
			end
		end
	end)
end

--------------------------------------------------------------------------------
-- Event wiring
--------------------------------------------------------------------------------

scroller:GetPropertyChangedSignal("AbsoluteSize"):Connect(layoutPage)

local themeConn: RBXScriptConnection? = nil
pcall(function()
	themeConn = settings().Studio.ThemeChanged:Connect(applyThemeColors)
end)

toggleButton.Click:Connect(function()
	widget.Enabled = not widget.Enabled
end)
widget:GetPropertyChangedSignal("Enabled"):Connect(function()
	toggleButton:SetActive(widget.Enabled)
end)

local function bindInputField(field: InputField, commit: (string) -> boolean)
	field.box.Focused:Connect(function()
		if not canEditAddress() then
			field.box:ReleaseFocus()
			return
		end
		field.focused = true
		styleInputField(field, true, true)
	end)
	field.box.FocusLost:Connect(function(enterPressed: boolean)
		field.focused = false
		local changed = commit(field.box.Text)
		if connectionState == "disconnected" and changed then
			connectFailed = false
		end
		layoutPage()
		applyState(true)
		if enterPressed and canEditAddress() and connectionState == "disconnected" then
			manualDisconnect = false
			task.spawn(connect, false)
		end
	end)
end

bindInputField(hostField, commitHost)
bindInputField(portField, commitPort)

plugin.Unloading:Connect(function()
	unloading = true
	setDotState(false, C.green, false, false)
	if themeConn then
		themeConn:Disconnect()
		themeConn = nil
	end
	disconnect(false)
	widget:Destroy()
end)

toggleButton:SetActive(widget.Enabled)
applyState(false)
layoutPage()
if autoConnect and isLoopbackHost(currentHost) then
	task.defer(connect, true)
end
startAutoReconnectLoop()
