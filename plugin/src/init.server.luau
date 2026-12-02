--!strict
-- RoGrid Studio Companion Plugin
-- Connects Roblox Studio to `rogrid dev` on localhost for live Workspace/DataModel
-- sourcemap sync, CollectionService tag autocomplete, and Studio Output streaming.

local CollectionService = game:GetService("CollectionService")
local HttpService = game:GetService("HttpService")
local LogService = game:GetService("LogService")
local RunService = game:GetService("RunService")

local DEFAULT_PORT = 34873
local MAX_WORLD_DEPTH = 64
local MAX_WORLD_NODES = 25000
local WORLD_DEBOUNCE_SECONDS = 0.25
local LOG_FLUSH_INTERVAL_SECONDS = 0.10
local MAX_LOG_QUEUE = 200
local MAX_LOG_BATCH = 50

local SETTING_PORT = "RoGrid_CompanionPort"
local SETTING_AUTO_CONNECT = "RoGrid_AutoConnect"
local SETTING_ACTIVE = "RoGrid_CompanionActive"

local SYNCED_SERVICE_NAMES = {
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

type WorldNodePayload = {
	name: string,
	className: string,
	children: { WorldNodePayload }?,
}

type LogEntryPayload = {
	message: string,
	level: string,
}

local function parsePort(raw: any): number
	local n = tonumber(raw)
	if type(n) == "number" and n >= 1 and n <= 65535 and n == math.floor(n) then
		return n
	end
	return DEFAULT_PORT
end

local function baseUrl(port: number): string
	return `http://127.0.0.1:{port}`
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

local function isSkippedReplicatedStorageDescendant(inst: Instance): boolean
	local repStorage = game:FindService("ReplicatedStorage")
	if not repStorage then
		return false
	end
	local current: Instance? = inst
	while current and current ~= repStorage do
		if current.Parent == repStorage then
			return SKIPPED_REPLICATED_STORAGE_CHILDREN[current.Name] == true
		end
		current = current.Parent
	end
	return false
end

local function postJson(url: string, payload: any): (boolean, any)
	local encodeOk, encoded = pcall(HttpService.JSONEncode, HttpService, payload)
	if not encodeOk then
		return false, encoded
	end
	local reqOk, res = pcall(HttpService.RequestAsync, HttpService, {
		Url = url,
		Method = "POST",
		Headers = { ["Content-Type"] = "application/json" },
		Body = encoded,
	})
	if not reqOk then
		return false, res
	end
	return res.Success, res
end

local function pingServer(port: number): (boolean, string?, string?)
	local reqOk, res = pcall(HttpService.RequestAsync, HttpService, {
		Url = `{baseUrl(port)}/v1/ping`,
		Method = "GET",
	})
	if not reqOk or not res.Success then
		return false, nil, nil
	end
	local decodeOk, data = pcall(HttpService.JSONDecode, HttpService, res.Body)
	if not decodeOk or type(data) ~= "table" or data.ok ~= true then
		return false, nil, nil
	end
	local projectName = if type(data.projectName) == "string" then data.projectName else "RoGrid"
	local version = if type(data.version) == "string" then data.version else ""
	return true, projectName, version
end

local function createLogStreamer(getPort: () -> number, isConnected: () -> boolean)
	local queue: { LogEntryPayload } = {}
	local messageConn: RBXScriptConnection? = nil
	local flushing = false
	local running = false

	local function flushNow()
		if flushing or #queue == 0 or not isConnected() then
			return
		end
		flushing = true
		local batchCount = math.min(#queue, MAX_LOG_BATCH)
		local batch = table.create(batchCount) :: { LogEntryPayload }
		for i = 1, batchCount do
			batch[i] = queue[i]
		end
		local remaining = #queue - batchCount
		for i = 1, remaining do
			queue[i] = queue[i + batchCount]
		end
		for i = remaining + 1, #queue do
			queue[i] = nil
		end

		postJson(`{baseUrl(getPort())}/v1/logs`, { entries = batch })
		flushing = false
	end

	local function start()
		if running then
			return
		end
		running = true
		messageConn = LogService.MessageOut:Connect(function(message: string, messageType: Enum.MessageType)
			if not running then
				return
			end
			if #queue >= MAX_LOG_QUEUE then
				table.remove(queue, 1)
			end
			table.insert(queue, {
				message = message,
				level = mapMessageType(messageType),
			})
		end)

		task.spawn(function()
			while running do
				task.wait(LOG_FLUSH_INTERVAL_SECONDS)
				if running then
					flushNow()
				end
			end
		end)
	end

	local function stop()
		running = false
		if messageConn then
			messageConn:Disconnect()
			messageConn = nil
		end
		table.clear(queue)
	end

	return {
		start = start,
		stop = stop,
	}
end

-- During Play Solo / Run mode, only stream Studio logs if the Edit-mode plugin is active;
-- avoid duplicating toolbar widgets or pushing transient runtime Workspace clones.
if RunService:IsRunning() then
	local active = plugin:GetSetting(SETTING_ACTIVE) == true
	if not active then
		return
	end
	local port = parsePort(plugin:GetSetting(SETTING_PORT))
	local ok = pingServer(port)
	if not ok then
		return
	end
	local streamer = createLogStreamer(function()
		return port
	end, function()
		return true
	end)
	streamer.start()
	plugin.Unloading:Connect(function()
		streamer.stop()
	end)
	return
end

-- Edit mode: full toolbar, DockWidget UI, live world sync, and log streaming.
local currentPort = parsePort(plugin:GetSetting(SETTING_PORT))
local savedAuto = plugin:GetSetting(SETTING_AUTO_CONNECT)
local autoConnect = if type(savedAuto) == "boolean" then savedAuto else true

local connected = false
local connectedProject: string? = nil
local worldConnections: { RBXScriptConnection } = {}
local worldSyncGeneration = 0
local lastSyncSummary = ""

local logStreamer = createLogStreamer(function()
	return currentPort
end, function()
	return connected
end)

-- Build Toolbar & DockWidget UI
local toolbar = plugin:CreateToolbar("RoGrid")
local toggleButton = toolbar:CreateButton(
	"RoGridCompanion",
	"Toggle RoGrid Live Companion panel",
	"rbxassetid://4458901886",
	"RoGrid"
)
toggleButton.ClickableWhenViewportHidden = true

local widgetInfo = DockWidgetPluginGuiInfo.new(
	Enum.InitialDockState.Float,
	false,
	false,
	280,
	210,
	240,
	180
)
local widget = plugin:CreateDockWidgetPluginGui("RoGridCompanionWidget", widgetInfo)
widget.Title = "RoGrid Companion"

local rootFrame = Instance.new("Frame")
rootFrame.Size = UDim2.fromScale(1, 1)
rootFrame.BackgroundColor3 = Color3.fromRGB(30, 32, 38)
rootFrame.BorderSizePixel = 0
rootFrame.Parent = widget

local padding = Instance.new("UIPadding")
padding.PaddingTop = UDim.new(0, 12)
padding.PaddingBottom = UDim.new(0, 12)
padding.PaddingLeft = UDim.new(0, 12)
padding.PaddingRight = UDim.new(0, 12)
padding.Parent = rootFrame

local layout = Instance.new("UIListLayout")
layout.Padding = UDim.new(0, 10)
layout.SortOrder = Enum.SortOrder.LayoutOrder
layout.Parent = rootFrame

-- Status Row
local statusRow = Instance.new("Frame")
statusRow.Size = UDim2.new(1, 0, 0, 24)
statusRow.BackgroundTransparency = 1
statusRow.LayoutOrder = 1
statusRow.Parent = rootFrame

local statusDot = Instance.new("Frame")
statusDot.Size = UDim2.fromOffset(10, 10)
statusDot.Position = UDim2.new(0, 0, 0.5, -5)
statusDot.BackgroundColor3 = Color3.fromRGB(220, 76, 76)
statusDot.BorderSizePixel = 0
statusDot.Parent = statusRow

local dotCorner = Instance.new("UICorner")
dotCorner.CornerRadius = UDim.new(1, 0)
dotCorner.Parent = statusDot

local statusLabel = Instance.new("TextLabel")
statusLabel.Size = UDim2.new(1, -18, 1, 0)
statusLabel.Position = UDim2.fromOffset(18, 0)
statusLabel.BackgroundTransparency = 1
statusLabel.Font = Enum.Font.SourceSansSemibold
statusLabel.TextSize = 16
statusLabel.TextXAlignment = Enum.TextXAlignment.Left
statusLabel.TextColor3 = Color3.fromRGB(235, 238, 245)
statusLabel.TextTruncate = Enum.TextTruncate.AtEnd
statusLabel.Text = "Disconnected"
statusLabel.Parent = statusRow

-- Port Row
local portRow = Instance.new("Frame")
portRow.Size = UDim2.new(1, 0, 0, 28)
portRow.BackgroundTransparency = 1
portRow.LayoutOrder = 2
portRow.Parent = rootFrame

local portLabel = Instance.new("TextLabel")
portLabel.Size = UDim2.new(0, 44, 1, 0)
portLabel.BackgroundTransparency = 1
portLabel.Font = Enum.Font.SourceSans
portLabel.TextSize = 15
portLabel.TextXAlignment = Enum.TextXAlignment.Left
portLabel.TextColor3 = Color3.fromRGB(190, 196, 210)
portLabel.Text = "Port"
portLabel.Parent = portRow

local portInput = Instance.new("TextBox")
portInput.Size = UDim2.new(1, -50, 1, 0)
portInput.Position = UDim2.fromOffset(50, 0)
portInput.BackgroundColor3 = Color3.fromRGB(43, 46, 56)
portInput.BorderSizePixel = 0
portInput.Font = Enum.Font.Code
portInput.TextSize = 14
portInput.TextColor3 = Color3.fromRGB(235, 238, 245)
portInput.ClearTextOnFocus = false
portInput.Text = tostring(currentPort)
portInput.Parent = portRow

local portCorner = Instance.new("UICorner")
portCorner.CornerRadius = UDim.new(0, 5)
portCorner.Parent = portInput

-- Connect / Disconnect Button
local connectButton = Instance.new("TextButton")
connectButton.Size = UDim2.new(1, 0, 0, 32)
connectButton.BackgroundColor3 = Color3.fromRGB(58, 130, 246)
connectButton.BorderSizePixel = 0
connectButton.Font = Enum.Font.SourceSansSemibold
connectButton.TextSize = 15
connectButton.TextColor3 = Color3.fromRGB(255, 255, 255)
connectButton.Text = "Connect"
connectButton.LayoutOrder = 3
connectButton.Parent = rootFrame

local btnCorner = Instance.new("UICorner")
btnCorner.CornerRadius = UDim.new(0, 6)
btnCorner.Parent = connectButton

-- Auto-connect Toggle Button
local autoButton = Instance.new("TextButton")
autoButton.Size = UDim2.new(1, 0, 0, 24)
autoButton.BackgroundTransparency = 1
autoButton.Font = Enum.Font.SourceSans
autoButton.TextSize = 14
autoButton.TextXAlignment = Enum.TextXAlignment.Left
autoButton.TextColor3 = Color3.fromRGB(205, 210, 224)
autoButton.LayoutOrder = 4
autoButton.Parent = rootFrame

-- Detail Footer
local detailLabel = Instance.new("TextLabel")
detailLabel.Size = UDim2.new(1, 0, 0, 32)
detailLabel.BackgroundTransparency = 1
detailLabel.Font = Enum.Font.SourceSans
detailLabel.TextSize = 13
detailLabel.TextWrapped = true
detailLabel.TextXAlignment = Enum.TextXAlignment.Left
detailLabel.TextYAlignment = Enum.TextYAlignment.Top
detailLabel.TextColor3 = Color3.fromRGB(145, 152, 168)
detailLabel.Text = `Target: {baseUrl(currentPort)}`
detailLabel.LayoutOrder = 5
detailLabel.Parent = rootFrame

local function updateUi()
	autoButton.Text = if autoConnect then "[x] Auto-connect on Studio start" else "[ ] Auto-connect on Studio start"
	if connected then
		statusDot.BackgroundColor3 = Color3.fromRGB(64, 196, 114)
		statusLabel.Text = `Connected to {connectedProject or "RoGrid"}`
		connectButton.Text = "Disconnect"
		connectButton.BackgroundColor3 = Color3.fromRGB(196, 68, 68)
		detailLabel.Text = if lastSyncSummary ~= "" then lastSyncSummary else `Connected at {baseUrl(currentPort)}`
	else
		statusDot.BackgroundColor3 = Color3.fromRGB(220, 76, 76)
		statusLabel.Text = "Disconnected"
		connectButton.Text = "Connect"
		connectButton.BackgroundColor3 = Color3.fromRGB(58, 130, 246)
		detailLabel.Text = if lastSyncSummary ~= "" then lastSyncSummary else `Target: {baseUrl(currentPort)}`
	end
end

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

	local function visitInstance(inst: Instance, depth: number, skipRoGridChildren: boolean): WorldNodePayload?
		if depth > MAX_WORLD_DEPTH or nodeCount >= MAX_WORLD_NODES then
			return nil
		end
		nodeCount += 1

		if not allTagsOk then
			local instTagsOk, instTags = pcall(CollectionService.GetTags, CollectionService, inst)
			if instTagsOk and type(instTags) == "table" then
				for _, tag in instTags do
					if type(tag) == "string" and tag ~= "" then
						tagSet[tag] = true
					end
				end
			end
		end

		local childrenOut: { WorldNodePayload }? = nil
		if depth < MAX_WORLD_DEPTH and nodeCount < MAX_WORLD_NODES then
			for _, child in inst:GetChildren() do
				if skipRoGridChildren and SKIPPED_REPLICATED_STORAGE_CHILDREN[child.Name] then
					continue
				end
				if nodeCount >= MAX_WORLD_NODES then
					break
				end
				local childNode = visitInstance(child, depth + 1, false)
				if childNode then
					if childrenOut == nil then
						childrenOut = {}
					end
					table.insert(childrenOut :: { WorldNodePayload }, childNode)
				end
			end
		end

		return {
			name = inst.Name,
			className = inst.ClassName,
			children = childrenOut,
		}
	end

	local servicesOut: { WorldNodePayload } = {}
	for _, serviceName in SYNCED_SERVICE_NAMES do
		local service = game:FindService(serviceName)
		if service then
			local isRepStorage = serviceName == "ReplicatedStorage"
			local node = visitInstance(service, 1, isRepStorage)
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
	}, nodeCount
end

local function clearWorldConnections()
	for _, conn in worldConnections do
		conn:Disconnect()
	end
	table.clear(worldConnections)
end

local function pushWorldSnapshot()
	if not connected then
		return
	end
	local snapshot, nodeCount = buildWorldSnapshot()
	local ok = postJson(`{baseUrl(currentPort)}/v1/world`, snapshot)
	if ok then
		lastSyncSummary = `Synced {nodeCount} instance(s), {#snapshot.tags} tag(s)`
		updateUi()
	end
end

local function scheduleWorldSync()
	if not connected then
		return
	end
	worldSyncGeneration += 1
	local gen = worldSyncGeneration
	task.delay(WORLD_DEBOUNCE_SECONDS, function()
		if connected and gen == worldSyncGeneration then
			pushWorldSnapshot()
		end
	end)
end

local function attachWorldWatchers()
	clearWorldConnections()

	for _, serviceName in SYNCED_SERVICE_NAMES do
		local service = game:FindService(serviceName)
		if service then
			local isRepStorage = serviceName == "ReplicatedStorage"
			table.insert(
				worldConnections,
				service.DescendantAdded:Connect(function(descendant: Instance)
					if isRepStorage and isSkippedReplicatedStorageDescendant(descendant) then
						return
					end
					scheduleWorldSync()
				end)
			)
			table.insert(
				worldConnections,
				service.DescendantRemoving:Connect(function(descendant: Instance)
					if isRepStorage and isSkippedReplicatedStorageDescendant(descendant) then
						return
					end
					scheduleWorldSync()
				end)
			)
		end
	end

	-- Connect CollectionService TagAdded / TagRemoved safely (older Studio builds may omit these signals)
	local tagAddedOk, tagAddedConn = pcall(function()
		return (CollectionService :: any).TagAdded:Connect(function()
			scheduleWorldSync()
		end)
	end)
	if tagAddedOk and typeof(tagAddedConn) == "RBXScriptConnection" then
		table.insert(worldConnections, tagAddedConn)
	end

	local tagRemovedOk, tagRemovedConn = pcall(function()
		return (CollectionService :: any).TagRemoved:Connect(function()
			scheduleWorldSync()
		end)
	end)
	if tagRemovedOk and typeof(tagRemovedConn) == "RBXScriptConnection" then
		table.insert(worldConnections, tagRemovedConn)
	end
end

local function disconnect(reason: string?)
	connected = false
	connectedProject = nil
	worldSyncGeneration += 1
	clearWorldConnections()
	logStreamer.stop()
	plugin:SetSetting(SETTING_ACTIVE, false)
	lastSyncSummary = reason or ""
	updateUi()
end

local function connect(silent: boolean)
	currentPort = parsePort(portInput.Text)
	portInput.Text = tostring(currentPort)
	plugin:SetSetting(SETTING_PORT, currentPort)

	statusLabel.Text = "Connecting..."
	local ok, projectName = pingServer(currentPort)
	if not ok then
		connected = false
		connectedProject = nil
		plugin:SetSetting(SETTING_ACTIVE, false)
		lastSyncSummary = if silent
			then `Waiting for rogrid dev on port {currentPort}`
			else `Could not reach rogrid dev on port {currentPort}`
		updateUi()
		return
	end

	connected = true
	connectedProject = projectName
	plugin:SetSetting(SETTING_ACTIVE, true)
	attachWorldWatchers()
	logStreamer.start()
	updateUi()
	task.spawn(pushWorldSnapshot)
end

-- UI Event Handlers
toggleButton.Click:Connect(function()
	widget.Enabled = not widget.Enabled
end)

widget:GetPropertyChangedSignal("Enabled"):Connect(function()
	toggleButton:SetActive(widget.Enabled)
end)

portInput.FocusLost:Connect(function()
	local parsed = parsePort(portInput.Text)
	currentPort = parsed
	portInput.Text = tostring(currentPort)
	plugin:SetSetting(SETTING_PORT, currentPort)
	if not connected then
		lastSyncSummary = ""
		updateUi()
	end
end)

connectButton.MouseButton1Click:Connect(function()
	if connected then
		disconnect("")
	else
		connect(false)
	end
end)

autoButton.MouseButton1Click:Connect(function()
	autoConnect = not autoConnect
	plugin:SetSetting(SETTING_AUTO_CONNECT, autoConnect)
	updateUi()
end)

plugin.Unloading:Connect(function()
	disconnect("")
end)

updateUi()
if autoConnect then
	task.defer(function()
		connect(true)
	end)
end
