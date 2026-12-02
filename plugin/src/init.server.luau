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
local HOST = "127.0.0.1"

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
	scrollbar: Color3,
	surface: Color3,
	surfaceRaised: Color3,
	surfaceHover: Color3,
	surfacePress: Color3,
	border: Color3,
	borderStrong: Color3,
	divider: Color3,
	textPrimary: Color3,
	textSecondary: Color3,
	textMuted: Color3,
	textOnAccent: Color3,
	accent: Color3,
	accentHover: Color3,
	accentPress: Color3,
	accentSoft: Color3,
	accentText: Color3,
	danger: Color3,
	dangerSoft: Color3,
	dangerText: Color3,
	warn: Color3,
	warnSoft: Color3,
	warnText: Color3,
	success: Color3,
	successSoft: Color3,
	successText: Color3,
	idleDot: Color3,
	idleSoft: Color3,
	idleText: Color3,
	toggleOff: Color3,
	toggleOn: Color3,
	thumb: Color3,
	logoTop: Color3,
	logoBottom: Color3,
}

-- Dark: matches Studio's dock panel chrome (#1E1F23 canvas, #26282E surfaces).
local DARK_PALETTE: Palette = {
	bg = Color3.fromRGB(30, 31, 35),
	scrollbar = Color3.fromRGB(72, 76, 88),
	surface = Color3.fromRGB(38, 40, 46),
	surfaceRaised = Color3.fromRGB(45, 47, 54),
	surfaceHover = Color3.fromRGB(46, 49, 57),
	surfacePress = Color3.fromRGB(53, 56, 65),
	border = Color3.fromRGB(54, 57, 66),
	borderStrong = Color3.fromRGB(74, 78, 91),
	divider = Color3.fromRGB(47, 50, 58),
	textPrimary = Color3.fromRGB(236, 238, 243),
	textSecondary = Color3.fromRGB(170, 175, 189),
	textMuted = Color3.fromRGB(121, 127, 142),
	textOnAccent = Color3.fromRGB(255, 255, 255),
	accent = Color3.fromRGB(99, 102, 241),
	accentHover = Color3.fromRGB(116, 120, 248),
	accentPress = Color3.fromRGB(82, 84, 220),
	accentSoft = Color3.fromRGB(42, 44, 76),
	accentText = Color3.fromRGB(165, 168, 255),
	danger = Color3.fromRGB(239, 68, 68),
	dangerSoft = Color3.fromRGB(58, 33, 37),
	dangerText = Color3.fromRGB(248, 113, 113),
	warn = Color3.fromRGB(245, 176, 65),
	warnSoft = Color3.fromRGB(54, 45, 28),
	warnText = Color3.fromRGB(250, 204, 121),
	success = Color3.fromRGB(52, 211, 153),
	successSoft = Color3.fromRGB(22, 48, 41),
	successText = Color3.fromRGB(110, 231, 183),
	idleDot = Color3.fromRGB(128, 134, 150),
	idleSoft = Color3.fromRGB(42, 44, 51),
	idleText = Color3.fromRGB(170, 175, 189),
	toggleOff = Color3.fromRGB(60, 64, 75),
	toggleOn = Color3.fromRGB(99, 102, 241),
	thumb = Color3.fromRGB(250, 250, 252),
	logoTop = Color3.fromRGB(139, 146, 252),
	logoBottom = Color3.fromRGB(79, 70, 229),
}

local LIGHT_PALETTE: Palette = {
	bg = Color3.fromRGB(247, 248, 250),
	scrollbar = Color3.fromRGB(200, 204, 214),
	surface = Color3.fromRGB(255, 255, 255),
	surfaceRaised = Color3.fromRGB(241, 243, 246),
	surfaceHover = Color3.fromRGB(243, 244, 247),
	surfacePress = Color3.fromRGB(233, 235, 240),
	border = Color3.fromRGB(222, 225, 232),
	borderStrong = Color3.fromRGB(198, 202, 212),
	divider = Color3.fromRGB(233, 235, 240),
	textPrimary = Color3.fromRGB(20, 22, 28),
	textSecondary = Color3.fromRGB(82, 88, 102),
	textMuted = Color3.fromRGB(128, 134, 148),
	textOnAccent = Color3.fromRGB(255, 255, 255),
	accent = Color3.fromRGB(79, 70, 229),
	accentHover = Color3.fromRGB(91, 84, 240),
	accentPress = Color3.fromRGB(62, 54, 190),
	accentSoft = Color3.fromRGB(236, 237, 254),
	accentText = Color3.fromRGB(67, 56, 202),
	danger = Color3.fromRGB(220, 38, 38),
	dangerSoft = Color3.fromRGB(254, 238, 238),
	dangerText = Color3.fromRGB(196, 30, 30),
	warn = Color3.fromRGB(217, 138, 24),
	warnSoft = Color3.fromRGB(254, 245, 224),
	warnText = Color3.fromRGB(160, 96, 12),
	success = Color3.fromRGB(16, 163, 108),
	successSoft = Color3.fromRGB(224, 247, 237),
	successText = Color3.fromRGB(14, 124, 82),
	idleDot = Color3.fromRGB(148, 154, 168),
	idleSoft = Color3.fromRGB(238, 240, 244),
	idleText = Color3.fromRGB(88, 95, 110),
	toggleOff = Color3.fromRGB(203, 208, 218),
	toggleOn = Color3.fromRGB(79, 70, 229),
	thumb = Color3.fromRGB(255, 255, 255),
	logoTop = Color3.fromRGB(129, 140, 248),
	logoBottom = Color3.fromRGB(79, 70, 229),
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
local lastSyncSummary = ""
local lastErrorText = ""

-- Live telemetry shown in the status card
local lastNodeCount: number? = nil
local lastTagCount: number? = nil
local lastSyncAt: number? = nil
local syncInFlight = false
local pluginAlive = true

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
local FONT_MONO_MEDIUM = Font.new(MONO_FAMILY, Enum.FontWeight.Medium)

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
	284,
	236,
	200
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

local function addStroke(parent: Instance, thickness: number?): UIStroke
	return create("UIStroke", {
		Thickness = thickness or 1,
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
		TextSize = 12,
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

-- A 6px status dot with a soft, expanding glow halo behind it.
type GlowDot = { holder: Frame, dot: Frame, halo: Frame, tween: Tween?, key: string }

local function makeGlowDot(parent: Instance, holderSize: number, layoutOrder: number): GlowDot
	local holder = create("Frame", {
		Name = "Indicator",
		Size = UDim2.fromOffset(holderSize, holderSize),
		BackgroundTransparency = 1,
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	local halo = create("Frame", {
		Name = "Glow",
		AnchorPoint = Vector2.new(0.5, 0.5),
		Position = UDim2.fromScale(0.5, 0.5),
		Size = UDim2.fromOffset(6, 6),
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		Parent = holder,
	})
	addCorner(halo, 99)
	local dot = create("Frame", {
		Name = "Dot",
		AnchorPoint = Vector2.new(0.5, 0.5),
		Position = UDim2.fromScale(0.5, 0.5),
		Size = UDim2.fromOffset(6, 6),
		BorderSizePixel = 0,
		Parent = holder,
	})
	addCorner(dot, 99)
	return { holder = holder, dot = dot, halo = halo, tween = nil, key = "" }
end

local function setGlow(glow: GlowDot, color: Color3, pulsePeriod: number?, animate: boolean)
	setProps(glow.dot, { BackgroundColor3 = color }, animate)
	glow.halo.BackgroundColor3 = color
	local key = if pulsePeriod then `pulse:{pulsePeriod}` else "still"
	if key == glow.key then
		return
	end
	glow.key = key
	if glow.tween then
		glow.tween:Cancel()
		glow.tween = nil
	end
	if pulsePeriod then
		local maxSize = glow.holder.Size.X.Offset + 4
		glow.halo.Size = UDim2.fromOffset(6, 6)
		glow.halo.BackgroundTransparency = 0.45
		local tween = TweenService:Create(
			glow.halo,
			TweenInfo.new(pulsePeriod, Enum.EasingStyle.Sine, Enum.EasingDirection.Out, -1),
			{ Size = UDim2.fromOffset(maxSize, maxSize), BackgroundTransparency = 1 }
		)
		glow.tween = tween
		tween:Play()
	else
		glow.halo.Size = UDim2.fromOffset(10, 10)
		glow.halo.BackgroundTransparency = 0.82
	end
end

local function stopGlow(glow: GlowDot)
	if glow.tween then
		glow.tween:Cancel()
		glow.tween = nil
	end
	glow.key = ""
end

-- Buttons: TextButton fill (with optional gradient) + child label so the gradient never tints text.
type ButtonKind = "primary" | "secondary" | "danger" | "busy"
type Button = {
	root: TextButton,
	label: TextLabel,
	stroke: UIStroke,
	gradient: UIGradient,
	scale: UIScale,
	kind: ButtonKind,
	hovered: boolean,
	pressed: boolean,
}

local function makeButton(parent: Instance, name: string, text: string): Button
	local root = create("TextButton", {
		Name = name,
		AnchorPoint = Vector2.new(0.5, 0.5),
		Position = UDim2.fromScale(0.5, 0.5),
		Size = UDim2.fromScale(1, 1),
		AutoButtonColor = false,
		BorderSizePixel = 0,
		Text = "",
		Parent = parent,
	})
	addCorner(root, 8)
	local stroke = addStroke(root)
	local gradient = create("UIGradient", {
		Color = ColorSequence.new(Color3.new(1, 1, 1), Color3.fromRGB(214, 214, 228)),
		Rotation = 90,
		Parent = root,
	})
	local scale = create("UIScale", { Parent = root })
	local label = makeLabel({
		Name = "Label",
		Size = UDim2.fromScale(1, 1),
		FontFace = FONT_BOLD,
		TextSize = 13,
		TextXAlignment = Enum.TextXAlignment.Center,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Text = text,
		Parent = root,
	})
	return {
		root = root,
		label = label,
		stroke = stroke,
		gradient = gradient,
		scale = scale,
		kind = "primary",
		hovered = false,
		pressed = false,
	}
end

local function styleButton(b: Button, animate: boolean)
	local p = getPalette()
	local bg, bgTransparency, textColor, textTransparency = p.accent, 0, p.textOnAccent, 0
	local strokeColor, strokeTransparency = p.accentHover, 0.5
	local useGradient = false

	if b.kind == "primary" then
		bg = if b.pressed then p.accentPress elseif b.hovered then p.accentHover else p.accent
		useGradient = true
	elseif b.kind == "busy" then
		bg, bgTransparency, textTransparency = p.accent, 0.4, 0.2
		useGradient = true
	elseif b.kind == "secondary" then
		bg = if b.pressed then p.surfacePress elseif b.hovered then p.surfaceHover else p.surface
		textColor = p.textPrimary
		strokeColor = if b.hovered then p.borderStrong else p.border
		strokeTransparency = 0
	else -- danger: calm until hovered, then a soft red tint
		bg = if b.hovered or b.pressed then p.dangerSoft else p.surface
		textColor = p.dangerText
		strokeColor = if b.hovered then p.danger else p.border
		strokeTransparency = if b.hovered then 0.45 else 0
	end

	b.gradient.Enabled = useGradient
	b.label.FontFace = if b.kind == "primary" or b.kind == "busy" then FONT_BOLD else FONT_MEDIUM
	setProps(b.root, { BackgroundColor3 = bg, BackgroundTransparency = bgTransparency }, animate, TWEEN_FAST)
	setProps(b.label, { TextColor3 = textColor, TextTransparency = textTransparency }, animate, TWEEN_FAST)
	setProps(b.stroke, { Color = strokeColor, Transparency = strokeTransparency }, animate, TWEEN_FAST)
	setProps(b.scale, { Scale = if b.pressed then 0.97 else 1 }, animate, TWEEN_FAST)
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
-- Layout
------------------------------------------------------------------------------------------

local rootFrame: ScrollingFrame = create("ScrollingFrame", {
	Name = "Root",
	Size = UDim2.fromScale(1, 1),
	BorderSizePixel = 0,
	CanvasSize = UDim2.new(),
	AutomaticCanvasSize = Enum.AutomaticSize.Y,
	ScrollingDirection = Enum.ScrollingDirection.Y,
	ScrollBarThickness = 4,
	VerticalScrollBarInset = Enum.ScrollBarInset.ScrollBar,
	ElasticBehavior = Enum.ElasticBehavior.Never,
	Parent = widget,
})
addPadding(rootFrame, 12, 12, 12, 12)
addList(rootFrame, Enum.FillDirection.Vertical, 10)

-- 1. Header: logo mark + wordmark + version pill | status pill ---------------------------

local headerRow = create("Frame", {
	Name = "Header",
	Size = UDim2.new(1, 0, 0, 28),
	BackgroundTransparency = 1,
	LayoutOrder = 1,
	Parent = rootFrame,
})

local brandGroup = create("Frame", {
	Name = "Brand",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromScale(0, 1),
	BackgroundTransparency = 1,
	Parent = headerRow,
})
addList(brandGroup, Enum.FillDirection.Horizontal, 8)

-- Logo mark: 26px rounded tile, indigo gradient, 3x3 micro-grid lit from the top-left corner.
local logoTile = create("Frame", {
	Name = "Logo",
	Size = UDim2.fromOffset(26, 26),
	BackgroundColor3 = Color3.new(1, 1, 1),
	BorderSizePixel = 0,
	LayoutOrder = 1,
	Parent = brandGroup,
})
addCorner(logoTile, 7)
local logoGradient: UIGradient = create("UIGradient", { Rotation = 55, Parent = logoTile })
local logoStroke = addStroke(logoTile)

local LOGO_CELL = 4
local LOGO_GAP = 2
local LOGO_ORIGIN = (26 - (LOGO_CELL * 3 + LOGO_GAP * 2)) / 2
local LOGO_PATTERN = {
	{ 0, 0, 0.5 },
	{ 0, 0.5, 0.78 },
	{ 0.5, 0.78, 0.78 },
}
for row = 1, 3 do
	for col = 1, 3 do
		local cell = create("Frame", {
			Name = `Cell{row}{col}`,
			Size = UDim2.fromOffset(LOGO_CELL, LOGO_CELL),
			Position = UDim2.fromOffset(
				LOGO_ORIGIN + (col - 1) * (LOGO_CELL + LOGO_GAP),
				LOGO_ORIGIN + (row - 1) * (LOGO_CELL + LOGO_GAP)
			),
			BackgroundColor3 = Color3.new(1, 1, 1),
			BackgroundTransparency = LOGO_PATTERN[row][col],
			BorderSizePixel = 0,
			Parent = logoTile,
		})
		addCorner(cell, 1)
	end
end

local brandTitle = makeLabel({
	Name = "Title",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 20),
	FontFace = FONT_BOLD,
	TextSize = 16,
	Text = "RoGrid",
	LayoutOrder = 2,
	Parent = brandGroup,
})

local versionPill = create("Frame", {
	Name = "Version",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 16),
	BorderSizePixel = 0,
	LayoutOrder = 3,
	Parent = brandGroup,
})
addCorner(versionPill, 8)
local versionStroke = addStroke(versionPill)
addPadding(versionPill, 0, 6, 0, 6)
local versionLabel = makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromScale(0, 1),
	FontFace = FONT_MONO,
	TextSize = 10,
	Text = `v{PLUGIN_VERSION}`,
	Parent = versionPill,
})

local statusPill = create("Frame", {
	Name = "StatusPill",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 22),
	AnchorPoint = Vector2.new(1, 0.5),
	Position = UDim2.fromScale(1, 0.5),
	BorderSizePixel = 0,
	Parent = headerRow,
})
addCorner(statusPill, 11)
local statusStroke = addStroke(statusPill)
addPadding(statusPill, 0, 10, 0, 7)
addList(statusPill, Enum.FillDirection.Horizontal, 5)
local statusGlow = makeGlowDot(statusPill, 12, 1)
local statusText = makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 22),
	FontFace = FONT_MEDIUM,
	TextSize = 11,
	Text = "Offline",
	LayoutOrder = 2,
	Parent = statusPill,
})

-- 2. Connection block: address field + actions ------------------------------------------

local connectionBlock = create("Frame", {
	Name = "Connection",
	AutomaticSize = Enum.AutomaticSize.Y,
	Size = UDim2.fromScale(1, 0),
	BackgroundTransparency = 1,
	LayoutOrder = 2,
	Parent = rootFrame,
})
addList(connectionBlock, Enum.FillDirection.Vertical, 8)

local addressSlot = create("Frame", {
	Name = "AddressSlot",
	Size = UDim2.new(1, 0, 0, 34),
	BackgroundTransparency = 1,
	LayoutOrder = 1,
	Parent = connectionBlock,
})

-- Soft focus glow ring that fades in around the field while the port is being edited.
local focusRing = create("Frame", {
	Name = "FocusRing",
	Size = UDim2.new(1, 4, 1, 4),
	Position = UDim2.fromOffset(-2, -2),
	BackgroundTransparency = 1,
	Parent = addressSlot,
})
addCorner(focusRing, 10)
local focusRingStroke = addStroke(focusRing, 3)
focusRingStroke.Transparency = 1

local addressField: TextButton = create("TextButton", {
	Name = "AddressBar",
	Size = UDim2.fromScale(1, 1),
	AutoButtonColor = false,
	BorderSizePixel = 0,
	Text = "",
	Parent = addressSlot,
})
addCorner(addressField, 8)
local addressStroke = addStroke(addressField)

local hostLabel = makeLabel({
	Name = "Host",
	Size = UDim2.new(1, -88, 1, 0),
	Position = UDim2.fromOffset(12, 0),
	FontFace = FONT_MONO,
	TextSize = 12,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Text = HOST,
	Parent = addressField,
})

local addressDivider = create("Frame", {
	Name = "Divider",
	Size = UDim2.fromOffset(1, 16),
	AnchorPoint = Vector2.new(0, 0.5),
	Position = UDim2.new(1, -72, 0.5, 0),
	BorderSizePixel = 0,
	Parent = addressField,
})

local portInput: TextBox = create("TextBox", {
	Name = "PortInput",
	Size = UDim2.new(0, 60, 1, 0),
	AnchorPoint = Vector2.new(1, 0),
	Position = UDim2.new(1, -10, 0, 0),
	BackgroundTransparency = 1,
	BorderSizePixel = 0,
	FontFace = FONT_MONO_MEDIUM,
	TextSize = 13,
	TextXAlignment = Enum.TextXAlignment.Right,
	ClearTextOnFocus = false,
	PlaceholderText = tostring(DEFAULT_PORT),
	Text = tostring(currentPort),
	Parent = addressField,
})

local actionRow = create("Frame", {
	Name = "Actions",
	Size = UDim2.new(1, 0, 0, 34),
	BackgroundTransparency = 1,
	LayoutOrder = 2,
	Parent = connectionBlock,
})

local syncButton = makeButton(actionRow, "SyncButton", "Sync")
syncButton.kind = "secondary"
syncButton.root.Visible = false
syncButton.root.Position = UDim2.new(0.25, -2, 0.5, 0)
syncButton.root.Size = UDim2.new(0.5, -4, 1, 0)

local primaryButton = makeButton(actionRow, "ConnectButton", "Connect")

-- 3. Status / telemetry card ------------------------------------------------------------

local card = create("Frame", {
	Name = "StatusCard",
	AutomaticSize = Enum.AutomaticSize.Y,
	Size = UDim2.fromScale(1, 0),
	BorderSizePixel = 0,
	LayoutOrder = 3,
	Parent = rootFrame,
})
addCorner(card, 10)
local cardStroke = addStroke(card)
addPadding(card, 10, 12, 10, 12)

-- Idle view: calm guidance / friendly error
local idleView = create("Frame", {
	Name = "Idle",
	AutomaticSize = Enum.AutomaticSize.Y,
	Size = UDim2.fromScale(1, 0),
	BackgroundTransparency = 1,
	Parent = card,
})

local idleIcon = create("Frame", {
	Name = "Icon",
	Size = UDim2.fromOffset(28, 28),
	BorderSizePixel = 0,
	Parent = idleView,
})
addCorner(idleIcon, 7)
local idleIconStroke = addStroke(idleIcon)
local idleGlyph = makeLabel({
	Size = UDim2.fromScale(1, 1),
	FontFace = FONT_MONO_MEDIUM,
	TextSize = 11,
	TextXAlignment = Enum.TextXAlignment.Center,
	Text = ">_",
	Parent = idleIcon,
})

local idleTextColumn = create("Frame", {
	Name = "Text",
	AutomaticSize = Enum.AutomaticSize.Y,
	Size = UDim2.new(1, -38, 0, 0),
	Position = UDim2.fromOffset(38, 0),
	BackgroundTransparency = 1,
	Parent = idleView,
})
addList(idleTextColumn, Enum.FillDirection.Vertical, 2)

local idleTitle = makeLabel({
	Size = UDim2.new(1, 0, 0, 16),
	FontFace = FONT_MEDIUM,
	TextSize = 13,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Text = "Waiting for rogrid dev",
	LayoutOrder = 1,
	Parent = idleTextColumn,
})

local idleSubtitle = makeLabel({
	AutomaticSize = Enum.AutomaticSize.Y,
	Size = UDim2.fromScale(1, 0),
	TextSize = 11,
	TextWrapped = true,
	RichText = true,
	TextYAlignment = Enum.TextYAlignment.Top,
	LineHeight = 1.1,
	LayoutOrder = 2,
	Parent = idleTextColumn,
})

-- Live view: project + logs indicator, then mini-stats
local liveView = create("Frame", {
	Name = "Live",
	AutomaticSize = Enum.AutomaticSize.Y,
	Size = UDim2.fromScale(1, 0),
	BackgroundTransparency = 1,
	Visible = false,
	Parent = card,
})
addList(liveView, Enum.FillDirection.Vertical, 8)

local liveTop = create("Frame", {
	Name = "Project",
	Size = UDim2.new(1, 0, 0, 32),
	BackgroundTransparency = 1,
	LayoutOrder = 1,
	Parent = liveView,
})

local projectLabel = makeLabel({
	Name = "Name",
	Size = UDim2.new(1, -86, 0, 18),
	FontFace = FONT_BOLD,
	TextSize = 14,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Parent = liveTop,
})

local endpointLabel = makeLabel({
	Name = "Endpoint",
	Size = UDim2.new(1, -86, 0, 14),
	Position = UDim2.fromOffset(0, 18),
	FontFace = FONT_MONO,
	TextSize = 10,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Parent = liveTop,
})

local logsBadge = create("Frame", {
	Name = "LogsBadge",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 20),
	AnchorPoint = Vector2.new(1, 0.5),
	Position = UDim2.fromScale(1, 0.5),
	BorderSizePixel = 0,
	Parent = liveTop,
})
addCorner(logsBadge, 10)
addPadding(logsBadge, 0, 8, 0, 6)
addList(logsBadge, Enum.FillDirection.Horizontal, 4)
local logsGlow = makeGlowDot(logsBadge, 10, 1)
local logsText = makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 20),
	FontFace = FONT_MEDIUM,
	TextSize = 10,
	Text = "Logs: Live",
	LayoutOrder = 2,
	Parent = logsBadge,
})

local liveDivider = create("Frame", {
	Name = "Divider",
	Size = UDim2.new(1, 0, 0, 1),
	BorderSizePixel = 0,
	LayoutOrder = 2,
	Parent = liveView,
})

local statsRow = create("Frame", {
	Name = "Stats",
	Size = UDim2.new(1, 0, 0, 30),
	BackgroundTransparency = 1,
	LayoutOrder = 3,
	Parent = liveView,
})

type Stat = { caption: TextLabel, value: TextLabel }
local function makeStat(index: number, caption: string): Stat
	local cell = create("Frame", {
		Name = caption,
		Size = UDim2.new(1 / 3, -4, 1, 0),
		Position = UDim2.new((index - 1) / 3, 0, 0, 0),
		BackgroundTransparency = 1,
		Parent = statsRow,
	})
	local captionLabel = makeLabel({
		Size = UDim2.new(1, 0, 0, 12),
		FontFace = FONT_MEDIUM,
		TextSize = 10,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Text = caption,
		Parent = cell,
	})
	local valueLabel = makeLabel({
		Size = UDim2.new(1, 0, 0, 17),
		Position = UDim2.fromOffset(0, 13),
		FontFace = FONT_MONO_MEDIUM,
		TextSize = 13,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Text = "—",
		Parent = cell,
	})
	return { caption = captionLabel, value = valueLabel }
end

local statInstances = makeStat(1, "Instances")
local statTags = makeStat(2, "Tags")
local statSynced = makeStat(3, "Synced")
local stats = { statInstances, statTags, statSynced }

-- 4. Auto-connect toggle ----------------------------------------------------------------

local autoRow: TextButton = create("TextButton", {
	Name = "AutoConnectRow",
	Size = UDim2.new(1, 0, 0, 20),
	BackgroundTransparency = 1,
	AutoButtonColor = false,
	Text = "",
	LayoutOrder = 4,
	Parent = rootFrame,
})

local autoLabel = makeLabel({
	Size = UDim2.new(1, -42, 1, 0),
	TextSize = 12,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Text = "Auto-connect on start",
	Parent = autoRow,
})

local toggleTrack = create("Frame", {
	Name = "Toggle",
	Size = UDim2.fromOffset(30, 16),
	AnchorPoint = Vector2.new(1, 0.5),
	Position = UDim2.fromScale(1, 0.5),
	BorderSizePixel = 0,
	Parent = autoRow,
})
addCorner(toggleTrack, 8)

local THUMB_OFF = UDim2.new(0, 2, 0.5, 0)
local THUMB_ON = UDim2.new(0, 16, 0.5, 0)
local toggleThumb = create("Frame", {
	Name = "Thumb",
	Size = UDim2.fromOffset(12, 12),
	AnchorPoint = Vector2.new(0, 0.5),
	Position = if autoConnect then THUMB_ON else THUMB_OFF,
	BorderSizePixel = 0,
	Parent = toggleTrack,
})
addCorner(toggleThumb, 6)

------------------------------------------------------------------------------------------
-- State -> visuals
------------------------------------------------------------------------------------------

local portFocused = false
local addressHovered = false
local autoHovered = false
local themeApplied = false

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

local function formatSyncedAgo(): string
	if syncInFlight then
		return "…"
	end
	if lastSyncAt == nil then
		return "—"
	end
	local elapsed = math.max(0, os.clock() - lastSyncAt)
	if elapsed < 3 then
		return "now"
	elseif elapsed < 60 then
		return `{math.floor(elapsed)}s ago`
	elseif elapsed < 3600 then
		return `{math.floor(elapsed / 60)}m ago`
	end
	return `{math.floor(elapsed / 3600)}h ago`
end

local function refreshStats()
	statInstances.value.Text = formatCount(lastNodeCount)
	statTags.value.Text = formatCount(lastTagCount)
	statSynced.value.Text = formatSyncedAgo()
end

local function applyAddressStyle(animate: boolean)
	local p = getPalette()
	local editable = connectionState == "disconnected"
	local strokeColor = if portFocused then p.accent elseif addressHovered and editable then p.borderStrong else p.border
	setProps(addressStroke, { Color = strokeColor }, animate, TWEEN_FAST)
	setProps(focusRingStroke, { Color = p.accent, Transparency = if portFocused then 0.72 else 1 }, animate, TWEEN_FAST)
end

local function applyToggleStyle(animate: boolean)
	local p = getPalette()
	local track = if autoConnect then p.toggleOn elseif autoHovered then p.borderStrong else p.toggleOff
	setProps(toggleTrack, { BackgroundColor3 = track }, animate, TWEEN_SMOOTH)
	setProps(toggleThumb, { Position = if autoConnect then THUMB_ON else THUMB_OFF }, animate, TWEEN_SMOOTH)
	setProps(autoLabel, { TextColor3 = if autoHovered then p.textPrimary else p.textSecondary }, animate, TWEEN_FAST)
end

local function applyThemeAndState(animate: boolean)
	local p = getPalette()
	local anim = animate and themeApplied
	themeApplied = true

	-- Chrome
	rootFrame.BackgroundColor3 = p.bg
	rootFrame.ScrollBarImageColor3 = p.scrollbar
	logoGradient.Color = ColorSequence.new(p.logoTop, p.logoBottom)
	logoStroke.Color = Color3.new(1, 1, 1)
	logoStroke.Transparency = if p == LIGHT_PALETTE then 1 else 0.85
	brandTitle.TextColor3 = p.textPrimary
	versionPill.BackgroundColor3 = p.surfaceRaised
	versionStroke.Color = p.border
	versionLabel.TextColor3 = p.textMuted
	versionLabel.Text = if connectedVersion and connectedVersion ~= ""
		then `v{connectedVersion}`
		else `v{PLUGIN_VERSION}`

	-- Address field
	local editable = connectionState == "disconnected"
	addressField.BackgroundColor3 = p.surface
	hostLabel.TextColor3 = p.textMuted
	addressDivider.BackgroundColor3 = p.divider
	portInput.TextEditable = editable
	portInput.PlaceholderColor3 = p.textMuted
	portInput.TextColor3 = if editable then p.textPrimary else p.textSecondary
	applyAddressStyle(anim)

	-- Card + toggle chrome
	card.BackgroundColor3 = p.surface
	cardStroke.Color = p.border
	liveDivider.BackgroundColor3 = p.divider
	for _, stat in stats do
		stat.caption.TextColor3 = p.textMuted
		stat.value.TextColor3 = p.textPrimary
	end
	toggleThumb.BackgroundColor3 = p.thumb
	applyToggleStyle(anim)

	-- Status-dependent pieces
	local pillDot, pillSoft, pillText, pillLabel, pulse
	if connectionState == "connected" then
		pillDot, pillSoft, pillText, pillLabel, pulse = p.success, p.successSoft, p.successText, "Connected", 1.8
	elseif connectionState == "connecting" then
		pillDot, pillSoft, pillText, pillLabel, pulse = p.warn, p.warnSoft, p.warnText, "Connecting", 0.9
	elseif lastErrorText ~= "" then
		pillDot, pillSoft, pillText, pillLabel, pulse = p.danger, p.dangerSoft, p.dangerText, "Offline", nil
	else
		pillDot, pillSoft, pillText, pillLabel, pulse = p.idleDot, p.idleSoft, p.idleText, "Offline", nil
	end
	statusText.Text = pillLabel
	setProps(statusPill, { BackgroundColor3 = pillSoft }, anim)
	setProps(statusText, { TextColor3 = pillText }, anim)
	statusStroke.Color = pillDot
	statusStroke.Transparency = if p == LIGHT_PALETTE then 0.7 else 0.78
	setGlow(statusGlow, pillDot, pulse, anim)

	-- Actions
	if connectionState == "connected" then
		primaryButton.kind = "danger"
		primaryButton.label.Text = "Disconnect"
		syncButton.root.Visible = true
		setProps(primaryButton.root, {
			Position = UDim2.new(0.75, 2, 0.5, 0),
			Size = UDim2.new(0.5, -4, 1, 0),
		}, anim)
	else
		primaryButton.kind = if connectionState == "connecting" then "busy" else "primary"
		primaryButton.label.Text = if connectionState == "connecting" then "Connecting…" else "Connect"
		syncButton.root.Visible = false
		setProps(primaryButton.root, {
			Position = UDim2.fromScale(0.5, 0.5),
			Size = UDim2.fromScale(1, 1),
		}, anim)
	end
	syncButton.label.Text = if syncInFlight then "Syncing…" else "Sync"
	styleButton(primaryButton, anim)
	styleButton(syncButton, anim)

	-- Card content
	if connectionState == "connected" then
		idleView.Visible = false
		liveView.Visible = true
		projectLabel.Text = connectedProject or "RoGrid"
		projectLabel.TextColor3 = p.textPrimary
		endpointLabel.Text = `{HOST}:{currentPort}`
		endpointLabel.TextColor3 = p.textMuted
		logsBadge.BackgroundColor3 = p.successSoft
		logsText.TextColor3 = p.successText
		setGlow(logsGlow, p.success, 1.4, anim)
		refreshStats()
	else
		stopGlow(logsGlow)
		liveView.Visible = false
		idleView.Visible = true
		local iconBg, iconFg, title, titleColor, body
		if connectionState == "connecting" then
			iconBg, iconFg, title, titleColor = p.accentSoft, p.accentText, "Connecting…", p.textPrimary
			body = `Looking for rogrid dev on <font face="RobotoMono">{HOST}:{currentPort}</font>`
			idleGlyph.Text = "···"
		elseif lastErrorText ~= "" then
			iconBg, iconFg, title, titleColor = p.dangerSoft, p.dangerText, "Can't reach rogrid dev", p.dangerText
			body = lastErrorText
			idleGlyph.Text = "!"
		else
			iconBg, iconFg, title, titleColor = p.idleSoft, p.textSecondary, "Waiting for rogrid dev", p.textPrimary
			body = `Run <font face="RobotoMono">rogrid dev</font> in your project terminal, then connect.`
			idleGlyph.Text = ">_"
		end
		setProps(idleIcon, { BackgroundColor3 = iconBg }, anim)
		idleIconStroke.Color = p.border
		idleIconStroke.Transparency = if connectionState == "disconnected" and lastErrorText == "" then 0 else 1
		idleGlyph.TextColor3 = iconFg
		idleTitle.Text = title
		idleTitle.TextColor3 = titleColor
		idleSubtitle.Text = body
		idleSubtitle.TextColor3 = p.textMuted
	end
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
		lastSyncSummary = `{nodeCount} instances · {#snapshot.tags} tags`
		lastNodeCount = nodeCount
		lastTagCount = #snapshot.tags
		lastSyncAt = os.clock()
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
	lastSyncSummary = ""
	lastNodeCount = nil
	lastTagCount = nil
	lastSyncAt = nil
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
		lastErrorText = if silent
			then ""
			else `Nothing answered on <font face="RobotoMono">{HOST}:{currentPort}</font>. Is the dev server running?`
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

------------------------------------------------------------------------------------------
-- Events
------------------------------------------------------------------------------------------

-- Studio Theme Listener
pcall(function()
	local studio = (settings() :: any).Studio
	studio.ThemeChanged:Connect(function()
		applyThemeAndState(false)
	end)
end)

-- Responsive header: drop the version pill when docked into a narrow pane.
local function applyResponsiveLayout()
	versionPill.Visible = rootFrame.AbsoluteSize.X >= 268
end
rootFrame:GetPropertyChangedSignal("AbsoluteSize"):Connect(applyResponsiveLayout)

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

bindButton(primaryButton, function()
	if connectionState == "connected" then
		disconnect("")
	elseif connectionState == "disconnected" then
		connect(false)
	end
end)

bindButton(syncButton, function()
	if connectionState == "connected" and not syncInFlight then
		task.spawn(pushWorldSnapshot)
	end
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

-- Keep "Synced  12s ago" ticking while connected.
task.spawn(function()
	while pluginAlive do
		task.wait(1)
		if pluginAlive and connectionState == "connected" then
			statSynced.value.Text = formatSyncedAgo()
		end
	end
end)

plugin.Unloading:Connect(function()
	pluginAlive = false
	stopGlow(statusGlow)
	stopGlow(logsGlow)
	disconnect("")
end)

applyThemeAndState(false)
applyResponsiveLayout()
if autoConnect then
	task.defer(function()
		connect(true)
	end)
end
