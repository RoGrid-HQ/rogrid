--!strict
-- RoGrid Studio Companion Plugin
-- Connects Roblox Studio to `rogrid dev` for live Workspace/DataModel sourcemap sync,
-- CollectionService tag autocomplete, and Studio Output streaming.

local CollectionService = game:GetService("CollectionService")
local HttpService = game:GetService("HttpService")
local LogService = game:GetService("LogService")
local RunService = game:GetService("RunService")
local TweenService = game:GetService("TweenService")

local DEFAULT_HOST = "localhost"
local DEFAULT_PORT = 34873
local MAX_WORLD_DEPTH = 64
local MAX_WORLD_NODES = 25000
local MAX_NAME_WATCHERS = 4000
local WORLD_DEBOUNCE_SECONDS = 0.25
local LOG_FLUSH_INTERVAL_SECONDS = 0.10
local MAX_LOG_QUEUE = 200
local MAX_LOG_BATCH = 50
local SYNC_TICK_SECONDS = 1

local SETTING_HOST = "RoGrid_CompanionHost"
local SETTING_PORT = "RoGrid_CompanionPort"
local SETTING_AUTO_CONNECT = "RoGrid_AutoConnect"
local SETTING_STREAM_OUTPUT = "RoGrid_StreamOutput"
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

------------------------------------------------------------------------------------------
-- Endpoint helpers
------------------------------------------------------------------------------------------

local function parsePort(raw: any): number
	local n = tonumber(raw)
	if type(n) == "number" and n >= 1 and n <= 65535 and n == math.floor(n) then
		return n
	end
	return DEFAULT_PORT
end

-- Accepts anything a user might paste ("http://LocalHost:34873/ ", "127.0.0.1/") and
-- reduces it to a bare hostname; falls back to localhost when nothing valid remains.
local function sanitizeHost(raw: any): string
	if type(raw) ~= "string" then
		return DEFAULT_HOST
	end
	local host = raw:gsub("%s+", "")
	host = host:gsub("^[hH][tT][tT][pP][sS]?://", "")
	host = host:gsub("^/+", "")
	host = (host:match("^[^/]*") or ""):lower()
	local bare = host:match("^([^:]+):%d*$")
	if bare then
		host = bare
	end
	if host == "" or #host > 253 or not host:match("^[%w%.%-_]+$") then
		return DEFAULT_HOST
	end
	return host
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

local function pingServer(host: string, port: number): (boolean, string?, string?)
	local reqOk, res = pcall(HttpService.RequestAsync, HttpService, {
		Url = `{baseUrl(host, port)}/v1/ping`,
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

local function createLogStreamer(getBaseUrl: () -> string, isConnected: () -> boolean)
	local queue: { LogEntryPayload } = {}
	local messageConn: RBXScriptConnection? = nil
	local flushing = false
	local running = false
	local runGeneration = 0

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

		postJson(`{getBaseUrl()}/v1/logs`, { entries = batch })
		flushing = false
	end

	local function start()
		if running then
			return
		end
		running = true
		runGeneration += 1
		local gen = runGeneration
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
			while running and gen == runGeneration do
				task.wait(LOG_FLUSH_INTERVAL_SECONDS)
				if running and gen == runGeneration then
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

-- During Play Solo / Run mode, only stream Studio logs if the Edit-mode plugin is active
-- and Output streaming is enabled; avoid duplicating toolbar widgets or pushing transient
-- runtime Workspace clones.
if RunService:IsRunning() then
	local active = plugin:GetSetting(SETTING_ACTIVE) == true
	local streamEnabled = plugin:GetSetting(SETTING_STREAM_OUTPUT) ~= false
	if not active or not streamEnabled then
		return
	end
	local host = sanitizeHost(plugin:GetSetting(SETTING_HOST))
	local port = parsePort(plugin:GetSetting(SETTING_PORT))
	local ok = pingServer(host, port)
	if not ok then
		return
	end
	local url = baseUrl(host, port)
	local streamer = createLogStreamer(function()
		return url
	end, function()
		return true
	end)
	streamer.start()
	plugin.Unloading:Connect(function()
		streamer.stop()
	end)
	return
end

------------------------------------------------------------------------------------------
-- Edit mode state
------------------------------------------------------------------------------------------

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
local unloading = false

-- Endpoint of the live session (inputs may be edited while connected without moving it).
local activeHost = currentHost
local activePort = currentPort
local connectedProject: string? = nil

local worldConnections: { RBXScriptConnection } = {}
local nameWatchers: { [Instance]: RBXScriptConnection } = {}
local nameWatcherCount = 0
local worldSyncGeneration = 0

local lastNodeCount: number? = nil
local lastTagCount: number? = nil
local lastSyncAt: number? = nil
local syncInFlight = false
local tickerGeneration = 0

local settingsOpen = false

local logStreamer = createLogStreamer(function()
	return baseUrl(activeHost, activePort)
end, function()
	return connectionState == "connected" and streamOutput
end)

------------------------------------------------------------------------------------------
-- Design tokens (v5 · Next-gen)
------------------------------------------------------------------------------------------

local function hex(value: string): Color3
	return Color3.fromHex(value)
end

local C = {
	bg = hex("#0A0A0A"),
	strip = hex("#111111"),
	border = hex("#262626"),
	borderStrong = hex("#2E2E2E"),
	hover = hex("#1A1A1A"),
	press = hex("#202020"),
	text = hex("#EDEDED"),
	textHover = hex("#FFFFFF"),
	muted = hex("#8F8F8F"),
	mutedHover = hex("#A8A8A8"),
	faint = hex("#6B6B6B"),
	primaryHover = hex("#FFFFFF"),
	primaryPress = hex("#D4D4D4"),
	green = hex("#50E3C2"),
	amber = hex("#F5A623"),
	red = hex("#E5484D"),
	idle = hex("#8F8F8F"),
	toggleOff = hex("#2E2E2E"),
}

local RING_TRANSPARENCY = 1 - 0x29 / 255
local RING_TRANSPARENCY_RED = 1 - 0x2E / 255

-- Typography: Builder Sans (Studio's UI face) + Roboto Mono, resolved via Font.fromEnum so
-- we only reference families that ship with Studio; falls back to Gotham / Code if missing.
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

local PAD = 12
local GAP = 10
local HEADER_H = 24
local BUTTON_H = 32
local STRIP_H = 40
local PORT_COL_W = 104
local RADIUS = 6
local CARD_RADIUS = 8
local MIN_PAGE_H = 190

local ICON_GEAR = "rbxasset://textures/ui/Settings/MenuBarIcons/GameSettingsTab@2x.png"
local ICON_BACK = "rbxasset://textures/ui/MenuBar/arrow_left.png"
local ICON_REFRESH = "rbxasset://textures/ui/ResetIcon.png"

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

local widgetInfo = DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Float, false, false, 336, 206, 260, 190)
local widget = plugin:CreateDockWidgetPluginGui("RoGridCompanionWidget", widgetInfo)
widget.Title = "RoGrid"
widget.ZIndexBehavior = Enum.ZIndexBehavior.Sibling

------------------------------------------------------------------------------------------
-- UI primitives
------------------------------------------------------------------------------------------

local TWEEN_FAST = TweenInfo.new(0.12, Enum.EasingStyle.Quad, Enum.EasingDirection.Out)
local TWEEN_SMOOTH = TweenInfo.new(0.18, Enum.EasingStyle.Quint, Enum.EasingDirection.Out)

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

local function frame(props: { [string]: any }): Frame
	props.BorderSizePixel = 0
	if props.BackgroundColor3 == nil and props.BackgroundTransparency == nil then
		props.BackgroundTransparency = 1
	end
	return create("Frame", props)
end

local function addCorner(parent: Instance, radius: number)
	create("UICorner", { CornerRadius = UDim.new(0, radius), Parent = parent })
end

local function addPadding(parent: Instance, top: number, right: number, bottom: number, left: number)
	create("UIPadding", {
		PaddingTop = UDim.new(0, top),
		PaddingRight = UDim.new(0, right),
		PaddingBottom = UDim.new(0, bottom),
		PaddingLeft = UDim.new(0, left),
		Parent = parent,
	})
end

local function addRow(parent: Instance, gap: number, align: Enum.HorizontalAlignment?): UIListLayout
	return create("UIListLayout", {
		FillDirection = Enum.FillDirection.Horizontal,
		Padding = UDim.new(0, gap),
		SortOrder = Enum.SortOrder.LayoutOrder,
		VerticalAlignment = Enum.VerticalAlignment.Center,
		HorizontalAlignment = align or Enum.HorizontalAlignment.Left,
		Parent = parent,
	})
end

local function addFill(parent: Instance)
	create("UIFlexItem", { FlexMode = Enum.UIFlexMode.Fill, Parent = parent })
end

local function label(props: { [string]: any }): TextLabel
	local defaults: { [string]: any } = {
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		FontFace = FONT_REGULAR,
		TextSize = 12,
		TextColor3 = C.text,
		TextXAlignment = Enum.TextXAlignment.Left,
		TextYAlignment = Enum.TextYAlignment.Center,
	}
	for key, value in props do
		defaults[key] = value
	end
	return create("TextLabel", defaults)
end

local function textInput(props: { [string]: any }): TextBox
	local defaults: { [string]: any } = {
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		ClearTextOnFocus = false,
		ClipsDescendants = true,
		FontFace = FONT_MONO_MEDIUM,
		TextSize = 14,
		TextColor3 = C.text,
		PlaceholderColor3 = C.faint,
		TextXAlignment = Enum.TextXAlignment.Left,
		TextYAlignment = Enum.TextYAlignment.Center,
	}
	for key, value in props do
		defaults[key] = value
	end
	return create("TextBox", defaults)
end

local function setProps(inst: Instance, props: { [string]: any }, animate: boolean, info: TweenInfo?)
	if animate then
		TweenService:Create(inst, info or TWEEN_FAST, props):Play()
	else
		for key, value in props do
			(inst :: any)[key] = value
		end
	end
end

local function vline(parent: Instance)
	frame({ Name = "Divider", Size = UDim2.new(0, 1, 1, 0), BackgroundColor3 = C.border, Parent = parent })
end

local function hline(parent: Instance)
	frame({ Name = "Divider", Size = UDim2.new(1, 0, 0, 1), BackgroundColor3 = C.border, ZIndex = 3, Parent = parent })
end

-- Toggle switch --------------------------------------------------------------------------

type Toggle = { track: Frame, thumb: Frame }

local THUMB_OFF = UDim2.new(0, 2, 0.5, 0)
local THUMB_ON = UDim2.new(0, 14, 0.5, 0)

local function makeToggle(parent: Instance, layoutOrder: number): Toggle
	local track = frame({
		Name = "Toggle",
		Size = UDim2.fromOffset(28, 16),
		BackgroundColor3 = C.text,
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(track, 8)
	local thumb = frame({
		Name = "Thumb",
		AnchorPoint = Vector2.new(0, 0.5),
		Position = THUMB_ON,
		Size = UDim2.fromOffset(12, 12),
		BackgroundColor3 = C.bg,
		Parent = track,
	})
	addCorner(thumb, 6)
	return { track = track, thumb = thumb }
end

local function styleToggle(t: Toggle, on: boolean, animate: boolean)
	setProps(t.track, { BackgroundColor3 = if on then C.text else C.toggleOff }, animate, TWEEN_SMOOTH)
	setProps(t.thumb, {
		Position = if on then THUMB_ON else THUMB_OFF,
		BackgroundColor3 = if on then C.bg else C.muted,
	}, animate, TWEEN_SMOOTH)
end

-- Buttons --------------------------------------------------------------------------------

type ButtonKind = "primary" | "secondary"
type Button = {
	root: TextButton,
	inner: Frame,
	icon: ImageLabel,
	text: TextLabel,
	kind: ButtonKind,
	hovered: boolean,
	pressed: boolean,
}

-- Secondary buttons draw their 1px border as an inset (outer fill = border colour, inner
-- surface inset by 1px) so the 32px box matches the design exactly, with no outer stroke.
local function makeButton(parent: Instance, name: string, kind: ButtonKind, layoutOrder: number): Button
	local root: TextButton = create("TextButton", {
		Name = name,
		Size = UDim2.fromScale(0, 1),
		AutoButtonColor = false,
		BorderSizePixel = 0,
		Text = "",
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(root, RADIUS)
	local inner = frame({
		Name = "Surface",
		Position = UDim2.fromOffset(1, 1),
		Size = UDim2.new(1, -2, 1, -2),
		BackgroundColor3 = C.bg,
		Visible = kind == "secondary",
		Parent = root,
	})
	addCorner(inner, RADIUS - 1)
	local content = frame({
		Name = "Content",
		AnchorPoint = Vector2.new(0.5, 0.5),
		Position = UDim2.fromScale(0.5, 0.5),
		AutomaticSize = Enum.AutomaticSize.X,
		Size = UDim2.fromOffset(0, 16),
		ZIndex = 2,
		Parent = root,
	})
	addRow(content, 6, Enum.HorizontalAlignment.Center)
	local icon: ImageLabel = create("ImageLabel", {
		Name = "Icon",
		Size = UDim2.fromOffset(14, 12),
		BackgroundTransparency = 1,
		Image = ICON_REFRESH,
		ImageRectOffset = Vector2.new(0, 13),
		ImageRectSize = Vector2.new(32, 26),
		ScaleType = Enum.ScaleType.Fit,
		Visible = false,
		LayoutOrder = 1,
		ZIndex = 2,
		Parent = content,
	})
	local text = label({
		Name = "Label",
		AutomaticSize = Enum.AutomaticSize.X,
		Size = UDim2.fromOffset(0, 16),
		FontFace = FONT_MEDIUM,
		TextSize = 13,
		LayoutOrder = 2,
		ZIndex = 2,
		Parent = content,
	})
	return {
		root = root,
		inner = inner,
		icon = icon,
		text = text,
		kind = kind,
		hovered = false,
		pressed = false,
	}
end

local function styleButton(b: Button, animate: boolean)
	if b.kind == "primary" then
		local fill = if b.pressed then C.primaryPress elseif b.hovered then C.primaryHover else C.text
		setProps(b.root, { BackgroundColor3 = fill }, animate)
		b.text.TextColor3 = C.bg
		b.icon.ImageColor3 = C.bg
	else
		local surface = if b.pressed then C.press elseif b.hovered then C.hover else C.bg
		setProps(b.root, { BackgroundColor3 = if b.hovered then hex("#3A3A3A") else C.borderStrong }, animate)
		setProps(b.inner, { BackgroundColor3 = surface }, animate)
		b.text.TextColor3 = C.text
		b.icon.ImageColor3 = C.text
	end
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

-- 24×24 ghost icon button (gear / back chevron).
type IconButton = { root: ImageButton, image: ImageLabel, hovered: boolean }

local function makeIconButton(parent: Instance, name: string, image: string, iconSize: number, layoutOrder: number): IconButton
	local root: ImageButton = create("ImageButton", {
		Name = name,
		Size = UDim2.fromOffset(HEADER_H, HEADER_H),
		AutoButtonColor = false,
		BorderSizePixel = 0,
		BackgroundColor3 = C.hover,
		BackgroundTransparency = 1,
		Image = "",
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(root, RADIUS)
	local img: ImageLabel = create("ImageLabel", {
		Name = "Glyph",
		AnchorPoint = Vector2.new(0.5, 0.5),
		Position = UDim2.fromScale(0.5, 0.5),
		Size = UDim2.fromOffset(iconSize, iconSize),
		BackgroundTransparency = 1,
		Image = image,
		ImageColor3 = C.muted,
		ScaleType = Enum.ScaleType.Fit,
		Parent = root,
	})
	local b: IconButton = { root = root, image = img, hovered = false }
	root.MouseEnter:Connect(function()
		b.hovered = true
		setProps(root, { BackgroundTransparency = 0 }, true)
	end)
	root.MouseLeave:Connect(function()
		b.hovered = false
		setProps(root, { BackgroundTransparency = 1 }, true)
	end)
	return b
end

------------------------------------------------------------------------------------------
-- Layout: 12px padding · 24px header · 10px gap · flexible card · 10px gap · 32px actions
------------------------------------------------------------------------------------------

local scroller: ScrollingFrame = create("ScrollingFrame", {
	Name = "Root",
	Size = UDim2.fromScale(1, 1),
	BackgroundColor3 = C.bg,
	BorderSizePixel = 0,
	CanvasSize = UDim2.new(),
	ScrollingDirection = Enum.ScrollingDirection.Y,
	ScrollBarThickness = 3,
	ScrollBarImageColor3 = C.borderStrong,
	VerticalScrollBarInset = Enum.ScrollBarInset.None,
	ElasticBehavior = Enum.ElasticBehavior.Never,
	Parent = widget,
})

local page = frame({ Name = "Page", Size = UDim2.new(1, 0, 0, MIN_PAGE_H), Parent = scroller })
addPadding(page, PAD, PAD, PAD, PAD)

-- Header (status) -------------------------------------------------------------------------

local header = frame({ Name = "Header", Size = UDim2.new(1, 0, 0, HEADER_H), Parent = page })
addRow(header, 8)

local ring = frame({
	Name = "StatusRing",
	Size = UDim2.fromOffset(14, 14),
	BackgroundColor3 = C.idle,
	BackgroundTransparency = RING_TRANSPARENCY,
	LayoutOrder = 1,
	Parent = header,
})
addCorner(ring, 7)
local dot = frame({
	Name = "Dot",
	AnchorPoint = Vector2.new(0.5, 0.5),
	Position = UDim2.fromScale(0.5, 0.5),
	Size = UDim2.fromOffset(6, 6),
	BackgroundColor3 = C.idle,
	Parent = ring,
})
addCorner(dot, 3)

local titleLabel = label({
	Name = "Title",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 18),
	FontFace = FONT_BOLD,
	TextSize = 14,
	TextTruncate = Enum.TextTruncate.AtEnd,
	LayoutOrder = 2,
	Parent = header,
})
local titleConstraint: UISizeConstraint = create("UISizeConstraint", { Parent = titleLabel })

local projectLabel = label({
	Name = "Project",
	Size = UDim2.fromOffset(0, 16),
	FontFace = FONT_MONO,
	TextColor3 = C.muted,
	TextTruncate = Enum.TextTruncate.AtEnd,
	LayoutOrder = 3,
	Parent = header,
})
addFill(projectLabel)

local gearButton = makeIconButton(header, "Settings", ICON_GEAR, 15, 4)

-- Header (settings) -----------------------------------------------------------------------

local settingsHeader = frame({ Name = "SettingsHeader", Size = UDim2.new(1, 0, 0, HEADER_H), Visible = false, Parent = page })
local settingsHeaderRow = frame({ Position = UDim2.fromOffset(-4, 0), Size = UDim2.new(1, 4, 1, 0), Parent = settingsHeader })
addRow(settingsHeaderRow, 4)
local backButton = makeIconButton(settingsHeaderRow, "Back", ICON_BACK, 16, 1)
backButton.image.ImageColor3 = C.text
label({
	Name = "Title",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 18),
	FontFace = FONT_BOLD,
	TextSize = 14,
	Text = "Settings",
	LayoutOrder = 2,
	Parent = settingsHeaderRow,
})

-- Card shell: 1px #262626 border drawn as an inset so the box is exact ------------------

local CARD_TOP = HEADER_H + GAP
local CARD_BOTTOM = BUTTON_H + GAP

local cardBorder = frame({
	Name = "Card",
	Position = UDim2.fromOffset(0, CARD_TOP),
	Size = UDim2.new(1, 0, 1, -(CARD_TOP + CARD_BOTTOM)),
	BackgroundColor3 = C.border,
	Parent = page,
})
addCorner(cardBorder, CARD_RADIUS)
local card = frame({
	Name = "Surface",
	Position = UDim2.fromOffset(1, 1),
	Size = UDim2.new(1, -2, 1, -2),
	BackgroundColor3 = C.bg,
	Parent = cardBorder,
})
addCorner(card, CARD_RADIUS - 1)

local cardTop = frame({ Name = "Top", Size = UDim2.new(1, 0, 1, -STRIP_H), Parent = card })

local strip = frame({
	Name = "Strip",
	AnchorPoint = Vector2.new(0, 1),
	Position = UDim2.fromScale(0, 1),
	Size = UDim2.new(1, 0, 0, STRIP_H),
	BackgroundColor3 = C.strip,
	Parent = card,
})
addCorner(strip, CARD_RADIUS - 1)
frame({ Name = "SquareTop", Size = UDim2.new(1, 0, 0, CARD_RADIUS), BackgroundColor3 = C.strip, ZIndex = 0, Parent = strip })
hline(strip)

local function stripBody(name: string, className: string?): GuiObject
	local body: GuiObject = create(className or "Frame", {
		Name = name,
		Position = UDim2.fromOffset(PAD, 1),
		Size = UDim2.new(1, -PAD * 2, 1, -1),
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		ZIndex = 2,
		Visible = false,
		Parent = strip,
	})
	if className == "TextButton" then
		local button = body :: TextButton
		button.Text = ""
		button.AutoButtonColor = false
	end
	addRow(body, GAP)
	return body
end

local function stripCaption(parent: Instance, text: string)
	label({
		Name = "Caption",
		AutomaticSize = Enum.AutomaticSize.X,
		Size = UDim2.fromOffset(0, 16),
		TextColor3 = C.muted,
		Text = text,
		LayoutOrder = 1,
		ZIndex = 2,
		Parent = parent,
	})
end

-- Cells (label over value) ----------------------------------------------------------------

type Cell = { root: TextButton, caption: TextLabel, stack: Frame }

local function makeCell(parent: Instance, name: string, caption: string, divider: boolean): Cell
	local root: TextButton = create("TextButton", {
		Name = name,
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		AutoButtonColor = false,
		Text = "",
		Parent = parent,
	})
	if divider then
		vline(root)
	end
	local stack = frame({
		Name = "Stack",
		AnchorPoint = Vector2.new(0, 0.5),
		Position = UDim2.new(0, PAD + (if divider then 1 else 0), 0.5, 0),
		Size = UDim2.new(1, -(PAD * 2 + (if divider then 1 else 0)), 0, 38),
		Parent = root,
	})
	local captionLabel = label({
		Name = "Caption",
		Size = UDim2.new(1, 0, 0, 16),
		TextColor3 = C.muted,
		Text = caption,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Parent = stack,
	})
	return { root = root, caption = captionLabel, stack = stack }
end

-- Address (Offline / Connecting / Can't connect) -----------------------------------------

local addressTop = frame({ Name = "Address", Size = UDim2.fromScale(1, 1), Parent = cardTop })

local hostCell = makeCell(addressTop, "Host", "Host", false)
hostCell.root.Size = UDim2.new(1, -PORT_COL_W, 1, 0)
local hostInput = textInput({
	Name = "HostInput",
	Position = UDim2.fromOffset(0, 18),
	Size = UDim2.new(1, 0, 0, 20),
	PlaceholderText = DEFAULT_HOST,
	Text = currentHost,
	Parent = hostCell.stack,
})

local portCell = makeCell(addressTop, "Port", "Port", true)
portCell.root.Position = UDim2.new(1, -PORT_COL_W, 0, 0)
portCell.root.Size = UDim2.new(0, PORT_COL_W, 1, 0)
local portInput = textInput({
	Name = "PortInput",
	Position = UDim2.fromOffset(0, 18),
	Size = UDim2.new(1, 0, 0, 20),
	PlaceholderText = tostring(DEFAULT_PORT),
	Text = tostring(currentPort),
	Parent = portCell.stack,
})

-- Stats (Connected) -----------------------------------------------------------------------

local statsTop = frame({ Name = "Stats", Size = UDim2.fromScale(1, 1), Visible = false, Parent = cardTop })

local function makeStat(name: string, caption: string, index: number): TextLabel
	local cell = makeCell(statsTop, name, caption, index > 0)
	cell.root.Position = UDim2.fromScale(index / 3, 0)
	cell.root.Size = UDim2.fromScale(1 / 3, 1)
	return label({
		Name = "Value",
		Position = UDim2.fromOffset(0, 18),
		Size = UDim2.new(1, 0, 0, 20),
		FontFace = FONT_MONO_MEDIUM,
		TextSize = 16,
		RichText = true,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Text = "—",
		Parent = cell.stack,
	})
end

local instancesValue = makeStat("Instances", "Instances", 0)
local tagsValue = makeStat("Tags", "Tags", 1)
local lastSyncValue = makeStat("LastSync", "Last sync", 2)

-- Strip · Run `rogrid dev` (read-only, selectable; Studio plugins can't write the clipboard)

local runStrip = stripBody("RunStrip")
stripCaption(runStrip, "Run")
local commandFrame = frame({ Name = "Command", Size = UDim2.fromOffset(0, 16), LayoutOrder = 2, ZIndex = 2, Parent = runStrip })
addFill(commandFrame)
addRow(commandFrame, 7)
label({
	Name = "Prompt",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 16),
	FontFace = FONT_MONO,
	TextSize = 11.5,
	TextColor3 = C.faint,
	Text = "$",
	LayoutOrder = 1,
	ZIndex = 2,
	Parent = commandFrame,
})
local commandBox = textInput({
	Name = "CommandText",
	Size = UDim2.fromOffset(0, 16),
	FontFace = FONT_MONO,
	TextSize = 11.5,
	Text = "rogrid dev",
	TextEditable = false,
	LayoutOrder = 2,
	ZIndex = 2,
	Parent = commandFrame,
})
addFill(commandBox)
local copyHint = label({
	Name = "CopyHint",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 16),
	TextSize = 11,
	TextColor3 = C.faint,
	Text = "Ctrl+C",
	LayoutOrder = 3,
	ZIndex = 2,
	Parent = runStrip,
})

-- Strip · Connecting status + spinner

local statusStrip = stripBody("StatusStrip")
stripCaption(statusStrip, "Status")
local statusText = label({
	Name = "Status",
	Size = UDim2.fromOffset(0, 16),
	FontFace = FONT_MONO,
	TextSize = 11.5,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Text = "Waiting for rogrid dev",
	LayoutOrder = 2,
	ZIndex = 2,
	Parent = statusStrip,
})
addFill(statusText)
local spinner = frame({ Name = "Spinner", Size = UDim2.fromOffset(14, 14), LayoutOrder = 3, ZIndex = 2, Parent = statusStrip })
local function spinnerRing(color: Color3): Frame
	local f = frame({
		AnchorPoint = Vector2.new(0.5, 0.5),
		Position = UDim2.fromScale(0.5, 0.5),
		Size = UDim2.fromOffset(10, 10),
		ZIndex = 2,
		Parent = spinner,
	})
	addCorner(f, 5)
	create("UIStroke", { Color = color, Thickness = 1.5, Parent = f })
	return f
end
spinnerRing(C.border)
local spinnerArc = spinnerRing(C.amber)
local spinnerGradient: UIGradient = create("UIGradient", {
	Transparency = NumberSequence.new({
		NumberSequenceKeypoint.new(0, 1),
		NumberSequenceKeypoint.new(0.6, 1),
		NumberSequenceKeypoint.new(0.85, 0),
		NumberSequenceKeypoint.new(1, 0),
	}),
	Parent = spinnerArc:FindFirstChildOfClass("UIStroke"),
})
local spinnerTween = TweenService:Create(
	spinnerGradient,
	TweenInfo.new(0.9, Enum.EasingStyle.Linear, Enum.EasingDirection.InOut, -1),
	{ Rotation = 360 }
)

-- Strip · Stream Output to terminal (Connected)

local streamStrip = stripBody("StreamStrip", "TextButton")
local streamLabel = label({
	Name = "Label",
	Size = UDim2.fromOffset(0, 16),
	Text = "Stream Output to terminal",
	TextTruncate = Enum.TextTruncate.AtEnd,
	LayoutOrder = 1,
	ZIndex = 2,
	Parent = streamStrip,
})
addFill(streamLabel)
local streamToggle = makeToggle(streamStrip, 2)
streamToggle.track.ZIndex = 2
streamToggle.thumb.ZIndex = 2

-- Settings card: three equal rows --------------------------------------------------------

local settingsRows = frame({ Name = "SettingsRows", Size = UDim2.fromScale(1, 1), Visible = false, Parent = card })

local function settingsRow(name: string, index: number, text: string, clickable: boolean): GuiObject
	local row: GuiObject = create(if clickable then "TextButton" else "Frame", {
		Name = name,
		Position = UDim2.fromScale(0, index / 3),
		Size = UDim2.fromScale(1, 1 / 3),
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		Parent = settingsRows,
	})
	if clickable then
		local button = row :: TextButton
		button.Text = ""
		button.AutoButtonColor = false
	end
	if index > 0 then
		hline(row)
	end
	local body = frame({ Name = "Body", Position = UDim2.fromOffset(PAD, 0), Size = UDim2.new(1, -PAD * 2, 1, 0), Parent = row })
	addRow(body, GAP)
	local rowLabel = label({
		Name = "Label",
		Size = UDim2.fromOffset(0, 16),
		FontFace = FONT_MEDIUM,
		TextSize = 13,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Text = text,
		LayoutOrder = 1,
		Parent = body,
	})
	addFill(rowLabel)
	return body
end

local serverBody = settingsRow("Server", 0, "Server", false)
local serverPill = frame({
	Name = "Endpoint",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 22),
	BackgroundColor3 = C.strip,
	LayoutOrder = 2,
	Parent = serverBody,
})
addCorner(serverPill, RADIUS - 1)
create("UIStroke", { Color = C.borderStrong, Thickness = 1, Parent = serverPill })
addPadding(serverPill, 0, 7, 0, 7)
addRow(serverPill, 0)
local settingsHostInput = textInput({
	Name = "HostInput",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 16),
	FontFace = FONT_MONO,
	TextSize = 12,
	TextXAlignment = Enum.TextXAlignment.Right,
	PlaceholderText = DEFAULT_HOST,
	Text = currentHost,
	LayoutOrder = 1,
	Parent = serverPill,
})
local settingsHostConstraint: UISizeConstraint = create("UISizeConstraint", {
	MinSize = Vector2.new(12, 16),
	MaxSize = Vector2.new(140, 16),
	Parent = settingsHostInput,
})
label({
	Name = "Colon",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 16),
	FontFace = FONT_MONO,
	TextColor3 = C.faint,
	Text = ":",
	LayoutOrder = 2,
	Parent = serverPill,
})
local settingsPortInput = textInput({
	Name = "PortInput",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 16),
	FontFace = FONT_MONO,
	TextSize = 12,
	PlaceholderText = tostring(DEFAULT_PORT),
	Text = tostring(currentPort),
	LayoutOrder = 3,
	Parent = serverPill,
})
create("UISizeConstraint", { MinSize = Vector2.new(12, 16), MaxSize = Vector2.new(48, 16), Parent = settingsPortInput })

local autoBody = settingsRow("AutoConnect", 1, "Connect when Studio opens", true)
local autoToggle = makeToggle(autoBody, 2)
local streamBody = settingsRow("StreamOutput", 2, "Stream Output to terminal", true)
local settingsStreamToggle = makeToggle(streamBody, 2)

-- Actions ---------------------------------------------------------------------------------

local actions = frame({
	Name = "Actions",
	AnchorPoint = Vector2.new(0, 1),
	Position = UDim2.fromScale(0, 1),
	Size = UDim2.new(1, 0, 0, BUTTON_H),
	Parent = page,
})
addRow(actions, 8)

local secondaryButton = makeButton(actions, "Secondary", "secondary", 1)
local primaryButton = makeButton(actions, "Primary", "primary", 2)
addFill(secondaryButton.root)
addFill(primaryButton.root)

------------------------------------------------------------------------------------------
-- State -> visuals
------------------------------------------------------------------------------------------

local themeApplied = false
local dotPulse: Tween? = nil
local spinning = false
local focusedCell: Cell? = nil
local hoveredCell: Cell? = nil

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

local SMALL_MUTED = `<font size="12" color="#8F8F8F">%s</font>`

local function formatLastSync(): string
	if lastSyncAt == nil then
		return "—"
	end
	local elapsed = math.max(0, os.clock() - (lastSyncAt :: number))
	if elapsed < 2 then
		return `<font size="13">just now</font>`
	end
	local value: string
	if elapsed < 60 then
		value = `{math.floor(elapsed)}s`
	elseif elapsed < 3600 then
		value = `{math.floor(elapsed / 60)}m`
	else
		value = `{math.floor(elapsed / 3600)}h`
	end
	return `{value} {string.format(SMALL_MUTED, "ago")}`
end

local function updateLastSync()
	lastSyncValue.Text = formatLastSync()
end

local function canEditAddress(): boolean
	return connectionState ~= "connecting"
end

local function styleCells()
	local editable = canEditAddress()
	for _, cell in { hostCell, portCell } do
		local color = C.muted
		if editable and focusedCell == cell then
			color = C.text
		elseif editable and hoveredCell == cell then
			color = C.mutedHover
		end
		setProps(cell.caption, { TextColor3 = color }, themeApplied)
	end
end

local function setStatus(color: Color3, ringTransparency: number, pulse: boolean, animate: boolean)
	setProps(ring, { BackgroundColor3 = color }, animate)
	ring.BackgroundTransparency = ringTransparency
	setProps(dot, { BackgroundColor3 = color }, animate)
	if pulse then
		if dotPulse == nil then
			dot.BackgroundTransparency = 0
			local tween = TweenService:Create(
				dot,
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
		dot.BackgroundTransparency = 0
	end
end

local function setSpinning(on: boolean)
	if on == spinning then
		return
	end
	spinning = on
	if on then
		spinnerGradient.Rotation = 0
		spinnerTween:Play()
	else
		spinnerTween:Cancel()
	end
end

-- Give the title its natural width but never let it push the gear out of the row.
local function layoutHeader()
	-- ring + gap, gap + (flexible project label) + gap, gear
	local available = header.AbsoluteSize.X - (14 + 8) - (8 + 8 + HEADER_H)
	titleConstraint.MaxSize = Vector2.new(math.max(0, available), 18)
	settingsHostConstraint.MaxSize = Vector2.new(math.max(12, math.floor(card.AbsoluteSize.X * 0.42)), 16)
end

-- Fill the pane; only scroll when docked shorter than the minimum layout height.
local function layoutPage()
	local height = math.max(scroller.AbsoluteSize.Y, MIN_PAGE_H)
	page.Size = UDim2.new(1, 0, 0, height)
	scroller.CanvasSize = UDim2.fromOffset(0, height)
end

local function applyState(animate: boolean)
	local anim = animate and themeApplied
	local connected = connectionState == "connected"
	local connecting = connectionState == "connecting"
	local failed = connectionState == "disconnected" and connectFailed

	-- Which screen
	header.Visible = not settingsOpen
	settingsHeader.Visible = settingsOpen
	cardTop.Visible = not settingsOpen
	strip.Visible = not settingsOpen
	settingsRows.Visible = settingsOpen
	addressTop.Visible = not connected
	statsTop.Visible = connected
	runStrip.Visible = connectionState == "disconnected"
	statusStrip.Visible = connecting
	streamStrip.Visible = connected
	setSpinning(connecting and not settingsOpen)

	-- Header
	if connected then
		titleLabel.Text = "Connected"
		projectLabel.Text = `· {connectedProject or "RoGrid"}`
		setStatus(C.green, RING_TRANSPARENCY, false, anim)
	elseif connecting then
		titleLabel.Text = "Connecting…"
		projectLabel.Text = ""
		setStatus(C.amber, RING_TRANSPARENCY, true, anim)
	elseif failed then
		titleLabel.Text = if failedHost == DEFAULT_HOST
			then `No server on port {failedPort}`
			else `No server at {failedHost}:{failedPort}`
		projectLabel.Text = ""
		setStatus(C.red, RING_TRANSPARENCY_RED, false, anim)
	else
		titleLabel.Text = "Not connected"
		projectLabel.Text = ""
		setStatus(C.idle, RING_TRANSPARENCY, false, anim)
	end
	titleLabel.TextColor3 = C.text

	-- Address inputs (locked + dimmed while connecting)
	local editable = canEditAddress()
	for _, box in { hostInput, portInput, settingsHostInput, settingsPortInput } do
		box.TextEditable = editable
		box.TextColor3 = if editable then C.text else C.faint
		if not editable and box:IsFocused() then
			box:ReleaseFocus()
		end
	end
	styleCells()

	-- Stats
	instancesValue.Text = if syncInFlight and lastNodeCount == nil then "…" else formatCount(lastNodeCount)
	tagsValue.Text = if syncInFlight and lastTagCount == nil then "…" else formatCount(lastTagCount)
	updateLastSync()

	-- Toggles
	styleToggle(streamToggle, streamOutput, anim)
	styleToggle(settingsStreamToggle, streamOutput, anim)
	styleToggle(autoToggle, autoConnect, anim)

	-- Actions
	local showSecondary = not settingsOpen and (connected or connecting)
	local showPrimary = settingsOpen or not connecting
	secondaryButton.root.Visible = showSecondary
	primaryButton.root.Visible = showPrimary
	secondaryButton.text.Text = if connected then "Disconnect" else "Cancel"
	if settingsOpen then
		primaryButton.text.Text = "Done"
		primaryButton.icon.Visible = false
	elseif connected then
		primaryButton.text.Text = if syncInFlight then "Syncing…" else "Sync now"
		primaryButton.icon.Visible = true
	elseif failed then
		primaryButton.text.Text = "Try again"
		primaryButton.icon.Visible = true
	else
		primaryButton.text.Text = "Connect"
		primaryButton.icon.Visible = false
	end
	styleButton(primaryButton, anim)
	styleButton(secondaryButton, anim)

	themeApplied = true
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
	applyState(true)
	local snapshot, nodeCount = buildWorldSnapshot()
	local ok = postJson(`{baseUrl(activeHost, activePort)}/v1/world`, snapshot)
	syncInFlight = false
	if ok and connectionState == "connected" then
		lastNodeCount = nodeCount
		lastTagCount = #snapshot.tags
		lastSyncAt = os.clock()
	end
	applyState(true)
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

------------------------------------------------------------------------------------------
-- Connection lifecycle
------------------------------------------------------------------------------------------

local function resetTelemetry()
	lastNodeCount = nil
	lastTagCount = nil
	lastSyncAt = nil
	syncInFlight = false
end

-- Re-renders "Last sync" once a second while connected; a new generation stops the old loop.
local function startSyncTicker()
	tickerGeneration += 1
	local gen = tickerGeneration
	task.spawn(function()
		while not unloading and gen == tickerGeneration and connectionState == "connected" do
			task.wait(SYNC_TICK_SECONDS)
			if unloading or gen ~= tickerGeneration or connectionState ~= "connected" then
				break
			end
			updateLastSync()
		end
	end)
end

local function stopSyncTicker()
	tickerGeneration += 1
end

local function applyStreaming()
	if connectionState == "connected" and streamOutput and not unloading then
		logStreamer.start()
	else
		logStreamer.stop()
	end
end

local function disconnect()
	connectAttempt += 1
	connectionState = "disconnected"
	connectFailed = false
	connectedProject = nil
	worldSyncGeneration += 1
	stopSyncTicker()
	clearWorldConnections()
	logStreamer.stop()
	plugin:SetSetting(SETTING_ACTIVE, false)
	resetTelemetry()
	applyState(true)
end

local function commitHost(raw: string): boolean
	local host = sanitizeHost(raw)
	local changed = host ~= currentHost
	currentHost = host
	hostInput.Text = host
	settingsHostInput.Text = host
	plugin:SetSetting(SETTING_HOST, host)
	return changed
end

local function commitPort(raw: string): boolean
	local port = parsePort(raw)
	local changed = port ~= currentPort
	currentPort = port
	portInput.Text = tostring(port)
	settingsPortInput.Text = tostring(port)
	plugin:SetSetting(SETTING_PORT, port)
	return changed
end

local function connect(silent: boolean)
	if connectionState == "connecting" or unloading then
		return
	end
	commitHost(hostInput.Text)
	commitPort(portInput.Text)

	connectAttempt += 1
	local attempt = connectAttempt
	local host, port = currentHost, currentPort
	connectionState = "connecting"
	connectFailed = false
	applyState(true)

	local ok, projectName = pingServer(host, port)

	-- Cancelled, superseded, or unloaded while the request was in flight: ignore the result.
	if attempt ~= connectAttempt or connectionState ~= "connecting" or unloading then
		return
	end

	if not ok then
		connectionState = "disconnected"
		connectFailed = not silent
		failedHost, failedPort = host, port
		connectedProject = nil
		plugin:SetSetting(SETTING_ACTIVE, false)
		resetTelemetry()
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
	applyState(true)
	task.spawn(pushWorldSnapshot)
end

local function cancelConnect()
	if connectionState ~= "connecting" then
		return
	end
	connectAttempt += 1
	connectionState = "disconnected"
	connectFailed = false
	applyState(true)
end

local function setSettingsOpen(open: boolean)
	settingsOpen = open
	for _, box in { hostInput, portInput, settingsHostInput, settingsPortInput } do
		if box:IsFocused() then
			box:ReleaseFocus()
		end
	end
	applyState(true)
end

-- Enter in Host or Port: connect immediately (or reconnect if the endpoint changed).
local function connectFromInput(endpointChanged: boolean)
	if settingsOpen then
		setSettingsOpen(false)
	end
	if connectionState == "disconnected" then
		task.spawn(connect, false)
	elseif connectionState == "connected" and endpointChanged then
		disconnect()
		task.spawn(connect, false)
	end
end

local function setStreamOutput(on: boolean)
	streamOutput = on
	plugin:SetSetting(SETTING_STREAM_OUTPUT, on)
	applyStreaming()
	applyState(true)
end

------------------------------------------------------------------------------------------
-- Events
------------------------------------------------------------------------------------------

scroller:GetPropertyChangedSignal("AbsoluteSize"):Connect(layoutPage)
header:GetPropertyChangedSignal("AbsoluteSize"):Connect(layoutHeader)

toggleButton.Click:Connect(function()
	widget.Enabled = not widget.Enabled
end)

widget:GetPropertyChangedSignal("Enabled"):Connect(function()
	toggleButton:SetActive(widget.Enabled)
end)

-- Host / Port cells: whole cell focuses its input; caption brightens on hover / focus.
local function bindAddressInput(cell: Cell?, box: TextBox, commit: (string) -> boolean)
	if cell then
		local c = cell :: Cell
		c.root.MouseEnter:Connect(function()
			hoveredCell = c
			styleCells()
		end)
		c.root.MouseLeave:Connect(function()
			if hoveredCell == c then
				hoveredCell = nil
			end
			styleCells()
		end)
		c.root.MouseButton1Click:Connect(function()
			if canEditAddress() then
				box:CaptureFocus()
			end
		end)
	end
	box.Focused:Connect(function()
		if not canEditAddress() then
			box:ReleaseFocus()
			return
		end
		focusedCell = cell
		styleCells()
	end)
	box.FocusLost:Connect(function(enterPressed: boolean)
		if cell and focusedCell == cell then
			focusedCell = nil
		end
		local changed = commit(box.Text)
		if connectionState == "disconnected" and changed then
			connectFailed = false
		end
		applyState(true)
		if enterPressed and canEditAddress() then
			connectFromInput(changed)
		end
	end)
end

bindAddressInput(hostCell, hostInput, commitHost)
bindAddressInput(portCell, portInput, commitPort)
bindAddressInput(nil, settingsHostInput, commitHost)
bindAddressInput(nil, settingsPortInput, commitPort)

-- Select the whole command on focus so Ctrl+C copies it in one go.
commandBox.Focused:Connect(function()
	commandBox.CursorPosition = #commandBox.Text + 1
	commandBox.SelectionStart = 1
	copyHint.TextColor3 = C.muted
end)
commandBox.FocusLost:Connect(function()
	commandBox.Text = "rogrid dev"
	copyHint.TextColor3 = C.faint
end)

bindButton(primaryButton, function()
	if settingsOpen then
		setSettingsOpen(false)
	elseif connectionState == "connected" then
		if not syncInFlight then
			task.spawn(pushWorldSnapshot)
		end
	elseif connectionState == "disconnected" then
		task.spawn(connect, false)
	end
end)

bindButton(secondaryButton, function()
	if connectionState == "connecting" then
		cancelConnect()
	elseif connectionState == "connected" then
		disconnect()
	end
end)

gearButton.root.MouseButton1Click:Connect(function()
	setSettingsOpen(true)
end)
gearButton.root.MouseEnter:Connect(function()
	setProps(gearButton.image, { ImageColor3 = C.text }, true)
end)
gearButton.root.MouseLeave:Connect(function()
	setProps(gearButton.image, { ImageColor3 = C.muted }, true)
end)

backButton.root.MouseButton1Click:Connect(function()
	setSettingsOpen(false)
end)

local streamButton = streamStrip :: TextButton
streamButton.MouseButton1Click:Connect(function()
	setStreamOutput(not streamOutput)
end)
streamButton.MouseEnter:Connect(function()
	setProps(streamLabel, { TextColor3 = C.textHover }, true)
end)
streamButton.MouseLeave:Connect(function()
	setProps(streamLabel, { TextColor3 = C.text }, true)
end)

local autoRow = autoBody.Parent :: TextButton
autoRow.MouseButton1Click:Connect(function()
	autoConnect = not autoConnect
	plugin:SetSetting(SETTING_AUTO_CONNECT, autoConnect)
	applyState(true)
end)

local streamRow = streamBody.Parent :: TextButton
streamRow.MouseButton1Click:Connect(function()
	setStreamOutput(not streamOutput)
end)

plugin.Unloading:Connect(function()
	unloading = true
	setSpinning(false)
	setStatus(C.idle, RING_TRANSPARENCY, false, false)
	disconnect()
end)

applyState(false)
layoutPage()
if autoConnect then
	task.defer(function()
		connect(true)
	end)
end
