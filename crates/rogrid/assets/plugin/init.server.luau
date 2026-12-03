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
local ICON_GEAR = "rbxasset://textures/ui/Settings/MenuBarIcons/GameSettingsTab@2x.png"
local ICON_BACK = "rbxasset://textures/ui/MenuBar/arrow_left.png"
local ICON_REFRESH = "rbxasset://textures/ui/ResetIcon.png"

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

local function postJson(url: string, payload: any): boolean
	local encodeOk, encoded = pcall(HttpService.JSONEncode, HttpService, payload)
	if not encodeOk then
		return false
	end
	local reqOk, res = pcall(HttpService.RequestAsync, HttpService, {
		Url = url,
		Method = "POST",
		Headers = { ["Content-Type"] = "application/json" },
		Body = encoded,
	})
	return reqOk and res.Success
end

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
	local projectName = if type(data.projectName) == "string" then data.projectName else "RoGrid"
	return true, projectName
end

local function createLogStreamer(getBaseUrl: () -> string, isActive: () -> boolean)
	local queue: { LogEntryPayload } = {}
	local messageConn: RBXScriptConnection? = nil
	local flushing = false
	local running = false
	local generation = 0

	local function flushNow()
		if flushing or #queue == 0 or not isActive() then
			return
		end
		flushing = true
		local count = math.min(#queue, MAX_LOG_BATCH)
		local batch = table.create(count) :: { LogEntryPayload }
		for i = 1, count do
			batch[i] = queue[i]
		end
		local remaining = #queue - count
		for i = 1, remaining do
			queue[i] = queue[i + count]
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
		generation += 1
		local gen = generation
		messageConn = LogService.MessageOut:Connect(function(message: string, messageType: Enum.MessageType)
			if not running then
				return
			end
			if #queue >= MAX_LOG_QUEUE then
				table.remove(queue, 1)
			end
			table.insert(queue, { message = message, level = mapMessageType(messageType) })
		end)
		task.spawn(function()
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
		if messageConn then
			messageConn:Disconnect()
			messageConn = nil
		end
		table.clear(queue)
	end

	return { start = start, stop = stop }
end

-- Play Solo / Run mode: only stream Studio logs when Edit mode is connected and streaming is enabled.
if RunService:IsRunning() then
	if plugin:GetSetting(SETTING_ACTIVE) ~= true or plugin:GetSetting(SETTING_STREAM_OUTPUT) == false then
		return
	end
	local host = sanitizeHost(plugin:GetSetting(SETTING_HOST))
	local port = parsePort(plugin:GetSetting(SETTING_PORT))
	if not pingServer(host, port) then
		return
	end
	local url = baseUrl(host, port)
	local streamer = createLogStreamer(function()
		return url
	end, function()
		return true
	end)
	streamer.start()
	plugin.Unloading:Connect(streamer.stop)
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
local unloading = false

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
local syncPending = false
local tickerGeneration = 0
local settingsOpen = false

local logStreamer = createLogStreamer(function()
	return baseUrl(activeHost, activePort)
end, function()
	return connectionState == "connected" and streamOutput
end)

--------------------------------------------------------------------------------
-- Theme tokens & fonts
--------------------------------------------------------------------------------

local C = {
	bg = Color3.fromHex("#0A0A0A"),
	strip = Color3.fromHex("#111111"),
	border = Color3.fromHex("#262626"),
	borderStrong = Color3.fromHex("#2E2E2E"),
	borderHover = Color3.fromHex("#3A3A3A"),
	hover = Color3.fromHex("#1A1A1A"),
	press = Color3.fromHex("#202020"),
	text = Color3.fromHex("#EDEDED"),
	textHover = Color3.fromHex("#FFFFFF"),
	muted = Color3.fromHex("#8F8F8F"),
	mutedHover = Color3.fromHex("#A8A8A8"),
	faint = Color3.fromHex("#6B6B6B"),
	primaryHover = Color3.fromHex("#FFFFFF"),
	primaryPress = Color3.fromHex("#D4D4D4"),
	green = Color3.fromHex("#50E3C2"),
	amber = Color3.fromHex("#F5A623"),
	red = Color3.fromHex("#E5484D"),
	idle = Color3.fromHex("#8F8F8F"),
	toggleOff = Color3.fromHex("#2E2E2E"),
}

local RING_ALPHA = 1 - 0x29 / 255
local RING_ALPHA_RED = 1 - 0x2E / 255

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
local FONT_MONO = Font.new(MONO_FAMILY, Enum.FontWeight.Regular)
local FONT_MONO_MEDIUM = Font.new(MONO_FAMILY, Enum.FontWeight.Medium)

local PAD = 14
local GAP = 12
local HEADER_H = 28
local BUTTON_H = 36
local STRIP_H = 44
local PORT_COL_W = 114
local RADIUS = 6
local CARD_RADIUS = 8
local MIN_PAGE_W = 340
local MAX_PAGE_W = 460
local MIN_PAGE_H = 244
local MAX_PAGE_H = 256
local FULL_BREAKPOINT_H = 236
local MEDIUM_BREAKPOINT_H = 172
local COMPACT_PAGE_H = 94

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

local function addStroke(parent: Instance, color: Color3, thickness: number?): UIStroke
	return make("UIStroke", {
		Color = color,
		Thickness = thickness or 1,
		ApplyStrokeMode = Enum.ApplyStrokeMode.Border,
		Parent = parent,
	})
end

local function addRow(parent: Instance, gap: number, align: Enum.HorizontalAlignment?)
	make("UIListLayout", {
		FillDirection = Enum.FillDirection.Horizontal,
		Padding = UDim.new(0, gap),
		SortOrder = Enum.SortOrder.LayoutOrder,
		VerticalAlignment = Enum.VerticalAlignment.Center,
		HorizontalAlignment = align or Enum.HorizontalAlignment.Left,
		Parent = parent,
	})
end

local function addFill(parent: Instance)
	make("UIFlexItem", { FlexMode = Enum.UIFlexMode.Fill, Parent = parent })
end

local function makeLabel(props: { [string]: any }): TextLabel
	local merged: { [string]: any } = {
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		FontFace = FONT_REGULAR,
		TextSize = 13,
		TextColor3 = C.text,
		TextXAlignment = Enum.TextXAlignment.Left,
		TextYAlignment = Enum.TextYAlignment.Center,
	}
	for k, v in props do
		merged[k] = v
	end
	return make("TextLabel", merged)
end

local function makeInput(props: { [string]: any }): TextBox
	local merged: { [string]: any } = {
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		ClearTextOnFocus = false,
		ClipsDescendants = true,
		FontFace = FONT_MONO_MEDIUM,
		TextSize = 16,
		TextColor3 = C.text,
		PlaceholderColor3 = C.faint,
		TextXAlignment = Enum.TextXAlignment.Left,
		TextYAlignment = Enum.TextYAlignment.Center,
	}
	for k, v in props do
		merged[k] = v
	end
	return make("TextBox", merged)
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
local THUMB_ON = UDim2.new(0, 16, 0.5, 0)

local function makeToggle(parent: Instance, layoutOrder: number): Toggle
	local track = makeFrame({
		Name = "Toggle",
		Size = UDim2.fromOffset(32, 18),
		BackgroundColor3 = C.text,
		LayoutOrder = layoutOrder,
		ZIndex = 2,
		Parent = parent,
	})
	addCorner(track, 9)
	local thumb = makeFrame({
		Name = "Thumb",
		AnchorPoint = Vector2.new(0, 0.5),
		Position = THUMB_ON,
		Size = UDim2.fromOffset(14, 14),
		BackgroundColor3 = C.bg,
		ZIndex = 2,
		Parent = track,
	})
	addCorner(thumb, 7)
	return { track = track, thumb = thumb }
end

local function styleToggle(toggle: Toggle, on: boolean, animate: boolean)
	setProps(toggle.track, { BackgroundColor3 = if on then C.text else C.toggleOff }, animate, TWEEN_SMOOTH)
	setProps(toggle.thumb, {
		Position = if on then THUMB_ON else THUMB_OFF,
		BackgroundColor3 = if on then C.bg else C.muted,
	}, animate, TWEEN_SMOOTH)
end

-- Action button
type ActionButton = {
	root: TextButton,
	flex: UIFlexItem,
	stroke: UIStroke?,
	icon: ImageLabel,
	text: TextLabel,
	primary: boolean,
	hovered: boolean,
	pressed: boolean,
}

local function setButtonCompact(btn: ActionButton, compact: boolean)
	btn.root.AutomaticSize = if compact then Enum.AutomaticSize.X else Enum.AutomaticSize.None
	btn.root.Size = UDim2.fromScale(0, 1)
	btn.flex.FlexMode = if compact then Enum.UIFlexMode.None else Enum.UIFlexMode.Fill
end

local function styleButton(btn: ActionButton, animate: boolean)
	if btn.primary then
		local fill = if btn.pressed then C.primaryPress elseif btn.hovered then C.primaryHover else C.text
		setProps(btn.root, { BackgroundColor3 = fill }, animate)
		btn.text.TextColor3 = C.bg
		btn.icon.ImageColor3 = C.bg
	else
		local fill = if btn.pressed then C.press elseif btn.hovered then C.hover else C.bg
		setProps(btn.root, { BackgroundColor3 = fill }, animate)
		if btn.stroke then
			setProps(btn.stroke, { Color = if btn.hovered then C.borderHover else C.borderStrong }, animate)
		end
		btn.text.TextColor3 = C.text
		btn.icon.ImageColor3 = C.text
	end
end

local function makeActionButton(parent: Instance, name: string, primary: boolean, layoutOrder: number, onClick: () -> ()): ActionButton
	local root: TextButton = make("TextButton", {
		Name = name,
		Size = UDim2.fromScale(0, 1),
		AutoButtonColor = false,
		BorderSizePixel = 0,
		BackgroundColor3 = if primary then C.text else C.bg,
		Text = "",
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(root, RADIUS)
	local flex: UIFlexItem = make("UIFlexItem", { FlexMode = Enum.UIFlexMode.Fill, Parent = root })
	make("UIPadding", { PaddingLeft = UDim.new(0, 14), PaddingRight = UDim.new(0, 14), Parent = root })
	addRow(root, 7, Enum.HorizontalAlignment.Center)
	local stroke = if primary then nil else addStroke(root, C.borderStrong, 1)

	local icon: ImageLabel = make("ImageLabel", {
		Size = UDim2.fromOffset(15, 13),
		BackgroundTransparency = 1,
		Image = ICON_REFRESH,
		ImageRectOffset = Vector2.new(0, 13),
		ImageRectSize = Vector2.new(32, 26),
		ScaleType = Enum.ScaleType.Fit,
		Visible = false,
		LayoutOrder = 1,
		Parent = root,
	})
	local text = makeLabel({
		AutomaticSize = Enum.AutomaticSize.X,
		Size = UDim2.fromOffset(0, 18),
		FontFace = FONT_MEDIUM,
		TextSize = 15,
		LayoutOrder = 2,
		Parent = root,
	})

	local btn: ActionButton = {
		root = root,
		flex = flex,
		stroke = stroke,
		icon = icon,
		text = text,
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

local function makeIconButton(
	parent: Instance,
	name: string,
	image: string,
	iconSize: number,
	iconColor: Color3,
	hoverColor: Color3?,
	layoutOrder: number,
	onClick: () -> ()
): ImageButton
	local root: ImageButton = make("ImageButton", {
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
	local img: ImageLabel = make("ImageLabel", {
		AnchorPoint = Vector2.new(0.5, 0.5),
		Position = UDim2.fromScale(0.5, 0.5),
		Size = UDim2.fromOffset(iconSize, iconSize),
		BackgroundTransparency = 1,
		Image = image,
		ImageColor3 = iconColor,
		ScaleType = Enum.ScaleType.Fit,
		Parent = root,
	})
	root.MouseEnter:Connect(function()
		setProps(root, { BackgroundTransparency = 0 }, true)
		if hoverColor then
			setProps(img, { ImageColor3 = hoverColor }, true)
		end
	end)
	root.MouseLeave:Connect(function()
		setProps(root, { BackgroundTransparency = 1 }, true)
		if hoverColor then
			setProps(img, { ImageColor3 = iconColor }, true)
		end
	end)
	root.MouseButton1Click:Connect(onClick)
	return root
end

--------------------------------------------------------------------------------
-- Toolbar, DockWidget & Layout
--------------------------------------------------------------------------------

local toolbar = plugin:CreateToolbar("RoGrid")
local toggleButton = toolbar:CreateButton("RoGridCompanion", "Toggle RoGrid Live Companion panel", TOOLBAR_ICON, "RoGrid")
toggleButton.ClickableWhenViewportHidden = true

local widget = plugin:CreateDockWidgetPluginGui(
	"RoGridCompanionWidget",
	DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Float, false, false, 368, 254, MIN_PAGE_W, MIN_PAGE_H)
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
	ScrollBarImageColor3 = Color3.fromRGB(82, 82, 82),
	VerticalScrollBarInset = Enum.ScrollBarInset.None,
	ElasticBehavior = Enum.ElasticBehavior.Never,
	Parent = widget,
})

local page = makeFrame({ Name = "Page", Size = UDim2.new(1, 0, 0, MIN_PAGE_H), Parent = scroller })
local pagePad: UIPadding = make("UIPadding", {
	PaddingTop = UDim.new(0, PAD),
	PaddingRight = UDim.new(0, PAD),
	PaddingBottom = UDim.new(0, PAD),
	PaddingLeft = UDim.new(0, PAD),
	Parent = page,
})

-- Forward declarations for callbacks referenced while constructing UI
local setSettingsOpen: (boolean) -> ()
local handlePrimaryClick: () -> ()
local handleSecondaryClick: () -> ()

-- Main Header
local header = makeFrame({ Name = "Header", Size = UDim2.new(1, 0, 0, HEADER_H), Parent = page })
addRow(header, 8)

local statusRing = makeFrame({
	Size = UDim2.fromOffset(16, 16),
	BackgroundColor3 = C.idle,
	BackgroundTransparency = RING_ALPHA,
	LayoutOrder = 1,
	Parent = header,
})
addCorner(statusRing, 8)
local statusDot = makeFrame({
	AnchorPoint = Vector2.new(0.5, 0.5),
	Position = UDim2.fromScale(0.5, 0.5),
	Size = UDim2.fromOffset(8, 8),
	BackgroundColor3 = C.idle,
	Parent = statusRing,
})
addCorner(statusDot, 4)

local titleLabel = makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 20),
	FontFace = FONT_BOLD,
	TextSize = 16,
	TextTruncate = Enum.TextTruncate.AtEnd,
	LayoutOrder = 2,
	Parent = header,
})
local titleConstraint: UISizeConstraint = make("UISizeConstraint", { Parent = titleLabel })

local projectLabel = makeLabel({
	Size = UDim2.fromOffset(0, 18),
	FontFace = FONT_MONO,
	TextColor3 = C.muted,
	TextTruncate = Enum.TextTruncate.AtEnd,
	LayoutOrder = 3,
	Parent = header,
})
addFill(projectLabel)

makeIconButton(header, "Settings", ICON_GEAR, 17, C.muted, C.text, 4, function()
	setSettingsOpen(true)
end)

-- Settings Header
local settingsHeader = makeFrame({ Name = "SettingsHeader", Size = UDim2.new(1, 0, 0, HEADER_H), Visible = false, Parent = page })
local settingsHeaderRow = makeFrame({ Position = UDim2.fromOffset(-4, 0), Size = UDim2.new(1, 4, 1, 0), Parent = settingsHeader })
addRow(settingsHeaderRow, 4)
makeIconButton(settingsHeaderRow, "Back", ICON_BACK, 17, C.text, nil, 1, function()
	setSettingsOpen(false)
end)
makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 20),
	FontFace = FONT_BOLD,
	TextSize = 16,
	Text = "Settings",
	LayoutOrder = 2,
	Parent = settingsHeaderRow,
})

-- Card shell
local CARD_TOP = HEADER_H + GAP
local CARD_BOTTOM = BUTTON_H + GAP
local card = makeFrame({
	Name = "Card",
	Position = UDim2.fromOffset(1, CARD_TOP + 1),
	Size = UDim2.new(1, -2, 1, -(CARD_TOP + CARD_BOTTOM + 2)),
	BackgroundColor3 = C.bg,
	Parent = page,
})
addCorner(card, CARD_RADIUS)
addStroke(card, C.border, 1)

local cardTop = makeFrame({ Name = "Top", Size = UDim2.new(1, 0, 1, -STRIP_H), Parent = card })

local strip = makeFrame({
	Name = "Strip",
	AnchorPoint = Vector2.new(0, 1),
	Position = UDim2.fromScale(0, 1),
	Size = UDim2.new(1, 0, 0, STRIP_H),
	BackgroundColor3 = C.strip,
	Parent = card,
})
addCorner(strip, CARD_RADIUS)
makeFrame({ Size = UDim2.new(1, 0, 0, CARD_RADIUS), BackgroundColor3 = C.strip, ZIndex = 0, Parent = strip })
makeFrame({ Size = UDim2.new(1, 0, 0, 1), BackgroundColor3 = C.border, ZIndex = 3, Parent = strip })

local function makeStripBody(name: string, clickable: boolean): GuiObject
	local body: GuiObject = make(if clickable then "TextButton" else "Frame", {
		Name = name,
		Position = UDim2.fromOffset(PAD, 1),
		Size = UDim2.new(1, -PAD * 2, 1, -1),
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		ZIndex = 2,
		Visible = false,
		Parent = strip,
	})
	if clickable then
		local btn = body :: TextButton
		btn.Text = ""
		btn.AutoButtonColor = false
	end
	addRow(body, GAP)
	return body
end

-- Cells (label over value)
type Cell = { root: TextButton, caption: TextLabel, stack: Frame }

local function makeCell(parent: Instance, name: string, caption: string, divider: boolean): Cell
	local root: TextButton = make("TextButton", {
		Name = name,
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		AutoButtonColor = false,
		Text = "",
		Parent = parent,
	})
	if divider then
		makeFrame({ Size = UDim2.new(0, 1, 1, 0), BackgroundColor3 = C.border, Parent = root })
	end
	local leftOffset = PAD + (if divider then 1 else 0)
	local stack = makeFrame({
		AnchorPoint = Vector2.new(0, 0.5),
		Position = UDim2.new(0, leftOffset, 0.5, 0),
		Size = UDim2.new(1, -(PAD + leftOffset), 0, 42),
		Parent = root,
	})
	local captionLabel = makeLabel({
		Size = UDim2.new(1, 0, 0, 17),
		TextColor3 = C.muted,
		Text = caption,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Parent = stack,
	})
	return { root = root, caption = captionLabel, stack = stack }
end

-- Address inputs (Offline / Connecting / Can't connect)
local addressTop = makeFrame({ Name = "Address", Size = UDim2.fromScale(1, 1), Parent = cardTop })

local hostCell = makeCell(addressTop, "Host", "Host", false)
hostCell.root.Size = UDim2.new(1, -PORT_COL_W, 1, 0)
local hostInput = makeInput({
	Position = UDim2.fromOffset(0, 20),
	Size = UDim2.new(1, 0, 0, 22),
	PlaceholderText = DEFAULT_HOST,
	Text = currentHost,
	Parent = hostCell.stack,
})

local portCell = makeCell(addressTop, "Port", "Port", true)
portCell.root.Position = UDim2.new(1, -PORT_COL_W, 0, 0)
portCell.root.Size = UDim2.new(0, PORT_COL_W, 1, 0)
local portInput = makeInput({
	Position = UDim2.fromOffset(0, 20),
	Size = UDim2.new(1, 0, 0, 22),
	PlaceholderText = tostring(DEFAULT_PORT),
	Text = tostring(currentPort),
	Parent = portCell.stack,
})

-- Connected stats (Instances / Tags / Last sync)
local statsTop = makeFrame({ Name = "Stats", Size = UDim2.fromScale(1, 1), Visible = false, Parent = cardTop })

local function makeStat(name: string, caption: string, index: number): TextLabel
	local cell = makeCell(statsTop, name, caption, index > 0)
	cell.root.Position = UDim2.fromScale(index / 3, 0)
	cell.root.Size = UDim2.fromScale(1 / 3, 1)
	return makeLabel({
		Position = UDim2.fromOffset(0, 20),
		Size = UDim2.new(1, 0, 0, 22),
		FontFace = FONT_MONO_MEDIUM,
		TextSize = 18,
		RichText = true,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Text = "—",
		Parent = cell.stack,
	})
end

local instancesValue = makeStat("Instances", "Instances", 0)
local tagsValue = makeStat("Tags", "Tags", 1)
local lastSyncValue = makeStat("LastSync", "Last sync", 2)

-- Strip 1: Offline / Error (`$ rogrid dev`, selectable for Ctrl+C)
local runStrip = makeStripBody("RunStrip", false)
makeLabel({ AutomaticSize = Enum.AutomaticSize.X, Size = UDim2.fromOffset(0, 18), TextColor3 = C.muted, Text = "Run", LayoutOrder = 1, ZIndex = 2, Parent = runStrip })
local commandFrame = makeFrame({ Size = UDim2.fromOffset(0, 18), LayoutOrder = 2, ZIndex = 2, Parent = runStrip })
addFill(commandFrame)
addRow(commandFrame, 6)
makeLabel({ AutomaticSize = Enum.AutomaticSize.X, Size = UDim2.fromOffset(0, 18), FontFace = FONT_MONO, TextSize = 14, TextColor3 = C.faint, Text = "$", LayoutOrder = 1, ZIndex = 2, Parent = commandFrame })
local commandBox = makeInput({ Size = UDim2.fromOffset(0, 18), FontFace = FONT_MONO, TextSize = 14, Text = "rogrid dev", TextEditable = false, LayoutOrder = 2, ZIndex = 2, Parent = commandFrame })
addFill(commandBox)
local copyHint = makeLabel({ AutomaticSize = Enum.AutomaticSize.X, Size = UDim2.fromOffset(0, 18), TextSize = 12, TextColor3 = C.faint, Text = "Ctrl+C", LayoutOrder = 3, ZIndex = 2, Parent = runStrip })

-- Strip 2: Connecting status + spinner
local statusStrip = makeStripBody("StatusStrip", false)
makeLabel({ AutomaticSize = Enum.AutomaticSize.X, Size = UDim2.fromOffset(0, 18), TextColor3 = C.muted, Text = "Status", LayoutOrder = 1, ZIndex = 2, Parent = statusStrip })
local statusText = makeLabel({ Size = UDim2.fromOffset(0, 18), FontFace = FONT_MONO, TextSize = 14, TextTruncate = Enum.TextTruncate.AtEnd, Text = "Waiting for rogrid dev", LayoutOrder = 2, ZIndex = 2, Parent = statusStrip })
addFill(statusText)

local spinner = makeFrame({ Size = UDim2.fromOffset(16, 16), LayoutOrder = 3, ZIndex = 2, Parent = statusStrip })
local function makeSpinnerRing(color: Color3): UIStroke
	local f = makeFrame({ AnchorPoint = Vector2.new(0.5, 0.5), Position = UDim2.fromScale(0.5, 0.5), Size = UDim2.fromOffset(12, 12), ZIndex = 2, Parent = spinner })
	addCorner(f, 6)
	return addStroke(f, color, 1.5)
end
makeSpinnerRing(C.border)
local spinnerArcStroke = makeSpinnerRing(C.amber)
local spinnerGradient: UIGradient = make("UIGradient", {
	Transparency = NumberSequence.new({
		NumberSequenceKeypoint.new(0, 1),
		NumberSequenceKeypoint.new(0.6, 1),
		NumberSequenceKeypoint.new(0.85, 0),
		NumberSequenceKeypoint.new(1, 0),
	}),
	Parent = spinnerArcStroke,
})
local spinnerTween = TweenService:Create(
	spinnerGradient,
	TweenInfo.new(0.9, Enum.EasingStyle.Linear, Enum.EasingDirection.InOut, -1),
	{ Rotation = 360 }
)

-- Strip 3: Connected ("Stream Output to terminal" toggle)
local streamStrip = makeStripBody("StreamStrip", true) :: TextButton
local streamLabel = makeLabel({ Size = UDim2.fromOffset(0, 18), TextSize = 14, Text = "Stream Output to terminal", TextTruncate = Enum.TextTruncate.AtEnd, LayoutOrder = 1, ZIndex = 2, Parent = streamStrip })
addFill(streamLabel)
local streamToggle = makeToggle(streamStrip, 2)

-- Settings rows (Server / Auto-connect / Stream Output)
local settingsRows = makeFrame({ Name = "SettingsRows", Size = UDim2.fromScale(1, 1), Visible = false, Parent = card })

local function makeSettingsRow(name: string, index: number, text: string, clickable: boolean): (GuiObject, Frame)
	local row: GuiObject = make(if clickable then "TextButton" else "Frame", {
		Name = name,
		Position = UDim2.fromScale(0, index / 3),
		Size = UDim2.fromScale(1, 1 / 3),
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		Parent = settingsRows,
	})
	if clickable then
		local btn = row :: TextButton
		btn.Text = ""
		btn.AutoButtonColor = false
	end
	if index > 0 then
		makeFrame({ Size = UDim2.new(1, 0, 0, 1), BackgroundColor3 = C.border, ZIndex = 3, Parent = row })
	end
	local body = makeFrame({ Position = UDim2.fromOffset(PAD, 0), Size = UDim2.new(1, -PAD * 2, 1, 0), Parent = row })
	addRow(body, GAP)
	local lbl = makeLabel({ Size = UDim2.fromOffset(0, 18), FontFace = FONT_MEDIUM, TextSize = 14, TextTruncate = Enum.TextTruncate.AtEnd, Text = text, LayoutOrder = 1, Parent = body })
	addFill(lbl)
	return row, body
end

local _, serverBody = makeSettingsRow("Server", 0, "Server", false)
local serverPill = makeFrame({ AutomaticSize = Enum.AutomaticSize.X, Size = UDim2.fromOffset(0, 26), BackgroundColor3 = C.strip, LayoutOrder = 2, Parent = serverBody })
addCorner(serverPill, RADIUS - 1)
addStroke(serverPill, C.borderStrong, 1)
make("UIPadding", { PaddingLeft = UDim.new(0, 8), PaddingRight = UDim.new(0, 8), Parent = serverPill })
addRow(serverPill, 0)

local settingsHostInput = makeInput({ AutomaticSize = Enum.AutomaticSize.X, Size = UDim2.fromOffset(0, 18), FontFace = FONT_MONO, TextSize = 13, TextXAlignment = Enum.TextXAlignment.Right, PlaceholderText = DEFAULT_HOST, Text = currentHost, LayoutOrder = 1, Parent = serverPill })
local settingsHostConstraint: UISizeConstraint = make("UISizeConstraint", { MinSize = Vector2.new(14, 18), MaxSize = Vector2.new(150, 18), Parent = settingsHostInput })
makeLabel({ AutomaticSize = Enum.AutomaticSize.X, Size = UDim2.fromOffset(0, 18), FontFace = FONT_MONO, TextSize = 13, TextColor3 = C.faint, Text = ":", LayoutOrder = 2, Parent = serverPill })
local settingsPortInput = makeInput({ AutomaticSize = Enum.AutomaticSize.X, Size = UDim2.fromOffset(0, 18), FontFace = FONT_MONO, TextSize = 13, PlaceholderText = tostring(DEFAULT_PORT), Text = tostring(currentPort), LayoutOrder = 3, Parent = serverPill })
make("UISizeConstraint", { MinSize = Vector2.new(14, 18), MaxSize = Vector2.new(56, 18), Parent = settingsPortInput })

local autoRowObj, autoBody = makeSettingsRow("AutoConnect", 1, "Connect when Studio opens", true)
local autoToggle = makeToggle(autoBody, 2)
local streamRowObj, streamBody = makeSettingsRow("StreamOutput", 2, "Stream Output to terminal", true)
local settingsStreamToggle = makeToggle(streamBody, 2)

-- Action bar
local actions = makeFrame({
	Name = "Actions",
	AnchorPoint = Vector2.new(0, 1),
	Position = UDim2.fromScale(0, 1),
	Size = UDim2.new(1, 0, 0, BUTTON_H),
	Parent = page,
})
addRow(actions, 8)

-- Compact summary pill (shown inside Actions when docked shorter than MEDIUM_BREAKPOINT_H)
local compactPill: TextButton = make("TextButton", {
	Name = "CompactSummary",
	Size = UDim2.fromScale(0, 1),
	AutoButtonColor = false,
	BorderSizePixel = 0,
	BackgroundColor3 = C.strip,
	Text = "",
	Visible = false,
	LayoutOrder = 0,
	Parent = actions,
})
addCorner(compactPill, RADIUS)
addFill(compactPill)
local compactPillStroke = addStroke(compactPill, C.border, 1)
make("UIPadding", { PaddingLeft = UDim.new(0, 12), PaddingRight = UDim.new(0, 12), Parent = compactPill })
local compactPillLabel = makeLabel({
	Size = UDim2.fromScale(1, 1),
	FontFace = FONT_MONO,
	TextSize = 13,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Parent = compactPill,
})
compactPill.MouseEnter:Connect(function()
	setProps(compactPillStroke, { Color = C.borderHover }, true)
end)
compactPill.MouseLeave:Connect(function()
	setProps(compactPillStroke, { Color = C.border }, true)
end)
compactPill.MouseButton1Click:Connect(function()
	setSettingsOpen(true)
end)

local secondaryButton = makeActionButton(actions, "Secondary", false, 1, function()
	handleSecondaryClick()
end)
local primaryButton = makeActionButton(actions, "Primary", true, 2, function()
	handlePrimaryClick()
end)

--------------------------------------------------------------------------------
-- State -> visuals
--------------------------------------------------------------------------------

local dotPulse: Tween? = nil
local spinning = false
local focusedCell: Cell? = nil
local hoveredCell: Cell? = nil

local function formatCount(n: number?): string
	if n == nil then
		return "—"
	end
	local formatted = tostring(math.floor(n)):reverse():gsub("(%d%d%d)", "%1,"):reverse()
	return if formatted:sub(1, 1) == "," then formatted:sub(2) else formatted
end

local function formatLastSync(): string
	if lastSyncAt == nil then
		return "—"
	end
	local elapsed = math.max(0, os.clock() - (lastSyncAt :: number))
	if elapsed < 2 then
		return `<font size="14">just now</font>`
	end
	local unit = if elapsed < 60
		then `{math.floor(elapsed)}s`
		elseif elapsed < 3600 then `{math.floor(elapsed / 60)}m`
		else `{math.floor(elapsed / 3600)}h`
	return `{unit} <font size="13" color="#8F8F8F">ago</font>`
end

local function canEditAddress(): boolean
	return connectionState ~= "connecting"
end

local function styleCells(animate: boolean)
	local editable = canEditAddress()
	for _, cell in { hostCell, portCell } do
		local color = if editable and focusedCell == cell
			then C.text
			elseif editable and hoveredCell == cell then C.mutedHover
			else C.muted
		setProps(cell.caption, { TextColor3 = color }, animate)
	end
end

local function setStatusLight(color: Color3, ringAlpha: number, pulse: boolean, animate: boolean)
	setProps(statusRing, { BackgroundColor3 = color }, animate)
	statusRing.BackgroundTransparency = ringAlpha
	setProps(statusDot, { BackgroundColor3 = color }, animate)
	if pulse then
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

type LayoutMode = "full" | "medium" | "compact"
local layoutMode: LayoutMode = "full"
local applyState: (boolean) -> ()

local function resolveLayoutMode(viewportH: number): LayoutMode
	if settingsOpen or viewportH >= FULL_BREAKPOINT_H then
		return "full"
	elseif viewportH >= MEDIUM_BREAKPOINT_H then
		return "medium"
	end
	return "compact"
end

local function layoutHeader()
	local available = header.AbsoluteSize.X - (16 + 8) - (8 + 8 + HEADER_H)
	titleConstraint.MaxSize = Vector2.new(math.max(0, available), 20)
	settingsHostConstraint.MaxSize = Vector2.new(math.max(14, math.floor(card.AbsoluteSize.X * 0.42)), 18)
end

local function layoutPage()
	local viewportW = scroller.AbsoluteSize.X
	local viewportH = scroller.AbsoluteSize.Y
	if viewportW <= 0 or viewportH <= 0 then
		page.Position = UDim2.new()
		page.Size = UDim2.new(1, 0, 0, MIN_PAGE_H)
		scroller.CanvasSize = UDim2.new()
		return
	end

	local nextMode = resolveLayoutMode(viewportH)
	local modeChanged = nextMode ~= layoutMode
	layoutMode = nextMode

	local pad, gap, minH, maxH
	if layoutMode == "full" then
		pad, gap, minH, maxH = PAD, GAP, MIN_PAGE_H, MAX_PAGE_H
	elseif layoutMode == "medium" then
		pad, gap, minH, maxH = 10, 8, MEDIUM_BREAKPOINT_H, 200
	else
		pad, gap, minH, maxH = 10, 10, COMPACT_PAGE_H, COMPACT_PAGE_H
	end

	pagePad.PaddingTop = UDim.new(0, pad)
	pagePad.PaddingRight = UDim.new(0, pad)
	pagePad.PaddingBottom = UDim.new(0, pad)
	pagePad.PaddingLeft = UDim.new(0, pad)

	card.Position = UDim2.fromOffset(1, HEADER_H + gap + 1)
	card.Size = UDim2.new(1, -2, 1, -(HEADER_H + gap + BUTTON_H + gap + 2))
	cardTop.Size = if layoutMode == "full" then UDim2.new(1, 0, 1, -STRIP_H) else UDim2.fromScale(1, 1)

	local pageW = math.min(viewportW, MAX_PAGE_W)
	local pageH = math.clamp(viewportH, minH, maxH)
	local offsetX = math.max(0, math.floor((viewportW - pageW) * 0.5))
	local offsetY = math.max(0, math.floor((viewportH - pageH) * 0.5))
	page.Position = UDim2.fromOffset(offsetX, offsetY)
	page.Size = UDim2.fromOffset(pageW, pageH)
	scroller.CanvasSize = UDim2.fromOffset(0, if viewportH < minH then minH else 0)
	if modeChanged then
		applyState(false)
	else
		layoutHeader()
	end
end

applyState = function(animate: boolean)
	local connected = connectionState == "connected"
	local connecting = connectionState == "connecting"
	local failed = connectionState == "disconnected" and connectFailed
	local compact = layoutMode == "compact" and not settingsOpen

	header.Visible = not settingsOpen
	settingsHeader.Visible = settingsOpen
	card.Visible = not compact
	cardTop.Visible = not settingsOpen
	strip.Visible = not settingsOpen and layoutMode == "full"
	settingsRows.Visible = settingsOpen
	addressTop.Visible = not connected
	statsTop.Visible = connected
	runStrip.Visible = connectionState == "disconnected"
	statusStrip.Visible = connecting
	streamStrip.Visible = connected
	setSpinning(connecting and not settingsOpen and layoutMode == "full")

	if connected then
		titleLabel.Text = "Connected"
		projectLabel.Text = `· {connectedProject or "RoGrid"}`
		setStatusLight(C.green, RING_ALPHA, false, animate)
	elseif connecting then
		titleLabel.Text = "Connecting…"
		projectLabel.Text = ""
		setStatusLight(C.amber, RING_ALPHA, true, animate)
	elseif failed then
		titleLabel.Text = if failedHost == DEFAULT_HOST
			then `No server on port {failedPort}`
			else `No server at {failedHost}:{failedPort}`
		projectLabel.Text = ""
		setStatusLight(C.red, RING_ALPHA_RED, false, animate)
	else
		titleLabel.Text = "Not connected"
		projectLabel.Text = ""
		setStatusLight(C.idle, RING_ALPHA, false, animate)
	end

	local editable = canEditAddress()
	for _, box in { hostInput, portInput, settingsHostInput, settingsPortInput } do
		box.TextEditable = editable
		box.TextColor3 = if editable then C.text else C.faint
		if not editable and box:IsFocused() then
			box:ReleaseFocus()
		end
	end
	styleCells(animate)

	instancesValue.Text = if syncInFlight and lastNodeCount == nil then "…" else formatCount(lastNodeCount)
	tagsValue.Text = if syncInFlight and lastTagCount == nil then "…" else formatCount(lastTagCount)
	lastSyncValue.Text = formatLastSync()

	compactPill.Visible = compact
	if compact then
		if connected then
			compactPillLabel.Text = `{formatCount(lastNodeCount)} inst · {formatCount(lastTagCount)} tags`
			compactPillLabel.TextColor3 = C.text
		elseif connecting then
			compactPillLabel.Text = "Waiting for rogrid dev"
			compactPillLabel.TextColor3 = C.muted
		else
			compactPillLabel.Text = `{currentHost}:{currentPort}`
			compactPillLabel.TextColor3 = C.text
		end
	end

	styleToggle(streamToggle, streamOutput, animate)
	styleToggle(settingsStreamToggle, streamOutput, animate)
	styleToggle(autoToggle, autoConnect, animate)

	setButtonCompact(primaryButton, compact)
	setButtonCompact(secondaryButton, compact)
	secondaryButton.root.Visible = not settingsOpen and (connected or connecting)
	primaryButton.root.Visible = settingsOpen or not connecting
	secondaryButton.text.Text = if connected then "Disconnect" else "Cancel"
	if settingsOpen then
		primaryButton.text.Text = "Done"
		primaryButton.icon.Visible = false
	elseif connected then
		primaryButton.text.Text = if syncInFlight then "Syncing…" elseif compact then "Sync" else "Sync now"
		primaryButton.icon.Visible = true
	elseif failed then
		primaryButton.text.Text = "Try again"
		primaryButton.icon.Visible = true
	else
		primaryButton.text.Text = "Connect"
		primaryButton.icon.Visible = false
	end
	styleButton(primaryButton, animate)
	styleButton(secondaryButton, animate)
	layoutHeader()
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

	local function visitInstance(inst: Instance, depth: number, skipRoGrid: boolean): WorldNodePayload?
		if depth > MAX_WORLD_DEPTH or nodeCount >= MAX_WORLD_NODES then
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
		if depth < MAX_WORLD_DEPTH and nodeCount < MAX_WORLD_NODES then
			for _, child in inst:GetChildren() do
				if skipRoGrid and SKIPPED_REPLICATED_STORAGE_CHILDREN[child.Name] then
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

		return { name = inst.Name, className = inst.ClassName, children = childrenOut }
	end

	local servicesOut: { WorldNodePayload } = {}
	for _, serviceName in SYNCED_SERVICES do
		local service = game:FindService(serviceName)
		if service then
			local node = visitInstance(service, 1, serviceName == "ReplicatedStorage")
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
	syncInFlight = false
	syncPending = false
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
	tickerGeneration += 1
	clearWorldConnections()
	logStreamer.stop()
	plugin:SetSetting(SETTING_ACTIVE, false)
	resetTelemetry()
	applyState(true)
end

-- Coalesces overlapping sync requests and cleanly drops connection if `rogrid dev` has stopped.
local function pushWorldSnapshot()
	if connectionState ~= "connected" then
		return
	end
	if syncInFlight then
		syncPending = true
		return
	end

	syncInFlight = true
	applyState(true)

	repeat
		syncPending = false
		local snapshot, nodeCount = buildWorldSnapshot()
		local ok = postJson(`{baseUrl(activeHost, activePort)}/v1/world`, snapshot)
		if connectionState ~= "connected" or unloading then
			break
		end
		if ok then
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

local function attachWorldWatchers()
	clearWorldConnections()

	for _, serviceName in SYNCED_SERVICES do
		local service = game:FindService(serviceName)
		if service then
			local isRepStorage = serviceName == "ReplicatedStorage"
			for _, desc in service:GetDescendants() do
				if nameWatcherCount >= MAX_NAME_WATCHERS then
					break
				end
				if not (isRepStorage and isSkippedReplicatedStorageDescendant(desc)) then
					watchInstanceName(desc)
				end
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
					if not (isRepStorage and isSkippedReplicatedStorageDescendant(descendant)) then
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
				lastSyncValue.Text = formatLastSync()
			end
		end
	end)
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
	commitHost(if settingsOpen then settingsHostInput.Text else hostInput.Text)
	commitPort(if settingsOpen then settingsPortInput.Text else portInput.Text)

	connectAttempt += 1
	local attempt = connectAttempt
	local host, port = currentHost, currentPort
	connectionState = "connecting"
	connectFailed = false
	applyState(true)

	local ok, projectName = pingServer(host, port)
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

setSettingsOpen = function(open: boolean)
	if settingsOpen and not open then
		commitHost(settingsHostInput.Text)
		commitPort(settingsPortInput.Text)
	end
	settingsOpen = open
	for _, box in { hostInput, portInput, settingsHostInput, settingsPortInput } do
		if box:IsFocused() then
			box:ReleaseFocus()
		end
	end
	layoutPage()
	if not open and connectionState == "connected" and (currentHost ~= activeHost or currentPort ~= activePort) then
		disconnect(false)
		task.spawn(connect, false)
		return
	end
	applyState(true)
end

handlePrimaryClick = function()
	if settingsOpen then
		setSettingsOpen(false)
	elseif connectionState == "connected" then
		task.spawn(pushWorldSnapshot)
	elseif connectionState == "disconnected" then
		task.spawn(connect, false)
	end
end

handleSecondaryClick = function()
	if connectionState == "connecting" then
		cancelConnect()
	elseif connectionState == "connected" then
		disconnect(false)
	end
end

local function setStreamOutput(on: boolean)
	streamOutput = on
	plugin:SetSetting(SETTING_STREAM_OUTPUT, on)
	applyStreaming()
	applyState(true)
end

--------------------------------------------------------------------------------
-- Event wiring
--------------------------------------------------------------------------------

scroller:GetPropertyChangedSignal("AbsoluteSize"):Connect(layoutPage)
header:GetPropertyChangedSignal("AbsoluteSize"):Connect(layoutHeader)

toggleButton.Click:Connect(function()
	widget.Enabled = not widget.Enabled
end)
widget:GetPropertyChangedSignal("Enabled"):Connect(function()
	toggleButton:SetActive(widget.Enabled)
end)

local function bindAddressInput(cell: Cell?, box: TextBox, commit: (string) -> boolean)
	if cell then
		local c = cell :: Cell
		c.root.MouseEnter:Connect(function()
			hoveredCell = c
			styleCells(true)
		end)
		c.root.MouseLeave:Connect(function()
			if hoveredCell == c then
				hoveredCell = nil
			end
			styleCells(true)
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
		styleCells(true)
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
			if settingsOpen then
				setSettingsOpen(false)
			elseif connectionState == "disconnected" then
				task.spawn(connect, false)
			elseif connectionState == "connected" and changed then
				disconnect(false)
				task.spawn(connect, false)
			end
		end
	end)
end

bindAddressInput(hostCell, hostInput, commitHost)
bindAddressInput(portCell, portInput, commitPort)
bindAddressInput(nil, settingsHostInput, commitHost)
bindAddressInput(nil, settingsPortInput, commitPort)

commandBox.Focused:Connect(function()
	commandBox.CursorPosition = #commandBox.Text + 1
	commandBox.SelectionStart = 1
	copyHint.TextColor3 = C.muted
end)
commandBox.FocusLost:Connect(function()
	commandBox.Text = "rogrid dev"
	copyHint.TextColor3 = C.faint
end)

streamStrip.MouseButton1Click:Connect(function()
	setStreamOutput(not streamOutput)
end)
streamStrip.MouseEnter:Connect(function()
	setProps(streamLabel, { TextColor3 = C.textHover }, true)
end)
streamStrip.MouseLeave:Connect(function()
	setProps(streamLabel, { TextColor3 = C.text }, true)
end)

local autoRowButton = autoRowObj :: TextButton
autoRowButton.MouseButton1Click:Connect(function()
	autoConnect = not autoConnect
	plugin:SetSetting(SETTING_AUTO_CONNECT, autoConnect)
	applyState(true)
end)

local streamRowButton = streamRowObj :: TextButton
streamRowButton.MouseButton1Click:Connect(function()
	setStreamOutput(not streamOutput)
end)

plugin.Unloading:Connect(function()
	unloading = true
	setSpinning(false)
	setStatusLight(C.idle, RING_ALPHA, false, false)
	disconnect(false)
end)

applyState(false)
layoutPage()
if autoConnect then
	task.defer(connect, true)
end
