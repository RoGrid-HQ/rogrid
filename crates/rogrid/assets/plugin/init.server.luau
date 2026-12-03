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
-- Studio-native theme tokens & fonts
--------------------------------------------------------------------------------

type ThemePalette = {
	bg: Color3,
	inputBg: Color3,
	inputBorder: Color3,
	border: Color3,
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
		border = pick(G.Border, M.Default, Color3.fromHex("#323640")),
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
local FONT_MONO = Font.new(MONO_FAMILY, Enum.FontWeight.Regular)
local FONT_MONO_MEDIUM = Font.new(MONO_FAMILY, Enum.FontWeight.Medium)
local FONT_MONO_BOLD = Font.new(MONO_FAMILY, Enum.FontWeight.Bold)

local HEADER_H = 34
local INPUT_H = 44
local STATS_H = 60
local STREAM_H = 28
local BUTTON_H = 38
local SETTINGS_H = 126
local PORT_COL_W = 96
local RADIUS = 8
local MIN_PAGE_W = 320
local MAX_PAGE_W = 430
local MIN_FLOAT_H = 176
local COMPACT_BREAKPOINT_H = 158
local COMPACT_PAGE_H = 100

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
		TextSize = 14,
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
		TextSize = 20,
		TextColor3 = C.text,
		PlaceholderColor3 = C.muted,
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
local THUMB_ON = UDim2.new(0, 18, 0.5, 0)

local function makeToggle(parent: Instance, layoutOrder: number): Toggle
	local track = makeFrame({
		Name = "Toggle",
		Size = UDim2.fromOffset(36, 20),
		BackgroundColor3 = C.primary,
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(track, 10)
	local thumb = makeFrame({
		Name = "Thumb",
		AnchorPoint = Vector2.new(0, 0.5),
		Position = THUMB_ON,
		Size = UDim2.fromOffset(16, 16),
		BackgroundColor3 = C.primaryText,
		Parent = track,
	})
	addCorner(thumb, 8)
	return { track = track, thumb = thumb }
end

local function styleToggle(toggle: Toggle, on: boolean, animate: boolean)
	setProps(toggle.track, { BackgroundColor3 = if on then C.primary else C.btnBorder }, animate, TWEEN_SMOOTH)
	setProps(toggle.thumb, {
		Position = if on then THUMB_ON else THUMB_OFF,
		BackgroundColor3 = if on then C.primaryText else C.subText,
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

local function setButtonFill(btn: ActionButton, fill: boolean)
	btn.root.AutomaticSize = if fill then Enum.AutomaticSize.None else Enum.AutomaticSize.X
	btn.root.Size = UDim2.fromScale(0, 1)
	btn.flex.FlexMode = if fill then Enum.UIFlexMode.Fill else Enum.UIFlexMode.None
end

local function styleButton(btn: ActionButton, animate: boolean)
	if btn.primary then
		local fill = if btn.pressed then C.primaryPress elseif btn.hovered then C.primaryHover else C.primary
		setProps(btn.root, { BackgroundColor3 = fill }, animate)
		btn.text.TextColor3 = C.primaryText
		btn.icon.ImageColor3 = C.primaryText
	else
		local fill = if btn.pressed then C.btnPress elseif btn.hovered then C.btnHover else C.btnBg
		setProps(btn.root, { BackgroundColor3 = fill }, animate)
		if btn.stroke then
			setProps(btn.stroke, { Color = C.btnBorder }, animate)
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
		BackgroundColor3 = if primary then C.primary else C.btnBg,
		Text = "",
		LayoutOrder = layoutOrder,
		Parent = parent,
	})
	addCorner(root, RADIUS)
	local flex = addFill(root)
	make("UIPadding", { PaddingLeft = UDim.new(0, 20), PaddingRight = UDim.new(0, 20), Parent = root })
	addRow(root, 8, Enum.HorizontalAlignment.Center)
	local stroke = if primary then nil else addStroke(root, C.btnBorder, 1)

	local icon: ImageLabel = make("ImageLabel", {
		Size = UDim2.fromOffset(16, 14),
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
		Size = UDim2.fromOffset(0, 20),
		FontFace = if primary then FONT_BOLD else FONT_MEDIUM,
		TextSize = 17,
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
	PaddingTop = UDim.new(0, 16),
	PaddingRight = UDim.new(0, 20),
	PaddingBottom = UDim.new(0, 16),
	PaddingLeft = UDim.new(0, 20),
	Parent = page,
})
local pageLayout = addColumn(page, 14)

-- Forward declarations for callbacks referenced while constructing UI
local setSettingsOpen: (boolean) -> ()
local handlePrimaryClick: () -> ()
local handleSecondaryClick: () -> ()

-- Main Header: [Grid icon] RoGrid  [● Status]                    [⚙]
local header = makeFrame({ Name = "Header", Size = UDim2.new(1, 0, 0, HEADER_H), LayoutOrder = 1, Parent = page })
addRow(header, 10)

local brandIcon: ImageLabel = make("ImageLabel", {
	Name = "BrandIcon",
	Size = UDim2.fromOffset(22, 22),
	BackgroundTransparency = 1,
	Image = TOOLBAR_ICON,
	ImageColor3 = C.text,
	ScaleType = Enum.ScaleType.Fit,
	LayoutOrder = 1,
	Parent = header,
})

local brandTitle = makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 24),
	FontFace = FONT_BOLD,
	TextSize = 22,
	Text = "RoGrid",
	LayoutOrder = 2,
	Parent = header,
})

local statusChip = makeFrame({
	Name = "StatusChip",
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 24),
	BackgroundColor3 = C.btnBg,
	LayoutOrder = 3,
	Parent = header,
})
addCorner(statusChip, 6)
local statusChipStroke = addStroke(statusChip, C.border, 1)
make("UIPadding", { PaddingLeft = UDim.new(0, 8), PaddingRight = UDim.new(0, 9), Parent = statusChip })
addRow(statusChip, 6)

local statusDot = makeFrame({
	Size = UDim2.fromOffset(8, 8),
	BackgroundColor3 = C.muted,
	LayoutOrder = 1,
	Parent = statusChip,
})
addCorner(statusDot, 4)

local statusChipLabel = makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 18),
	FontFace = FONT_MEDIUM,
	TextSize = 13,
	TextColor3 = C.subText,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Text = "Offline",
	LayoutOrder = 2,
	Parent = statusChip,
})
local statusChipConstraint: UISizeConstraint = make("UISizeConstraint", { MaxSize = Vector2.new(160, 18), Parent = statusChipLabel })

local headerSpacer = makeFrame({ Size = UDim2.fromOffset(0, 1), LayoutOrder = 4, Parent = header })
addFill(headerSpacer)

local settingsBtn = makeIconButton(header, "Settings", ICON_GEAR, 20, 5, function()
	setSettingsOpen(true)
end)

-- Settings Header: [←] Settings
local settingsHeader = makeFrame({ Name = "SettingsHeader", Size = UDim2.new(1, 0, 0, HEADER_H), Visible = false, LayoutOrder = 1, Parent = page })
addRow(settingsHeader, 6)
local backBtn = makeIconButton(settingsHeader, "Back", ICON_BACK, 20, 1, function()
	setSettingsOpen(false)
end)
local settingsTitle = makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 24),
	FontFace = FONT_BOLD,
	TextSize = 21,
	Text = "Settings",
	LayoutOrder = 2,
	Parent = settingsHeader,
})

-- Address input bar (Offline / Connecting / Error): [ localhost       | 34873 ]
local addressBar = makeFrame({
	Name = "AddressBar",
	Size = UDim2.new(1, 0, 0, INPUT_H),
	BackgroundColor3 = C.inputBg,
	LayoutOrder = 2,
	Parent = page,
})
addCorner(addressBar, RADIUS)
local addressStroke = addStroke(addressBar, C.inputBorder, 1)

local hostHit: TextButton = make("TextButton", {
	Name = "HostHit",
	Size = UDim2.new(1, -(PORT_COL_W + 1), 1, 0),
	BackgroundTransparency = 1,
	BorderSizePixel = 0,
	AutoButtonColor = false,
	Text = "",
	Parent = addressBar,
})
local hostInput = makeInput({
	Position = UDim2.fromOffset(14, 0),
	Size = UDim2.new(1, -22, 1, 0),
	PlaceholderText = DEFAULT_HOST,
	Text = currentHost,
	Parent = hostHit,
})

local addressDivider = makeFrame({
	AnchorPoint = Vector2.new(0, 0.5),
	Position = UDim2.new(1, -(PORT_COL_W + 1), 0.5, 0),
	Size = UDim2.fromOffset(1, 22),
	BackgroundColor3 = C.border,
	Parent = addressBar,
})

local portHit: TextButton = make("TextButton", {
	Name = "PortHit",
	Position = UDim2.new(1, -PORT_COL_W, 0, 0),
	Size = UDim2.new(0, PORT_COL_W, 1, 0),
	BackgroundTransparency = 1,
	BorderSizePixel = 0,
	AutoButtonColor = false,
	Text = "",
	Parent = addressBar,
})
local portInput = makeInput({
	Position = UDim2.fromOffset(8, 0),
	Size = UDim2.new(1, -22, 1, 0),
	TextXAlignment = Enum.TextXAlignment.Right,
	PlaceholderText = tostring(DEFAULT_PORT),
	Text = tostring(currentPort),
	Parent = portHit,
})

-- Connected stats (3 native Studio tiles)
local statsRow = makeFrame({
	Name = "StatsRow",
	Size = UDim2.new(1, 0, 0, STATS_H),
	Visible = false,
	LayoutOrder = 2,
	Parent = page,
})
addRow(statsRow, 8)

type StatTile = { frame: Frame, stroke: UIStroke, value: TextLabel, caption: TextLabel }
local statTiles: { StatTile } = {}

local function makeStatTile(name: string, caption: string, order: number): TextLabel
	local tile = makeFrame({
		Name = name,
		Size = UDim2.fromScale(0, 1),
		BackgroundColor3 = C.inputBg,
		LayoutOrder = order,
		Parent = statsRow,
	})
	addCorner(tile, RADIUS)
	addFill(tile)
	local stroke = addStroke(tile, C.border, 1)

	local stack = makeFrame({
		AnchorPoint = Vector2.new(0, 0.5),
		Position = UDim2.new(0, 12, 0.5, 0),
		Size = UDim2.new(1, -24, 0, 40),
		Parent = tile,
	})
	local value = makeLabel({
		Size = UDim2.new(1, 0, 0, 24),
		FontFace = FONT_MONO_BOLD,
		TextSize = 20,
		RichText = true,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Text = "—",
		Parent = stack,
	})
	local cap = makeLabel({
		Position = UDim2.fromOffset(0, 24),
		Size = UDim2.new(1, 0, 0, 16),
		TextSize = 12,
		TextColor3 = C.muted,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Text = caption,
		Parent = stack,
	})
	table.insert(statTiles, { frame = tile, stroke = stroke, value = value, caption = cap })
	return value
end

local instancesValue = makeStatTile("Instances", "Instances", 1)
local tagsValue = makeStatTile("Tags", "Tags", 2)
local lastSyncValue = makeStatTile("LastSync", "Synced", 3)

-- Connected inline Stream Output toggle row
local streamRow: TextButton = make("TextButton", {
	Name = "StreamRow",
	Size = UDim2.new(1, 0, 0, STREAM_H),
	BackgroundTransparency = 1,
	BorderSizePixel = 0,
	AutoButtonColor = false,
	Text = "",
	Visible = false,
	LayoutOrder = 3,
	Parent = page,
})
addRow(streamRow, 10)
local streamLabel = makeLabel({
	Size = UDim2.fromOffset(0, 20),
	TextSize = 15,
	TextColor3 = C.subText,
	Text = "Stream Output to terminal",
	TextTruncate = Enum.TextTruncate.AtEnd,
	LayoutOrder = 1,
	Parent = streamRow,
})
addFill(streamLabel)
local streamToggle = makeToggle(streamRow, 2)

-- Settings rows container
local settingsCard = makeFrame({
	Name = "SettingsCard",
	Size = UDim2.new(1, 0, 0, SETTINGS_H),
	BackgroundColor3 = C.inputBg,
	Visible = false,
	LayoutOrder = 2,
	Parent = page,
})
addCorner(settingsCard, RADIUS)
local settingsCardStroke = addStroke(settingsCard, C.border, 1)

local settingsDividers: { Frame } = {}
local settingsRowLabels: { TextLabel } = {}

local function makeSettingsRow(name: string, index: number, text: string, clickable: boolean): (GuiObject, Frame)
	local row: GuiObject = make(if clickable then "TextButton" else "Frame", {
		Name = name,
		Position = UDim2.fromScale(0, index / 3),
		Size = UDim2.fromScale(1, 1 / 3),
		BackgroundTransparency = 1,
		BorderSizePixel = 0,
		Parent = settingsCard,
	})
	if clickable then
		local btn = row :: TextButton
		btn.Text = ""
		btn.AutoButtonColor = false
	end
	if index > 0 then
		local div = makeFrame({ Size = UDim2.new(1, 0, 0, 1), BackgroundColor3 = C.border, ZIndex = 2, Parent = row })
		table.insert(settingsDividers, div)
	end
	local body = makeFrame({ Position = UDim2.fromOffset(14, 0), Size = UDim2.new(1, -28, 1, 0), Parent = row })
	addRow(body, 10)
	local lbl = makeLabel({
		Size = UDim2.fromOffset(0, 20),
		FontFace = FONT_MEDIUM,
		TextSize = 15,
		TextTruncate = Enum.TextTruncate.AtEnd,
		Text = text,
		LayoutOrder = 1,
		Parent = body,
	})
	addFill(lbl)
	table.insert(settingsRowLabels, lbl)
	return row, body
end

local _, serverBody = makeSettingsRow("Server", 0, "Server", false)
local serverPill = makeFrame({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 28),
	BackgroundColor3 = C.bg,
	LayoutOrder = 2,
	Parent = serverBody,
})
addCorner(serverPill, 6)
local serverPillStroke = addStroke(serverPill, C.inputBorder, 1)
make("UIPadding", { PaddingLeft = UDim.new(0, 9), PaddingRight = UDim.new(0, 9), Parent = serverPill })
addRow(serverPill, 0)

local settingsHostInput = makeInput({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 20),
	FontFace = FONT_MONO,
	TextSize = 15,
	TextXAlignment = Enum.TextXAlignment.Right,
	PlaceholderText = DEFAULT_HOST,
	Text = currentHost,
	LayoutOrder = 1,
	Parent = serverPill,
})
local settingsHostConstraint: UISizeConstraint = make("UISizeConstraint", { MinSize = Vector2.new(18, 20), MaxSize = Vector2.new(150, 20), Parent = settingsHostInput })
local serverColon = makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 20),
	FontFace = FONT_MONO,
	TextSize = 15,
	TextColor3 = C.muted,
	Text = ":",
	LayoutOrder = 2,
	Parent = serverPill,
})
local settingsPortInput = makeInput({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 20),
	FontFace = FONT_MONO,
	TextSize = 15,
	PlaceholderText = tostring(DEFAULT_PORT),
	Text = tostring(currentPort),
	LayoutOrder = 3,
	Parent = serverPill,
})
make("UISizeConstraint", { MinSize = Vector2.new(18, 20), MaxSize = Vector2.new(64, 20), Parent = settingsPortInput })

local autoRowObj, autoBody = makeSettingsRow("AutoConnect", 1, "Auto-connect", true)
local autoToggle = makeToggle(autoBody, 2)
local streamRowObj, streamBody = makeSettingsRow("StreamOutput", 2, "Stream Output to terminal", true)
local settingsStreamToggle = makeToggle(streamBody, 2)

-- Action bar (bottom row)
local actions = makeFrame({
	Name = "Actions",
	Size = UDim2.new(1, 0, 0, BUTTON_H),
	LayoutOrder = 4,
	Parent = page,
})
addRow(actions, 10)

-- Left helper slot in Action bar (selectable `$ rogrid dev`, error hint, connecting spinner, or compact pill)
local actionLeft = makeFrame({
	Name = "ActionLeft",
	Size = UDim2.fromScale(0, 1),
	LayoutOrder = 0,
	Parent = actions,
})
addFill(actionLeft)

-- 1) Offline command hint (`$ rogrid dev`, selectable for Ctrl+C)
local runHint = makeFrame({ Name = "RunHint", Size = UDim2.fromScale(1, 1), Parent = actionLeft })
addRow(runHint, 5)
local dollarLabel = makeLabel({
	AutomaticSize = Enum.AutomaticSize.X,
	Size = UDim2.fromOffset(0, 20),
	FontFace = FONT_MONO,
	TextSize = 14,
	TextColor3 = C.muted,
	Text = "$",
	LayoutOrder = 1,
	Parent = runHint,
})
local commandBox = makeInput({
	Size = UDim2.fromOffset(0, 20),
	FontFace = FONT_MONO,
	TextSize = 14,
	TextColor3 = C.subText,
	Text = "rogrid dev",
	TextEditable = false,
	LayoutOrder = 2,
	Parent = runHint,
})
addFill(commandBox)

-- 2) Error message
local errorHint = makeLabel({
	Name = "ErrorHint",
	Size = UDim2.fromScale(1, 1),
	FontFace = FONT_MEDIUM,
	TextSize = 14,
	TextColor3 = C.red,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Visible = false,
	Parent = actionLeft,
})

-- 3) Connecting spinner + text
local connectingHint = makeFrame({ Name = "ConnectingHint", Size = UDim2.fromScale(1, 1), Visible = false, Parent = actionLeft })
addRow(connectingHint, 8)
local spinner = makeFrame({ Size = UDim2.fromOffset(16, 16), LayoutOrder = 1, Parent = connectingHint })
local function makeSpinnerRing(color: Color3): UIStroke
	local f = makeFrame({ AnchorPoint = Vector2.new(0.5, 0.5), Position = UDim2.fromScale(0.5, 0.5), Size = UDim2.fromOffset(14, 14), Parent = spinner })
	addCorner(f, 7)
	return addStroke(f, color, 2)
end
local spinnerTrackStroke = makeSpinnerRing(C.border)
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
local connectingLabel = makeLabel({
	Size = UDim2.fromOffset(0, 20),
	TextSize = 15,
	TextColor3 = C.subText,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Text = "Waiting for rogrid dev…",
	LayoutOrder = 2,
	Parent = connectingHint,
})
addFill(connectingLabel)

-- 4) Compact pill (shown when docked shorter than COMPACT_BREAKPOINT_H)
local compactPill: TextButton = make("TextButton", {
	Name = "CompactPill",
	Size = UDim2.fromScale(1, 1),
	AutoButtonColor = false,
	BorderSizePixel = 0,
	BackgroundColor3 = C.inputBg,
	Text = "",
	Visible = false,
	Parent = actionLeft,
})
addCorner(compactPill, RADIUS)
local compactPillStroke = addStroke(compactPill, C.inputBorder, 1)
make("UIPadding", { PaddingLeft = UDim.new(0, 12), PaddingRight = UDim.new(0, 12), Parent = compactPill })
local compactPillLabel = makeLabel({
	Size = UDim2.fromScale(1, 1),
	FontFace = FONT_MONO_MEDIUM,
	TextSize = 16,
	TextTruncate = Enum.TextTruncate.AtEnd,
	Parent = compactPill,
})
compactPill.MouseEnter:Connect(function()
	setProps(compactPillStroke, { Color = C.primary }, true)
end)
compactPill.MouseLeave:Connect(function()
	setProps(compactPillStroke, { Color = C.inputBorder }, true)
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
-- State -> visuals & responsive layout
--------------------------------------------------------------------------------

local dotPulse: Tween? = nil
local spinning = false
local addressFocused = false
local addressHovered = false
local compactMode = false
local showStreamRow = true
local applyState: (boolean) -> ()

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
		return `<font size="15">just now</font>`
	end
	local unit = if elapsed < 60
		then `{math.floor(elapsed)}s`
		elseif elapsed < 3600 then `{math.floor(elapsed / 60)}m`
		else `{math.floor(elapsed / 3600)}h`
	return `{unit} <font size="13">ago</font>`
end

local function canEditAddress(): boolean
	return connectionState ~= "connecting"
end

local function styleAddressBar(animate: boolean)
	local editable = canEditAddress()
	local borderColor = if editable and addressFocused
		then C.primary
		elseif editable and addressHovered then C.btnBorder
		else C.inputBorder
	setProps(addressStroke, { Color = borderColor }, animate)
end

local function setStatusLight(color: Color3, pulse: boolean, animate: boolean)
	setProps(statusDot, { BackgroundColor3 = color }, animate)
	setProps(brandIcon, { ImageColor3 = if color == C.muted then C.text else color }, animate)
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

local function applyThemeColors()
	C = readStudioTheme()
	scroller.BackgroundColor3 = C.bg
	scroller.ScrollBarImageColor3 = C.scrollBar
	brandTitle.TextColor3 = C.text
	settingsTitle.TextColor3 = C.text
	statusChip.BackgroundColor3 = C.btnBg
	statusChipStroke.Color = C.border
	statusChipLabel.TextColor3 = C.subText
	addressBar.BackgroundColor3 = C.inputBg
	addressDivider.BackgroundColor3 = C.border
	settingsCard.BackgroundColor3 = C.inputBg
	settingsCardStroke.Color = C.border
	serverPill.BackgroundColor3 = C.bg
	serverPillStroke.Color = C.inputBorder
	serverColon.TextColor3 = C.muted
	dollarLabel.TextColor3 = C.muted
	commandBox.TextColor3 = C.subText
	errorHint.TextColor3 = C.red
	connectingLabel.TextColor3 = C.subText
	spinnerTrackStroke.Color = C.border
	spinnerArcStroke.Color = C.amber
	streamLabel.TextColor3 = C.subText
	compactPill.BackgroundColor3 = C.inputBg
	compactPillStroke.Color = C.inputBorder
	for _, div in settingsDividers do
		div.BackgroundColor3 = C.border
	end
	for _, lbl in settingsRowLabels do
		lbl.TextColor3 = C.text
	end
	for _, tile in statTiles do
		tile.frame.BackgroundColor3 = C.inputBg
		tile.stroke.Color = C.border
		tile.value.TextColor3 = C.text
		tile.caption.TextColor3 = C.muted
	end
	for _, box in { hostInput, portInput, settingsHostInput, settingsPortInput } do
		box.PlaceholderColor3 = C.muted
	end
	for _, btn in { settingsBtn, backBtn } do
		btn.root.BackgroundColor3 = C.btnHover
		btn.img.ImageColor3 = if btn.hovered then C.text else C.subText
	end
	applyState(false)
end

local function layoutHeader()
	local available = header.AbsoluteSize.X - (22 + 10 + 78 + 10 + HEADER_H + 10)
	statusChipConstraint.MaxSize = Vector2.new(math.max(40, available), 18)
	settingsHostConstraint.MaxSize = Vector2.new(math.max(18, math.floor(settingsCard.AbsoluteSize.X * 0.42)), 20)
end

local function computeNaturalHeight(isCompact: boolean, withStreamRow: boolean): number
	if settingsOpen then
		return 16 + HEADER_H + 12 + SETTINGS_H + 12 + BUTTON_H + 16
	elseif isCompact then
		return COMPACT_PAGE_H
	elseif connectionState == "connected" then
		local base = 16 + HEADER_H + 12 + STATS_H + 12 + BUTTON_H + 16
		return if withStreamRow then base + 12 + STREAM_H else base
	end
	return 16 + HEADER_H + 14 + INPUT_H + 14 + BUTTON_H + 16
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

	local nextCompact = not settingsOpen and viewportH < COMPACT_BREAKPOINT_H
	local nextStream = connectionState == "connected" and not nextCompact and viewportH >= 220
	local modeChanged = (nextCompact ~= compactMode) or (nextStream ~= showStreamRow)
	compactMode = nextCompact
	showStreamRow = nextStream

	local padX = if viewportW < 350 then 14 else 20
	local padY = if compactMode then 10 else 16
	local gap = if settingsOpen or connectionState == "connected" then 12 elseif compactMode then 8 else 14
	pagePad.PaddingTop = UDim.new(0, padY)
	pagePad.PaddingBottom = UDim.new(0, padY)
	pagePad.PaddingLeft = UDim.new(0, padX)
	pagePad.PaddingRight = UDim.new(0, padX)
	pageLayout.Padding = UDim.new(0, gap)

	local pageW = math.min(viewportW, MAX_PAGE_W)
	local pageH = computeNaturalHeight(compactMode, showStreamRow)
	local offsetX = math.max(0, math.floor((viewportW - pageW) * 0.5))
	local offsetY = math.max(0, math.floor((viewportH - pageH) * 0.5))
	page.Position = UDim2.fromOffset(offsetX, offsetY)
	page.Size = UDim2.fromOffset(pageW, pageH)
	scroller.CanvasSize = UDim2.fromOffset(0, if viewportH < pageH then pageH else 0)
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
	local compact = compactMode and not settingsOpen

	header.Visible = not settingsOpen
	settingsHeader.Visible = settingsOpen
	settingsCard.Visible = settingsOpen
	addressBar.Visible = not settingsOpen and not connected and not compact
	statsRow.Visible = not settingsOpen and connected and not compact
	streamRow.Visible = not settingsOpen and connected and showStreamRow and not compact

	if connected then
		statusChipLabel.Text = connectedProject or "Connected"
		statusChipLabel.TextColor3 = C.text
		setStatusLight(C.green, false, animate)
	elseif connecting then
		statusChipLabel.Text = "Connecting"
		statusChipLabel.TextColor3 = C.subText
		setStatusLight(C.amber, true, animate)
	elseif failed then
		statusChipLabel.Text = "No server"
		statusChipLabel.TextColor3 = C.red
		setStatusLight(C.red, false, animate)
	else
		statusChipLabel.Text = "Offline"
		statusChipLabel.TextColor3 = C.subText
		setStatusLight(C.muted, false, animate)
	end

	local editable = canEditAddress()
	for _, box in { hostInput, portInput, settingsHostInput, settingsPortInput } do
		box.TextEditable = editable
		box.TextColor3 = if editable then C.text else C.muted
		if not editable and box:IsFocused() then
			box:ReleaseFocus()
		end
	end
	styleAddressBar(animate)

	instancesValue.Text = if syncInFlight and lastNodeCount == nil then "…" else formatCount(lastNodeCount)
	tagsValue.Text = if syncInFlight and lastTagCount == nil then "…" else formatCount(lastTagCount)
	lastSyncValue.Text = formatLastSync()

	styleToggle(streamToggle, streamOutput, animate)
	styleToggle(settingsStreamToggle, streamOutput, animate)
	styleToggle(autoToggle, autoConnect, animate)

	-- Action bar layout
	local twoEqualButtons = not settingsOpen and connected and not compact
	actionLeft.Visible = not twoEqualButtons
	runHint.Visible = not settingsOpen and not connected and not connecting and not failed and not compact
	errorHint.Visible = not settingsOpen and failed and not compact
	connectingHint.Visible = not settingsOpen and connecting and not compact
	compactPill.Visible = compact
	setSpinning(connectingHint.Visible)

	if failed then
		errorHint.Text = if failedHost == DEFAULT_HOST
			then `No server on :{failedPort}`
			else `No server at {failedHost}:{failedPort}`
	end
	if compact then
		if connected then
			compactPillLabel.Text = `{formatCount(lastNodeCount)} · {formatCount(lastTagCount)} tags`
			compactPillLabel.TextColor3 = C.text
		elseif connecting then
			compactPillLabel.Text = "Waiting…"
			compactPillLabel.TextColor3 = C.subText
		else
			compactPillLabel.Text = `{currentHost}:{currentPort}`
			compactPillLabel.TextColor3 = C.text
		end
	end

	setButtonFill(primaryButton, twoEqualButtons)
	setButtonFill(secondaryButton, twoEqualButtons)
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
		primaryButton.text.Text = "Retry"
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
	layoutPage()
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
	layoutPage()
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
	task.spawn(pushWorldSnapshot)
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

addressBar.MouseEnter:Connect(function()
	addressHovered = true
	styleAddressBar(true)
end)
addressBar.MouseLeave:Connect(function()
	addressHovered = false
	styleAddressBar(true)
end)

local function bindAddressInput(hit: TextButton?, box: TextBox, commit: (string) -> boolean, isMain: boolean)
	if hit then
		hit.MouseButton1Click:Connect(function()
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
		if isMain then
			addressFocused = true
			styleAddressBar(true)
		end
	end)
	box.FocusLost:Connect(function(enterPressed: boolean)
		if isMain then
			addressFocused = hostInput:IsFocused() or portInput:IsFocused()
			styleAddressBar(true)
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

bindAddressInput(hostHit, hostInput, commitHost, true)
bindAddressInput(portHit, portInput, commitPort, true)
bindAddressInput(nil, settingsHostInput, commitHost, false)
bindAddressInput(nil, settingsPortInput, commitPort, false)

commandBox.Focused:Connect(function()
	commandBox.CursorPosition = #commandBox.Text + 1
	commandBox.SelectionStart = 1
end)
commandBox.FocusLost:Connect(function()
	commandBox.Text = "rogrid dev"
end)

streamRow.MouseButton1Click:Connect(function()
	setStreamOutput(not streamOutput)
end)
streamRow.MouseEnter:Connect(function()
	setProps(streamLabel, { TextColor3 = C.text }, true)
end)
streamRow.MouseLeave:Connect(function()
	setProps(streamLabel, { TextColor3 = C.subText }, true)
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
	setStatusLight(C.muted, false, false)
	if themeConn then
		themeConn:Disconnect()
		themeConn = nil
	end
	disconnect(false)
end)

applyState(false)
layoutPage()
if autoConnect then
	task.defer(connect, true)
end
