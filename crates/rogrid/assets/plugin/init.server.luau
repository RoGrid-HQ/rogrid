--!strict
-- RoGrid Studio Companion Plugin
-- Connects Roblox Studio to `rogrid dev` on localhost for live Workspace/DataModel
-- sourcemap sync, CollectionService tag autocomplete, and Studio Output streaming.

local CollectionService = game:GetService("CollectionService")
local HttpService = game:GetService("HttpService")
local LogService = game:GetService("LogService")
local RunService = game:GetService("RunService")
local TweenService = game:GetService("TweenService")

local DEFAULT_PORT = 34873
local MAX_WORLD_DEPTH = 64
local MAX_WORLD_NODES = 25000
local MAX_NAME_WATCHERS = 4000
local WORLD_DEBOUNCE_SECONDS = 0.25
local LOG_FLUSH_INTERVAL_SECONDS = 0.10
local MAX_LOG_QUEUE = 200
local MAX_LOG_BATCH = 50

local SETTING_PORT = "RoGrid_CompanionPort"
local SETTING_AUTO_CONNECT = "RoGrid_AutoConnect"
local SETTING_ACTIVE = "RoGrid_CompanionActive"

local TOOLBAR_ICON = "rbxasset://textures/StudioSharedUI/grid@2x.png"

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

type Palette = {
	bg: Color3,
	surface: Color3,
	surfaceHover: Color3,
	border: Color3,
	borderFocus: Color3,
	divider: Color3,
	textPrimary: Color3,
	textSecondary: Color3,
	textMuted: Color3,
	accent: Color3,
	accentHover: Color3,
	danger: Color3,
	dangerHover: Color3,
	statusOffDot: Color3,
	statusOffBg: Color3,
	statusOffText: Color3,
	statusBusyDot: Color3,
	statusBusyBg: Color3,
	statusBusyText: Color3,
	statusOnDot: Color3,
	statusOnBg: Color3,
	statusOnText: Color3,
	toggleOffTrack: Color3,
	toggleOnTrack: Color3,
	toggleThumb: Color3,
}

local DARK_PALETTE: Palette = {
	bg = Color3.fromRGB(25, 26, 30),
	surface = Color3.fromRGB(34, 36, 42),
	surfaceHover = Color3.fromRGB(43, 46, 54),
	border = Color3.fromRGB(54, 57, 68),
	borderFocus = Color3.fromRGB(99, 102, 241),
	divider = Color3.fromRGB(52, 55, 65),
	textPrimary = Color3.fromRGB(242, 244, 248),
	textSecondary = Color3.fromRGB(168, 174, 189),
	textMuted = Color3.fromRGB(118, 124, 140),
	accent = Color3.fromRGB(79, 70, 229),
	accentHover = Color3.fromRGB(99, 102, 241),
	danger = Color3.fromRGB(205, 58, 68),
	dangerHover = Color3.fromRGB(224, 74, 84),
	statusOffDot = Color3.fromRGB(140, 146, 162),
	statusOffBg = Color3.fromRGB(39, 41, 49),
	statusOffText = Color3.fromRGB(168, 174, 189),
	statusBusyDot = Color3.fromRGB(245, 180, 65),
	statusBusyBg = Color3.fromRGB(56, 45, 26),
	statusBusyText = Color3.fromRGB(252, 211, 128),
	statusOnDot = Color3.fromRGB(52, 211, 153),
	statusOnBg = Color3.fromRGB(22, 52, 42),
	statusOnText = Color3.fromRGB(110, 231, 183),
	toggleOffTrack = Color3.fromRGB(64, 68, 80),
	toggleOnTrack = Color3.fromRGB(79, 70, 229),
	toggleThumb = Color3.fromRGB(250, 250, 252),
}

local LIGHT_PALETTE: Palette = {
	bg = Color3.fromRGB(247, 248, 250),
	surface = Color3.fromRGB(255, 255, 255),
	surfaceHover = Color3.fromRGB(238, 240, 245),
	border = Color3.fromRGB(214, 218, 226),
	borderFocus = Color3.fromRGB(79, 70, 229),
	divider = Color3.fromRGB(224, 228, 235),
	textPrimary = Color3.fromRGB(22, 24, 29),
	textSecondary = Color3.fromRGB(88, 95, 110),
	textMuted = Color3.fromRGB(130, 137, 152),
	accent = Color3.fromRGB(79, 70, 229),
	accentHover = Color3.fromRGB(67, 56, 202),
	danger = Color3.fromRGB(212, 52, 62),
	dangerHover = Color3.fromRGB(188, 42, 52),
	statusOffDot = Color3.fromRGB(138, 145, 160),
	statusOffBg = Color3.fromRGB(235, 237, 242),
	statusOffText = Color3.fromRGB(92, 98, 112),
	statusBusyDot = Color3.fromRGB(217, 138, 24),
	statusBusyBg = Color3.fromRGB(254, 243, 218),
	statusBusyText = Color3.fromRGB(160, 96, 12),
	statusOnDot = Color3.fromRGB(16, 163, 108),
	statusOnBg = Color3.fromRGB(222, 247, 236),
	statusOnText = Color3.fromRGB(14, 124, 82),
	toggleOffTrack = Color3.fromRGB(196, 202, 214),
	toggleOnTrack = Color3.fromRGB(79, 70, 229),
	toggleThumb = Color3.fromRGB(255, 255, 255),
}

local function getPalette(): Palette
	local ok, isLight = pcall(function()
		local studio = (settings() :: any).Studio
		local theme = studio.Theme
		return theme.Name == "Light"
	end)
	if ok and isLight then
		return LIGHT_PALETTE
	end
	return DARK_PALETTE
end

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

-- Edit mode: toolbar, sleek DockWidget UI, live world sync, and log streaming.
local currentPort = parsePort(plugin:GetSetting(SETTING_PORT))
local savedAuto = plugin:GetSetting(SETTING_AUTO_CONNECT)
local autoConnect = if type(savedAuto) == "boolean" then savedAuto else true

local connectionState: "disconnected" | "connecting" | "connected" = "disconnected"
local connectedProject: string? = nil
local connectedVersion: string? = nil
local worldConnections: { RBXScriptConnection } = {}
local nameWatchers: { [Instance]: RBXScriptConnection } = {}
local nameWatcherCount = 0
local worldSyncGeneration = 0
local lastSyncSummary = ""
local lastErrorText = ""

local logStreamer = createLogStreamer(function()
	return currentPort
end, function()
	return connectionState == "connected"
end)

-- Toolbar & DockWidget
local toolbar = plugin:CreateToolbar("RoGrid")
local toggleButton = toolbar:CreateButton(
	"RoGridCompanion",
	"Toggle RoGrid Live Companion panel",
	TOOLBAR_ICON,
	"RoGrid"
)
toggleButton.ClickableWhenViewportHidden = true

local widgetInfo = DockWidgetPluginGuiInfo.new(
	Enum.InitialDockState.Float,
	false,
	false,
	300,
	208,
	250,
	196
)
local widget = plugin:CreateDockWidgetPluginGui("RoGridCompanionWidget", widgetInfo)
widget.Title = "RoGrid"
widget.ZIndexBehavior = Enum.ZIndexBehavior.Sibling

local function addCorner(parent: Instance, radius: number): UICorner
	local corner = Instance.new("UICorner")
	corner.CornerRadius = UDim.new(0, radius)
	corner.Parent = parent
	return corner
end

local function addStroke(parent: Instance, color: Color3, thickness: number): UIStroke
	local stroke = Instance.new("UIStroke")
	stroke.Color = color
	stroke.Thickness = thickness
	stroke.ApplyStrokeMode = Enum.ApplyStrokeMode.Border
	stroke.Parent = parent
	return stroke
end

local rootFrame = Instance.new("Frame")
rootFrame.Name = "Root"
rootFrame.Size = UDim2.fromScale(1, 1)
rootFrame.BorderSizePixel = 0
rootFrame.Parent = widget

local rootPadding = Instance.new("UIPadding")
rootPadding.PaddingTop = UDim.new(0, 14)
rootPadding.PaddingBottom = UDim.new(0, 14)
rootPadding.PaddingLeft = UDim.new(0, 14)
rootPadding.PaddingRight = UDim.new(0, 14)
rootPadding.Parent = rootFrame

local rootLayout = Instance.new("UIListLayout")
rootLayout.Padding = UDim.new(0, 12)
rootLayout.SortOrder = Enum.SortOrder.LayoutOrder
rootLayout.Parent = rootFrame

-- 1. Brand Header Row (RoGrid wordmark + version | status pill)
local headerRow = Instance.new("Frame")
headerRow.Name = "Header"
headerRow.Size = UDim2.new(1, 0, 0, 26)
headerRow.BackgroundTransparency = 1
headerRow.LayoutOrder = 1
headerRow.Parent = rootFrame

local brandGroup = Instance.new("Frame")
brandGroup.Size = UDim2.new(0.6, 0, 1, 0)
brandGroup.BackgroundTransparency = 1
brandGroup.Parent = headerRow

local brandLayout = Instance.new("UIListLayout")
brandLayout.FillDirection = Enum.FillDirection.Horizontal
brandLayout.VerticalAlignment = Enum.VerticalAlignment.Center
brandLayout.Padding = UDim.new(0, 7)
brandLayout.SortOrder = Enum.SortOrder.LayoutOrder
brandLayout.Parent = brandGroup

local brandTitle = Instance.new("TextLabel")
brandTitle.AutomaticSize = Enum.AutomaticSize.X
brandTitle.Size = UDim2.fromOffset(0, 24)
brandTitle.BackgroundTransparency = 1
brandTitle.Font = Enum.Font.GothamBold
brandTitle.TextSize = 18
brandTitle.TextXAlignment = Enum.TextXAlignment.Left
brandTitle.Text = "RoGrid"
brandTitle.LayoutOrder = 1
brandTitle.Parent = brandGroup

local versionLabel = Instance.new("TextLabel")
versionLabel.AutomaticSize = Enum.AutomaticSize.X
versionLabel.Size = UDim2.fromOffset(0, 20)
versionLabel.BackgroundTransparency = 1
versionLabel.Font = Enum.Font.GothamMedium
versionLabel.TextSize = 11
versionLabel.TextXAlignment = Enum.TextXAlignment.Left
versionLabel.TextYAlignment = Enum.TextYAlignment.Bottom
versionLabel.Text = "v0.6"
versionLabel.LayoutOrder = 2
versionLabel.Parent = brandGroup

-- Status Pill (right-aligned)
local statusPill = Instance.new("Frame")
statusPill.Name = "StatusPill"
statusPill.AutomaticSize = Enum.AutomaticSize.X
statusPill.Size = UDim2.fromOffset(0, 22)
statusPill.AnchorPoint = Vector2.new(1, 0.5)
statusPill.Position = UDim2.new(1, 0, 0.5, 0)
statusPill.BorderSizePixel = 0
statusPill.Parent = headerRow
addCorner(statusPill, 11)

local pillPadding = Instance.new("UIPadding")
pillPadding.PaddingLeft = UDim.new(0, 8)
pillPadding.PaddingRight = UDim.new(0, 9)
pillPadding.Parent = statusPill

local pillLayout = Instance.new("UIListLayout")
pillLayout.FillDirection = Enum.FillDirection.Horizontal
pillLayout.VerticalAlignment = Enum.VerticalAlignment.Center
pillLayout.Padding = UDim.new(0, 6)
pillLayout.SortOrder = Enum.SortOrder.LayoutOrder
pillLayout.Parent = statusPill

local statusDot = Instance.new("Frame")
statusDot.Size = UDim2.fromOffset(7, 7)
statusDot.BorderSizePixel = 0
statusDot.LayoutOrder = 1
statusDot.Parent = statusPill
addCorner(statusDot, 4)

local statusText = Instance.new("TextLabel")
statusText.AutomaticSize = Enum.AutomaticSize.X
statusText.Size = UDim2.fromOffset(0, 18)
statusText.BackgroundTransparency = 1
statusText.Font = Enum.Font.GothamMedium
statusText.TextSize = 11
statusText.Text = "Offline"
statusText.LayoutOrder = 2
statusText.Parent = statusPill

-- 2. Unified Address Bar (`127.0.0.1` | `34873`)
local addressCard = Instance.new("Frame")
addressCard.Name = "AddressBar"
addressCard.Size = UDim2.new(1, 0, 0, 34)
addressCard.BorderSizePixel = 0
addressCard.LayoutOrder = 2
addressCard.Parent = rootFrame
addCorner(addressCard, 8)
local addressStroke = addStroke(addressCard, DARK_PALETTE.border, 1)

local hostLabel = Instance.new("TextLabel")
hostLabel.Size = UDim2.new(1, -86, 1, 0)
hostLabel.Position = UDim2.fromOffset(12, 0)
hostLabel.BackgroundTransparency = 1
hostLabel.Font = Enum.Font.Code
hostLabel.TextSize = 13
hostLabel.TextXAlignment = Enum.TextXAlignment.Left
hostLabel.Text = "127.0.0.1"
hostLabel.Parent = addressCard

local addressDivider = Instance.new("Frame")
addressDivider.Size = UDim2.new(0, 1, 0, 18)
addressDivider.AnchorPoint = Vector2.new(1, 0.5)
addressDivider.Position = UDim2.new(1, -74, 0.5, 0)
addressDivider.BorderSizePixel = 0
addressDivider.Parent = addressCard

local portInput = Instance.new("TextBox")
portInput.Name = "PortInput"
portInput.Size = UDim2.new(0, 64, 1, 0)
portInput.AnchorPoint = Vector2.new(1, 0)
portInput.Position = UDim2.new(1, -8, 0, 0)
portInput.BackgroundTransparency = 1
portInput.BorderSizePixel = 0
portInput.Font = Enum.Font.Code
portInput.TextSize = 13
portInput.TextXAlignment = Enum.TextXAlignment.Right
portInput.ClearTextOnFocus = false
portInput.Text = tostring(currentPort)
portInput.Parent = addressCard

-- 3. Primary Action Row (Connect/Disconnect + Sync Now when connected)
local actionRow = Instance.new("Frame")
actionRow.Name = "Actions"
actionRow.Size = UDim2.new(1, 0, 0, 34)
actionRow.BackgroundTransparency = 1
actionRow.LayoutOrder = 3
actionRow.Parent = rootFrame

local syncButton = Instance.new("TextButton")
syncButton.Name = "SyncButton"
syncButton.Size = UDim2.new(0, 72, 1, 0)
syncButton.Position = UDim2.fromOffset(0, 0)
syncButton.BorderSizePixel = 0
syncButton.AutoButtonColor = false
syncButton.Font = Enum.Font.GothamMedium
syncButton.TextSize = 13
syncButton.Text = "Sync"
syncButton.Visible = false
syncButton.Parent = actionRow
addCorner(syncButton, 8)
local syncStroke = addStroke(syncButton, DARK_PALETTE.border, 1)

local connectButton = Instance.new("TextButton")
connectButton.Name = "ConnectButton"
connectButton.Size = UDim2.new(1, 0, 1, 0)
connectButton.Position = UDim2.fromOffset(0, 0)
connectButton.BorderSizePixel = 0
connectButton.AutoButtonColor = false
connectButton.Font = Enum.Font.GothamSemibold
connectButton.TextSize = 13
connectButton.TextColor3 = Color3.fromRGB(255, 255, 255)
connectButton.Text = "Connect"
connectButton.Parent = actionRow
addCorner(connectButton, 8)

-- 4. Auto-connect Row with Modern Pill Toggle Switch
local autoRow = Instance.new("TextButton")
autoRow.Name = "AutoConnectRow"
autoRow.Size = UDim2.new(1, 0, 0, 24)
autoRow.BackgroundTransparency = 1
autoRow.AutoButtonColor = false
autoRow.Text = ""
autoRow.LayoutOrder = 4
autoRow.Parent = rootFrame

local autoLabel = Instance.new("TextLabel")
autoLabel.Size = UDim2.new(1, -46, 1, 0)
autoLabel.BackgroundTransparency = 1
autoLabel.Font = Enum.Font.Gotham
autoLabel.TextSize = 12
autoLabel.TextXAlignment = Enum.TextXAlignment.Left
autoLabel.Text = "Auto-connect on start"
autoLabel.Parent = autoRow

local toggleTrack = Instance.new("Frame")
toggleTrack.Size = UDim2.fromOffset(34, 18)
toggleTrack.AnchorPoint = Vector2.new(1, 0.5)
toggleTrack.Position = UDim2.new(1, 0, 0.5, 0)
toggleTrack.BorderSizePixel = 0
toggleTrack.Parent = autoRow
addCorner(toggleTrack, 9)

local toggleThumb = Instance.new("Frame")
toggleThumb.Size = UDim2.fromOffset(14, 14)
toggleThumb.AnchorPoint = Vector2.new(0, 0.5)
toggleThumb.Position = UDim2.new(0, if autoConnect then 18 else 2, 0.5, 0)
toggleThumb.BorderSizePixel = 0
toggleThumb.Parent = toggleTrack
addCorner(toggleThumb, 7)

-- 5. Subtle Live Telemetry Footer
local footerFrame = Instance.new("Frame")
footerFrame.Name = "Footer"
footerFrame.Size = UDim2.new(1, 0, 0, 28)
footerFrame.BorderSizePixel = 0
footerFrame.LayoutOrder = 5
footerFrame.Parent = rootFrame
addCorner(footerFrame, 6)

local footerPadding = Instance.new("UIPadding")
footerPadding.PaddingLeft = UDim.new(0, 10)
footerPadding.PaddingRight = UDim.new(0, 10)
footerPadding.Parent = footerFrame

local footerLabel = Instance.new("TextLabel")
footerLabel.Size = UDim2.fromScale(1, 1)
footerLabel.BackgroundTransparency = 1
footerLabel.Font = Enum.Font.Gotham
footerLabel.TextSize = 11
footerLabel.TextXAlignment = Enum.TextXAlignment.Left
footerLabel.TextTruncate = Enum.TextTruncate.AtEnd
footerLabel.Text = "Run `rogrid dev` in your project terminal"
footerLabel.Parent = footerFrame

local portFocused = false
local connectHovered = false
local syncHovered = false

local function applyThemeAndState(animateToggle: boolean)
	local p = getPalette()

	rootFrame.BackgroundColor3 = p.bg
	brandTitle.TextColor3 = p.textPrimary
	versionLabel.TextColor3 = p.textMuted
	versionLabel.Text = if connectedVersion and connectedVersion ~= "" then `v{connectedVersion}` else "v0.6"

	addressCard.BackgroundColor3 = p.surface
	addressStroke.Color = if portFocused then p.borderFocus else p.border
	hostLabel.TextColor3 = p.textMuted
	addressDivider.BackgroundColor3 = p.divider
	portInput.TextColor3 = p.textPrimary

	autoLabel.TextColor3 = p.textSecondary
	toggleThumb.BackgroundColor3 = p.toggleThumb
	local targetTrackColor = if autoConnect then p.toggleOnTrack else p.toggleOffTrack
	local targetThumbPos = UDim2.new(0, if autoConnect then 18 else 2, 0.5, 0)
	if animateToggle then
		local info = TweenInfo.new(0.14, Enum.EasingStyle.Quad, Enum.EasingDirection.Out)
		TweenService:Create(toggleTrack, info, { BackgroundColor3 = targetTrackColor }):Play()
		TweenService:Create(toggleThumb, info, { Position = targetThumbPos }):Play()
	else
		toggleTrack.BackgroundColor3 = targetTrackColor
		toggleThumb.Position = targetThumbPos
	end

	syncButton.BackgroundColor3 = if syncHovered then p.surfaceHover else p.surface
	syncButton.TextColor3 = p.textPrimary
	syncStroke.Color = p.border

	footerFrame.BackgroundColor3 = p.surface

	if connectionState == "connected" then
		statusPill.BackgroundColor3 = p.statusOnBg
		statusDot.BackgroundColor3 = p.statusOnDot
		statusText.TextColor3 = p.statusOnText
		statusText.Text = "Connected"

		syncButton.Visible = true
		connectButton.Position = UDim2.fromOffset(80, 0)
		connectButton.Size = UDim2.new(1, -80, 1, 0)
		connectButton.Text = "Disconnect"
		connectButton.BackgroundColor3 = if connectHovered then p.dangerHover else p.danger

		local proj = connectedProject or "RoGrid"
		footerLabel.TextColor3 = p.textSecondary
		footerLabel.Text = if lastSyncSummary ~= "" then `{proj}  ·  {lastSyncSummary}` else `{proj}  ·  Port {currentPort}`
	elseif connectionState == "connecting" then
		statusPill.BackgroundColor3 = p.statusBusyBg
		statusDot.BackgroundColor3 = p.statusBusyDot
		statusText.TextColor3 = p.statusBusyText
		statusText.Text = "Connecting"

		syncButton.Visible = false
		connectButton.Position = UDim2.fromOffset(0, 0)
		connectButton.Size = UDim2.new(1, 0, 1, 0)
		connectButton.Text = "Connecting..."
		connectButton.BackgroundColor3 = p.accent

		footerLabel.TextColor3 = p.textMuted
		footerLabel.Text = `Checking 127.0.0.1:{currentPort}...`
	else
		statusPill.BackgroundColor3 = p.statusOffBg
		statusDot.BackgroundColor3 = p.statusOffDot
		statusText.TextColor3 = p.statusOffText
		statusText.Text = "Offline"

		syncButton.Visible = false
		connectButton.Position = UDim2.fromOffset(0, 0)
		connectButton.Size = UDim2.new(1, 0, 1, 0)
		connectButton.Text = "Connect"
		connectButton.BackgroundColor3 = if connectHovered then p.accentHover else p.accent

		if lastErrorText ~= "" then
			footerLabel.TextColor3 = p.statusBusyText
			footerLabel.Text = lastErrorText
		else
			footerLabel.TextColor3 = p.textMuted
			footerLabel.Text = "Run `rogrid dev` in your project terminal"
		end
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

	for _, conn in nameWatchers do
		conn:Disconnect()
	end
	table.clear(nameWatchers)
	nameWatcherCount = 0
end

local function pushWorldSnapshot()
	if connectionState ~= "connected" then
		return
	end
	local snapshot, nodeCount = buildWorldSnapshot()
	local ok = postJson(`{baseUrl(currentPort)}/v1/world`, snapshot)
	if ok then
		lastSyncSummary = `{nodeCount} instances · {#snapshot.tags} tags`
		applyThemeAndState(false)
	end
end

local function scheduleWorldSync()
	if connectionState ~= "connected" then
		return
	end
	worldSyncGeneration += 1
	local gen = worldSyncGeneration
	task.delay(WORLD_DEBOUNCE_SECONDS, function()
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
	nameWatchers[inst] = inst:GetPropertyChangedSignal("Name"):Connect(function()
		scheduleWorldSync()
	end)
end

local function unwatchInstanceName(inst: Instance)
	local conn = nameWatchers[inst]
	if conn ~= nil then
		conn:Disconnect()
		nameWatchers[inst] = nil
		nameWatcherCount -= 1
	end
end

local function attachWorldWatchers()
	clearWorldConnections()

	for _, serviceName in SYNCED_SERVICE_NAMES do
		local service = game:FindService(serviceName)
		if service then
			local isRepStorage = serviceName == "ReplicatedStorage"

			-- Watch Name changes on existing instances (up to cap) so Explorer renames sync live
			for _, desc in service:GetDescendants() do
				if nameWatcherCount >= MAX_NAME_WATCHERS then
					break
				end
				if isRepStorage and isSkippedReplicatedStorageDescendant(desc) then
					continue
				end
				watchInstanceName(desc)
			end

			table.insert(
				worldConnections,
				service.DescendantAdded:Connect(function(descendant: Instance)
					if isRepStorage and isSkippedReplicatedStorageDescendant(descendant) then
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
	connectionState = "disconnected"
	connectedProject = nil
	connectedVersion = nil
	worldSyncGeneration += 1
	clearWorldConnections()
	logStreamer.stop()
	plugin:SetSetting(SETTING_ACTIVE, false)
	lastSyncSummary = ""
	lastErrorText = reason or ""
	applyThemeAndState(false)
end

local function connect(silent: boolean)
	currentPort = parsePort(portInput.Text)
	portInput.Text = tostring(currentPort)
	plugin:SetSetting(SETTING_PORT, currentPort)

	connectionState = "connecting"
	lastErrorText = ""
	applyThemeAndState(false)

	local ok, projectName, version = pingServer(currentPort)
	if not ok then
		connectionState = "disconnected"
		connectedProject = nil
		connectedVersion = nil
		plugin:SetSetting(SETTING_ACTIVE, false)
		lastSyncSummary = ""
		lastErrorText = if silent
			then ""
			else `Could not reach rogrid dev on port {currentPort}`
		applyThemeAndState(false)
		return
	end

	connectionState = "connected"
	connectedProject = projectName
	connectedVersion = version
	lastErrorText = ""
	plugin:SetSetting(SETTING_ACTIVE, true)
	attachWorldWatchers()
	logStreamer.start()
	applyThemeAndState(false)
	task.spawn(pushWorldSnapshot)
end

-- Studio Theme Listener
pcall(function()
	local studio = (settings() :: any).Studio
	studio.ThemeChanged:Connect(function()
		applyThemeAndState(false)
	end)
end)

-- UI Event Handlers
toggleButton.Click:Connect(function()
	widget.Enabled = not widget.Enabled
end)

widget:GetPropertyChangedSignal("Enabled"):Connect(function()
	toggleButton:SetActive(widget.Enabled)
end)

portInput.Focused:Connect(function()
	portFocused = true
	applyThemeAndState(false)
end)

portInput.FocusLost:Connect(function()
	portFocused = false
	local parsed = parsePort(portInput.Text)
	currentPort = parsed
	portInput.Text = tostring(currentPort)
	plugin:SetSetting(SETTING_PORT, currentPort)
	if connectionState == "disconnected" then
		lastErrorText = ""
	end
	applyThemeAndState(false)
end)

connectButton.MouseEnter:Connect(function()
	connectHovered = true
	applyThemeAndState(false)
end)

connectButton.MouseLeave:Connect(function()
	connectHovered = false
	applyThemeAndState(false)
end)

connectButton.MouseButton1Click:Connect(function()
	if connectionState == "connected" then
		disconnect("")
	elseif connectionState == "disconnected" then
		connect(false)
	end
end)

syncButton.MouseEnter:Connect(function()
	syncHovered = true
	applyThemeAndState(false)
end)

syncButton.MouseLeave:Connect(function()
	syncHovered = false
	applyThemeAndState(false)
end)

syncButton.MouseButton1Click:Connect(function()
	if connectionState == "connected" then
		task.spawn(pushWorldSnapshot)
	end
end)

autoRow.MouseButton1Click:Connect(function()
	autoConnect = not autoConnect
	plugin:SetSetting(SETTING_AUTO_CONNECT, autoConnect)
	applyThemeAndState(true)
end)

plugin.Unloading:Connect(function()
	disconnect("")
end)

applyThemeAndState(false)
if autoConnect then
	task.defer(function()
		connect(true)
	end)
end
