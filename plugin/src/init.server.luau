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
local PLUGIN_VERSION = "0.6.0"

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

-- Theme tokens. The canvas is Studio's own MainBackground so the panel sits flush in the
-- dock with no seam; every surface/border is derived from it so it harmonises with any theme.
type Palette = {
	isLight: boolean,
	bg: Color3,
	field: Color3,
	fieldHover: Color3,
	border: Color3,
	borderStrong: Color3,
	ghostHover: Color3,
	ghostPress: Color3,
	scrollbar: Color3,
	text: Color3,
	textSecondary: Color3,
	textMuted: Color3,
	onAccent: Color3,
	accent: Color3,
	accentHover: Color3,
	accentPress: Color3,
	danger: Color3,
	dangerHover: Color3,
	dangerPress: Color3,
	dangerText: Color3,
	success: Color3,
	successText: Color3,
	warn: Color3,
	idle: Color3,
	toggleOff: Color3,
	thumb: Color3,
}

local function studioColor(guideName: string): Color3?
	local ok, color = pcall(function()
		local theme = (settings() :: any).Studio.Theme
		return theme:GetColor((Enum.StudioStyleGuideColor :: any)[guideName])
	end)
	if ok and typeof(color) == "Color3" then
		return color
	end
	return nil
end

local function buildPalette(): Palette
	local bg = studioColor("MainBackground") or Color3.fromRGB(25, 26, 31)
	local luminance = 0.299 * bg.R + 0.587 * bg.G + 0.114 * bg.B
	if luminance > 0.5 then
		local ink = Color3.new(0, 0, 0)
		return {
			isLight = true,
			bg = bg,
			field = bg:Lerp(ink, 0.045),
			fieldHover = bg:Lerp(ink, 0.07),
			border = bg:Lerp(ink, 0.14),
			borderStrong = bg:Lerp(ink, 0.24),
			ghostHover = bg:Lerp(ink, 0.04),
			ghostPress = bg:Lerp(ink, 0.08),
			scrollbar = bg:Lerp(ink, 0.25),
			text = Color3.fromRGB(24, 26, 32),
			textSecondary = Color3.fromRGB(78, 84, 98),
			textMuted = Color3.fromRGB(118, 124, 138),
			onAccent = Color3.fromRGB(255, 255, 255),
			accent = Color3.fromRGB(79, 82, 221),
			accentHover = Color3.fromRGB(92, 96, 232),
			accentPress = Color3.fromRGB(66, 68, 196),
			danger = Color3.fromRGB(205, 52, 52),
			dangerHover = Color3.fromRGB(220, 64, 64),
			dangerPress = Color3.fromRGB(184, 44, 44),
			dangerText = Color3.fromRGB(196, 40, 40),
			success = Color3.fromRGB(22, 163, 106),
			successText = Color3.fromRGB(14, 128, 82),
			warn = Color3.fromRGB(214, 140, 30),
			idle = Color3.fromRGB(150, 156, 170),
			toggleOff = bg:Lerp(ink, 0.2),
			thumb = Color3.fromRGB(255, 255, 255),
		}
	end
	local white = Color3.new(1, 1, 1)
	return {
		isLight = false,
		bg = bg,
		field = bg:Lerp(white, 0.075),
		fieldHover = bg:Lerp(white, 0.1),
		border = bg:Lerp(white, 0.13),
		borderStrong = bg:Lerp(white, 0.22),
		ghostHover = bg:Lerp(white, 0.05),
		ghostPress = bg:Lerp(white, 0.09),
		scrollbar = bg:Lerp(white, 0.2),
		text = Color3.fromRGB(232, 234, 240),
		textSecondary = Color3.fromRGB(172, 177, 190),
		textMuted = Color3.fromRGB(124, 129, 143),
		onAccent = Color3.fromRGB(255, 255, 255),
		accent = Color3.fromRGB(94, 99, 230),
		accentHover = Color3.fromRGB(108, 113, 240),
		accentPress = Color3.fromRGB(80, 84, 210),
		danger = Color3.fromRGB(200, 62, 62),
		dangerHover = Color3.fromRGB(216, 74, 74),
		dangerPress = Color3.fromRGB(180, 52, 52),
		dangerText = Color3.fromRGB(240, 112, 112),
		success = Color3.fromRGB(52, 199, 140),
		successText = Color3.fromRGB(98, 220, 170),
		warn = Color3.fromRGB(240, 176, 70),
		idle = Color3.fromRGB(118, 124, 138),
		toggleOff = bg:Lerp(white, 0.2),
		thumb = Color3.fromRGB(250, 250, 252),
	}
end

local palette = buildPalette()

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

-- Edit mode: toolbar, DockWidget UI, live world sync, and log streaming.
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
local lastErrorText = ""

-- Live telemetry shown in the status bar
local lastNodeCount: number? = nil
local lastTagCount: number? = nil
local syncInFlight = false

-- Which screen is showing: the main (home / connected) view or the settings sub-view.
local settingsOpen = false

local logStreamer = createLogStreamer(function()
	return currentPort
end, function()
	return connectionState == "connected"
end)

------------------------------------------------------------------------------------------
-- Typography: Builder Sans (Studio's UI face) + Roboto Mono, resolved via Font.fromEnum so
-- we only reference families that ship with Studio; falls back to Gotham / Code if missing.
------------------------------------------------------------------------------------------

local function resolveFontFamily(enumName: string, fallback: Enum.Font): string
	local ok, family = pcall(function()
		return Font.fromEnum((Enum.Font :: any)[enumName]).Family
	end)
	if ok and type(family) == "string" and family ~= "" then
		return family
	end
	return Font.fromEnum(fallback).Family
end

local SANS_FAMILY = resolveFontFamily("BuilderSans", Enum.Font.Gotham)
local MONO_FAMILY = resolveFontFamily("RobotoMono", Enum.Font.Code)

local FONT_REGULAR = Font.new(SANS_FAMILY, Enum.FontWeight.Regular)
local FONT_MEDIUM = Font.new(SANS_FAMILY, Enum.FontWeight.Medium)
local FONT_BOLD = Font.new(SANS_FAMILY, Enum.FontWeight.Bold)
local FONT_MONO = Font.new(MONO_FAMILY, Enum.FontWeight.Regular)

-- Type scale & spacing (px)
local TEXT_TITLE = 22
local TEXT_BODY = 14
local TEXT_CAPTION = 13

local OUTER_PAD = 20
local MAX_CONTENT_WIDTH = 420
local HEADER_HEIGHT = 30
local FIELD_HEIGHT = 38
local BUTTON_HEIGHT = 34
local RADIUS = 6

------------------------------------------------------------------------------------------
-- Toolbar & DockWidget
------------------------------------------------------------------------------------------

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
	312,
	240,
	236,
	180
)
local widget = plugin:CreateDockWidgetPluginGui("RoGridCompanionWidget", widgetInfo)
widget.Title = "RoGrid"
widget.ZIndexBehavior = Enum.ZIndexBehavior.Sibling

------------------------------------------------------------------------------------------
-- UI primitives
------------------------------------------------------------------------------------------

local TWEEN_FAST = TweenInfo.new(0.12, Enum.EasingStyle.Quad, Enum.EasingDirection.Out)
local TWEEN_SMOOTH = TweenInfo.new(0.2, Enum.EasingStyle.Quint, Enum.EasingDirection.Out)

local function create(className: string, props: { [string]: any }): any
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

local function addCorner(parent: Instance, radius: number): UICorner
	return create("UICorner", { CornerRadius = UDim.new(0, radius), Parent = parent })
end

local function addStroke(parent: Instance): UIStroke
	return create("UIStroke", {
		Thickness = 1,
		ApplyStrokeMode = Enum.ApplyStrokeMode.Border,
		Parent = parent,
	})
end

local function addPadding(parent: Instance, top: number, right: number, bottom: number, left: number): UIPadding
	return create("UIPadding", {
		PaddingTop = UDim.new(0, top),
		PaddingRight = UDim.new(0, right),
		PaddingBottom = UDim.new(0, bottom),
		PaddingLeft = UDim.new(0, left),
		Parent = parent,
	})
end

local function addList(parent: Instance, direction: Enum.FillDirection, gap: number): UIListLayout
	return create("UIListLayout", {
		FillDirection = direction,
		Padding = UDim.new(0, gap),
		SortOrder = Enum.SortOrder.LayoutOrder,
		VerticalAlignment = if direction == Enum.FillDirection.Horizontal
			then Enum.VerticalAlignment.Center
			else Enum.VerticalAlignment.Top,
		Parent = parent,
	})
end

local function makeLabel(props: { [string]: any }): TextLabel
	local label = create("TextLabel", {
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		FontFace = FONT_REGULAR,
		TextSize = TEXT_BODY,
		TextXAlignment = Enum.TextXAlignment.Left,
		TextYAlignment = Enum.TextYAlignment.Center,
	})
	for key, value in props do
		if key ~= "Parent" then
			(label :: any)[key] = value
		end
	end
	if props.Parent then
		label.Parent = props.Parent
	end
	return label
end

local function makeColumn(name: string, parent: Instance, layoutOrder: number, gap: number): Frame
	local frame = create("Frame", {
		Name = name,
		AutomaticSize = Enum.AutomaticSize.Y,
		Size = UDim2.fromScale(1, 0),
		BackgroundTransparency = 1,
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addList(frame, Enum.FillDirection.Vertical, gap)
	return frame
end

-- A horizontal row whose children hug the right edge (calm secondary + primary pair).
local function makeActionRow(name: string, parent: Instance, layoutOrder: number): Frame
	local row = create("Frame", {
		Name = name,
		Size = UDim2.new(1, 0, 0, BUTTON_HEIGHT),
		BackgroundTransparency = 1,
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	local list = addList(row, Enum.FillDirection.Horizontal, 8)
	list.HorizontalAlignment = Enum.HorizontalAlignment.Right
	return row
end

-- Smoothly animate (or snap) a set of properties.
local function setProps(inst: Instance, props: { [string]: any }, animate: boolean, info: TweenInfo?)
	if animate then
		TweenService:Create(inst, info or TWEEN_SMOOTH, props):Play()
	else
		for key, value in props do
			(inst :: any)[key] = value
		end
	end
end

-- Buttons ---------------------------------------------------------------------------------

type ButtonKind = "primary" | "secondary" | "danger" | "busy"
type Button = {
	root: TextButton,
	stroke: UIStroke,
	scale: UIScale,
	kind: ButtonKind,
	hovered: boolean,
	pressed: boolean,
}

local function makeButton(parent: Instance, name: string, text: string, width: number, layoutOrder: number): Button
	local root = create("TextButton", {
		Name = name,
		Size = UDim2.fromOffset(width, BUTTON_HEIGHT),
		AutoButtonColor = false,
		BorderSizePixel = 0,
		FontFace = FONT_MEDIUM,
		TextSize = TEXT_BODY,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Text = text,
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(root, RADIUS)
	return {
		root = root,
		stroke = addStroke(root),
		scale = create("UIScale", { Parent = root }),
		kind = "secondary",
		hovered = false,
		pressed = false,
	}
end

local function styleButton(b: Button, animate: boolean)
	local p = palette
	local bg, bgTransparency = p.bg, 0
	local textColor, textTransparency = p.onAccent, 0
	local strokeColor, strokeTransparency = p.border, 1

	if b.kind == "primary" then
		bg = if b.pressed then p.accentPress elseif b.hovered then p.accentHover else p.accent
	elseif b.kind == "busy" then
		bg, bgTransparency, textTransparency = p.accent, 0.35, 0.15
	elseif b.kind == "danger" then
		bg = if b.pressed then p.dangerPress elseif b.hovered then p.dangerHover else p.danger
	else -- secondary: quiet outline, fills in softly on hover
		bg = if b.pressed then p.ghostPress elseif b.hovered then p.ghostHover else p.bg
		textColor = if b.hovered then p.text else p.textSecondary
		strokeColor = if b.hovered then p.borderStrong else p.border
		strokeTransparency = 0
	end

	setProps(b.root, {
		BackgroundColor3 = bg,
		BackgroundTransparency = bgTransparency,
		TextColor3 = textColor,
		TextTransparency = textTransparency,
	}, animate, TWEEN_FAST)
	setProps(b.stroke, { Color = strokeColor, Transparency = strokeTransparency }, animate, TWEEN_FAST)
	setProps(b.scale, { Scale = if b.pressed then 0.98 else 1 }, animate, TWEEN_FAST)
end

local function bindButton(b: Button, onClick: () -> ())
	b.root.MouseEnter:Connect(function()
		b.hovered = true
		styleButton(b, true)
	end)
	b.root.MouseLeave:Connect(function()
		b.hovered = false
		b.pressed = false
		styleButton(b, true)
	end)
	b.root.MouseButton1Down:Connect(function()
		b.pressed = true
		styleButton(b, true)
	end)
	b.root.MouseButton1Up:Connect(function()
		b.pressed = false
		styleButton(b, true)
	end)
	b.root.MouseButton1Click:Connect(onClick)
end

------------------------------------------------------------------------------------------
-- Layout: flush Studio background, 20px gutters, content block vertically centred.
------------------------------------------------------------------------------------------

local rootFrame: ScrollingFrame = create("ScrollingFrame", {
	Name = "Root",
	Size = UDim2.fromScale(1, 1),
	BorderSizePixel = 0,
	CanvasSize = UDim2.new(),
	ScrollingDirection = Enum.ScrollingDirection.Y,
	ScrollBarThickness = 4,
	VerticalScrollBarInset = Enum.ScrollBarInset.ScrollBar,
	ElasticBehavior = Enum.ElasticBehavior.Never,
	Parent = widget,
})

local content = create("Frame", {
	Name = "Content",
	AnchorPoint = Vector2.new(0.5, 0),
	Position = UDim2.new(0.5, 0, 0, OUTER_PAD),
	AutomaticSize = Enum.AutomaticSize.Y,
	Size = UDim2.new(1, -OUTER_PAD * 2, 0, 0),
	BackgroundTransparency = 1,
	Parent = rootFrame,
})
create("UISizeConstraint", { MaxSize = Vector2.new(MAX_CONTENT_WIDTH, math.huge), Parent = content })
addList(content, Enum.FillDirection.Vertical, 12)

-- Row 1 · Brand header: wordmark, version, optional project, status dot ------------------

local headerRow = create("Frame", {
	Name = "Header",
	Size = UDim2.new(1, 0, 0, HEADER_HEIGHT),
	BackgroundTransparency = 1,
	LayoutOrder = 1,
	Parent = content,
})
addList(headerRow, Enum.FillDirection.Horizontal, 8)

local brandTitle = makeLabel({
	Name = "Title",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, HEADER_HEIGHT),
	FontFace = FONT_BOLD,
	TextSize = TEXT_TITLE,
	Text = "RoGrid",
	LayoutOrder = 1,
	Parent = headerRow,
})

-- Secondary header text sits ~2px low so it reads on the wordmark's baseline.
local function makeHeaderCaption(name: string, layoutOrder: number): TextLabel
	local label = makeLabel({
		Name = name,
		AutomaticSize = Enum.AutomaticSize.X,
		Size = UDim2.fromOffset(0, HEADER_HEIGHT),
		TextSize = TEXT_CAPTION,
		TextTruncate = Enum.TextTruncate.AtEnd,
		LayoutOrder = layoutOrder,
		Parent = headerRow,
	})
	addPadding(label, 4, 0, 0, 0)
	return label
end

local versionLabel = makeHeaderCaption("Version", 2)
versionLabel.Text = PLUGIN_VERSION

local projectLabel = makeHeaderCaption("Project", 3)
projectLabel.Visible = false
local projectConstraint: UISizeConstraint = create("UISizeConstraint", { Parent = projectLabel })

local statusDotHolder = create("Frame", {
	Name = "Status",
	Size = UDim2.fromOffset(8, HEADER_HEIGHT),
	BackgroundTransparency = 1,
	LayoutOrder = 4,
	Parent = headerRow,
})
local statusDot = create("Frame", {
	Name = "Dot",
	AnchorPoint = Vector2.new(0.5, 0.5),
	Position = UDim2.new(0.5, 0, 0.5, 2),
	Size = UDim2.fromOffset(7, 7),
	BorderSizePixel = 0,
	Parent = statusDotHolder,
})
addCorner(statusDot, 99)

-- Row 2 · Home view: address field, action pair, error caption -------------------------

local homeView = makeColumn("Home", content, 2, 10)

local addressField: TextButton = create("TextButton", {
	Name = "AddressBar",
	Size = UDim2.new(1, 0, 0, FIELD_HEIGHT),
	AutoButtonColor = false,
	BorderSizePixel = 0,
	Text = "",
	LayoutOrder = 1,
	Parent = homeView,
})
addCorner(addressField, RADIUS)
local addressStroke = addStroke(addressField)
addPadding(addressField, 0, 14, 0, 14)

local hostLabel = makeLabel({
	Name = "Host",
	Size = UDim2.new(1, -80, 1, 0),
	FontFace = FONT_MONO,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Text = "localhost",
	Parent = addressField,
})

local portInput: TextBox = create("TextBox", {
	Name = "PortInput",
	Size = UDim2.new(0, 72, 1, 0),
	AnchorPoint = Vector2.new(1, 0),
	Position = UDim2.fromScale(1, 0),
	BackgroundTransparency = 1,
	BorderSizePixel = 0,
	FontFace = FONT_MONO,
	TextSize = TEXT_BODY,
	TextXAlignment = Enum.TextXAlignment.Right,
	ClearTextOnFocus = false,
	PlaceholderText = tostring(DEFAULT_PORT),
	Text = tostring(currentPort),
	Parent = addressField,
})

local homeActions = makeActionRow("Actions", homeView, 2)
local settingsButton = makeButton(homeActions, "SettingsButton", "Settings", 92, 1)
local connectButton = makeButton(homeActions, "ConnectButton", "Connect", 104, 2)
connectButton.kind = "primary"

local errorLabel = makeLabel({
	Name = "Error",
	AutomaticSize = Enum.AutomaticSize.Y,
	Size = UDim2.fromScale(1, 0),
	TextSize = TEXT_CAPTION,
	TextWrapped = true,
	TextXAlignment = Enum.TextXAlignment.Right,
	Visible = false,
	LayoutOrder = 3,
	Parent = homeView,
})

-- Row 2 · Connected view: one recessed status bar + action pair -------------------------

local liveView = makeColumn("Live", content, 3, 10)
liveView.Visible = false

local statusBar = create("Frame", {
	Name = "StatusBar",
	Size = UDim2.new(1, 0, 0, FIELD_HEIGHT),
	BorderSizePixel = 0,
	LayoutOrder = 1,
	Parent = liveView,
})
addCorner(statusBar, RADIUS)
addPadding(statusBar, 0, 14, 0, 14)

local statsLabel = makeLabel({
	Name = "Stats",
	Size = UDim2.new(1, -64, 1, 0),
	TextTruncate = Enum.TextTruncate.AtEnd,
	Parent = statusBar,
})

local liveBadge = create("Frame", {
	Name = "Live",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromScale(0, 1),
	AnchorPoint = Vector2.new(1, 0),
	Position = UDim2.fromScale(1, 0),
	BackgroundTransparency = 1,
	Parent = statusBar,
})
addList(liveBadge, Enum.FillDirection.Horizontal, 6)
local liveDot = create("Frame", {
	Name = "Dot",
	Size = UDim2.fromOffset(6, 6),
	BorderSizePixel = 0,
	LayoutOrder = 1,
	Parent = liveBadge,
})
addCorner(liveDot, 99)
local liveText = makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromScale(0, 1),
	FontFace = FONT_MEDIUM,
	TextSize = TEXT_CAPTION,
	Text = "Live",
	LayoutOrder = 2,
	Parent = liveBadge,
})

local liveActions = makeActionRow("Actions", liveView, 2)
local syncButton = makeButton(liveActions, "SyncButton", "Sync", 84, 1)
local disconnectButton = makeButton(liveActions, "DisconnectButton", "Disconnect", 110, 2)
disconnectButton.kind = "danger"

-- Settings sub-view: back link, auto-connect switch, quick hint --------------------------

local settingsView = makeColumn("Settings", content, 4, 12)
settingsView.Visible = false

local backButton: TextButton = create("TextButton", {
	Name = "Back",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, HEADER_HEIGHT),
	BackgroundTransparency = 1,
	BorderSizePixel = 0,
	AutoButtonColor = false,
	FontFace = FONT_MEDIUM,
	TextSize = TEXT_BODY,
	TextXAlignment = Enum.TextXAlignment.Left,
	Text = "←  Back",
	LayoutOrder = 1,
	Parent = settingsView,
})

local autoRow: TextButton = create("TextButton", {
	Name = "AutoConnectRow",
	Size = UDim2.new(1, 0, 0, 44),
	AutoButtonColor = false,
	BorderSizePixel = 0,
	Text = "",
	LayoutOrder = 2,
	Parent = settingsView,
})
addCorner(autoRow, RADIUS)
addPadding(autoRow, 0, 14, 0, 14)

local autoLabel = makeLabel({
	Size = UDim2.new(1, -48, 1, 0),
	TextTruncate = Enum.TextTruncate.AtEnd,
	Text = "Auto-connect on Studio start",
	Parent = autoRow,
})

local toggleTrack = create("Frame", {
	Name = "Toggle",
	Size = UDim2.fromOffset(36, 20),
	AnchorPoint = Vector2.new(1, 0.5),
	Position = UDim2.fromScale(1, 0.5),
	BorderSizePixel = 0,
	Parent = autoRow,
})
addCorner(toggleTrack, 10)

local THUMB_OFF = UDim2.new(0, 2, 0.5, 0)
local THUMB_ON = UDim2.new(0, 18, 0.5, 0)
local toggleThumb = create("Frame", {
	Name = "Thumb",
	Size = UDim2.fromOffset(16, 16),
	AnchorPoint = Vector2.new(0, 0.5),
	Position = if autoConnect then THUMB_ON else THUMB_OFF,
	BorderSizePixel = 0,
	Parent = toggleTrack,
})
addCorner(toggleThumb, 8)

local settingsHint = makeLabel({
	Name = "Hint",
	AutomaticSize = Enum.AutomaticSize.Y,
	Size = UDim2.fromScale(1, 0),
	TextSize = TEXT_CAPTION,
	TextWrapped = true,
	RichText = true,
	Text = `Run <font face="RobotoMono">rogrid dev</font> in your project folder, then press Connect.`,
	LayoutOrder = 3,
	Parent = settingsView,
})

------------------------------------------------------------------------------------------
-- State -> visuals
------------------------------------------------------------------------------------------

local portFocused = false
local addressHovered = false
local autoHovered = false
local backHovered = false
local themeApplied = false
local dotPulse: Tween? = nil
local dotPulseColor: Color3? = nil

local function formatCount(n: number?): string
	if n == nil then
		return "—"
	end
	local s = tostring(math.floor(n))
	local formatted = s:reverse():gsub("(%d%d%d)", "%1,"):reverse()
	if formatted:sub(1, 1) == "," then
		formatted = formatted:sub(2)
	end
	return formatted
end

local function plural(n: number, word: string): string
	return `{formatCount(n)} {word}{if n == 1 then "" else "s"}`
end

-- Keep the content block centred vertically; fall back to top-aligned + scroll when cramped.
local function layoutCanvas()
	local viewHeight = rootFrame.AbsoluteSize.Y
	local contentHeight = content.AbsoluteSize.Y
	local canvasHeight = math.max(viewHeight, contentHeight + OUTER_PAD * 2)
	rootFrame.CanvasSize = UDim2.fromOffset(0, canvasHeight)
	content.Position = UDim2.new(0.5, 0, 0, math.floor((canvasHeight - contentHeight) / 2))
end

-- Let the project name take whatever header width is left, truncating with an ellipsis.
local function layoutHeader()
	local used = brandTitle.AbsoluteSize.X + versionLabel.AbsoluteSize.X + statusDotHolder.AbsoluteSize.X + 8 * 3
	projectConstraint.MaxSize = Vector2.new(math.max(0, headerRow.AbsoluteSize.X - used), HEADER_HEIGHT)
end

local function setStatusDot(color: Color3, pulse: boolean, animate: boolean)
	setProps(statusDot, { BackgroundColor3 = color }, animate)
	if pulse then
		if dotPulse and dotPulseColor == color then
			return
		end
		if dotPulse then
			dotPulse:Cancel()
		end
		statusDot.BackgroundTransparency = 0
		dotPulseColor = color
		local tween = TweenService:Create(
			statusDot,
			TweenInfo.new(0.7, Enum.EasingStyle.Sine, Enum.EasingDirection.InOut, -1, true),
			{ BackgroundTransparency = 0.65 }
		)
		dotPulse = tween
		tween:Play()
	else
		if dotPulse then
			dotPulse:Cancel()
			dotPulse = nil
			dotPulseColor = nil
		end
		statusDot.BackgroundTransparency = 0
	end
end

local function applyAddressStyle(animate: boolean)
	local p = palette
	local editable = connectionState == "disconnected"
	local hover = addressHovered and editable and not portFocused
	setProps(addressField, { BackgroundColor3 = if hover then p.fieldHover else p.field }, animate, TWEEN_FAST)
	setProps(addressStroke, {
		Color = p.accent,
		Transparency = if portFocused then 0.15 else 1,
	}, animate, TWEEN_FAST)
end

local function applyToggleStyle(animate: boolean)
	local p = palette
	local track = if autoConnect then p.accent elseif autoHovered then p.borderStrong else p.toggleOff
	setProps(autoRow, { BackgroundColor3 = if autoHovered then p.fieldHover else p.field }, animate, TWEEN_FAST)
	setProps(toggleTrack, { BackgroundColor3 = track }, animate, TWEEN_SMOOTH)
	setProps(toggleThumb, { Position = if autoConnect then THUMB_ON else THUMB_OFF }, animate, TWEEN_SMOOTH)
end

local function applyBackStyle(animate: boolean)
	setProps(backButton, {
		TextColor3 = if backHovered then palette.text else palette.textSecondary,
	}, animate, TWEEN_FAST)
end

local function applyThemeAndState(animate: boolean)
	local p = palette
	local anim = animate and themeApplied
	themeApplied = true
	local connected = connectionState == "connected"

	-- Chrome
	rootFrame.BackgroundColor3 = p.bg
	rootFrame.ScrollBarImageColor3 = p.scrollbar
	brandTitle.TextColor3 = p.text
	versionLabel.TextColor3 = p.textMuted
	versionLabel.Text = if connectedVersion and connectedVersion ~= "" then connectedVersion else PLUGIN_VERSION
	projectLabel.TextColor3 = p.textMuted

	-- Which screen
	headerRow.Visible = not settingsOpen
	homeView.Visible = not settingsOpen and not connected
	liveView.Visible = not settingsOpen and connected
	settingsView.Visible = settingsOpen

	-- Status dot (+ project name while connected)
	if connected then
		setStatusDot(p.success, false, anim)
		projectLabel.Text = `· {connectedProject or "RoGrid"}`
		projectLabel.Visible = true
	else
		projectLabel.Visible = false
		if connectionState == "connecting" then
			setStatusDot(p.warn, true, anim)
		elseif lastErrorText ~= "" then
			setStatusDot(p.danger, false, anim)
		else
			setStatusDot(p.idle, false, anim)
		end
	end

	-- Home: address field + actions + error caption
	local editable = connectionState == "disconnected"
	hostLabel.TextColor3 = p.textSecondary
	portInput.TextEditable = editable
	portInput.PlaceholderColor3 = p.textMuted
	portInput.TextColor3 = if editable then p.text else p.textSecondary
	applyAddressStyle(anim)

	connectButton.kind = if connectionState == "connecting" then "busy" else "primary"
	connectButton.root.Text = if connectionState == "connecting" then "Connecting…" else "Connect"
	errorLabel.Text = lastErrorText
	errorLabel.TextColor3 = p.dangerText
	errorLabel.Visible = lastErrorText ~= "" and not connected

	-- Connected: status bar
	statusBar.BackgroundColor3 = p.field
	statsLabel.TextColor3 = p.text
	if lastNodeCount ~= nil and lastTagCount ~= nil then
		statsLabel.Text = `{plural(lastNodeCount, "instance")} · {plural(lastTagCount, "tag")}`
	else
		statsLabel.Text = "Syncing…"
	end
	liveDot.BackgroundColor3 = p.success
	liveText.TextColor3 = p.successText
	syncButton.root.Text = if syncInFlight then "Syncing…" else "Sync"

	for _, b in { settingsButton, connectButton, syncButton, disconnectButton } do
		styleButton(b, anim)
	end

	-- Settings
	toggleThumb.BackgroundColor3 = p.thumb
	autoLabel.TextColor3 = p.text
	settingsHint.TextColor3 = p.textMuted
	applyToggleStyle(anim)
	applyBackStyle(anim)

	layoutHeader()
end

------------------------------------------------------------------------------------------
-- World sync
------------------------------------------------------------------------------------------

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
	syncInFlight = true
	applyThemeAndState(true)
	local snapshot, nodeCount = buildWorldSnapshot()
	local ok = postJson(`{baseUrl(currentPort)}/v1/world`, snapshot)
	syncInFlight = false
	if ok and connectionState == "connected" then
		lastNodeCount = nodeCount
		lastTagCount = #snapshot.tags
	end
	applyThemeAndState(true)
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

local function resetTelemetry()
	lastNodeCount = nil
	lastTagCount = nil
	syncInFlight = false
end

local function disconnect(reason: string?)
	connectionState = "disconnected"
	connectedProject = nil
	connectedVersion = nil
	worldSyncGeneration += 1
	clearWorldConnections()
	logStreamer.stop()
	plugin:SetSetting(SETTING_ACTIVE, false)
	resetTelemetry()
	lastErrorText = reason or ""
	applyThemeAndState(true)
end

local function connect(silent: boolean)
	currentPort = parsePort(portInput.Text)
	portInput.Text = tostring(currentPort)
	plugin:SetSetting(SETTING_PORT, currentPort)

	connectionState = "connecting"
	lastErrorText = ""
	applyThemeAndState(true)

	local ok, projectName, version = pingServer(currentPort)
	if not ok then
		connectionState = "disconnected"
		connectedProject = nil
		connectedVersion = nil
		plugin:SetSetting(SETTING_ACTIVE, false)
		resetTelemetry()
		lastErrorText = if silent then "" else `Couldn't reach rogrid dev on port {currentPort}.`
		applyThemeAndState(true)
		return
	end

	connectionState = "connected"
	connectedProject = projectName
	connectedVersion = version
	lastErrorText = ""
	plugin:SetSetting(SETTING_ACTIVE, true)
	attachWorldWatchers()
	logStreamer.start()
	applyThemeAndState(true)
	task.spawn(pushWorldSnapshot)
end

local function setSettingsOpen(open: boolean)
	settingsOpen = open
	if open then
		portInput:ReleaseFocus()
	end
	applyThemeAndState(true)
end

------------------------------------------------------------------------------------------
-- Events
------------------------------------------------------------------------------------------

-- Studio theme listener: re-derive every token from the new MainBackground.
pcall(function()
	local studio = (settings() :: any).Studio
	studio.ThemeChanged:Connect(function()
		palette = buildPalette()
		applyThemeAndState(false)
	end)
end)

rootFrame:GetPropertyChangedSignal("AbsoluteSize"):Connect(layoutCanvas)
content:GetPropertyChangedSignal("AbsoluteSize"):Connect(layoutCanvas)
headerRow:GetPropertyChangedSignal("AbsoluteSize"):Connect(layoutHeader)
versionLabel:GetPropertyChangedSignal("AbsoluteSize"):Connect(layoutHeader)

toggleButton.Click:Connect(function()
	widget.Enabled = not widget.Enabled
end)

widget:GetPropertyChangedSignal("Enabled"):Connect(function()
	toggleButton:SetActive(widget.Enabled)
end)

addressField.MouseEnter:Connect(function()
	addressHovered = true
	applyAddressStyle(true)
end)

addressField.MouseLeave:Connect(function()
	addressHovered = false
	applyAddressStyle(true)
end)

addressField.MouseButton1Click:Connect(function()
	if connectionState == "disconnected" then
		portInput:CaptureFocus()
	end
end)

portInput.Focused:Connect(function()
	portFocused = connectionState == "disconnected"
	applyAddressStyle(true)
end)

portInput.FocusLost:Connect(function(enterPressed: boolean)
	portFocused = false
	local parsed = parsePort(portInput.Text)
	currentPort = parsed
	portInput.Text = tostring(currentPort)
	plugin:SetSetting(SETTING_PORT, currentPort)
	if connectionState == "disconnected" then
		lastErrorText = ""
	end
	applyThemeAndState(true)
	if enterPressed and connectionState == "disconnected" then
		task.spawn(connect, false)
	end
end)

bindButton(connectButton, function()
	if connectionState == "disconnected" then
		connect(false)
	end
end)

bindButton(settingsButton, function()
	setSettingsOpen(true)
end)

bindButton(disconnectButton, function()
	if connectionState == "connected" then
		disconnect("")
	end
end)

bindButton(syncButton, function()
	if connectionState == "connected" and not syncInFlight then
		task.spawn(pushWorldSnapshot)
	end
end)

backButton.MouseEnter:Connect(function()
	backHovered = true
	applyBackStyle(true)
end)

backButton.MouseLeave:Connect(function()
	backHovered = false
	applyBackStyle(true)
end)

backButton.MouseButton1Click:Connect(function()
	setSettingsOpen(false)
end)

autoRow.MouseEnter:Connect(function()
	autoHovered = true
	applyToggleStyle(true)
end)

autoRow.MouseLeave:Connect(function()
	autoHovered = false
	applyToggleStyle(true)
end)

autoRow.MouseButton1Click:Connect(function()
	autoConnect = not autoConnect
	plugin:SetSetting(SETTING_AUTO_CONNECT, autoConnect)
	applyToggleStyle(true)
end)

plugin.Unloading:Connect(function()
	setStatusDot(palette.idle, false, false)
	disconnect("")
end)

applyThemeAndState(false)
layoutCanvas()
if autoConnect then
	task.defer(function()
		connect(true)
	end)
end
