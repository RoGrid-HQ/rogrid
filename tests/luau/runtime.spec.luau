--!strict

local fs = require("@lune/fs")
local luau = require("@lune/luau")
local process = require("@lune/process")
local roblox = require("@lune/roblox")
local task = require("@lune/task")

local RoGrid = require("../../crates/rogrid/luau/runtime")
local Inspector = require("../../crates/rogrid/luau/runtime/Inspector")
local Validators = RoGrid.Validators

--------------------------------------------------------------------------------
-- Minimal Test Runner
--------------------------------------------------------------------------------

local passed = 0
local failed = 0
local failures: { { name: string, err: string } } = {}

local function assertTrue(cond: any, msg: string?)
	if not cond then
		error(msg or "expected truthy value", 2)
	end
end

local function assertFalse(cond: any, msg: string?)
	if cond then
		error(msg or "expected falsy value", 2)
	end
end

local function assertEqual(actual: any, expected: any, msg: string?)
	if actual ~= expected then
		error(
			string.format(
				"%s: expected %s (%s), got %s (%s)",
				msg or "assertion failed",
				tostring(expected),
				type(expected),
				tostring(actual),
				type(actual)
			),
			2
		)
	end
end

local function test(name: string, fn: () -> ())
	local ok, err = pcall(fn)
	if ok then
		passed += 1
		print(string.format("[PASS] %s", name))
	else
		failed += 1
		table.insert(failures, { name = name, err = tostring(err) })
		print(string.format("[FAIL] %s\n       %s", name, tostring(err)))
	end
end

--------------------------------------------------------------------------------
-- Mock Roblox DataModel
--------------------------------------------------------------------------------

type Connection = {
	Disconnect: (self: Connection) -> (),
}

type Signal = {
	Connect: (self: Signal, fn: (...any) -> ()) -> Connection,
	Fire: (self: Signal, ...any) -> (),
	Wait: (self: Signal) -> ...any,
	_listeners: { (...any) -> () },
}

local function createSignal(): Signal
	local listeners: { (...any) -> () } = {}

	local signal = {} :: any
	signal._listeners = listeners

	function signal:Connect(fn: (...any) -> ()): Connection
		table.insert(listeners, fn)
		local active = true
		return {
			Disconnect = function()
				if not active then
					return
				end
				active = false
				local idx = table.find(listeners, fn)
				if idx ~= nil then
					table.remove(listeners, idx)
				end
			end,
		}
	end

	function signal:Fire(...: any)
		local snapshot = table.clone(listeners)
		local args = table.pack(...)
		for _, fn in ipairs(snapshot) do
			task.spawn(fn, table.unpack(args, 1, args.n))
		end
	end

	function signal:Wait(): ...any
		local running = coroutine.running()
		local conn: Connection? = nil
		conn = self:Connect(function(...: any)
			if conn ~= nil then
				conn:Disconnect()
				conn = nil
			end
			if coroutine.status(running) == "suspended" then
				task.spawn(running, ...)
			end
		end)
		return coroutine.yield()
	end

	return signal :: Signal
end

local CLASS_PARENTS: { [string]: string } = {
	Folder = "Instance",
	BaseRemoteEvent = "Instance",
	RemoteEvent = "BaseRemoteEvent",
	UnreliableRemoteEvent = "BaseRemoteEvent",
	Player = "Instance",
	PVInstance = "Instance",
	BasePart = "PVInstance",
	Part = "BasePart",
	MeshPart = "BasePart",
	Model = "PVInstance",
	ReplicatedStorage = "Instance",
	Players = "Instance",
}

local function classInherits(className: string, target: string): boolean
	local cur: string? = className
	while cur ~= nil do
		if cur == target then
			return true
		end
		cur = CLASS_PARENTS[cur]
	end
	return false
end

local function mockTypeof(v: any): string
	if type(v) == "table" then
		local tag = rawget(v, "__mockType")
		if type(tag) == "string" then
			return tag
		end
	end
	return typeof(v)
end

local function makeMockDatatype(typeName: string, data: { [string]: any }?): any
	local obj: { [string]: any } = if data ~= nil then table.clone(data) else {}
	obj.__mockType = typeName
	return obj
end

local function makeMockEnumItem(enumName: string, itemName: string): any
	return setmetatable({
		__mockType = "EnumItem",
		EnumType = setmetatable({ Name = enumName }, {
			__tostring = function()
				return enumName
			end,
		}),
		Name = itemName,
	}, {
		__tostring = function()
			return "Enum." .. enumName .. "." .. itemName
		end,
	})
end

type MockEnv = {
	ReplicatedStorage: any,
	ServerStorage: any,
	Players: any,
	CollectionService: any,
	Heartbeat: any,
	clock: () -> number,
	advanceClock: (dt: number) -> (),
	InstanceNew: (className: string) -> any,
	task: any,
	warn: (...any) -> (),
	typeof: (v: any) -> string,
	isStudio: boolean?,
	warnings: { string },
	localPlayer: any,
	setLocalPlayer: (player: any) -> (),
	addPlayer: (name: string) -> any,
	removePlayer: (player: any) -> (),
	makeInstance: (className: string, name: string?) -> any,
}

local function createMockEnv(): MockEnv
	local warnings: { string } = {}
	local playersList: { any } = {}
	local localPlayer: any = nil

	local function createInstance(className: string, initialName: string?): any
		local children: { any } = {}
		local attributes: { [string]: any } = {}
		local attrSignals: { [string]: Signal } = {}
		local childAdded = createSignal()
		local parent: any = nil

		local fields: { [string]: any } = {
			__mockType = "Instance",
			ClassName = className,
			Name = initialName or className,
			ChildAdded = childAdded,
		}

		local methods: { [string]: any } = {}

		function methods:IsA(targetClass: string): boolean
			return classInherits(fields.ClassName, targetClass)
		end

		function methods:GetFullName(): string
			local parts = { fields.Name }
			local cur = parent
			while cur ~= nil do
				table.insert(parts, 1, cur.Name)
				cur = cur.Parent
			end
			return table.concat(parts, ".")
		end

		function methods:FindFirstChild(name: string): any
			for _, child in ipairs(children) do
				if child.Name == name then
					return child
				end
			end
			return nil
		end

		function methods:GetChildren(): { any }
			return table.clone(children)
		end

		function methods:WaitForChild(name: string): any
			local found = self:FindFirstChild(name)
			if found ~= nil then
				return found
			end
			local running = coroutine.running()
			local conn: Connection? = nil
			conn = childAdded:Connect(function(child: any)
				if child.Name == name then
					if conn ~= nil then
						conn:Disconnect()
						conn = nil
					end
					if coroutine.status(running) == "suspended" then
						task.spawn(running, child)
					end
				end
			end)
			local recheck = self:FindFirstChild(name)
			if recheck ~= nil then
				if conn ~= nil then
					conn:Disconnect()
				end
				return recheck
			end
			return coroutine.yield()
		end

		function methods:GetAttribute(attrName: string): any
			return attributes[attrName]
		end

		function methods:SetAttribute(attrName: string, value: any)
			attributes[attrName] = value
			local sig = attrSignals[attrName]
			if sig ~= nil then
				sig:Fire()
			end
		end

		function methods:GetAttributeChangedSignal(attrName: string): Signal
			local sig = attrSignals[attrName]
			if sig == nil then
				sig = createSignal()
				attrSignals[attrName] = sig
			end
			return sig
		end

		function methods:Destroy()
			self.Parent = nil
			table.clear(children)
		end

		function methods:_addChild(child: any)
			table.insert(children, child)
			childAdded:Fire(child)
		end

		function methods:_removeChild(child: any)
			local idx = table.find(children, child)
			if idx ~= nil then
				table.remove(children, idx)
			end
		end

		if className == "BindableFunction" then
			function methods:Invoke(...: any): any
				if type(fields.OnInvoke) == "function" then
					return fields.OnInvoke(...)
				end
				return nil
			end
		end

		if className == "RemoteEvent" or className == "UnreliableRemoteEvent" then
			local onServerEvent = createSignal()
			local onClientEvent = createSignal()
			local perPlayerSignals: { [any]: Signal } = {}
			local deliveries: { { player: any, args: { any }, n: number } } = {}

			fields.OnServerEvent = onServerEvent
			fields.OnClientEvent = onClientEvent
			fields._deliveries = deliveries

			function methods:FireServer(...: any)
				assert(localPlayer ~= nil, "mock localPlayer must be set before FireServer")
				onServerEvent:Fire(localPlayer, ...)
			end

			function methods:FireClient(targetPlayer: any, ...: any)
				local packed = table.pack(...)
				table.insert(deliveries, {
					player = targetPlayer,
					args = packed,
					n = packed.n,
				})
				local playerSig = perPlayerSignals[targetPlayer]
				if playerSig ~= nil then
					playerSig:Fire(...)
				end
				if targetPlayer == localPlayer then
					onClientEvent:Fire(...)
				end
			end

			function methods:FireAllClients(...: any)
				for _, p in ipairs(playersList) do
					self:FireClient(p, ...)
				end
			end

			function methods:GetClientSignalFor(targetPlayer: any): Signal
				local sig = perPlayerSignals[targetPlayer]
				if sig == nil then
					sig = createSignal()
					perPlayerSignals[targetPlayer] = sig
				end
				return sig
			end
		end

		local proxy = setmetatable({
			__mockType = "Instance",
		}, {
			__index = function(_, key: string): any
				if key == "Parent" then
					return parent
				end
				if fields[key] ~= nil then
					return fields[key]
				end
				return methods[key]
			end,
			__newindex = function(self, key: string, value: any)
				if key == "Parent" then
					if parent ~= nil then
						parent:_removeChild(self)
					end
					parent = value
					if parent ~= nil then
						parent:_addChild(self)
					end
					return
				end
				fields[key] = value
			end,
			__tostring = function()
				return fields.Name
			end,
		})

		return proxy
	end

	local replicatedStorage = createInstance("ReplicatedStorage", "ReplicatedStorage")
	local serverStorage = createInstance("ServerStorage", "ServerStorage")
	local players = createInstance("Players", "Players")
	local playerAdded = createSignal()
	local playerRemoving = createSignal()
	local nextUserId = 100
	players.PlayerAdded = playerAdded
	players.PlayerRemoving = playerRemoving
	players.GetPlayers = function()
		return table.clone(playersList)
	end

	-- Mock CollectionService
	local taggedByTag: { [string]: { any } } = {}
	local addedSignals: { [string]: Signal } = {}
	local removedSignals: { [string]: Signal } = {}
	local collectionService: { [string]: any } = {}

	function collectionService:GetInstanceAddedSignal(tag: string): Signal
		local sig = addedSignals[tag]
		if sig == nil then
			sig = createSignal()
			addedSignals[tag] = sig
		end
		return sig
	end

	function collectionService:GetInstanceRemovedSignal(tag: string): Signal
		local sig = removedSignals[tag]
		if sig == nil then
			sig = createSignal()
			removedSignals[tag] = sig
		end
		return sig
	end

	function collectionService:GetTagged(tag: string): { any }
		local list = taggedByTag[tag]
		return if list ~= nil then table.clone(list) else {}
	end

	function collectionService:AddTag(inst: any, tag: string)
		local list = taggedByTag[tag]
		if list == nil then
			list = {}
			taggedByTag[tag] = list
		end
		if table.find(list, inst) == nil then
			table.insert(list, inst)
			self:GetInstanceAddedSignal(tag):Fire(inst)
		end
	end

	function collectionService:RemoveTag(inst: any, tag: string)
		local list = taggedByTag[tag]
		if list == nil then
			return
		end
		local idx = table.find(list, inst)
		if idx ~= nil then
			table.remove(list, idx)
			self:GetInstanceRemovedSignal(tag):Fire(inst)
		end
	end

	local heartbeat = createSignal()
	local mockNow = 100

	local env: MockEnv = {
		ReplicatedStorage = replicatedStorage,
		ServerStorage = serverStorage,
		Players = players,
		CollectionService = collectionService,
		Heartbeat = heartbeat,
		clock = function(): number
			return mockNow
		end,
		advanceClock = function(dt: number)
			mockNow += dt
		end,
		InstanceNew = function(className: string)
			return createInstance(className)
		end,
		task = task,
		warn = function(...: any)
			local parts: { string } = {}
			for i = 1, select("#", ...) do
				table.insert(parts, tostring((select(i, ...))))
			end
			table.insert(warnings, table.concat(parts, " "))
		end,
		typeof = mockTypeof,
		warnings = warnings,
		localPlayer = nil,
		setLocalPlayer = function(player: any)
			localPlayer = player
		end,
		addPlayer = function(name: string)
			local p = createInstance("Player", name)
			nextUserId += 1
			p.UserId = nextUserId
			p.Parent = players
			table.insert(playersList, p)
			playerAdded:Fire(p)
			return p
		end,
		removePlayer = function(player: any)
			local idx = table.find(playersList, player)
			if idx ~= nil then
				table.remove(playersList, idx)
			end
			playerRemoving:Fire(player)
			player.Parent = nil
		end,
		makeInstance = createInstance,
	}

	return env
end

--------------------------------------------------------------------------------
-- 1. Validator Tests
--------------------------------------------------------------------------------

test("Validators: boolean, string, buffer, nilType", function()
	assertTrue(Validators.boolean(true))
	assertTrue(Validators.boolean(false))
	assertFalse(Validators.boolean(nil))
	assertFalse(Validators.boolean(1))
	assertFalse(Validators.boolean("true"))

	assertTrue(Validators.string(""))
	assertTrue(Validators.string("rogrid"))
	assertFalse(Validators.string(123))
	assertFalse(Validators.string(nil))

	local buf = buffer.create(4)
	assertTrue(Validators.buffer(buf))
	assertFalse(Validators.buffer("abcd"))
	assertFalse(Validators.buffer({}))
	assertFalse(Validators.buffer(nil))

	assertTrue(Validators.nilType(nil))
	assertFalse(Validators.nilType(false))
	assertFalse(Validators.nilType(0))
	assertFalse(Validators.nilType(""))

	-- Public RoGrid.Validators must be frozen and hide internal typeof test hooks
	assertTrue(table.isfrozen(RoGrid.Validators), "public RoGrid.Validators must be frozen")
	assertEqual((RoGrid.Validators :: any).setTypeof, nil, "setTypeof must not be publicly exposed")
	assertEqual((RoGrid.Validators :: any)._setTypeof, nil, "_setTypeof must not be publicly exposed")
end)

test("Validators: number rejects NaN, +math.huge, -math.huge", function()
	assertTrue(Validators.number(0))
	assertTrue(Validators.number(-42))
	assertTrue(Validators.number(3.14159))

	local nan = 0 / 0
	local okNan = Validators.number(nan)
	assertFalse(okNan, "NaN must be rejected")

	local okPosInf = Validators.number(math.huge)
	assertFalse(okPosInf, "+math.huge must be rejected")

	local okNegInf = Validators.number(-math.huge)
	assertFalse(okNegInf, "-math.huge must be rejected")

	assertFalse(Validators.number("42"))
	assertFalse(Validators.number(nil))
	assertFalse(Validators.number(true))
end)

test("Validators: literal, datatype, instance, enum, enumItem", function()
	local env = createMockEnv()
	RoGrid._internal.setEnv(env)

	-- literal
	local litStr = Validators.literal("attack")
	assertTrue(litStr("attack"))
	assertFalse(litStr("defend"))
	assertFalse(litStr(1))

	local litNum = Validators.literal(42)
	assertTrue(litNum(42))
	assertFalse(litNum(43))
	assertFalse(litNum("42"))
	assertFalse(litNum(0 / 0))

	local litBool = Validators.literal(true)
	assertTrue(litBool(true))
	assertFalse(litBool(false))
	assertFalse(litBool(1))

	-- datatype("Vector3") and datatype("Content")
	local v3 = makeMockDatatype("Vector3", { X = 1, Y = 2, Z = 3 })
	local content = makeMockDatatype("Content", { Uri = "rbxassetid://123" })
	assertTrue(Validators.datatype("Vector3")(v3))
	assertFalse(Validators.datatype("Vector3")(content))
	assertFalse(Validators.datatype("Vector3")({ X = 1, Y = 2, Z = 3 }))
	assertTrue(Validators.datatype("Content")(content))
	assertFalse(Validators.datatype("Content")(v3))
	assertFalse(Validators.datatype("Content")("rbxassetid://123"))

	-- instance("BasePart") with IsA inheritance
	local part = env.makeInstance("Part", "Floor")
	local meshPart = env.makeInstance("MeshPart", "Tree")
	local folder = env.makeInstance("Folder", "Stuff")
	local isBasePart = Validators.instance("BasePart")
	assertTrue(isBasePart(part))
	assertTrue(isBasePart(meshPart))
	assertFalse(isBasePart(folder))
	assertFalse(isBasePart({}))
	assertFalse(isBasePart("Part"))
	assertTrue(Validators.instance("Instance")(folder))

	-- enum and enumItem
	local plastic = makeMockEnumItem("Material", "Plastic")
	local wood = makeMockEnumItem("Material", "Wood")
	local keyA = makeMockEnumItem("KeyCode", "A")
	local isMaterial = Validators.enum("Material")
	local isPlastic = Validators.enumItem("Material", "Plastic")

	assertTrue(isMaterial(plastic))
	assertTrue(isMaterial(wood))
	assertFalse(isMaterial(keyA))
	assertFalse(isMaterial("Plastic"))
	assertFalse(isMaterial({}))

	assertTrue(isPlastic(plastic))
	assertFalse(isPlastic(wood))
	assertFalse(isPlastic(keyA))
	assertFalse(isPlastic(nil))

	RoGrid._internal.resetEnv()
end)

test("Validators: optional, array, map, record, union, tuple", function()
	-- optional
	local optStr = Validators.optional(Validators.string)
	assertTrue(optStr(nil))
	assertTrue(optStr("hello"))
	assertFalse(optStr(123))

	-- array: dense 1..N only
	local numArr = Validators.array(Validators.number)
	assertTrue(numArr({}))
	assertTrue(numArr({ 1, 2, 3 }))
	assertFalse(numArr({ [1] = 1, [3] = 3 }), "sparse array must fail")
	assertFalse(numArr({ 1, 2, extra = 3 }), "array with string key must fail")
	assertFalse(numArr({ [0] = 1 }), "0-indexed array must fail")
	assertFalse(numArr({ [-1] = 1 }), "negative key must fail")
	assertFalse(numArr({ [1.5] = 1 }), "fractional key must fail")
	assertFalse(numArr({ 1, "bad" }), "invalid element must fail")
	assertFalse(numArr({ 1, 0 / 0 }), "NaN element must fail")
	assertFalse(numArr("not a table"))

	-- map
	local strToNum = Validators.map(Validators.string, Validators.number)
	assertTrue(strToNum({}))
	assertTrue(strToNum({ hp = 100, mp = 50 }))
	assertFalse(strToNum({ [1] = 100 }), "wrong map key type must fail")
	assertFalse(strToNum({ hp = "full" }), "wrong map value type must fail")
	assertFalse(strToNum(nil))

	-- record: strict extra key rejection + required/optional fields
	local playerStats = Validators.record({
		name = Validators.string,
		level = Validators.number,
		title = Validators.optional(Validators.string),
	})
	assertTrue(playerStats({ name = "Alice", level = 10 }))
	assertTrue(playerStats({ name = "Alice", level = 10, title = "Knight" }))
	assertFalse(playerStats({ name = "Alice" }), "missing required field must fail")
	assertFalse(
		playerStats({ name = "Alice", level = 10, extra = true }),
		"extra key in record must fail"
	)
	assertFalse(
		playerStats({ name = "Alice", level = 10, [1] = "sneaky" }),
		"numeric extra key in record must fail"
	)
	assertFalse(playerStats({ name = "Alice", level = 10, title = 99 }), "bad optional field type must fail")
	assertFalse(playerStats("not a table"))

	-- union
	local idValidator = Validators.union({
		Validators.string,
		Validators.number,
		Validators.literal(false),
	})
	assertTrue(idValidator("abc"))
	assertTrue(idValidator(123))
	assertTrue(idValidator(false))
	assertFalse(idValidator(true))
	assertFalse(idValidator({}))

	-- tuple: rejects extra non-nil args
	local tup = Validators.tuple({
		Validators.string,
		Validators.number,
		Validators.optional(Validators.boolean),
	})
	assertTrue(tup("hit", 25))
	assertTrue(tup("hit", 25, true))
	assertTrue(tup("hit", 25, nil))
	assertTrue(tup("hit", 25, true, nil))
	assertFalse(tup("hit", 25, true, "extra"), "extra non-nil argument must fail")
	assertFalse(tup("hit", 25, nil, "extra"), "extra non-nil after nil must fail")
	assertFalse(tup("hit"), "missing required argument must fail")
	assertFalse(tup("hit", 0 / 0), "invalid argument must fail")

	local emptyTup = Validators.tuple({})
	assertTrue(emptyTup())
	assertFalse(emptyTup("unexpected"))
end)

--------------------------------------------------------------------------------
-- 2. Reliable Server Event Tests
--------------------------------------------------------------------------------

test("RoGrid.event: validates args, invokes handler with (player, ...), drops invalid", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-event-1",
		server = {
			["Combat/Actions"] = {
				swing = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({
						Validators.string,
						Validators.number,
					}),
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)

	local calls: { { player: any, weapon: string, power: number } } = {}
	local marker = RoGrid.event(function(player: any, weapon: string, power: number)
		table.insert(calls, { player = player, weapon = weapon, power = power })
	end)
	assertTrue(table.isfrozen(marker), "endpoint marker must be frozen")
	assertEqual(marker.__rogrid_endpoint, true)
	assertEqual(marker.kind, "event")

	RoGrid._internal.registerServerModule("Combat/Actions", { swing = marker }, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerEventProxy("Combat/Actions", "swing", "event")
	assertTrue(table.isfrozen(proxy), "proxy must be frozen")

	-- Valid fire
	proxy.fire("Sword", 50)
	task.wait()
	assertEqual(#calls, 1, "valid event should invoke handler once")
	assertEqual(calls[1].player, alice)
	assertEqual(calls[1].weapon, "Sword")
	assertEqual(calls[1].power, 50)

	-- Invalid fires (wrong types, NaN, extra arg)
	local warnsBefore = #env.warnings
	proxy.fire("Sword", 0 / 0)
	proxy.fire(123, 50)
	proxy.fire("Sword", 50, "extra-arg")
	task.wait()
	assertEqual(#calls, 1, "invalid events must NOT invoke handler")
	assertEqual(#env.warnings, warnsBefore + 3, "invalid events must warn")

	RoGrid._internal.resetEnv()
end)

--------------------------------------------------------------------------------
-- 3. Unreliable Server Event Tests
--------------------------------------------------------------------------------

test("RoGrid.unreliable: creates UnreliableRemoteEvent, validates payload, delivers", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-unrel-1",
		server = {
			["Movement/Sync"] = {
				position = {
					kind = "unreliable" :: "unreliable",
					validateArgs = Validators.tuple({
						Validators.datatype("Vector3"),
					}),
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)

	local remote = env.ReplicatedStorage
		:FindFirstChild("__RoGridNet")
		:FindFirstChild("Server")
		:FindFirstChild("Movement/Sync::position")
	assertTrue(remote ~= nil, "unreliable remote must exist")
	assertEqual(remote.ClassName, "UnreliableRemoteEvent", "must be UnreliableRemoteEvent")

	local received: { any } = {}
	local marker = RoGrid.unreliable(function(player: any, pos: any)
		table.insert(received, { player = player, pos = pos })
	end)
	assertTrue(table.isfrozen(marker))
	assertEqual(marker.kind, "unreliable")

	RoGrid._internal.registerServerModule("Movement/Sync", { position = marker }, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerEventProxy("Movement/Sync", "position", "unreliable")
	local vec = makeMockDatatype("Vector3", { X = 10, Y = 20, Z = 30 })

	proxy.fire(vec)
	proxy.fire({ X = 10, Y = 20, Z = 30 }) -- invalid plain table
	task.wait()

	assertEqual(#received, 1, "only valid Vector3 payload should be delivered")
	assertEqual(received[1].player, alice)
	assertEqual(received[1].pos, vec)

	RoGrid._internal.resetEnv()
end)

--------------------------------------------------------------------------------
-- 4. Server -> Client Events (fire, fireAll, fireExcept, fireList + validation)
--------------------------------------------------------------------------------

test("Server -> Client events: fire, fireAll, fireExcept, fireList & client validation", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	local bob = env.addPlayer("Bob")
	local charlie = env.addPlayer("Charlie")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-client-1",
		server = {},
		client = {
			["HUD/Notify"] = {
				toast = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({
						Validators.string,
						Validators.number,
					}),
				},
				tick = {
					kind = "unreliable" :: "unreliable",
					validateArgs = Validators.tuple({ Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local clientFolder = env.ReplicatedStorage
		:FindFirstChild("__RoGridNet")
		:FindFirstChild("Client")
	local toastRemote = clientFolder:FindFirstChild("HUD/Notify::toast")
	local tickRemote = clientFolder:FindFirstChild("HUD/Notify::tick")
	assertEqual(toastRemote.ClassName, "RemoteEvent")
	assertEqual(tickRemote.ClassName, "UnreliableRemoteEvent")

	-- Track validated deliveries on Alice (localPlayer) via registerClientModule
	local aliceValidated: { { text: string, duration: number } } = {}
	RoGrid._internal.registerClientModule("HUD/Notify", {
		toast = RoGrid.event(function(text: string, duration: number)
			table.insert(aliceValidated, { text = text, duration = duration })
		end),
		tick = RoGrid.unreliable(function(_dt: number) end),
	}, schema)

	-- Track raw deliveries per player
	local byPlayer: { [any]: { string } } = { [alice] = {}, [bob] = {}, [charlie] = {} }
	for _, p in ipairs({ alice, bob, charlie }) do
		toastRemote:GetClientSignalFor(p):Connect(function(text: any)
			table.insert(byPlayer[p], tostring(text))
		end)
	end

	local clientProxy = RoGrid._internal.createClientEventProxy("HUD/Notify", "toast", "event")
	assertTrue(table.isfrozen(clientProxy))

	-- fire(player, ...)
	clientProxy.fire(bob, "only-bob", 3)
	-- fireAll(...)
	clientProxy.fireAll("everyone", 5)
	-- fireExcept(bob, ...)
	clientProxy.fireExcept(bob, "not-bob", 2)
	-- fireList({ alice, charlie }, ...)
	clientProxy.fireList({ alice, charlie }, "subset", 1)
	-- invalid payload sent to alice directly: client validator must drop it
	clientProxy.fire(alice, 9999, "bad-type")
	task.wait()

	-- Verify exact targets per player
	assertEqual(#byPlayer[alice], 4) -- everyone, not-bob, subset, invalid raw
	assertEqual(byPlayer[alice][1], "everyone")
	assertEqual(byPlayer[alice][2], "not-bob")
	assertEqual(byPlayer[alice][3], "subset")

	assertEqual(#byPlayer[bob], 2) -- only-bob, everyone (NOT not-bob, NOT subset)
	assertEqual(byPlayer[bob][1], "only-bob")
	assertEqual(byPlayer[bob][2], "everyone")

	assertEqual(#byPlayer[charlie], 3) -- everyone, not-bob, subset
	assertEqual(byPlayer[charlie][1], "everyone")
	assertEqual(byPlayer[charlie][2], "not-bob")
	assertEqual(byPlayer[charlie][3], "subset")

	-- Verify client-side validation on Alice dropped the invalid payload
	assertEqual(#aliceValidated, 3, "client validator must drop invalid payload")
	assertEqual(aliceValidated[1].text, "everyone")
	assertEqual(aliceValidated[2].text, "not-bob")
	assertEqual(aliceValidated[3].text, "subset")

	RoGrid._internal.resetEnv()
end)

--------------------------------------------------------------------------------
-- 5. Typed RoGrid.request Tests
--------------------------------------------------------------------------------

test("RoGrid.request: successful RPC & invalid arguments rejection", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-req-1",
		server = {
			["Shop/Api"] = {
				buyItem = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({
						Validators.string,
						Validators.number,
					}),
					validateReturn = Validators.record({
						success = Validators.boolean,
						balance = Validators.number,
					}),
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)

	local handlerInvocations = 0
	RoGrid._internal.registerServerModule("Shop/Api", {
		buyItem = RoGrid.request(function(player: any, itemId: string, qty: number)
			handlerInvocations += 1
			assertEqual(player, alice)
			return {
				success = true,
				balance = 1000 - qty * (#itemId * 10),
			}
		end),
	}, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerRequestProxy("Shop/Api", "buyItem")
	assertTrue(table.isfrozen(proxy))

	-- Valid call
	local ok, res = pcall(proxy.invoke, "potion", 2)
	assertTrue(ok, "valid RPC should succeed: " .. tostring(res))
	assertEqual(res.success, true)
	assertEqual(res.balance, 880)
	assertEqual(handlerInvocations, 1)

	-- Invalid args (NaN qty, wrong type, extra arg)
	local okBad1, errBad1 = pcall(proxy.invoke, "potion", 0 / 0)
	assertFalse(okBad1)
	assertTrue(string.find(tostring(errBad1), "Invalid request arguments", 1, true) ~= nil)

	local okBad2, errBad2 = pcall(proxy.invoke, 123, 1)
	assertFalse(okBad2)
	assertTrue(string.find(tostring(errBad2), "Invalid request arguments", 1, true) ~= nil)

	local okBad3, errBad3 = pcall(proxy.invoke, "potion", 1, "extra")
	assertFalse(okBad3)
	assertTrue(string.find(tostring(errBad3), "Invalid request arguments", 1, true) ~= nil)

	assertEqual(handlerInvocations, 1, "invalid args must never invoke handler")

	-- Raw invalid requestIds should be silently dropped without crashing or invoking handler
	local remote = env.ReplicatedStorage
		:FindFirstChild("__RoGridNet")
		:FindFirstChild("Server")
		:FindFirstChild("Shop/Api::buyItem")
	remote:FireServer()
	remote:FireServer("not-a-number", "potion", 1)
	remote:FireServer(0, "potion", 1)
	remote:FireServer(-5, "potion", 1)
	remote:FireServer(1.5, "potion", 1)
	remote:FireServer(0 / 0, "potion", 1)
	remote:FireServer(math.huge, "potion", 1)
	task.wait()
	assertEqual(handlerInvocations, 1, "invalid requestId must never invoke handler")

	RoGrid._internal.resetEnv()
end)

test("RoGrid.request: invoke is untimed by default; invokeWithTimeout rejects and cleans up pending entry", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)

	local delayCalls = 0
	local origTask = env.task
	local wrappedTask = table.clone(origTask)
	wrappedTask.delay = function(duration: number, fn: any, ...: any)
		delayCalls += 1
		return origTask.delay(duration, fn, ...)
	end
	env.task = wrappedTask
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-timeout-1",
		server = {
			["Slow/Api"] = {
				hang = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({ Validators.boolean }),
					validateReturn = Validators.string,
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)

	local stuckThreads: { thread } = {}
	RoGrid._internal.registerServerModule("Slow/Api", {
		hang = RoGrid.request(function(_player: any, shouldHang: boolean)
			if shouldHang then
				table.insert(stuckThreads, coroutine.running())
				coroutine.yield()
				return "late-reply"
			end
			return "fast-reply"
		end),
	}, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerRequestProxy("Slow/Api", "hang")

	-- Plain .invoke() schedules ZERO task.delay timers and waits until server finishes
	local okUntimed = false
	local resUntimed: any = nil
	task.spawn(function()
		okUntimed, resUntimed = pcall(proxy.invoke, true)
	end)
	task.wait(0.06)
	assertEqual(delayCalls, 0, "plain .invoke() must not schedule a timeout timer")
	assertEqual(#stuckThreads, 1)
	task.spawn(stuckThreads[1])
	table.clear(stuckThreads)
	task.wait()
	assertTrue(okUntimed, "untimed invoke should wait for reply: " .. tostring(resUntimed))
	assertEqual(resUntimed, "late-reply")

	-- Invalid timeout arguments fail immediately: bare message under pcall(fn, ...) and blames caller under wrapper
	local okZero, errZero = pcall(proxy.invokeWithTimeout, 0, false)
	assertFalse(okZero)
	assertEqual(errZero, "invokeWithTimeout expects a positive finite timeout in seconds")
	local okWrap, errWrap = pcall(function()
		proxy.invokeWithTimeout(0, false)
	end)
	assertFalse(okWrap)
	assertTrue(
		string.find(tostring(errWrap), "runtime.spec", 1, true) ~= nil,
		"invalid timeout error must blame caller, got: " .. tostring(errWrap)
	)
	assertFalse(pcall(proxy.invokeWithTimeout, -1, false))
	assertFalse(pcall(proxy.invokeWithTimeout, 0 / 0, false))
	assertFalse(pcall(proxy.invokeWithTimeout, math.huge, false))
	assertFalse(pcall(proxy.invokeWithTimeout, ("5" :: any), false))

	-- Opt-in invokeWithTimeout rejects on hang with exact bare message and cleans up pending entry
	local ok, err = pcall(proxy.invokeWithTimeout, 0.05, true)
	assertFalse(ok, "hanging request with invokeWithTimeout must time out")
	assertEqual(err, "RoGrid request timed out", "invokeWithTimeout must return exact bare timeout string")
	assertEqual(delayCalls, 1)

	-- Resume stuck handler to simulate a late reply after timeout; should not crash
	for _, th in ipairs(stuckThreads) do
		task.spawn(th)
	end
	table.clear(stuckThreads)
	task.wait()

	-- invokeWithTimeout succeeds when server responds before deadline
	local ok2, res2 = pcall(proxy.invokeWithTimeout, 2, false)
	assertTrue(ok2, "request after timeout should succeed: " .. tostring(res2))
	assertEqual(res2, "fast-reply")

	RoGrid._internal.resetEnv()
end)

test("RoGrid.request: handles concurrent yielding requests without artificial framework cap", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	local bob = env.addPlayer("Bob")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-concurrent-1",
		server = {
			["Work/Api"] = {
				compute = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({ Validators.number }),
					validateReturn = Validators.number,
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)

	local held: { thread } = {}
	RoGrid._internal.registerServerModule("Work/Api", {
		compute = RoGrid.request(function(_player: any, n: number)
			table.insert(held, coroutine.running())
			coroutine.yield()
			return n * 10
		end),
	}, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerRequestProxy("Work/Api", "compute")

	-- Launch 25 concurrent yielding requests for Alice (well above old hardcoded 16)
	local results: { [number]: { ok: boolean, value: any } } = {}
	for i = 1, 25 do
		task.spawn(function()
			local ok, val = pcall(proxy.invoke, i)
			results[i] = { ok = ok, value = val }
		end)
	end
	task.wait()
	assertEqual(#held, 25, "all 25 concurrent requests should run without hitting a framework cap")

	local toResume = table.clone(held)
	table.clear(held)
	for _, th in ipairs(toResume) do
		task.spawn(th)
	end
	task.wait()

	for i = 1, 25 do
		assertTrue(results[i] ~= nil and results[i].ok, "request #" .. tostring(i) .. " must succeed")
		assertEqual(results[i].value, i * 10)
	end

	-- PlayerRemoving while a request is yielding finishes safely without error
	env.setLocalPlayer(bob)
	task.spawn(function()
		pcall(proxy.invoke, 8)
	end)
	task.wait()
	assertEqual(#held, 1)
	env.removePlayer(bob)
	task.spawn(held[1])
	task.wait()

	RoGrid._internal.resetEnv()
end)

test("RoGrid.request: no stack-trace leakage & return validation failure", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-err-1",
		server = {
			["Secure/Api"] = {
				crash = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({}),
					validateReturn = Validators.string,
				},
				badReturn = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({}),
					validateReturn = Validators.number,
				},
				healthy = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({}),
					validateReturn = Validators.string,
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("Secure/Api", {
		crash = RoGrid.request(function(_player: any)
			error("SECRET_DB_PASSWORD /internal/path.luau:42")
		end),
		badReturn = RoGrid.request(function(_player: any)
			return "definitely-not-a-number" :: any
		end),
		healthy = RoGrid.request(function(_player: any)
			return "still-alive"
		end),
	}, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local crashProxy = RoGrid._internal.createServerRequestProxy("Secure/Api", "crash")
	local badRetProxy = RoGrid._internal.createServerRequestProxy("Secure/Api", "badReturn")
	local healthyProxy = RoGrid._internal.createServerRequestProxy("Secure/Api", "healthy")

	-- Handler throws sensitive error
	local okCrash, errCrash = pcall(crashProxy.invoke)
	assertFalse(okCrash, "crashing handler must reject client call")
	local errStr = tostring(errCrash)
	assertTrue(
		string.find(errStr, "Internal server error", 1, true) ~= nil,
		"client must see 'Internal server error', got: " .. errStr
	)
	assertFalse(
		string.find(errStr, "SECRET_DB_PASSWORD", 1, true) ~= nil,
		"client must NEVER receive secret error message!"
	)
	assertFalse(
		string.find(errStr, "/internal/path.luau", 1, true) ~= nil,
		"client must NEVER receive internal file paths!"
	)

	-- Verify server warn received the full error details
	local serverLoggedSecret = false
	for _, w in ipairs(env.warnings) do
		if string.find(w, "SECRET_DB_PASSWORD", 1, true) ~= nil then
			serverLoggedSecret = true
			break
		end
	end
	assertTrue(serverLoggedSecret, "server warn must receive full error details")

	-- Return value validation failure
	local okBadRet, errBadRet = pcall(badRetProxy.invoke)
	assertFalse(okBadRet, "invalid return value must reject client call")
	local badRetStr = tostring(errBadRet)
	assertTrue(
		string.find(badRetStr, "Internal server error", 1, true) ~= nil,
		"return validation failure must return 'Internal server error', got: " .. badRetStr
	)
	assertFalse(
		string.find(badRetStr, "definitely-not-a-number", 1, true) ~= nil,
		"return validation error must not leak internal return data"
	)

	-- Verify subsequent requests still succeed after earlier errors
	local okHealthy, resHealthy = pcall(healthyProxy.invoke)
	assertTrue(okHealthy)
	assertEqual(resHealthy, "still-alive")

	RoGrid._internal.resetEnv()
end)

--------------------------------------------------------------------------------
-- 6. Schema Revision & Ready Synchronization Tests
--------------------------------------------------------------------------------

test("Schema revision check: waits for Ready, succeeds on match, errors on mismatch", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local serverSchema = {
		revision = "abc123def456",
		server = {},
		client = {},
	}
	local matchingClientSchema = {
		revision = "abc123def456",
		server = {},
		client = {},
	}
	local mismatchedClientSchema = {
		revision = "old-rev-999",
		server = {},
		client = {},
	}

	RoGrid._internal.initServer(serverSchema)

	-- Start initClient BEFORE markServerReady: must wait until Ready == true
	local clientReady = false
	local clientErr: any = nil
	task.spawn(function()
		local ok, err = pcall(RoGrid._internal.initClient, matchingClientSchema)
		if ok then
			clientReady = true
		else
			clientErr = err
		end
	end)
	task.wait()
	assertFalse(clientReady, "initClient must wait until markServerReady is called")
	assertEqual(clientErr, nil)

	RoGrid._internal.markServerReady()
	task.wait()
	assertTrue(clientReady, "initClient must complete once server is marked ready")
	assertEqual(clientErr, nil)

	-- Mismatched revision must throw a clear error
	local okMismatch, errMismatch = pcall(RoGrid._internal.initClient, mismatchedClientSchema)
	assertFalse(okMismatch, "mismatched revision must error")
	local msg = tostring(errMismatch)
	assertTrue(
		string.find(msg, "RoGrid schema revision mismatch", 1, true) ~= nil,
		"expected clear revision mismatch error, got: " .. msg
	)
	assertTrue(string.find(msg, "abc123def456", 1, true) ~= nil)
	assertTrue(string.find(msg, "old-rev-999", 1, true) ~= nil)

	RoGrid._internal.resetEnv()
end)

--------------------------------------------------------------------------------
-- 7. Direct Local Invocation of Endpoint Markers (__call)
--------------------------------------------------------------------------------

test("Endpoint markers are directly callable via __call on the same realm", function()
	local eventCalledWith: { any } = {}
	local setReady = RoGrid.event(function(player: any, ready: boolean)
		eventCalledWith = { player, ready }
		return "event-ok"
	end)

	local aimCalledWith: { any } = {}
	local aim = RoGrid.unreliable(function(player: any, x: number, y: number)
		aimCalledWith = { player, x, y }
		return x + y
	end)

	local getLoadout = RoGrid.request(function(player: any, slot: number)
		return { owner = player, slot = slot * 10 }
	end)

	assertTrue(table.isfrozen(setReady), "event marker must remain frozen")
	assertTrue(table.isfrozen(aim), "unreliable marker must remain frozen")
	assertTrue(table.isfrozen(getLoadout), "request marker must remain frozen")

	local evRet = (setReady :: any)("Alice", true)
	assertEqual(evRet, "event-ok")
	assertEqual(eventCalledWith[1], "Alice")
	assertEqual(eventCalledWith[2], true)

	local aimRet = (aim :: any)("Alice", 3, 4)
	assertEqual(aimRet, 7)
	assertEqual(aimCalledWith[1], "Alice")
	assertEqual(aimCalledWith[2], 3)
	assertEqual(aimCalledWith[3], 4)

	local reqRet = (getLoadout :: any)("Alice", 2)
	assertEqual(reqRet.owner, "Alice")
	assertEqual(reqRet.slot, 20)
end)

--------------------------------------------------------------------------------
-- 8. World Tag Lifecycle Tests (RoGrid.tag)
--------------------------------------------------------------------------------

test("RoGrid.tag: mounts existing & dynamic instances, runs cleanup on untag, prevents double-mount", function()
	local env = createMockEnv()
	RoGrid._internal.setEnv(env)

	local existingDoor = env.makeInstance("Model", "FrontDoor")
	local dynamicDoor = env.makeInstance("Model", "BackDoor")
	env.CollectionService:AddTag(existingDoor, "Door")

	local mountedNames: { string } = {}
	local cleanedNames: { string } = {}

	RoGrid.tag("Door", function(door: any)
		table.insert(mountedNames, door.Name)
		return function()
			table.insert(cleanedNames, door.Name)
		end
	end, "Model")

	task.wait()
	assertEqual(#mountedNames, 1, "existing tagged instance must mount immediately")
	assertEqual(mountedNames[1], "FrontDoor")

	-- Firing added signal again for an already-mounted instance must NOT double-mount
	env.CollectionService:GetInstanceAddedSignal("Door"):Fire(existingDoor)
	task.wait()
	assertEqual(#mountedNames, 1, "already-mounted instance must not double-mount")

	-- Dynamically tagging a new instance mounts it
	env.CollectionService:AddTag(dynamicDoor, "Door")
	task.wait()
	assertEqual(#mountedNames, 2, "newly tagged instance must mount")
	assertEqual(mountedNames[2], "BackDoor")

	-- Removing tag triggers returned cleanup function
	env.CollectionService:RemoveTag(existingDoor, "Door")
	assertEqual(#cleanedNames, 1, "untagged instance must run cleanup")
	assertEqual(cleanedNames[1], "FrontDoor")

	-- Removing again is a no-op
	env.CollectionService:GetInstanceRemovedSignal("Door"):Fire(existingDoor)
	assertEqual(#cleanedNames, 1, "double untag must not double-run cleanup")

	RoGrid._internal.resetEnv()
end)

test("RoGrid.tag: early untag during async yielding mount still runs cleanup", function()
	local env = createMockEnv()
	RoGrid._internal.setEnv(env)

	local coin = env.makeInstance("Part", "GoldCoin")
	local cleanupRan = false
	local mountFinished = false

	RoGrid.tag("Coin", function(_instance: any)
		task.wait(0.05)
		mountFinished = true
		return function()
			cleanupRan = true
		end
	end, "BasePart")

	env.CollectionService:AddTag(coin, "Coin")
	task.wait(0.01)
	-- Remove tag BEFORE async handler completes
	env.CollectionService:RemoveTag(coin, "Coin")
	assertFalse(cleanupRan, "cleanup cannot run before handler returns it")

	task.wait(0.08)
	assertTrue(mountFinished, "async handler should finish")
	assertTrue(cleanupRan, "cleanup returned after early untag must run immediately")

	RoGrid._internal.resetEnv()
end)

test("RoGrid.tag: runtime IsA class guard warns and skips mismatched classes (via schema & explicit)", function()
	local env = createMockEnv()
	RoGrid._internal.setEnv(env)

	-- Initialize server schema carrying tag -> expectedClass mapping
	local schema = {
		revision = "rev-tags-1",
		server = {},
		client = {},
		serverTags = {
			Door = "Model",
		},
	}
	RoGrid._internal.initServer(schema)

	local badFolder = env.makeInstance("Folder", "NotADoor")
	local goodModel = env.makeInstance("Model", "RealDoor")
	env.CollectionService:AddTag(badFolder, "Door")
	env.CollectionService:AddTag(goodModel, "Door")

	local mounted: { string } = {}
	RoGrid.tag("Door", function(door: any)
		table.insert(mounted, door.Name)
		return nil
	end)

	task.wait()
	assertEqual(#mounted, 1, "only matching Model class must be mounted")
	assertEqual(mounted[1], "RealDoor")
	assertTrue(#env.warnings >= 1, "mismatched Folder must emit a warning")
	assertTrue(
		string.find(env.warnings[1], "expected Instance of class 'Model'", 1, true) ~= nil,
		"expected clear class mismatch warning, got: " .. tostring(env.warnings[1])
	)

	RoGrid._internal.resetEnv()
end)

--------------------------------------------------------------------------------
-- 9. Replicated State Tests (RoGrid.state & RoGrid.playerState)
--------------------------------------------------------------------------------

test("RoGrid.state: global hydration, explicit {set, remove} patches, atomic arrays, watch & Disconnect", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local matchValidator = Validators.record({
		phase = Validators.union({
			Validators.literal("lobby"),
			Validators.literal("playing"),
		}),
		timeLeft = Validators.number,
		banner = Validators.optional(Validators.string),
		scores = Validators.array(Validators.number),
	})

	local schema = {
		revision = "rev-state-1",
		server = {},
		client = {},
		state = {
			Match = {
				state = {
					kind = "state" :: "state",
					validateValue = matchValidator,
				},
			},
		},
		playerState = {},
	}

	RoGrid._internal.initServer(schema)

	local Match = {
		state = RoGrid.state({
			phase = "lobby",
			timeLeft = 30,
			banner = "Warmup",
			scores = { 1, 2 },
		}),
	}

	RoGrid._internal.registerServerModule("Match", Match, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local MatchClient = {
		state = RoGrid._internal.createGlobalStateProxy("Match", "state"),
	}

	-- Immediate hydrated snapshot on client (deeply frozen)
	local snap = MatchClient.state.get()
	assertEqual(snap.phase, "lobby")
	assertEqual(snap.timeLeft, 30)
	assertEqual(snap.banner, "Warmup")
	assertEqual(#snap.scores, 2)
	assertTrue(table.isfrozen(snap), "client snapshot must be frozen")
	assertTrue(table.isfrozen(snap.scores), "nested client arrays must be frozen")

	-- watch() fires immediately ONCE with (value, nil)
	local watchEvents: { { val: any, prev: any } } = {}
	local conn = MatchClient.state.watch(function(val: any, prev: any)
		table.insert(watchEvents, { val = val, prev = prev })
	end)
	assertEqual(#watchEvents, 1, "watch must fire immediately once")
	assertEqual(watchEvents[1].val.timeLeft, 30)
	assertEqual(watchEvents[1].prev, nil)

	-- Server update commits immediately on server, flushes via Heartbeat with explicit remove + array replace
	Match.state.update(function(s: any)
		s.timeLeft = 29
		s.banner = nil
		table.insert(s.scores, 3)
	end)
	assertEqual(Match.state.get().timeLeft, 29, "server .get() must see update immediately")
	assertEqual(Match.state.get().banner, nil)
	assertEqual(#Match.state.get().scores, 3)

	env.Heartbeat:Fire()
	task.wait()

	assertEqual(#watchEvents, 2, "client watch must fire after flush")
	assertEqual(watchEvents[2].prev.timeLeft, 30)
	assertEqual(watchEvents[2].prev.banner, "Warmup")
	assertEqual(watchEvents[2].val.timeLeft, 29)
	assertEqual(watchEvents[2].val.banner, nil, "explicit remove patch must clear optional field to nil")
	assertEqual(#watchEvents[2].val.scores, 3, "array update must replicate atomically")
	assertEqual(watchEvents[2].val.scores[3], 3)

	-- Disconnect stops further notifications (and repeated Disconnect is safe)
	conn:Disconnect()
	conn:Disconnect()
	Match.state.update(function(s: any)
		s.timeLeft = 28
	end)
	env.Heartbeat:Fire()
	task.wait()
	assertEqual(#watchEvents, 2, "disconnected watcher must not fire")
	assertEqual(MatchClient.state.get().timeLeft, 28, "client state still updates")

	RoGrid._internal.resetEnv()
end)

test("RoGrid.playerState: strict per-player isolation & late-joiner hydration", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	local bob = env.addPlayer("Bob")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local profileValidator = Validators.record({
		coins = Validators.number,
		inventory = Validators.array(Validators.string),
	})

	local schema = {
		revision = "rev-pstate-1",
		server = {},
		client = {},
		state = {},
		playerState = {
			Profile = {
				data = {
					kind = "playerState" :: "playerState",
					validateValue = profileValidator,
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	local Profile = {
		data = RoGrid.playerState({
			coins = 0,
			inventory = {},
		}),
	}
	RoGrid._internal.registerServerModule("Profile", Profile, schema)
	RoGrid._internal.markServerReady()

	-- Hydrate Alice
	RoGrid._internal.initClient(schema)
	local ProfileClient = {
		data = RoGrid._internal.createPlayerStateProxy("Profile", "data"),
	}
	assertEqual(ProfileClient.data.get().coins, 0)

	-- Track what Bob receives on __RoGridState
	local stateRemote = env.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("__RoGridState")
	local bobMessages: { any } = {}
	stateRemote:GetClientSignalFor(bob):Connect(function(msgType: any, payload: any)
		table.insert(bobMessages, { msgType = msgType, payload = payload })
	end)

	-- Mutate Alice's private state; Bob must NEVER receive Alice's delta
	Profile.data.update(alice, function(d: any)
		d.coins = 50
		table.insert(d.inventory, "Sword")
	end)
	RoGrid._internal.flushStates()
	task.wait()

	assertEqual(ProfileClient.data.get().coins, 50)
	assertEqual(ProfileClient.data.get().inventory[1], "Sword")
	assertEqual(#bobMessages, 0, "Bob must never receive Alice's private state delta")

	-- Mutate Bob's state BEFORE Bob joins (lazy init!) then Bob sends hello
	Profile.data.set(bob, { coins = 999, inventory = { "Shield" } })
	env.setLocalPlayer(bob)
	stateRemote:FireServer("hello")
	task.wait()
	assertEqual(#bobMessages, 1, "Bob should receive his initial snapshot")
	assertEqual(bobMessages[1].msgType, "snapshot")
	assertEqual(bobMessages[1].payload.player["Profile::data"].coins, 999)

	RoGrid._internal.resetEnv()
end)

test("Replicated state ordering: flushes BEFORE reliable client events and request replies", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-order-1",
		server = {
			Shop = {
				buy = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({ Validators.number }),
					validateReturn = Validators.boolean,
				},
			},
		},
		client = {
			Notifications = {
				show = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({ Validators.string }),
				},
			},
		},
		state = {
			Match = {
				state = {
					kind = "state" :: "state",
					validateValue = Validators.record({ phase = Validators.string }),
				},
			},
		},
		playerState = {
			Profile = {
				data = {
					kind = "playerState" :: "playerState",
					validateValue = Validators.record({ coins = Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)

	local Match = {
		state = RoGrid.state({ phase = "lobby" }),
	}
	local Profile = {
		data = RoGrid.playerState({ coins = 100 }),
	}
	local Shop = {
		buy = RoGrid.request(function(player: any, cost: number)
			Profile.data.update(player, function(d: any)
				d.coins -= cost
			end)
			return true
		end),
	}

	RoGrid._internal.registerServerModule("Match", Match, schema)
	RoGrid._internal.registerServerModule("Profile", Profile, schema)
	RoGrid._internal.registerServerModule("Shop", Shop, schema)
	RoGrid._internal.markServerReady()

	RoGrid._internal.initClient(schema)

	local MatchNet = { state = RoGrid._internal.createGlobalStateProxy("Match", "state") }
	local ProfileNet = { data = RoGrid._internal.createPlayerStateProxy("Profile", "data") }

	local observedPhaseInEvent: string? = nil
	local NotificationsClient = {
		show = RoGrid.event(function(_msg: string)
			observedPhaseInEvent = MatchNet.state.get().phase
		end),
	}
	RoGrid._internal.registerClientModule("Notifications", NotificationsClient, schema)

	-- 1. Reliable event ordering (WITHOUT firing Heartbeat!)
	local NotificationsNet = {
		show = RoGrid._internal.createClientEventProxy("Notifications", "show", "event"),
	}
	Match.state.update(function(s: any)
		s.phase = "playing"
	end)
	NotificationsNet.show.fireAll("Go!")
	task.wait()
	assertEqual(
		observedPhaseInEvent,
		"playing",
		"state update MUST arrive on client before subsequent reliable event handler runs"
	)

	-- 2. Request reply ordering (WITHOUT firing Heartbeat!)
	local ShopNet = {
		buy = RoGrid._internal.createServerRequestProxy("Shop", "buy"),
	}
	local ok, bought = pcall(ShopNet.buy.invoke, 35)
	assertTrue(ok and bought == true)
	assertEqual(
		ProfileNet.data.get().coins,
		65,
		"playerState update MUST arrive on client before RoGrid.request reply resolves"
	)

	RoGrid._internal.resetEnv()
end)

test("State guards: non-yielding, no-return, rollback on error, re-entrancy, frozen draft, colon-call", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	RoGrid._internal.setEnv(env)

	-- Passing a factory function to state / playerState must error
	local okStateFn, errStateFn = pcall(function()
		RoGrid.state(function()
			return { count = 1 }
		end)
	end)
	assertFalse(okStateFn, "passing a function to RoGrid.state must error")
	assertTrue(string.find(tostring(errStateFn), "not a factory function", 1, true) ~= nil)

	local okPlayerStateFn, errPlayerStateFn = pcall(function()
		RoGrid.playerState(function()
			return { coins = 10 }
		end)
	end)
	assertFalse(okPlayerStateFn, "passing a function to RoGrid.playerState must error")
	assertTrue(string.find(tostring(errPlayerStateFn), "not a factory function", 1, true) ~= nil)

	local st = RoGrid.state({ count = 1 })
	local ps = RoGrid.playerState({ coins = 10 })

	-- Yield inside update fails and leaves state untouched
	local okYield, errYield = pcall(function()
		st.update(function(s: any)
			s.count = 999
			task.wait(0.01)
		end)
	end)
	assertFalse(okYield, "yielding inside update must error")
	assertTrue(string.find(tostring(errYield), "must not yield", 1, true) ~= nil)
	assertEqual(st.get().count, 1)

	-- Returning non-nil value from update fails and leaves state untouched
	local okRet, errRet = pcall(function()
		st.update(function(s: any)
			s.count = 50
			return s :: any
		end)
	end)
	assertFalse(okRet, "returning a value from update must error")
	assertTrue(string.find(tostring(errRet), "must not return a value", 1, true) ~= nil)
	assertEqual(st.get().count, 1)

	-- Error inside update rolls back cleanly
	local okThrow = pcall(function()
		st.update(function(s: any)
			s.count = 777
			error("boom")
		end)
	end)
	assertFalse(okThrow)
	assertEqual(st.get().count, 1)

	-- Re-entrant update is rejected
	local okReent, errReent = pcall(function()
		st.update(function(_s: any)
			st.update(function(s2: any)
				s2.count = 2
			end)
		end)
	end)
	assertFalse(okReent)
	assertTrue(string.find(tostring(errReent), "re-entrant", 1, true) ~= nil)

	-- Held draft is deeply frozen after commit
	local capturedDraft: any = nil
	st.update(function(s: any)
		s.count = 2
		capturedDraft = s
	end)
	local okMutateHeld = pcall(function()
		capturedDraft.count = 999
	end)
	assertFalse(okMutateHeld, "mutating a draft after commit must error")

	-- Colon syntax on playerState gives clear error message
	local okColon, errColon = pcall(function()
		(ps :: any):update(alice, function(d: any)
			d.coins += 1
		end)
	end)
	assertFalse(okColon, "colon call on playerState must error")
	assertTrue(
		string.find(tostring(errColon), "with a dot (.), not a colon (:)", 1, true) ~= nil,
		"expected colon guidance error, got: " .. tostring(errColon)
	)

	RoGrid._internal.resetEnv()
end)

test("Deferred PlayerRemoving cleanup preserves .get(player) for saves and ignores late writes", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-leave-1",
		server = {},
		client = {},
		state = {},
		playerState = {
			Profile = {
				data = {
					kind = "playerState" :: "playerState",
					validateValue = Validators.record({ coins = Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	local Profile = {
		data = RoGrid.playerState({ coins = 0 }),
	}
	RoGrid._internal.registerServerModule("Profile", Profile, schema)
	RoGrid._internal.markServerReady()

	Profile.data.set(alice, { coins = 420 })

	-- User DataStore save listener connected AFTER initServer
	local savedCoins: number? = nil
	env.Players.PlayerRemoving:Connect(function(player: any)
		savedCoins = Profile.data.get(player).coins
	end)

	env.removePlayer(alice)
	assertEqual(savedCoins, 420, "PlayerRemoving save handler must still be able to read Profile.data.get(player)")

	-- Wait for deferred cleanup
	task.wait()

	-- Late async write after leave must warn and no-op (never resurrect!)
	local warnsBefore = #env.warnings
	Profile.data.set(alice, { coins = 9999 })
	Profile.data.update(alice, function(d: any)
		d.coins += 1
	end)
	assertTrue(#env.warnings >= warnsBefore + 2, "writes after leave must warn")

	local okReadAfterLeave = pcall(Profile.data.get, alice)
	assertFalse(okReadAfterLeave, "cleaned-up player entry must not be resurrected")

	RoGrid._internal.resetEnv()
end)

test("Anti-DoS: state snapshot 'hello' handshake is rate-limited per player", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-rl-1",
		server = {},
		client = {},
		state = {
			Match = {
				state = {
					kind = "state" :: "state",
					validateValue = Validators.record({ phase = Validators.string }),
				},
			},
		},
		playerState = {},
	}

	RoGrid._internal.initServer(schema)
	local Match = {
		state = RoGrid.state({ phase = "lobby" }),
	}
	RoGrid._internal.registerServerModule("Match", Match, schema)
	RoGrid._internal.markServerReady()

	local stateRemote = env.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("__RoGridState")
	local snapshots = 0
	stateRemote.OnClientEvent:Connect(function(msgType: any)
		if msgType == "snapshot" then
			snapshots += 1
		end
	end)

	-- 4 rapid "hello" calls within the 10s window: first 3 succeed, 4th is rate-limited
	local warnsBefore = #env.warnings
	stateRemote:FireServer("hello")
	stateRemote:FireServer("hello")
	stateRemote:FireServer("hello")
	stateRemote:FireServer("hello")
	task.wait()

	assertEqual(snapshots, 3, "expected 3 allowed snapshots in rate-limit window")
	assertTrue(#env.warnings > warnsBefore, "rate-limited hello must emit a warning")

	-- After window passes, hello works again
	env.advanceClock(11)
	stateRemote:FireServer("hello")
	task.wait()
	assertEqual(snapshots, 4, "hello should succeed again after rate-limit window resets")

	RoGrid._internal.resetEnv()
end)

--------------------------------------------------------------------------------
-- 10. Runtime Hardening Regression Tests
--------------------------------------------------------------------------------

test("Validators.datatype: rejects NaN and infinity in Vector3 and CFrame", function()
	local isVec3 = Validators.datatype("Vector3")
	assertTrue(isVec3(roblox.Vector3.new(1, -2.5, 3)))
	assertFalse(isVec3(roblox.Vector3.new(0 / 0, 0, 0)), "Vector3 NaN X must fail")
	assertFalse(isVec3(roblox.Vector3.new(0, math.huge, 0)), "Vector3 +inf Y must fail")
	assertFalse(isVec3(roblox.Vector3.new(0, 0, -math.huge)), "Vector3 -inf Z must fail")

	local isCF = Validators.datatype("CFrame")
	assertTrue(isCF(roblox.CFrame.new(1, 2, 3)))
	assertFalse(isCF(roblox.CFrame.new(0 / 0, 0, 0)), "CFrame NaN position must fail")
	assertFalse(isCF(roblox.CFrame.new(math.huge, 0, 0)), "CFrame +inf position must fail")
	assertFalse(
		isCF(roblox.CFrame.new(0, 0, 0, 1, 0, 0, 0, 0 / 0, 0, 0, 0, 1)),
		"CFrame NaN rotation component must fail"
	)

	-- PhysicalProperties finite component checks
	local env = createMockEnv()
	RoGrid._internal.setEnv(env)
	local isPhys = Validators.datatype("PhysicalProperties")
	local goodPhys = makeMockDatatype("PhysicalProperties", {
		Density = 1,
		Friction = 0.5,
		Elasticity = 0.3,
		FrictionWeight = 1,
		ElasticityWeight = 1,
	})
	local badPhys = makeMockDatatype("PhysicalProperties", {
		Density = 0 / 0,
		Friction = 0.5,
		Elasticity = 0.3,
		FrictionWeight = 1,
		ElasticityWeight = 1,
	})
	assertTrue(isPhys(goodPhys), "finite PhysicalProperties must pass")
	assertFalse(isPhys(badPhys), "NaN PhysicalProperties must fail")
	RoGrid._internal.resetEnv()
end)

test("initServer: attaches OnServerEvent sink listeners to client-bound remotes", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-sink-1",
		server = {},
		client = {
			["HUD/Alerts"] = {
				banner = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({ Validators.string }),
				},
				pulse = {
					kind = "unreliable" :: "unreliable",
					validateArgs = Validators.tuple({ Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)

	local clientFolder = env.ReplicatedStorage
		:FindFirstChild("__RoGridNet")
		:FindFirstChild("Client")
	local bannerRemote = clientFolder:FindFirstChild("HUD/Alerts::banner")
	local pulseRemote = clientFolder:FindFirstChild("HUD/Alerts::pulse")

	assertTrue(#bannerRemote.OnServerEvent._listeners >= 1, "reliable client remote must have OnServerEvent sink")
	assertTrue(#pulseRemote.OnServerEvent._listeners >= 1, "unreliable client remote must have OnServerEvent sink")

	-- Firing from a client must drain cleanly without error or warnings
	bannerRemote:FireServer("forged")
	pulseRemote:FireServer(123)
	task.wait()
	assertEqual(#env.warnings, 0)

	RoGrid._internal.resetEnv()
end)

test("Warnings: escapes newlines, truncates long values, and rate-limits per player", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	local bob = env.addPlayer("Bob")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	-- Direct validator error escaping & truncation
	local hugeForged = "bad\nforged\r" .. string.rep("X", 10000)
	local okVal, errVal = Validators.literal("expected")(hugeForged)
	assertFalse(okVal)
	assertTrue(type(errVal) == "string")
	local errStr = errVal :: string
	assertFalse(string.find(errStr, "\n", 1, true) ~= nil, "raw newline must be escaped")
	assertFalse(string.find(errStr, "\r", 1, true) ~= nil, "raw CR must be escaped")
	assertTrue(string.find(errStr, "\\n", 1, true) ~= nil, "escaped \\n must appear in preview")
	assertTrue(string.find(errStr, "...", 1, true) ~= nil, "long value must be truncated with ...")
	assertTrue(#errStr < 160, "truncated validator error must stay bounded, got len " .. tostring(#errStr))

	-- Server-side per-player warning throttle (max 5 within window)
	local schema = {
		revision = "rev-warn-rl-1",
		server = {
			Chat = {
				send = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({ Validators.literal("ok") }),
				},
				boom = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({}),
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("Chat", {
		send = RoGrid.event(function(_player: any, _msg: string) end),
		boom = RoGrid.event(function(_player: any)
			error("forged\n[FAKE] admin login")
		end),
	}, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerEventProxy("Chat", "send", "event")
	local boomProxy = RoGrid._internal.createServerEventProxy("Chat", "boom", "event")
	for _ = 1, 20 do
		proxy.fire(hugeForged)
	end
	task.wait()

	assertEqual(#env.warnings, 5, "20 invalid packets from one player must emit at most 5 warnings in window")
	for _, w in ipairs(env.warnings) do
		assertFalse(string.find(w, "\n", 1, true) ~= nil, "server warning must not contain raw newlines")
		assertTrue(#w < 256, "server warning must remain bounded")
	end

	-- Another player has an independent budget
	env.setLocalPlayer(bob)
	proxy.fire("wrong")
	task.wait()
	assertEqual(#env.warnings, 6, "Bob must not be throttled by Alice's warnings")

	-- After window expires, Alice's warnings resume
	env.advanceClock(11)
	env.setLocalPlayer(alice)
	proxy.fire("wrong")
	task.wait()
	assertEqual(#env.warnings, 7, "Alice's warning budget must reset after window")

	-- No-checks event handler errors also strip newlines from server warnings
	boomProxy.fire()
	task.wait()
	assertEqual(#env.warnings, 8)
	assertTrue(
		string.find(env.warnings[#env.warnings], "\n", 1, true) == nil,
		"no-checks handler warning must strip newlines"
	)

	RoGrid._internal.resetEnv()
end)

test("PlayerRemoving: rejects post-leave state handshake and clears player tracking", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-departed-1",
		server = {},
		client = {},
		state = {
			Match = {
				state = {
					kind = "state" :: "state",
					validateValue = Validators.record({ phase = Validators.string }),
				},
			},
		},
		playerState = {
			Profile = {
				data = {
					kind = "playerState" :: "playerState",
					validateValue = Validators.record({ coins = Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	local Match = {
		state = RoGrid.state({ phase = "lobby" }),
	}
	local Profile = {
		data = RoGrid.playerState({ coins = 10 }),
	}
	RoGrid._internal.registerServerModule("Match", Match, schema)
	RoGrid._internal.registerServerModule("Profile", Profile, schema)
	RoGrid._internal.markServerReady()

	local stateRemote = env.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("__RoGridState")
	local snapshots = 0
	stateRemote.OnClientEvent:Connect(function(msgType: any)
		if msgType == "snapshot" then
			snapshots += 1
		end
	end)

	-- Initial handshake while active succeeds
	stateRemote:FireServer("hello")
	task.wait()
	assertEqual(snapshots, 1)

	-- Player leaves and deferred cleanup completes
	env.removePlayer(alice)
	task.wait()

	-- Post-leave handshake must be ignored and must not resurrect player state
	stateRemote:FireServer("hello")
	task.wait()
	assertEqual(snapshots, 1, "departed player must not receive snapshot on post-leave hello")
	assertFalse(pcall(Profile.data.get, alice), "departed player must not have resurrected state")

	RoGrid._internal.resetEnv()
end)

--------------------------------------------------------------------------------
-- Server Checks Tests
--------------------------------------------------------------------------------

test("Server checks: validation runs first, module checks precede endpoint checks, short-circuit & same-realm bypass", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-checks-1",
		server = {
			Admin = {
				kick = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({ Validators.string }),
				},
			},
		},
		client = {},
	}
	local serverChecks = {
		Admin = {
			hasModuleChecks = true,
			moduleCheckCount = 1,
			endpoints = {
				kick = 2,
			},
		},
	}

	RoGrid._internal.initServer(schema, nil, serverChecks)

	local trace: { string } = {}
	local allowModule = true
	local allowFirst = true
	local capturedEndpoint: any = nil

	RoGrid.checks({
		function(player: any, endpoint: any, targetName: string): boolean
			assertEqual(player, alice)
			capturedEndpoint = endpoint
			table.insert(trace, "mod:" .. targetName)
			return allowModule
		end,
	})

	local Admin = {
		kick = RoGrid.event(function(_player: any, targetName: string)
			table.insert(trace, "handler:" .. targetName)
		end, {
			checks = {
				function(_player: any, _endpoint: any, targetName: string): boolean
					table.insert(trace, "ep1:" .. targetName)
					return allowFirst
				end,
				function(_player: any, _endpoint: any, targetName: string): boolean
					table.insert(trace, "ep2:" .. targetName)
					return true
				end,
			},
		}),
	}

	-- Verify caller source points to the caller file, not runtime/init.luau
	assertTrue(
		type(Admin.kick.source) == "string" and string.find(Admin.kick.source, "runtime.spec", 1, true) ~= nil,
		"marker.source must resolve to caller module, got: " .. tostring(Admin.kick.source)
	)

	RoGrid._internal.registerServerModule("Admin", Admin, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerEventProxy("Admin", "kick", "event")

	-- 1. Invalid args fail validation BEFORE any check runs
	proxy.fire(12345 :: any)
	task.wait()
	assertEqual(#trace, 0, "invalid args must not invoke checks")

	-- 2. All checks pass in order: module -> ep1 -> ep2 -> handler
	proxy.fire("Bob")
	task.wait()
	assertEqual(table.concat(trace, ","), "mod:Bob,ep1:Bob,ep2:Bob,handler:Bob")
	assertTrue(capturedEndpoint ~= nil and table.isfrozen(capturedEndpoint), "endpoint metadata must be frozen")
	assertEqual(capturedEndpoint.module, "Admin")
	assertEqual(capturedEndpoint.name, "kick")
	assertEqual(capturedEndpoint.kind, "event")

	-- 3. Short-circuit on ep1 failure (ep2 and handler must not run)
	table.clear(trace)
	allowFirst = false
	proxy.fire("Charlie")
	task.wait()
	assertEqual(table.concat(trace, ","), "mod:Charlie,ep1:Charlie")

	-- 4. Short-circuit on module check failure
	table.clear(trace)
	allowModule = false
	allowFirst = true
	proxy.fire("Dave")
	task.wait()
	assertEqual(table.concat(trace, ","), "mod:Dave")

	-- 5. Direct same-realm call bypasses checks completely
	table.clear(trace)
	Admin.kick(alice, "DirectCall")
	assertEqual(table.concat(trace, ","), "handler:DirectCall")

	RoGrid._internal.resetEnv()
end)

test("Server checks: yielding event checks work and abort if player leaves mid-yield", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-checks-yield-1",
		server = {
			Guild = {
				claim = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({ Validators.string }),
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)

	local suspended: { thread } = {}
	local handled: { string } = {}

	local Guild = {
		claim = RoGrid.event(function(_player: any, rewardId: string)
			table.insert(handled, rewardId)
		end, {
			checks = {
				function(_player: any): boolean
					table.insert(suspended, coroutine.running())
					coroutine.yield()
					return true
				end,
			},
		}),
	}

	RoGrid._internal.registerServerModule("Guild", Guild, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerEventProxy("Guild", "claim", "event")

	-- Case 1: player stays connected while check yields -> handler runs after resume
	proxy.fire("daily-1")
	task.wait()
	assertEqual(#suspended, 1)
	assertEqual(#handled, 0)
	task.spawn(suspended[1])
	task.wait()
	assertEqual(#handled, 1)
	assertEqual(handled[1], "daily-1")

	-- Case 2: player leaves mid-yield -> handler MUST NOT run
	proxy.fire("daily-2")
	task.wait()
	assertEqual(#suspended, 2)
	env.removePlayer(alice)
	task.spawn(suspended[2])
	task.wait()
	assertEqual(#handled, 1, "handler must not run if player left during yielding check")

	RoGrid._internal.resetEnv()
end)

test("Server checks: request rejection reasons, sanitization, fail-closed errors/nil, and async checks", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-checks-req-1",
		server = {
			Shop = {
				buy = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({ Validators.string }),
					validateReturn = Validators.boolean,
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)

	local mode = "pass"
	local held: { thread } = {}
	local handlerCalls = 0

	local Shop = {
		buy = RoGrid.request(function(_player: any, _itemId: string): boolean
			handlerCalls += 1
			return true
		end, {
			checks = {
				function(_player: any): (boolean, ...string?)
					if mode == "reject-reason" then
						return false, "NotEnoughGold"
					elseif mode == "reject-default" then
						return false
					elseif mode == "reject-dirty" then
						return false, "Bad\nReason\t\194\133\226\128\174\226\128\168" .. string.rep("é", 90)
					elseif mode == "throw" then
						error("secret-db-password-leak")
					elseif mode == "nil-return" then
						return (nil :: any)
					elseif mode == "yield" then
						table.insert(held, coroutine.running())
						coroutine.yield()
						return true
					end
					return true
				end,
			},
		}),
	}

	RoGrid._internal.registerServerModule("Shop", Shop, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerRequestProxy("Shop", "buy")

	-- 1. Custom rejection reason (exact bare string with no runtime path prefix)
	mode = "reject-reason"
	local ok1, err1 = pcall(proxy.invoke, "Sword")
	assertFalse(ok1)
	assertEqual(err1, "NotEnoughGold", "request rejection must return exact bare reason string")

	-- 2. Default rejection reason (exact bare string)
	mode = "reject-default"
	local ok2, err2 = pcall(proxy.invoke, "Sword")
	assertFalse(ok2)
	assertEqual(err2, "Request rejected", "default rejection must return exact bare string")

	-- 3. Sanitizes ASCII/C1/bidi/line-separator controls without artificially truncating valid UTF-8
	mode = "reject-dirty"
	local ok3, err3 = pcall(proxy.invoke, "Sword")
	assertFalse(ok3)
	assertEqual(err3, "Bad Reason  " .. string.rep("é", 90), "sanitized rejection reason must be exact bare UTF-8 string")

	-- 4. Throwing check fails closed with exact bare string without leaking internal message
	mode = "throw"
	local warnsBefore = #env.warnings
	local ok4, err4 = pcall(proxy.invoke, "Sword")
	assertFalse(ok4)
	assertEqual(err4, "Internal server error", "throwing check must return exact bare Internal server error")
	assertEqual(#env.warnings, warnsBefore + 1)

	-- 5. Missing/non-boolean return fails closed with exact bare string and warning
	mode = "nil-return"
	local ok5, err5 = pcall(proxy.invoke, "Sword")
	assertFalse(ok5)
	assertEqual(err5, "Internal server error", "non-boolean check must return exact bare Internal server error")
	assertEqual(#env.warnings, warnsBefore + 2)
	assertEqual(handlerCalls, 0, "handler must never run on rejected or errored checks")

	-- 6. Yielding check resolves and invokes handler cleanly
	mode = "yield"
	local okAsync = false
	local resAsync: any = nil
	task.spawn(function()
		okAsync, resAsync = pcall(proxy.invoke, "Shield")
	end)
	task.wait()
	assertEqual(#held, 1)

	task.spawn(held[1])
	task.wait()
	assertTrue(okAsync)
	assertEqual(resAsync, true)
	assertEqual(handlerCalls, 1)

	-- Next call succeeds
	mode = "pass"
	local okAfter, resAfter = pcall(proxy.invoke, "Boots")
	assertTrue(okAfter)
	assertEqual(resAfter, true)
	assertEqual(handlerCalls, 2)

	-- 7. Player disconnecting mid-yield aborts without running handler or sending FireClient
	mode = "yield"
	local remote = env.ReplicatedStorage
		:FindFirstChild("__RoGridNet")
		:FindFirstChild("Server")
		:FindFirstChild("Shop::buy")
	local deliveriesBefore = #remote._deliveries
	task.spawn(function()
		pcall(proxy.invoke, "Ring")
	end)
	task.wait()
	assertEqual(#held, 2)
	env.removePlayer(alice)
	task.spawn(held[2])
	task.wait()
	assertEqual(handlerCalls, 2, "handler must not run after player leaves mid-check")
	assertEqual(#remote._deliveries, deliveriesBefore, "must not FireClient to departed player")

	RoGrid._internal.resetEnv()
end)

test("Server checks: unreliable endpoints run sync checks and reject yielding/erroring checks", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-checks-unrel-1",
		server = {
			Movement = {
				aim = {
					kind = "unreliable" :: "unreliable",
					validateArgs = Validators.tuple({ Validators.number }),
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)

	local mode = "pass"
	local received: { number } = {}

	local Movement = {
		aim = RoGrid.unreliable(function(_player: any, yaw: number)
			table.insert(received, yaw)
		end, {
			checks = {
				function(_player: any, endpoint: any, _yaw: number): boolean
					assertEqual(endpoint.kind, "unreliable")
					if mode == "reject" then
						return false
					elseif mode == "yield" then
						coroutine.yield()
						return true
					elseif mode == "error" then
						error("boom")
					elseif mode == "non-bool" then
						return ("yes" :: any)
					end
					return true
				end,
			},
		}),
	}

	RoGrid._internal.registerServerModule("Movement", Movement, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerEventProxy("Movement", "aim", "unreliable")

	proxy.fire(45)
	task.wait()
	assertEqual(#received, 1)
	assertEqual(received[1], 45)

	mode = "reject"
	proxy.fire(90)
	task.wait()
	assertEqual(#received, 1)

	local warnsBefore = #env.warnings
	mode = "yield"
	proxy.fire(180)
	task.wait()
	assertEqual(#received, 1, "yielding check on unreliable must fail closed")
	assertEqual(#env.warnings, warnsBefore + 1)
	assertTrue(string.find(env.warnings[#env.warnings], "must not yield", 1, true) ~= nil)

	mode = "error"
	proxy.fire(270)
	task.wait()
	assertEqual(#received, 1)
	assertEqual(#env.warnings, warnsBefore + 2)

	mode = "non-bool"
	proxy.fire(360)
	task.wait()
	assertEqual(#received, 1)
	assertEqual(#env.warnings, warnsBefore + 3)

	RoGrid._internal.resetEnv()
end)

test("Server checks: fail-closed boot validation catches nil check typos", function()
	local env = createMockEnv()
	RoGrid._internal.setEnv(env)

	local isAlive = function(_p: any): boolean
		return true
	end

	-- Leading nil or empty list throws immediately
	assertFalse(pcall(function()
		RoGrid.event(function(_p: any) end, { checks = { (nil :: any), isAlive } })
	end), "leading nil in checks list must throw")

	assertFalse(pcall(function()
		RoGrid.checks({})
	end), "empty RoGrid.checks list must throw")

	-- Trailing nil typo caught at registerServerModule via SERVER_CHECKS expected count
	local schema = {
		revision = "rev-checks-boot-1",
		server = {
			Vault = {
				open = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({}),
				},
			},
		},
		client = {},
	}
	local serverChecks = {
		Vault = {
			endpoints = {
				open = 2,
			},
		},
	}

	RoGrid._internal.initServer(schema, nil, serverChecks)

	-- Simulates `{ isAlive, Perms.isAdmn }` where Perms.isAdmn evaluated to nil
	local Vault = {
		open = RoGrid.event(function(_p: any) end, { checks = { isAlive, (nil :: any) } }),
	}

	local okBoot, errBoot = pcall(RoGrid._internal.registerServerModule, "Vault", Vault, schema)
	assertFalse(okBoot, "registerServerModule must fail closed when check count mismatches SERVER_CHECKS")
	assertTrue(
		string.find(tostring(errBoot), "expected 2 checks, got 1", 1, true) ~= nil,
		"unexpected error: " .. tostring(errBoot)
	)

	-- Module-level count mismatch also fails closed at boot
	RoGrid._internal.initServer(schema, nil, {
		Vault = {
			hasModuleChecks = true,
			moduleCheckCount = 2,
		},
	})
	RoGrid.checks({ isAlive, (nil :: any) })
	local Vault2 = {
		open = RoGrid.event(function(_p: any) end),
	}
	local okModBoot, errModBoot = pcall(RoGrid._internal.registerServerModule, "Vault", Vault2, schema)
	assertFalse(okModBoot, "registerServerModule must fail closed on moduleCheckCount mismatch")
	assertTrue(
		string.find(tostring(errModBoot), "expected 2 checks in RoGrid.checks", 1, true) ~= nil,
		"unexpected error: " .. tostring(errModBoot)
	)

	-- L1: calling RoGrid.checks twice in the same module throws instead of silently overwriting
	RoGrid._internal.initServer(schema)
	RoGrid.checks({ isAlive })
	assertFalse(pcall(function()
		RoGrid.checks({ isAlive })
	end), "duplicate RoGrid.checks in same module must throw")

	-- L7: registerClientModule rejects markers with server checks attached
	local clientSchema = {
		revision = "rev-client-checks-reject",
		server = {},
		client = {
			Ui = {
				notify = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({}),
				},
			},
		},
	}
	RoGrid._internal.initServer(clientSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(clientSchema)
	local okClientReg = pcall(RoGrid._internal.registerClientModule, "Ui", {
		notify = RoGrid.event(function() end, { checks = { isAlive } }),
	}, clientSchema)
	assertFalse(okClientReg, "registerClientModule must reject endpoint markers with checks")

	RoGrid._internal.resetEnv()
end)

test("Server checks hardening: --!optimize 2 caller source, unreliable yield cancellation, rate-limited check warns, throwing __tostring, and post-leave drops", function()
	-- H1: Compile the real runtime tree at optimizationLevel = 2 and verify RoGrid.checks + RoGrid.event resolve caller source
	local runtimeDir = "crates/rogrid/luau/runtime"
	local o2ModuleCache: { [string]: any } = {}
	local function loadRuntimeO2(moduleName: string): any
		local cached = o2ModuleCache[moduleName]
		if cached ~= nil then
			return cached
		end
		local src = fs.readFile(runtimeDir .. "/" .. moduleName .. ".luau")
		local bc = luau.compile(src, { optimizationLevel = 2, debugLevel = 1 })
		local modEnv = setmetatable({
			require = function(path: string): any
				local child = string.match(path, "^@self/([%w_]+)$") or string.match(path, "^%./([%w_]+)$")
				if child ~= nil then
					return loadRuntimeO2(child)
				end
				error("unexpected require in O2 test: " .. tostring(path))
			end,
		}, { __index = _G })
		local chunk = luau.load(bc, { debugName = "RoGridRuntimeO2/" .. moduleName, environment = modEnv })
		local result = chunk()
		o2ModuleCache[moduleName] = result
		return result
	end
	local RoGridO2: any = loadRuntimeO2("init")

	local o2MockEnv = createMockEnv()
	local o2Alice = o2MockEnv.addPlayer("Alice")
	o2MockEnv.setLocalPlayer(o2Alice)
	RoGridO2._internal.setEnv(o2MockEnv)

	local o2Schema = {
		revision = "rev-o2-1",
		server = {
			Admin = {
				kick = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({}),
				},
			},
		},
		client = {},
		state = {
			Admin = {
				status = {
					kind = "state" :: "state",
					validateValue = Validators.record({ level = Validators.number }),
				},
			},
		},
	}
	RoGridO2._internal.initServer(o2Schema, nil, {
		Admin = { hasModuleChecks = true, moduleCheckCount = 1 },
	})
	local o2Checked = 0
	RoGridO2.checks({
		function(_p: any): boolean
			o2Checked += 1
			return true
		end,
	})
	local o2Handled = 0
	local AdminO2 = {
		status = RoGridO2.state({ level = 1 }),
		kick = RoGridO2.event(function(_p: any)
			o2Handled += 1
		end),
	}
	assertTrue(
		type(AdminO2.kick.source) == "string" and string.find(AdminO2.kick.source, "runtime.spec", 1, true) ~= nil,
		"O2 marker.source must resolve caller module, got: " .. tostring(AdminO2.kick.source)
	)
	RoGridO2._internal.registerServerModule("Admin", AdminO2, o2Schema)
	RoGridO2._internal.markServerReady()
	RoGridO2._internal.initClient(o2Schema)
	-- Verify O2 error caller attribution blames this test call site, not an internal runtime helper
	local okBadState, errBadState = pcall(function()
		AdminO2.status.set({ level = "bad" :: any })
	end)
	assertFalse(okBadState, "O2 state.set invalid value must throw")
	assertTrue(
		type(errBadState) == "string" and string.find(errBadState, "runtime.spec", 1, true) ~= nil,
		"O2 state.set error must attribute caller file (runtime.spec), got: " .. tostring(errBadState)
	)
	RoGridO2._internal.createServerEventProxy("Admin", "kick", "event").fire()
	task.wait()
	assertEqual(o2Checked, 1, "O2 module check must run")
	assertEqual(o2Handled, 1, "O2 handler must run")
	RoGridO2._internal.resetEnv()

	-- M4 + L2 + L3 on standard runtime
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-hardening-1",
		server = {
			Hard = {
				unrel = {
					kind = "unreliable" :: "unreliable",
					validateArgs = Validators.tuple({}),
				},
				spam = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({}),
				},
				badErr = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({}),
					validateReturn = Validators.boolean,
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)

	local afterYieldRan = false
	local spamChecks = 0
	local spamHandled = 0
	local throwBadObj = true
	local badErrObj = setmetatable({}, {
		__tostring = function(): string
			error("tostring blew up")
		end,
	})

	local Hard = {
		unrel = RoGrid.unreliable(function(_p: any) end, {
			checks = {
				function(_p: any): boolean
					task.wait(0.03)
					afterYieldRan = true
					return true
				end,
			},
		}),
		spam = RoGrid.event(function(_p: any)
			spamHandled += 1
		end, {
			checks = {
				function(_p: any): boolean
					spamChecks += 1
					error("bad\nline\tmsg")
				end,
			},
		}),
		badErr = RoGrid.request(function(_p: any): boolean
			return true
		end, {
			checks = {
				function(_p: any): boolean
					if throwBadObj then
						error(badErrObj)
					end
					return true
				end,
			},
		}),
	}

	RoGrid._internal.registerServerModule("Hard", Hard, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local unrelProxy = RoGrid._internal.createServerEventProxy("Hard", "unrel", "unreliable")
	local spamProxy = RoGrid._internal.createServerEventProxy("Hard", "spam", "event")
	local badErrProxy = RoGrid._internal.createServerRequestProxy("Hard", "badErr")

	-- M4a: suspended coroutine on unreliable is cancelled so code after task.wait never runs
	unrelProxy.fire()
	task.wait(0.08)
	assertFalse(afterYieldRan, "yielding unreliable check coroutine must be cancelled")

	-- M4b: check error warnings are rate-limited per player and strip newlines
	env.advanceClock(20)
	local warnsBefore = #env.warnings
	for _ = 1, 12 do
		spamProxy.fire()
	end
	task.wait()
	assertEqual(#env.warnings - warnsBefore, 5, "check error warnings must be rate-limited per player")
	assertTrue(string.find(env.warnings[#env.warnings], "\n", 1, true) == nil, "check error warning must strip newlines")

	-- L3: error object with throwing __tostring still replies cleanly and leaves future calls healthy
	local okBad, errBad = pcall(badErrProxy.invoke)
	assertFalse(okBad)
	assertTrue(string.find(tostring(errBad), "Internal server error", 1, true) ~= nil)
	throwBadObj = false
	local okNext, resNext = pcall(badErrProxy.invoke)
	assertTrue(okNext, "subsequent request must succeed after throwing __tostring: " .. tostring(resNext))
	assertEqual(resNext, true)

	-- L2: departed player firing AFTER PlayerRemoving cleanup completes is dropped
	env.removePlayer(alice)
	task.wait()
	local checksBeforeDeparted = spamChecks
	spamProxy.fire()
	task.wait()
	assertEqual(spamChecks, checksBeforeDeparted, "departed player must be dropped before checks run")
	assertEqual(spamHandled, 0)

	RoGrid._internal.resetEnv()
end)

test("Inspector: traces every arrival, records check labels/timings, peeks state safely, and aggregates bursts", function()
	local env = createMockEnv()
	env.isStudio = false
	RoGrid._internal.setEnv(env)
	local inertSchema = { revision = "rev-insp-inert", server = {}, client = {} }
	RoGrid._internal.initServer(inertSchema)
	assertEqual(
		RoGrid._internal.attachInspector(Inspector, { projectName = "Test", buildId = 1 }),
		nil,
		"inspector must stay inert when isStudio=false"
	)
	assertEqual(env.ServerStorage:FindFirstChild("__RoGridInspector"), nil)
	RoGrid._internal.resetEnv()

	env = createMockEnv()
	env.isStudio = true
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-insp-1",
		server = {
			Shop = {
				buy = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({ Validators.string, Validators.number }),
					validateReturn = Validators.boolean,
				},
				ping = {
					kind = "unreliable" :: "unreliable",
					validateArgs = Validators.tuple({ Validators.string }),
				},
			},
		},
		client = {},
		state = {
			Shop = {
				globalCount = {
					kind = "state" :: "state",
					validateValue = Validators.record({ n = Validators.number }),
				},
			},
		},
		playerState = {
			Shop = {
				profile = {
					kind = "playerState" :: "playerState",
					validateValue = Validators.record({ gold = Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.attachInspector(Inspector, {
		projectName = "Demo",
		place = "lobby",
		companionPort = 34875,
		buildId = 7,
		revision = "rev-insp-1",
		checkLabels = {
			Shop = {
				endpoints = {
					buy = { "hasGold" },
				},
			},
		},
	})

	local bf = env.ServerStorage:FindFirstChild("__RoGridInspector")
	assertTrue(bf ~= nil, "ServerStorage.__RoGridInspector BindableFunction must exist in Studio")
	local pingRes = (bf :: any):Invoke("ping")
	assertEqual(pingRes.place, "lobby")
	assertEqual(pingRes.companionPort, 34875)

	local allowGold = false
	local Shop: any = {}
	Shop.globalCount = RoGrid.state({ n = 0 })
	Shop.profile = RoGrid.playerState({ gold = 100 })
	Shop.buy = RoGrid.request(function(player: any, _item: string, _qty: number): boolean
		Shop.profile.update(player, function(d: any)
			d.gold -= 25
		end)
		return true
	end, {
		checks = {
			function(_p: any, _ep: any): (boolean, string?)
				if not allowGold then
					return false, "NotEnoughGold"
				end
				return true
			end,
		},
	})
	Shop.ping = RoGrid.unreliable(function(_p: any, _msg: string) end)

	RoGrid._internal.registerServerModule("Shop", Shop, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local buyProxy = RoGrid._internal.createServerRequestProxy("Shop", "buy")
	local pingProxy = RoGrid._internal.createServerEventProxy("Shop", "ping", "unreliable")
	local profileClient = RoGrid._internal.createPlayerStateProxy("Shop", "profile")

	-- Hydrate Alice and verify inspector _peekAll does NOT swallow pending playerState deltas
	assertEqual(profileClient.get().gold, 100)

	-- 1. Rejected request
	local ok1, err1 = pcall(buyProxy.invoke, "sword", 1)
	assertFalse(ok1)
	assertEqual(err1, "NotEnoughGold")

	-- 2. Invalid request args (NaN)
	local ok2, _ = pcall(buyProxy.invoke, "sword", 0 / 0)
	assertFalse(ok2)

	-- 3. Successful request that mutates playerState
	allowGold = true
	local ok3, res3 = pcall(buyProxy.invoke, "sword", 1)
	assertTrue(ok3)
	assertEqual(res3, true)
	assertEqual(profileClient.get().gold, 75, "client playerState replication must remain intact")

	-- Drain via BindableFunction and verify all 3 arrivals + mutation + check label
	local drained = bf:Invoke("drain", 0)
	assertEqual(drained.projectName, "Demo")
	assertEqual(drained.buildId, 7)
	assertEqual(#drained.events, 3, "every arrival must produce exactly 1 trace")
	assertEqual(drained.events[1].outcome, "rejected")
	assertEqual(drained.events[1].checks[1].label, "hasGold")
	assertEqual(drained.events[2].outcome, "invalid")
	assertEqual(drained.events[3].outcome, "ok")
	assertEqual(drained.events[3].reply, true)
	assertEqual(#drained.mutations, 1)
	assertEqual(drained.mutations[1].via, "Shop::buy")
	assertEqual(drained.mutations[1].diffs[1].path, "gold")
	assertEqual(drained.mutations[1].diffs[1].old, 100)
	assertEqual(drained.mutations[1].diffs[1].new, 75)
	assertTrue(drained.states ~= nil and drained.states.player["Shop::profile"]["Alice"].value.gold == 75)

	-- 4. Burst traffic triggers rate-based aggregation & invalid UTF-8 / sizeWarn handled safely
	local seqBeforeBurst = drained.latestSeq
	local bigPayload = string.rep("A", 860)
	for _ = 1, 10 do
		pingProxy.fire(bigPayload)
	end
	local invalidUtf8 = string.char(0xFF, 0xFE, 0x80, 0x81)
	pingProxy.fire(invalidUtf8)
	env.advanceClock(0.3)

	local drained2 = bf:Invoke("drain", seqBeforeBurst)
	local foundAgg = false
	local foundSizeWarn = false
	for _, ev in ipairs(drained2.events) do
		if ev.aggregated == true then
			foundAgg = true
			assertTrue(ev.count >= 6, "burst should fold remaining calls into aggregated record")
		end
		if ev.sizeWarn == true then
			foundSizeWarn = true
		end
	end
	assertTrue(foundAgg, "rate-based aggregation must fold burst calls")
	assertTrue(foundSizeWarn, "860B unreliable payload must trigger sizeWarn")

	-- 5. Unchanged state drains nil states; failures survive >1,000-event generalRing overflow via failureRing
	local drainedIdle = bf:Invoke("drain", drained2.latestSeq)
	assertEqual(drainedIdle.states, nil, "unchanged state must not re-encode on idle drain")

	local seqBeforeOverflow = drainedIdle.latestSeq
	allowGold = false
	pcall(buyProxy.invoke, "void_blade", 1)
	for i = 1, 1050 do
		env.advanceClock(0.3)
		pingProxy.fire("tick" .. tostring(i))
	end
	local drainedOverflow = bf:Invoke("drain", seqBeforeOverflow)
	local survivedFailure = false
	for _, ev in ipairs(drainedOverflow.events) do
		if ev.endpoint == "Shop::buy" and ev.outcome == "rejected" then
			survivedFailure = true
			break
		end
	end
	assertTrue(survivedFailure, "rejected event must survive generalRing overflow via failureRing")

	RoGrid._internal.resetEnv()
end)

test("Inspector: S->C tracing, mid-burst errors, encoder edge cases, global state diffs, and detach", function()
	local env = createMockEnv()
	env.isStudio = true
	local alice = env.addPlayer("Alice")
	local bob = env.addPlayer("Bob")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local throwNow = false
	local schema = {
		revision = "rev-insp-edge-1",
		server = {
			Edge = {
				tick = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({ Validators.string }),
				},
				payload = {
					kind = "event" :: "event",
					validateArgs = function()
						return true
					end,
				},
			},
		},
		client = {
			Hud = {
				notify = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({ Validators.string }),
				},
			},
		},
		state = {
			Match = {
				board = {
					kind = "state" :: "state",
					validateValue = function()
						return true
					end,
				},
			},
		},
		playerState = {},
	}

	RoGrid._internal.initServer(schema)
	local insp = RoGrid._internal.attachInspector(Inspector, { projectName = "EdgeDemo", buildId = 2 })
	assertTrue(insp ~= nil)

	local Edge = {
		tick = RoGrid.event(function(_p: any, _msg: string)
			if throwNow then
				error("mid-burst-boom")
			end
		end),
		payload = RoGrid.event(function(_p: any, _a: any, _b: any, _c: any, _d: any, _e: any, _f: any) end),
	}
	local Match = {
		board = RoGrid.state({ round = 1, meta = { map = "Arena", bonus = 10 } }),
	}
	RoGrid._internal.registerServerModule("Edge", Edge, schema)
	RoGrid._internal.registerServerModule("Match", Match, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local bf = env.ServerStorage:FindFirstChild("__RoGridInspector")
	local tickProxy = RoGrid._internal.createServerEventProxy("Edge", "tick", "event")
	local payloadProxy = RoGrid._internal.createServerEventProxy("Edge", "payload", "event")
	local hudProxy = RoGrid._internal.createClientEventProxy("Hud", "notify", "event")

	-- 1. S->C discrete (fire, fireAll, fireExcept, fireList) + burst aggregation
	hudProxy.fire(alice, "one")
	hudProxy.fireAll("two")
	hudProxy.fireExcept(bob, "three")
	hudProxy.fireList({ alice, bob }, "four")
	for i = 1, 8 do
		hudProxy.fireAll("burst-" .. tostring(i))
	end
	env.advanceClock(0.3)

	local d1 = bf:Invoke("drain", 0)
	local s2cDiscrete = 0
	local s2cAggCount = 0
	for _, ev in ipairs(d1.events) do
		if ev.direction == "s2c" and ev.endpoint == "Hud::notify" then
			if ev.aggregated then
				s2cAggCount += ev.count
			else
				s2cDiscrete += 1
			end
		end
	end
	assertEqual(s2cDiscrete, 4, "first 4 S->C sends must be discrete")
	assertEqual(s2cAggCount, 8, "remaining 8 S->C sends must fold into burst aggregate")

	-- 2. Mid-burst validation failure AND mid-burst handler error must still capture full args/outcome/detail
	local cursor = d1.latestSeq
	for _ = 1, 8 do
		tickProxy.fire("ok")
	end
	-- Now inside active burst window:
	tickProxy.fire(12345 :: any) -- invalid arg mid-burst!
	throwNow = true
	tickProxy.fire("trigger-err") -- handler error mid-burst!
	throwNow = false
	env.advanceClock(0.3)

	local d2 = bf:Invoke("drain", cursor)
	local sawInvalid, sawError = false, false
	for _, ev in ipairs(d2.events) do
		if ev.endpoint == "Edge::tick" and ev.outcome == "invalid" then
			sawInvalid = true
			assertEqual(ev.args[1], 12345, "mid-burst invalid event must capture raw args")
		elseif ev.endpoint == "Edge::tick" and ev.outcome == "error" then
			sawError = true
			assertEqual(ev.args[1], "trigger-err", "mid-burst error event must capture args")
			assertTrue(string.find(ev.detail or "", "mid-burst-boom", 1, true) ~= nil)
		end
	end
	assertTrue(sawInvalid, "mid-burst invalid call must be captured")
	assertTrue(sawError, "mid-burst handler error must be captured")

	-- 3. Encoder edge cases: cyclic table, depth > 6, >100 keys, >1024B multibyte UTF-8, NaN/Inf, buffer, Instance
	cursor = d2.latestSeq
	local cyclic: any = { label = "loop" }
	cyclic.selfRef = cyclic
	local deep: any = { v = 1 }
	for _ = 1, 8 do
		deep = { child = deep }
	end
	local wide: { [string]: number } = {}
	for i = 1, 110 do
		wide["k" .. tostring(i)] = i
	end
	-- 4-byte UTF-8 emoji repeated 300 times = 1200 bytes (> MAX_STRING_BYTES = 1024)
	local multibyte = string.rep("\xF0\x9F\x9A\x80", 300)
	local buf = buffer.create(8)
	buffer.writestring(buf, 0, "ROGRID!!")

	payloadProxy.fire(cyclic, deep, wide, multibyte, 0 / 0, buf)
	local d3 = bf:Invoke("drain", cursor)
	assertEqual(#d3.events, 1)
	local encArgs = d3.events[1].args
	assertEqual(encArgs[1].selfRef.t, "cycle", "cyclic table must encode as cycle sentinel")
	-- Walk down 6 levels of `child` -> depth 6 hits truncation sentinel
	local cur = encArgs[2]
	for _ = 1, 6 do
		cur = cur.child
	end
	assertEqual(cur.t, "truncated", "deep table must truncate at MAX_DEPTH")
	assertEqual(encArgs[3]["__truncated"], true, ">100 table keys must set __truncated")
	assertEqual(encArgs[4].t, "string")
	assertEqual(encArgs[4].truncated, true)
	assertTrue(utf8.len(encArgs[4].v) ~= nil, "truncated multibyte string must remain valid UTF-8")
	assertTrue(#encArgs[4].v <= 1024 and #encArgs[4].v >= 1020)
	assertEqual(encArgs[5].t, "number")
	assertEqual(encArgs[5].v, "nan")
	assertEqual(encArgs[6].t, "buffer")
	assertEqual(encArgs[6].len, 8)

	-- 4. Global RoGrid.state nested diff, removed key diff, and no-op update (0 mutations)
	cursor = d3.latestSeq
	Match.board.update(function(_draft)
		-- intentional no-op
	end)
	local dNoop = bf:Invoke("drain", cursor)
	assertEqual(#dNoop.mutations, 0, "no-op state.update must emit 0 mutations")

	Match.board.update(function(draft)
		draft.meta.map = "Volcano"
		draft.meta.bonus = nil :: any
		draft.items = { "StarterSword" }
	end)
	local dMut = bf:Invoke("drain", dNoop.latestSeq)
	assertEqual(#dMut.mutations, 1)
	assertEqual(dMut.mutations[1].scope, "global")
	assertEqual(dMut.mutations[1].key, "Match::board")
	local sawMapDiff, sawRemovedDiff = false, false
	for _, diff in ipairs(dMut.mutations[1].diffs) do
		if diff.path == "meta.map" and diff.old == "Arena" and diff.new == "Volcano" then
			sawMapDiff = true
		elseif diff.path == "meta.bonus" and diff.old == 10 and type(diff.new) == "table" and diff.new.t == "nil" then
			sawRemovedDiff = true
		end
	end
	assertTrue(sawMapDiff, "nested global state diff must record meta.map change")
	assertTrue(sawRemovedDiff, "removed nested key must record old -> nil diff")

	-- Verify array index diff path formats as `items[2]` (no dot before `[`)
	Match.board.update(function(draft)
		table.insert(draft.items, "Shield")
	end)
	local dArr = bf:Invoke("drain", dMut.latestSeq)
	assertEqual(#dArr.mutations, 1)
	assertEqual(dArr.mutations[1].diffs[1].path, "items[2]")

	-- 5. Inspector.detach() destroys BindableFunction cleanly
	insp.detach()
	assertEqual(env.ServerStorage:FindFirstChild("__RoGridInspector"), nil)

	RoGrid._internal.resetEnv()
end)

test("RoGrid.request: rolling 1..125 requestId reuse and >125 concurrent spillover", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local held: { { th: thread, val: number } } = {}
	local Api = {
		echo = RoGrid.request(function(_player: any, n: number): number
			return n * 2
		end),
		hold = RoGrid.request(function(_player: any, n: number): number
			table.insert(held, { th = coroutine.running(), val = n })
			coroutine.yield()
			return n + 1000
		end),
	}

	local schema = {
		revision = "rev-rolling-id",
		server = {
			["Roll"] = {
				echo = {
					kind = "request" :: "request",
					wire = "buffer" :: "buffer",
					hasRefs = false,
					encodeRequest = function(reqId: number, n: number)
						local idLen = if reqId < 254 then 1 elseif reqId < 65536 then 3 else 5
						local b = buffer.create(idLen + 2)
						if idLen == 1 then
							buffer.writeu8(b, 0, reqId)
						elseif idLen == 3 then
							buffer.writeu8(b, 0, 254)
							buffer.writeu16(b, 1, reqId)
						else
							buffer.writeu8(b, 0, 255)
							buffer.writeu32(b, 1, reqId)
						end
						buffer.writeu16(b, idLen, n)
						return true, b, nil, 0
					end,
					decodeArgs = function(rawBuf: buffer, startOff: number)
						return true, nil, buffer.readu16(rawBuf, startOff)
					end,
					encodeReplyOk = function(reqId: number, val: number)
						local hdrLen = if reqId >= 1 and reqId <= 125 then 1 elseif reqId < 65536 then 4 else 6
						local b = buffer.create(hdrLen + 2)
						if hdrLen == 1 then
							buffer.writeu8(b, 0, 128 + reqId)
						elseif hdrLen == 4 then
							buffer.writeu8(b, 0, 254)
							buffer.writeu16(b, 1, reqId)
							buffer.writeu8(b, 3, 1)
						else
							buffer.writeu8(b, 0, 255)
							buffer.writeu32(b, 1, reqId)
							buffer.writeu8(b, 5, 1)
						end
						buffer.writeu16(b, hdrLen, val)
						return true, b, nil, 0
					end,
					decodeReturn = function(rawBuf: buffer, startOff: number)
						return true, nil, buffer.readu16(rawBuf, startOff)
					end,
				},
				hold = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({ Validators.number }),
					validateReturn = Validators.number,
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("Roll", Api, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local echoProxy = RoGrid._internal.createServerRequestProxy("Roll", "echo", schema.server.Roll.echo)
	local echoRemote = env.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("Server"):FindFirstChild("Roll::echo")
	local lastReqBytes = 0
	echoRemote.OnServerEvent:Connect(function(_p: any, rawBuf: any)
		if type(rawBuf) == "buffer" then
			lastReqBytes = buffer.len(rawBuf)
		end
	end)

	-- 140 sequential calls wrap cleanly in 1..125 so request & reply buffers ALWAYS remain 3 bytes (1B hdr + 2B u16)
	for i = 1, 140 do
		local res = echoProxy.invoke(i)
		assertEqual(res, i * 2)
	end
	assertEqual(lastReqBytes, 3, "rolling requestId must stay 1 byte after >125 sequential calls")
	local lastReplyBuf = echoRemote._deliveries[#echoRemote._deliveries].args[1]
	assertEqual(buffer.len(lastReplyBuf), 3, "folded OK reply must stay 1 byte header after >125 sequential calls")

	-- 130 simultaneous yielding requests spill past 125 into 126..130 and all resolve accurately
	local holdProxy = RoGrid._internal.createServerRequestProxy("Roll", "hold", schema.server.Roll.hold)
	local results: { [number]: number } = {}
	for i = 1, 130 do
		task.spawn(function()
			results[i] = holdProxy.invoke(i)
		end)
	end
	task.wait()
	assertEqual(#held, 130, "all 130 concurrent requests must be in flight")

	-- Resume in reverse order to stress out-of-order resolution across ring + spill IDs
	for i = #held, 1, -1 do
		task.spawn(held[i].th)
	end
	task.wait()
	for i = 1, 130 do
		assertEqual(results[i], i + 1000, "concurrent spilled request #" .. tostring(i))
	end

	RoGrid._internal.resetEnv()
end)

test("State: structural sharing in applyPatch preserves untouched frozen subtrees and immutability", function()
	local State = require("../../crates/rogrid/luau/runtime/State")

	local prev = State.deepFreeze({
		a = { x = 1, y = 2 },
		b = { k = 10, m = { p = 99 } },
		arr = { 1, 2, 3 },
	})
	local nextState = {
		a = { x = 42, y = 2 },
		b = { k = 10, m = { p = 99 } },
		arr = { 1, 2, 3 },
	}

	local patch = State.computePatch(prev, nextState)
	assertTrue(patch ~= nil and patch.replace == false, "record diff must produce incremental patch")
	local applied = State.applyPatch(prev, patch)

	assertEqual(applied.a.x, 42)
	assertEqual(applied.a.y, 2)
	assertEqual(applied.b, prev.b, "untouched sibling subtree b must be shared by reference")
	assertEqual(applied.b.m, prev.b.m, "untouched deep subtree b.m must be shared by reference")
	assertEqual(applied.arr, prev.arr, "untouched array subtree must be shared by reference")
	assertTrue(table.isfrozen(applied), "applied root must be frozen")
	assertTrue(table.isfrozen(applied.a), "modified subtree a must be frozen")
	assertTrue(table.isfrozen(applied.b), "shared subtree b must remain frozen")

	-- Removal patch preserves untouched subtrees too
	local nextRemoved = {
		a = { x = 42 },
		b = { k = 10, m = { p = 99 } },
		arr = { 1, 2, 3 },
	}
	local patch2 = State.computePatch(applied, nextRemoved)
	assertTrue(patch2 ~= nil and patch2.remove ~= nil and #patch2.remove == 1)
	local applied2 = State.applyPatch(applied, patch2)
	assertEqual(applied2.a.y, nil)
	assertEqual(applied2.a.x, 42)
	assertEqual(applied2.b, prev.b, "untouched subtree b remains shared after key removal")
	assertTrue(table.isfrozen(applied2) and table.isfrozen(applied2.a))

	-- Shallow-frozen parent wrapping a mutable child table must still get recursively deep-frozen
	local mutableChild = { "sword" }
	local shallowFrozen = table.freeze({ weapons = mutableChild })
	State.deepFreeze(shallowFrozen)
	assertTrue(table.isfrozen(shallowFrozen), "shallow-frozen outer remains frozen")
	assertTrue(table.isfrozen(mutableChild), "mutable child inside shallow-frozen parent must be frozen")
end)

--------------------------------------------------------------------------------
-- 10. Keyed State Maps (RoGrid.publicMap & RoGrid.privateMap)
--------------------------------------------------------------------------------

test("RoGrid.publicMap('Player'): join auto-init, update, watch/watchAll, deferred leave cleanup", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local rowValidator = Validators.record({
		kills = Validators.number,
		team = Validators.string,
		alive = Validators.boolean,
	})

	local schema = {
		revision = "rev-pubmap-player-1",
		server = {},
		client = {},
		state = {},
		playerState = {},
		publicMap = {
			Combat = {
				stats = {
					kind = "publicMap" :: "publicMap",
					keyKind = "Player" :: "Player",
					validateValue = rowValidator,
				},
			},
		},
		privateMap = {},
	}

	RoGrid._internal.initServer(schema)
	local Combat = {
		stats = RoGrid.publicMap("Player", { kills = 0, team = "Lobby", alive = true }),
	}
	-- Player map must NOT expose add/remove/viewers
	assertEqual((Combat.stats :: any).add, nil, "Player publicMap must not expose .add")
	assertEqual((Combat.stats :: any).remove, nil, "Player publicMap must not expose .remove")
	assertEqual((Combat.stats :: any).viewers, nil, "publicMap must not expose .viewers")

	RoGrid._internal.registerServerModule("Combat", Combat, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local CombatClient = {
		stats = RoGrid._internal.createPublicMapProxy("Combat", "stats", "Player"),
	}

	-- Alice already existed when _bind ran -> hydrated immediately with defaults
	assertEqual(CombatClient.stats.get(alice).kills, 0)
	assertEqual(CombatClient.stats.get(alice).team, "Lobby")
	assertTrue(table.isfrozen(CombatClient.stats.all()), "client .all() must be frozen")

	local allEvents: { { key: any, val: any, prev: any } } = {}
	local connAll = CombatClient.stats.watchAll(function(player: any, val: any, prev: any)
		table.insert(allEvents, { key = player, val = val, prev = prev })
	end)
	assertEqual(#allEvents, 1, "watchAll fires immediately for existing Alice")
	assertEqual(allEvents[1].key, alice)
	assertEqual(allEvents[1].val.kills, 0)
	assertEqual(allEvents[1].prev, nil)

	-- Bob joins after hydration -> PlayerAdded auto-creates his row and broadcasts to Alice
	local bob = env.addPlayer("Bob")
	assertEqual(Combat.stats.get(bob).kills, 0, "server auto-created Bob row on PlayerAdded")
	env.Heartbeat:Fire()
	task.wait()

	assertEqual(CombatClient.stats.get(bob).kills, 0, "Alice sees Bob's default row")
	assertEqual(#allEvents, 2, "watchAll fires on Bob join")
	assertEqual(allEvents[2].key, bob)
	assertEqual(allEvents[2].val.kills, 0)
	assertEqual(allEvents[2].prev, nil)

	-- Watch Bob specifically
	local bobEvents: { { val: any, prev: any } } = {}
	local connBob = CombatClient.stats.watch(bob, function(val: any, prev: any)
		table.insert(bobEvents, { val = val, prev = prev })
	end)
	assertEqual(#bobEvents, 1)
	assertEqual(bobEvents[1].val.kills, 0)

	-- Update Bob's kills
	Combat.stats.update(bob, function(s: any)
		s.kills += 3
		s.team = "Red"
	end)
	assertEqual(Combat.stats.get(bob).kills, 3)
	env.Heartbeat:Fire()
	task.wait()

	assertEqual(CombatClient.stats.get(bob).kills, 3)
	assertEqual(CombatClient.stats.get(bob).team, "Red")
	assertEqual(#bobEvents, 2)
	assertEqual(bobEvents[2].val.kills, 3)
	assertEqual(bobEvents[2].prev.kills, 0)

	-- Deferred PlayerRemoving preserves server .get(bob) in synchronous handler, then removes & replicates
	local savedKills = -1
	env.Players.PlayerRemoving:Connect(function(p: any)
		if p == bob then
			savedKills = Combat.stats.get(p).kills
			-- Late write while leaving warns and no-ops
			Combat.stats.update(p, function(s: any)
				s.kills = 999
			end)
		end
	end)
	env.removePlayer(bob)
	assertEqual(savedKills, 3, "synchronous PlayerRemoving handler can still read Bob's row")
	assertEqual(Combat.stats.get(bob).kills, 3, "leaving write was ignored")

	task.wait() -- run deferred drop
	env.Heartbeat:Fire()
	task.wait()

	assertEqual(CombatClient.stats.get(bob), nil, "Bob removed from client map after leave")
	assertEqual(allEvents[#allEvents].key, bob, "watchAll removal passes exact Bob Player object")
	assertEqual(allEvents[#allEvents].val, nil, "watchAll removal passes nil value")
	assertEqual(allEvents[#allEvents].prev.kills, 3, "watchAll removal passes previous row")
	assertEqual(bobEvents[#bobEvents].val, nil, "watch(bob) receives nil on leave")

	connBob:Disconnect()
	connAll:Disconnect()
	RoGrid._internal.resetEnv()
end)

test("RoGrid.publicMap('string' & 'number'): add/set/update/remove, no-op semantics & guards", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-pubmap-kv-1",
		server = {},
		client = {},
		state = {},
		playerState = {},
		publicMap = {
			Teams = {
				scores = {
					kind = "publicMap" :: "publicMap",
					keyKind = "string" :: "string",
					validateValue = Validators.record({ score = Validators.number }),
				},
				slots = {
					kind = "publicMap" :: "publicMap",
					keyKind = "number" :: "number",
					validateValue = Validators.record({ label = Validators.string }),
				},
			},
		},
		privateMap = {},
	}

	RoGrid._internal.initServer(schema)
	local Teams = {
		scores = RoGrid.publicMap("string", { score = 0 }),
		slots = RoGrid.publicMap("number", { label = "empty" }),
	}
	RoGrid._internal.registerServerModule("Teams", Teams, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local scoresClient = RoGrid._internal.createPublicMapProxy("Teams", "scores", "string")
	local slotsClient = RoGrid._internal.createPublicMapProxy("Teams", "slots", "number")

	-- update on missing key warns and never creates/resurrects
	local warnsBefore = #env.warnings
	Teams.scores.update("Ghost", function(t: any)
		t.score += 1
	end)
	assertTrue(#env.warnings > warnsBefore, "update on missing key must warn")
	assertEqual(Teams.scores.get("Ghost"), nil, "update on missing key must not create row")

	-- add creates from default, second add is a no-op (does not reset!)
	Teams.scores.add("Red")
	Teams.scores.update("Red", function(t: any)
		t.score += 5
	end)
	Teams.scores.add("Red")
	assertEqual(Teams.scores.get("Red").score, 5, "add on existing key must be a no-op")

	-- Number keys (including 0 and negative integers) round-trip as numbers
	Teams.slots.add(0)
	Teams.slots.set(-5, { label = "neg" })
	Teams.slots.set(42, { label = "answer" })
	-- Non-integer number key must error
	local okFloat = pcall(function()
		Teams.slots.add(1.5)
	end)
	assertFalse(okFloat, "non-integer number key must error")

	env.Heartbeat:Fire()
	task.wait()

	assertEqual(scoresClient.get("Red").score, 5)
	assertEqual(slotsClient.get(0).label, "empty")
	assertEqual(slotsClient.get(-5).label, "neg")
	assertEqual(slotsClient.get(42).label, "answer")

	-- remove deletes row and updates client
	Teams.scores.remove("Red")
	Teams.scores.remove("Red") -- idempotent
	env.Heartbeat:Fire()
	task.wait()
	assertEqual(scoresClient.get("Red"), nil)

	-- Late update after remove does NOT resurrect
	Teams.scores.update("Red", function(t: any)
		t.score = 99
	end)
	assertEqual(Teams.scores.get("Red"), nil)

	RoGrid._internal.resetEnv()
end)

test("RoGrid.privateMap: strict viewer isolation, dynamic setViewers(), and PlayerRemoving pruning", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	local bob = env.addPlayer("Bob")
	local charlie = env.addPlayer("Charlie")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-privmap-1",
		server = {},
		client = {},
		state = {},
		playerState = {},
		publicMap = {},
		privateMap = {
			Secrets = {
				plans = {
					kind = "privateMap" :: "privateMap",
					keyKind = "string" :: "string",
					validateValue = Validators.record({ target = Validators.string }),
				},
				roles = {
					kind = "privateMap" :: "privateMap",
					keyKind = "Player" :: "Player",
					validateValue = Validators.record({ role = Validators.string }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	local Secrets = {
		plans = RoGrid.privateMap("string", { target = "" }),
		roles = RoGrid.privateMap("Player", { role = "Innocent" }),
	}
	RoGrid._internal.registerServerModule("Secrets", Secrets, schema)
	RoGrid._internal.markServerReady()

	-- Hydrate Alice via initClient
	RoGrid._internal.initClient(schema)
	local plansClient = RoGrid._internal.createPrivateMapProxy("Secrets", "plans", "string")
	local rolesClient = RoGrid._internal.createPrivateMapProxy("Secrets", "roles", "Player")

	-- Every privateMap row starts visible to nobody until viewers() is called
	assertEqual(rolesClient.get(alice), nil, "Alice must not see her own privateMap row until viewers() is called")
	assertEqual(rolesClient.get(bob), nil, "Alice must not see Bob's private role initially")
	assertEqual(rolesClient.get(charlie), nil, "Alice must not see Charlie's private role")

	-- Track what Bob & Charlie receive on __RoGridState
	local stateRemote = env.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("__RoGridState")
	local bobMsgs: { any } = {}
	local charlieMsgs: { any } = {}
	stateRemote:GetClientSignalFor(bob):Connect(function(msgType: any, payload: any)
		table.insert(bobMsgs, { msgType = msgType, payload = payload })
	end)
	stateRemote:GetClientSignalFor(charlie):Connect(function(msgType: any, payload: any)
		table.insert(charlieMsgs, { msgType = msgType, payload = payload })
	end)

	-- Hydrate Bob & Charlie
	env.setLocalPlayer(bob)
	stateRemote:FireServer("hello")
	env.setLocalPlayer(charlie)
	stateRemote:FireServer("hello")
	env.setLocalPlayer(alice)
	task.wait()
	table.clear(bobMsgs)
	table.clear(charlieMsgs)

	-- Add a string privateMap row: visible to NOBODY until viewers() is called
	Secrets.plans.add("Red")
	Secrets.plans.update("Red", function(p: any)
		p.target = "Vault"
	end)
	RoGrid._internal.flushStates()
	task.wait()
	assertEqual(plansClient.get("Red"), nil, "new string privateMap row starts visible to nobody")
	assertEqual(#bobMsgs, 0)
	assertEqual(#charlieMsgs, 0)

	-- Grant viewers = { alice, bob } -> Alice and Bob see "Red", Charlie NEVER gets a packet
	Secrets.plans.setViewers("Red", { alice, bob })
	RoGrid._internal.flushStates()
	task.wait()
	assertEqual(plansClient.get("Red").target, "Vault", "Alice now sees Red plan")
	assertEqual(#bobMsgs, 1, "Bob received Red plan delta")
	assertEqual(#charlieMsgs, 0, "Charlie must never receive Red plan")

	-- Replace viewers = { bob } -> Alice receives removal delta, Charlie still gets 0 packets
	table.clear(bobMsgs)
	Secrets.plans.setViewers("Red", { bob })
	RoGrid._internal.flushStates()
	task.wait()
	assertEqual(plansClient.get("Red"), nil, "Alice lost access after setViewers() replaced")
	assertEqual(#charlieMsgs, 0)

	-- Share Bob's private Player role with Alice (e.g. teammates / mafia)
	Secrets.roles.update(bob, function(r: any)
		r.role = "Mafia"
	end)
	Secrets.roles.setViewers(bob, { bob, alice })
	RoGrid._internal.flushStates()
	task.wait()
	assertEqual(rolesClient.get(bob).role, "Mafia", "Alice sees Bob's role after setViewers() granted")
	assertEqual(#charlieMsgs, 0, "Charlie still never receives Bob's role")

	-- Bob leaves -> Alice receives removal of Bob's role
	env.removePlayer(bob)
	task.wait()
	RoGrid._internal.flushStates()
	task.wait()
	assertEqual(rolesClient.get(bob), nil, "Bob's private Player row removed from Alice after Bob leaves")

	RoGrid._internal.resetEnv()
end)

test("RoGrid.publicMap('Player'): buffers client deltas arriving before Players.PlayerAdded", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-pubmap-race-1",
		server = {},
		client = {},
		state = {},
		playerState = {},
		publicMap = {
			Combat = {
				stats = {
					kind = "publicMap" :: "publicMap",
					keyKind = "Player" :: "Player",
					validateValue = Validators.record({ kills = Validators.number }),
				},
			},
		},
		privateMap = {},
	}

	RoGrid._internal.initServer(schema)
	local Combat = {
		stats = RoGrid.publicMap("Player", { kills = 0 }),
	}
	RoGrid._internal.registerServerModule("Combat", Combat, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local CombatClient = {
		stats = RoGrid._internal.createPublicMapProxy("Combat", "stats", "Player"),
	}
	local seenJoins: { { player: any, kills: number } } = {}
	CombatClient.stats.watchAll(function(player: any, row: any)
		if row ~= nil then
			table.insert(seenJoins, { player = player, kills = row.kills })
		end
	end)
	assertEqual(#seenJoins, 1) -- Alice

	-- Simulate a state delta arriving for a brand-new Player UserId 9999 BEFORE Players.PlayerAdded fires!
	local stateRemote = env.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("__RoGridState")
	stateRemote:FireClient(alice, "delta", {
		{
			scope = "global",
			key = "Combat::stats",
			replace = false,
			set = {
				{ path = { "9999" }, value = { kills = 7 } },
			},
		},
	})
	task.wait()
	-- Not exposed yet because Player 9999 hasn't replicated into game.Players
	assertEqual(#seenJoins, 1, "unmatched UserId row must be buffered until PlayerAdded")

	-- Now Roblox finishes replicating Player 9999 and fires PlayerAdded
	local latePlayer = env.makeInstance("Player", "LateBob")
	latePlayer.UserId = 9999
	latePlayer.Parent = env.Players
	env.Players.PlayerAdded:Fire(latePlayer)
	task.wait()

	assertEqual(CombatClient.stats.get(latePlayer).kills, 7, "buffered row promoted immediately on PlayerAdded")
	assertEqual(#seenJoins, 2, "watchAll fires once PlayerAdded resolves buffered row")
	assertEqual(seenJoins[2].player, latePlayer)
	assertEqual(seenJoins[2].kills, 7)

	RoGrid._internal.resetEnv()
end)

test("Map hardening: pre-bind validation, repeat snapshot dedup, setViewers() array check, and UserId ownership", function()
	-- 1. M1: pre-bound invalid row must fail loudly in _bind (never poison hydration)
	do
		local env = createMockEnv()
		RoGrid._internal.setEnv(env)
		local schema = {
			revision = "rev-m1",
			server = {},
			client = {},
			state = {},
			playerState = {},
			publicMap = {
				Teams = {
					scores = {
						kind = "publicMap" :: "publicMap",
						keyKind = "string" :: "string",
						validateValue = Validators.record({ score = Validators.number }),
					},
				},
			},
			privateMap = {},
		}
		RoGrid._internal.initServer(schema)
		local Teams = {
			scores = RoGrid.publicMap("string", { score = 0 }),
		}
		Teams.scores.set("Red", { score = "bad" :: any })
		local okBind = pcall(function()
			RoGrid._internal.registerServerModule("Teams", Teams, schema)
		end)
		assertFalse(okBind, "pre-bound invalid row must fail during _bind")
		RoGrid._internal.resetEnv()
	end

	-- 2. M2: repeat snapshot after hydration must NOT cause spurious watchAll burst on unchanged rows
	do
		local env = createMockEnv()
		local alice = env.addPlayer("Alice")
		env.setLocalPlayer(alice)
		RoGrid._internal.setEnv(env)
		local schema = {
			revision = "rev-m2",
			server = {},
			client = {},
			state = {},
			playerState = {},
			publicMap = {
				Teams = {
					scores = {
						kind = "publicMap" :: "publicMap",
						keyKind = "string" :: "string",
						validateValue = Validators.record({ score = Validators.number }),
					},
				},
			},
			privateMap = {},
		}
		RoGrid._internal.initServer(schema)
		local Teams = {
			scores = RoGrid.publicMap("string", { score = 0 }),
		}
		RoGrid._internal.registerServerModule("Teams", Teams, schema)
		Teams.scores.set("A", { score = 1 })
		Teams.scores.set("B", { score = 2 })
		Teams.scores.set("C", { score = 3 })
		RoGrid._internal.markServerReady()
		RoGrid._internal.initClient(schema)

		local scoresClient = RoGrid._internal.createPublicMapProxy("Teams", "scores", "string")
		local changedKeys: { string } = {}
		scoresClient.watchAll(function(k: any, _v: any, prev: any)
			if prev ~= nil then
				table.insert(changedKeys, k)
			end
		end)

		-- Simulate duplicate hello snapshot arriving after hydration
		local stateRemote = env.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("__RoGridState")
		stateRemote:FireServer("hello")
		task.wait()

		-- Update ONLY "A" -> only "A" should fire watchAll (not B or C!)
		Teams.scores.update("A", function(t: any)
			t.score = 10
		end)
		env.Heartbeat:Fire()
		task.wait()
		assertEqual(#changedKeys, 1, "only changed row A should fire watchAll after repeat snapshot")
		assertEqual(changedKeys[1], "A")
		RoGrid._internal.resetEnv()
	end

	-- 3. L1: viewers() rejects non-array / sparse tables
	do
		local env = createMockEnv()
		local alice = env.addPlayer("Alice")
		local bob = env.addPlayer("Bob")
		RoGrid._internal.setEnv(env)
		local schema = {
			revision = "rev-l1",
			server = {},
			client = {},
			state = {},
			playerState = {},
			publicMap = {},
			privateMap = {
				Secrets = {
					plans = {
						kind = "privateMap" :: "privateMap",
						keyKind = "string" :: "string",
						validateValue = Validators.record({ target = Validators.string }),
					},
				},
			},
		}
		RoGrid._internal.initServer(schema)
		local Secrets = {
			plans = RoGrid.privateMap("string", { target = "" }),
		}
		RoGrid._internal.registerServerModule("Secrets", Secrets, schema)
		Secrets.plans.add("Red")

		local okDict = pcall(function()
			Secrets.plans.setViewers("Red", { [alice] = true } :: any)
		end)
		assertFalse(okDict, "setViewers() must reject dictionary table")

		local okHole = pcall(function()
			local sparse: any = { [1] = alice, [3] = bob }
			Secrets.plans.setViewers("Red", sparse)
		end)
		assertFalse(okHole, "setViewers() must reject sparse array with nil hole")
		RoGrid._internal.resetEnv()
	end

	-- 4. L2: deferred drop of old Player instance does not delete new Player instance with same UserId
	do
		local env = createMockEnv()
		local oldAlice = env.addPlayer("Alice")
		oldAlice.UserId = 7777
		RoGrid._internal.setEnv(env)
		local schema = {
			revision = "rev-l2",
			server = {},
			client = {},
			state = {},
			playerState = {},
			publicMap = {
				Combat = {
					stats = {
						kind = "publicMap" :: "publicMap",
						keyKind = "Player" :: "Player",
						validateValue = Validators.record({ kills = Validators.number }),
					},
				},
			},
			privateMap = {},
		}
		RoGrid._internal.initServer(schema)
		local Combat = {
			stats = RoGrid.publicMap("Player", { kills = 0 }),
		}
		RoGrid._internal.registerServerModule("Combat", Combat, schema)
		Combat.stats.update(oldAlice, function(s: any)
			s.kills = 5
		end)

		-- Remove oldAlice, and BEFORE deferred drop runs, add newAlice with same UserId 7777
		env.removePlayer(oldAlice)
		local newAlice = env.addPlayer("AliceRejoin")
		newAlice.UserId = 7777
		Combat.stats.update(newAlice, function(s: any)
			s.kills = 2
		end)
		task.wait() -- deferred drop for oldAlice runs now

		assertEqual(Combat.stats.get(newAlice).kills, 2, "newAlice row must survive oldAlice deferred drop")
		RoGrid._internal.resetEnv()
	end
end)

test("Interactive Inspector exec: commandKey auth, setState (all 4 primitives), setViewers, and C->S callEndpoint", function()
	local env = createMockEnv()
	env.isStudio = true
	local alice = env.addPlayer("Alice")
	local bob = env.addPlayer("Bob")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-exec-1",
		server = {
			Shop = {
				buy = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({ Validators.string, Validators.number }),
					validateReturn = Validators.boolean,
				},
				ping = {
					kind = "event" :: "event",
					validateArgs = Validators.tuple({ Validators.string }),
				},
			},
			BufMod = {
				hit = {
					kind = "event" :: "event",
					wire = "buffer" :: "buffer",
					encodeArgs = function(dmg: any): (boolean, any)
						if type(dmg) ~= "number" or dmg < 0 or dmg > 255 or dmg % 1 ~= 0 then
							return false, "expected u8"
						end
						local b = buffer.create(1)
						buffer.writeu8(b, 0, dmg)
						return true, b
					end,
					decodeArgs = function(rawBuf: any): (boolean, any, any)
						return true, nil, buffer.readu8(rawBuf, 0)
					end,
				},
			},
		},
		client = {},
		state = {
			Match = {
				info = {
					kind = "state" :: "state",
					validateValue = Validators.record({
						phase = Validators.string,
						timeLeft = Validators.number,
						banner = Validators.optional(Validators.string),
					}),
				},
			},
		},
		playerState = {
			Profile = {
				data = {
					kind = "playerState" :: "playerState",
					validateValue = Validators.record({ coins = Validators.number }),
				},
			},
		},
		publicMap = {
			Teams = {
				scores = {
					kind = "publicMap" :: "publicMap",
					keyKind = "string" :: "string",
					validateValue = Validators.record({ points = Validators.number }),
				},
			},
		},
		privateMap = {
			Roles = {
				secret = {
					kind = "privateMap" :: "privateMap",
					keyKind = "Player" :: "Player",
					validateValue = Validators.record({ role = Validators.string }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	local insp = RoGrid._internal.attachInspector(Inspector, {
		projectName = "ExecDemo",
		buildId = 1,
		revision = "rev-exec-1",
		commandKey = "secret-cmd-key",
		pollKey = "secret-poll-key",
	})
	assertTrue(insp ~= nil)

	local pingLog: { string } = {}
	local Match = {
		info = RoGrid.state({ phase = "lobby", timeLeft = 30, banner = "Warmup" }),
	}
	local Profile = {
		data = RoGrid.playerState({ coins = 10 }),
	}
	local Teams = {
		scores = RoGrid.publicMap("string", { points = 0 }),
	}
	local Roles = {
		secret = RoGrid.privateMap("Player", { role = "Villager" }),
	}
	local Shop = {
		buy = RoGrid.request(function(player: any, _item: string, cost: number): boolean
			Profile.data.update(player, function(d: any)
				d.coins -= cost
			end)
			return true
		end, {
			checks = {
				function(player: any, _ep: any, _item: string, cost: number): (boolean, string?)
					if Profile.data.get(player).coins < cost then
						return false, "NotEnoughGold"
					end
					return true, nil
				end,
			},
		}),
		ping = RoGrid.event(function(_p: any, msg: string)
			table.insert(pingLog, msg)
		end),
	}

	RoGrid._internal.registerServerModule("Match", Match, schema)
	RoGrid._internal.registerServerModule("Profile", Profile, schema)
	RoGrid._internal.registerServerModule("Teams", Teams, schema)
	RoGrid._internal.registerServerModule("Roles", Roles, schema)
	RoGrid._internal.registerServerModule("Shop", Shop, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local matchClient = RoGrid._internal.createGlobalStateProxy("Match", "info")
	local rolesClient = RoGrid._internal.createPrivateMapProxy("Roles", "secret", "Player")
	local bf = env.ServerStorage:FindFirstChild("__RoGridInspector")
	assertTrue(bf ~= nil)

	-- 1. ping exposes pollKey (never commandKey!)
	local pingRes = bf:Invoke("ping")
	assertEqual(pingRes.pollKey, "secret-poll-key")
	assertEqual(pingRes.commandKey, nil, "ping must never leak commandKey")

	-- 2. exec rejects wrong/missing commandKey
	local badAuth = bf:Invoke("exec", { kind = "setState", commandKey = "wrong" })
	assertFalse(badAuth.ok, "exec must reject wrong commandKey")

	-- 3. setState patch + unset on RoGrid.state -> replicates to client & tags `via Inspector`
	local rState = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "setState",
		store = "Match::info",
		stateKind = "state",
		action = "patch",
		ops = {
			{ op = "set", path = { { k = "str", v = "timeLeft" } }, value = { k = "num", v = 5 } },
			{ op = "unset", path = { { k = "str", v = "banner" } } },
		},
	})
	assertTrue(rState.ok, "setState patch on Match.info must succeed: " .. tostring(rState.error))
	task.wait()
	assertEqual(matchClient.get().timeLeft, 5, "client must receive replicated edit immediately")
	assertEqual(matchClient.get().banner, nil, "unset must clear optional field to nil")

	-- 4. setState on RoGrid.playerState gives Alice 200 coins
	local rPs = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "setState",
		store = "Profile::data",
		stateKind = "playerState",
		action = "patch",
		player = { k = "player", v = "Alice" },
		ops = { { op = "set", path = { { k = "str", v = "coins" } }, value = { k = "num", v = 200 } } },
	})
	assertTrue(rPs.ok)
	assertEqual(Profile.data.get(alice).coins, 200)

	-- 5. setState add + patch on publicMap("string")
	local rAdd = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "setState",
		store = "Teams::scores",
		stateKind = "publicMap",
		keyKind = "string",
		action = "add",
		key = { k = "str", v = "Red" },
		value = { k = "rec", v = { points = { k = "num", v = 42 } } },
	})
	assertTrue(rAdd.ok)
	assertEqual(Teams.scores.get("Red").points, 42)

	-- 6. setState + setViewers on privateMap("Player") -> Alice immediately sees her role
	assertEqual(rolesClient.get(alice), nil, "privateMap row hidden before viewers set")
	local rPm = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "setState",
		store = "Roles::secret",
		stateKind = "privateMap",
		keyKind = "Player",
		action = "patch",
		key = { k = "player", v = "Alice" },
		ops = { { op = "set", path = { { k = "str", v = "role" } }, value = { k = "str", v = "Mafia" } } },
	})
	assertTrue(rPm.ok)
	local rView = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "setViewers",
		store = "Roles::secret",
		keyKind = "Player",
		key = { k = "player", v = "Alice" },
		viewers = { { k = "player", v = "Alice" } },
	})
	assertTrue(rView.ok)
	task.wait()
	assertTrue(rolesClient.get(alice) ~= nil and rolesClient.get(alice).role == "Mafia", "Alice must receive privateMap row after setViewers")

	-- 7. callEndpoint on C->S request (check passes for Alice, rejects for Bob, invalid raw arg rejected by validator)
	local rBuyOk = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "callEndpoint",
		endpoint = "Shop::buy",
		player = { k = "player", v = "Alice" },
		args = { { k = "str", v = "Sword" }, { k = "num", v = 75 } },
		argCount = 2,
	})
	assertTrue(rBuyOk.ok)
	assertEqual(rBuyOk.result.outcome, "ok")
	assertEqual(rBuyOk.result.reply, true)
	assertEqual(Profile.data.get(alice).coins, 125)

	local rBuyRej = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "callEndpoint",
		endpoint = "Shop::buy",
		player = { k = "player", v = "Bob" },
		args = { { k = "str", v = "Sword" }, { k = "num", v = 75 } },
		argCount = 2,
	})
	assertTrue(rBuyRej.ok)
	assertEqual(rBuyRej.result.outcome, "rejected")
	assertEqual(rBuyRej.result.detail, "NotEnoughGold")

	local rBuyBad = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "callEndpoint",
		endpoint = "Shop::buy",
		player = { k = "player", v = "Alice" },
		args = { { k = "raw", v = 999 }, { k = "raw", v = "not-a-number" } },
		argCount = 2,
		raw = true,
	})
	assertTrue(rBuyBad.ok)
	assertEqual(rBuyBad.result.outcome, "invalid")

	-- 8. callEndpoint on C->S event
	local rPing = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "callEndpoint",
		endpoint = "Shop::ping",
		player = { k = "player", v = "Alice" },
		args = { { k = "str", v = "hello-inspector" } },
		argCount = 1,
	})
	assertTrue(rPing.ok)
	assertEqual(rPing.result.outcome, "ok")
	assertEqual(pingLog[1], "hello-inspector")

	-- 9. drain() includes `via = "Inspector"`, `privateMaps`, and `players`
	local drained = bf:Invoke("drain", 0)
	local sawInspectorVia = false
	for _, m in ipairs(drained.mutations) do
		if m.via == "Inspector" then
			sawInspectorVia = true
			break
		end
	end
	assertTrue(sawInspectorVia, "mutations triggered by Inspector must carry via = 'Inspector'")
	assertTrue(drained.states ~= nil and drained.states.privateMaps ~= nil and drained.states.privateMaps["Roles::secret"] ~= nil)
	assertTrue(drained.states.players ~= nil and #drained.states.players == 2)

	-- 10. Audit regressions:
	--     - M1: patch/setViewers on missing map row returns ok=false (never silent no-op!)
	local rMissPatch = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "setState",
		store = "Teams::scores",
		stateKind = "publicMap",
		keyKind = "string",
		action = "patch",
		key = { k = "str", v = "NoSuchTeam" },
		ops = { { op = "set", path = { { k = "str", v = "points" } }, value = { k = "num", v = 1 } } },
	})
	assertFalse(rMissPatch.ok, "patching missing map row must return ok=false")

	local rMissView = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "setViewers",
		store = "Roles::secret",
		keyKind = "Player",
		key = { k = "str", v = "NoSuchRow" },
		viewers = {},
	})
	assertFalse(rMissView.ok, "setViewers on missing row must return ok=false")

	--     - Low: add with invalid row value rolls back so no default row is left behind
	local rBadAdd = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "setState",
		store = "Teams::scores",
		stateKind = "publicMap",
		keyKind = "string",
		action = "add",
		key = { k = "str", v = "BrokenTeam" },
		value = { k = "rec", v = { points = { k = "str", v = "not-a-number" } } },
	})
	assertFalse(rBadAdd.ok, "add with invalid value must fail")
	assertEqual(Teams.scores.get("BrokenTeam"), nil, "failed add must roll back default row")

	--     - M4: mismatched sessionId / buildId rejected
	local rBadSess = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		sessionId = "wrong-session",
		kind = "setState",
		store = "Match::info",
		stateKind = "state",
		action = "patch",
		ops = { { op = "set", path = { { k = "str", v = "timeLeft" } }, value = { k = "num", v = 1 } } },
	})
	assertFalse(rBadSess.ok, "mismatched sessionId must be rejected")

	--     - Low: injected request trace preserves `reply`
	local sawBuyReply = false
	for _, ev in ipairs(drained.events) do
		if ev.endpoint == "Shop::buy" and ev.outcome == "ok" and ev.reply == true then
			sawBuyReply = true
			break
		end
	end
	assertTrue(sawBuyReply, "injected request trace must record its reply")

	--     - H1: buffer-wire endpoint (encodeArgs/decodeArgs only, NO validateArgs) rejects invalid args
	local bufHits: { number } = {}
	local BufMod = {
		hit = RoGrid.event(function(_p: any, dmg: number)
			table.insert(bufHits, dmg)
		end),
	}
	RoGrid._internal.registerServerModule("BufMod", BufMod, schema)
	local rBufBad = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "callEndpoint",
		endpoint = "BufMod::hit",
		player = { k = "player", v = "Alice" },
		args = { { k = "num", v = 999 } },
		argCount = 1,
	})
	assertTrue(rBufBad.ok)
	assertEqual(rBufBad.result.outcome, "invalid", "buffer-wire injector must validate via encodeArgs/decodeArgs")
	assertEqual(#bufHits, 0, "invalid buffer-wire call must not invoke handler")

	local rBufOk = bf:Invoke("exec", {
		commandKey = "secret-cmd-key",
		kind = "callEndpoint",
		endpoint = "BufMod::hit",
		player = { k = "player", v = "Alice" },
		args = { { k = "num", v = 42 } },
		argCount = 1,
	})
	assertTrue(rBufOk.ok)
	assertEqual(rBufOk.result.outcome, "ok")
	assertEqual(bufHits[1], 42)

	RoGrid._internal.resetEnv()
end)

test("RoGrid.onPlayer + RoGrid.onLeave: existing/joining, LIFO, state ordering, late cleanup, dedupe, and tag cleanables", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-player-hooks",
		server = {},
		client = {},
		playerState = {
			Profile = {
				data = {
					validateValue = function(v: any)
						return type(v) == "table" and type(v.coins) == "number", nil
					end,
				},
			},
		},
	}
	RoGrid._internal.initServer(schema)
	local Profile = {
		data = RoGrid.playerState({ coins = 10 }),
	}
	RoGrid._internal.registerServerModule("Profile", Profile, schema)
	RoGrid._internal.markServerReady()

	local joined: { string } = {}
	local order: { string } = {}
	local savedCoins: { [string]: number } = {}
	local connDisconnected = 0
	local petDestroyed = 0
	local dupRuns = 0

	local mockConn = {
		Disconnect = function()
			connDisconnected += 1
			table.insert(order, "conn")
		end,
	}
	local mockPet = {
		Destroy = function()
			petDestroyed += 1
			table.insert(order, "pet")
		end,
	}
	local dupFn = function()
		dupRuns += 1
		table.insert(order, "dup")
	end

	-- Handler registered AFTER Alice is already in game
	RoGrid.onPlayer(function(player: any)
		table.insert(joined, player.Name)
		Profile.data.set(player, { coins = if player == alice then 77 else 25 })
		if player == alice then
			RoGrid.onLeave(player, dupFn)
			RoGrid.onLeave(player, dupFn) -- deduplicated!
			RoGrid.onLeave(player, mockConn)
			RoGrid.onLeave(player, mockPet)
			RoGrid.onLeave(player, function()
				table.insert(order, "boom")
				error("simulated cleanup failure")
			end)
			RoGrid.onLeave(player, function()
				-- Profile.data.get(player) must still be readable before deferred state drop!
				savedCoins[player.Name] = Profile.data.get(player).coins
				table.insert(order, "save")
			end)
		else
			-- Shorthand return of a cleanable object works on onPlayer too
			return {
				Disconnect = function()
					table.insert(order, "bob-ret")
				end,
			}
		end
	end)

	task.wait()
	assertEqual(#joined, 1, "existing player Alice received onPlayer")
	assertEqual(joined[1], "Alice")

	-- Newly joining player Bob
	local bob = env.addPlayer("Bob")
	task.wait()
	assertEqual(#joined, 2, "joining player Bob received onPlayer")
	assertEqual(joined[2], "Bob")

	-- Non-cleanable argument to onLeave must error loudly
	local okBad = pcall(function()
		RoGrid.onLeave(alice, 123 :: any)
	end)
	assertFalse(okBad, "RoGrid.onLeave must reject non-cleanable values")

	-- Alice leaves: cleanups run LIFO, error is isolated, save reads live coins, dup runs once
	env.removePlayer(alice)
	task.wait()
	assertEqual(savedCoins["Alice"], 77, "onLeave must read playerState before deferred drop")
	assertEqual(connDisconnected, 1, "connection disconnected on leave")
	assertEqual(petDestroyed, 1, "instance destroyed on leave")
	assertEqual(dupRuns, 1, "duplicate resource cleaned only once")
	assertEqual(order[1], "save", "LIFO 1: save")
	assertEqual(order[2], "boom", "LIFO 2: boom (isolated)")
	assertEqual(order[3], "pet", "LIFO 3: pet")
	assertEqual(order[4], "conn", "LIFO 4: conn")
	assertEqual(order[5], "dup", "LIFO 5: dup")

	-- Late RoGrid.onLeave after player already left cleans up IMMEDIATELY (no leak)
	local lateCleaned = false
	RoGrid.onLeave(alice, {
		Disconnect = function()
			lateCleaned = true
		end,
	})
	assertTrue(lateCleaned, "late onLeave after player left must clean up immediately")

	-- Bob leaves: returned cleanable from onPlayer runs
	env.removePlayer(bob)
	task.wait()
	assertEqual(order[6], "bob-ret", "returned cleanable from onPlayer ran on Bob leave")

	-- RoGrid.tag shorthand: returning a connection or Instance directly (normal + mid-yield removal)
	local doorConnClosed = 0
	local doorPart = env.makeInstance("Model", "Door1")
	RoGrid.tag("DoorShort", function(_door: any)
		return {
			Disconnect = function()
				doorConnClosed += 1
			end,
		}
	end)
	env.CollectionService:AddTag(doorPart, "DoorShort")
	task.wait()
	assertEqual(doorConnClosed, 0)
	env.CollectionService:RemoveTag(doorPart, "DoorShort")
	task.wait()
	assertEqual(doorConnClosed, 1, "RoGrid.tag returning a connection must disconnect on untag")

	local yieldPart = env.makeInstance("Model", "Door2")
	local yieldDestroyed = 0
	RoGrid.tag("DoorYield", function(_door: any)
		task.wait(0.03)
		return {
			Destroy = function()
				yieldDestroyed += 1
			end,
		}
	end)
	env.CollectionService:AddTag(yieldPart, "DoorYield")
	env.CollectionService:RemoveTag(yieldPart, "DoorYield")
	task.wait(0.06)
	assertEqual(yieldDestroyed, 1, "RoGrid.tag mid-yield removal must destroy returned Instance")

	RoGrid._internal.resetEnv()

	-- Standalone (client-like, without initServer) onPlayer + onLeave
	local env2 = createMockEnv()
	local eve = env2.addPlayer("Eve")
	RoGrid._internal.setEnv(env2)
	local eveJoined = 0
	local eveLeft = 0
	RoGrid.onPlayer(function(p: any)
		eveJoined += 1
		RoGrid.onLeave(p, function()
			eveLeft += 1
		end)
	end)
	task.wait()
	assertEqual(eveJoined, 1)
	env2.removePlayer(eve)
	task.wait()
	assertEqual(eveLeft, 1, "standalone client-style onPlayer + onLeave works without initServer")
	RoGrid._internal.resetEnv()
end)

test("onPlayer and tag clean up all returned Cleanables (multi-value returns, nil gaps, mid-yield untag, non-cleanable warn)", function()
	local env = createMockEnv()
	local warnings: { string } = {}
	env.warn = function(...: any)
		table.insert(warnings, tostring((...)))
	end
	RoGrid._internal.setEnv(env)

	local alice = env.addPlayer("Alice")
	local playerOrder: { string } = {}
	RoGrid.onPlayer(function(_p: any)
		return function()
			table.insert(playerOrder, "first")
		end, nil, {
			Disconnect = function()
				table.insert(playerOrder, "second")
			end,
		}, 12345 :: any
	end)
	task.wait()
	env.removePlayer(alice)
	task.wait()
	assertEqual(#playerOrder, 2, "both returned cleanables from onPlayer must run on leave")
	assertEqual(playerOrder[1], "second", "onPlayer returned cleanables run in LIFO order")
	assertEqual(playerOrder[2], "first")
	local sawPlayerWarn = false
	for _, w in ipairs(warnings) do
		if string.find(w, "non%-cleanable") then
			sawPlayerWarn = true
			break
		end
	end
	assertTrue(sawPlayerWarn, "non-cleanable extra return value from onPlayer must log a warning")

	-- onPlayer multi-return cleanup when player leaves mid-yield must also run in LIFO order
	local bob = env.addPlayer("Bob")
	local midYieldPlayerOrder: { string } = {}
	RoGrid.onPlayer(function(p: any)
		if p ~= bob then
			return
		end
		task.wait(0.03)
		return function()
			table.insert(midYieldPlayerOrder, "first")
		end, {
			Disconnect = function()
				table.insert(midYieldPlayerOrder, "second")
			end,
		}
	end)
	env.removePlayer(bob)
	task.wait(0.06)
	assertEqual(#midYieldPlayerOrder, 2, "mid-yield player leave must clean up all returned cleanables")
	assertEqual(midYieldPlayerOrder[1], "second", "mid-yield onPlayer returned cleanables must run in LIFO order")
	assertEqual(midYieldPlayerOrder[2], "first")

	-- RoGrid.tag multi-return cleanup (normal unmount + mid-yield unmount)
	local tagOrder: { string } = {}
	local inst1 = env.makeInstance("Model", "MultiTag1")
	RoGrid.tag("MultiTag", function(_inst: any)
		return function()
			table.insert(tagOrder, "c1")
		end, nil, {
			Destroy = function()
				table.insert(tagOrder, "c2")
			end,
		}
	end)
	env.CollectionService:AddTag(inst1, "MultiTag")
	task.wait()
	assertEqual(#tagOrder, 0)
	env.CollectionService:RemoveTag(inst1, "MultiTag")
	task.wait()
	assertEqual(#tagOrder, 2, "both returned cleanables from RoGrid.tag must run on untag")
	assertEqual(tagOrder[1], "c2", "tag returned cleanables run in LIFO order")
	assertEqual(tagOrder[2], "c1")

	local midYieldOrder: { string } = {}
	local inst2 = env.makeInstance("Model", "MultiTagYield")
	RoGrid.tag("MultiTagYield", function(_inst: any)
		task.wait(0.03)
		return function()
			table.insert(midYieldOrder, "y1")
		end, {
			Disconnect = function()
				table.insert(midYieldOrder, "y2")
			end,
		}
	end)
	env.CollectionService:AddTag(inst2, "MultiTagYield")
	env.CollectionService:RemoveTag(inst2, "MultiTagYield")
	task.wait(0.06)
	assertEqual(#midYieldOrder, 2, "mid-yield untag must clean up all returned cleanables")
	assertEqual(midYieldOrder[1], "y2")
	assertEqual(midYieldOrder[2], "y1")

	RoGrid._internal.resetEnv()
end)

test("onPlayer/onLeave Mythos regressions: H1 throwing/yielding table, M1 ready gate, M2 player guard, M3 unregister, L2 thread, L3 strict __index", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-mythos-lifecycle",
		server = {},
		client = {},
		playerState = {
			Profile = {
				data = {
					validateValue = function(v: any)
						return type(v) == "table" and type(v.coins) == "number", nil
					end,
				},
			},
		},
	}
	RoGrid._internal.initServer(schema)
	local Profile = {
		data = RoGrid.playerState({ coins = 0 }),
	}

	-- M1: registering onPlayer BEFORE markServerReady must NOT dispatch until markServerReady()!
	local preReadyCalls = 0
	RoGrid.onPlayer(function(player: any)
		preReadyCalls += 1
		Profile.data.set(player, { coins = 55 })
	end)
	task.wait()
	assertEqual(preReadyCalls, 0, "M1: onPlayer must wait for markServerReady before dispatching existing players")

	RoGrid._internal.registerServerModule("Profile", Profile, schema)
	RoGrid._internal.markServerReady()
	task.wait()
	assertEqual(preReadyCalls, 1, "M1: markServerReady dispatches queued onPlayer handlers after state is bound")
	assertEqual(Profile.data.get(alice).coins, 55)

	-- M2: non-Player and colon call must error cleanly (never destroy Player!)
	local aliceDestroyed = false
	alice.Destroy = function()
		aliceDestroyed = true
	end
	local okStr = pcall(function()
		RoGrid.onLeave("Alice" :: any, function() end)
	end)
	assertFalse(okStr, "M2: non-Player string must be rejected")
	local okColon, colonErr = pcall(function()
		(RoGrid :: any):onLeave(alice, function() end)
	end)
	assertFalse(okColon, "M2: colon call RoGrid:onLeave must be rejected")
	assertFalse(aliceDestroyed, "M2: colon call must never destroy Player")
	assertTrue(string.find(tostring(colonErr), "dot", 1, true) ~= nil, "M2: colon error mentions dot syntax")

	-- L3: strict throwing __index table in isCleanable raises intended onLeave error (not metatable crash)
	local strictObj = setmetatable({}, {
		__index = function(_self, k)
			error("forbidden field " .. tostring(k))
		end,
	})
	local okStrict, strictErr = pcall(function()
		RoGrid.onLeave(alice, strictObj :: any)
	end)
	assertFalse(okStrict, "L3: strict __index non-cleanable rejected")
	assertTrue(string.find(tostring(strictErr), "RoGrid.onLeave expects", 1, true) ~= nil, "L3: raises intended onLeave assert")

	-- M3: unregister function removes registration cleanly without running it
	local cancelledRan = false
	local cancelReg = RoGrid.onLeave(alice, function()
		cancelledRan = true
	end)
	cancelReg()

	-- L2: suspended thread cleanable is cancelled on leave
	local threadDone = false
	local bgThread = task.spawn(function()
		task.wait(10)
		threadDone = true
	end)
	RoGrid.onLeave(alice, bgThread)

	-- H1: throwing __index guard + yielding table Destroy must NOT skip earlier save callback or dropPlayer!
	local saveSawCoins: number? = nil
	RoGrid.onLeave(alice, function()
		saveSawCoins = Profile.data.get(alice).coins
	end)

	local yieldingDestroyRan = false
	local yieldingTable = {
		Destroy = function()
			yieldingDestroyRan = true
			task.wait(0.05)
		end,
	}
	RoGrid.onLeave(alice, yieldingTable)

	local poisonArmed = false
	local poisonedTable = setmetatable({
		Destroy = function() end,
	}, {
		__index = function(_self, k)
			if poisonArmed then
				error("use after destroy: " .. tostring(k))
			end
			return nil
		end,
	})
	RoGrid.onLeave(alice, poisonedTable)
	-- Now clear Destroy and arm throwing __index before leave!
	rawset(poisonedTable :: any, "Destroy", nil)
	poisonArmed = true

	env.removePlayer(alice)
	task.wait(0.02)
	assertEqual(saveSawCoins, 55, "H1: earlier save callback must still run despite poisoned/yielding tables")
	assertTrue(yieldingDestroyRan, "H1: yielding table Destroy started")
	assertFalse(cancelledRan, "M3: unregistered callback must not run")
	assertEqual(coroutine.status(bgThread), "dead", "L2: suspended thread cancelled on leave")
	assertFalse(threadDone, "L2: cancelled thread must not resume")

	-- Deferred _dropPlayer must still have run even with poisoned & yielding cleanables!
	local okReadAfterDrop = pcall(function()
		return Profile.data.get(alice)
	end)
	assertFalse(okReadAfterDrop, "H1: playerState must still be dropped after leave")

	RoGrid._internal.resetEnv()
end)

test("RoGrid.savedState: attach/reconcile/DataStore-safe validation, write-through, alive/read/commit safety, shared session detach & BindToClose", function()
	local env = createMockEnv()
	local bindToCloseCbs: { () -> () } = {}
	env.bindToClose = function(cb: () -> ())
		table.insert(bindToCloseCbs, cb)
	end
	local alice = env.addPlayer("Alice", 501)
	local bob = env.addPlayer("Bob", 502)
	RoGrid._internal.setEnv(env)

	local V = RoGrid.Validators
	local DataSchema = {
		revision = "saved-rev-1",
		server = {},
		client = {},
		state = {
			Match = {
				info = {
					kind = "state",
					validateValue = V.record({ phase = V.string }),
				},
			},
		},
		savedState = {
			Data = {
				profile = {
					kind = "savedState",
					managed = true,
					validateValue = V.plainRecord({
						coins = V.number,
						inventory = V.plainArray(V.utf8String),
						settings = V.plainRecord({ music = V.boolean }),
						note = V.optional(V.utf8String),
					}),
					reconcileShape = {
						coins = true,
						inventory = true,
						settings = { music = true },
					},
				},
				stats = {
					kind = "savedState",
					managed = true,
					validateValue = V.plainRecord({ playtime = V.number }),
					reconcileShape = { playtime = true },
				},
			},
		},
		mirrorState = {
			Data = {
				lyra = {
					kind = "mirrorState",
					managed = true,
					validateValue = V.plainRecord({ gems = V.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(DataSchema)

	local Match = { info = RoGrid.state({ phase = "lobby" }) }
	local Data = {
		profile = RoGrid.savedState({
			coins = 10,
			inventory = { "Starter" },
			settings = { music = true },
			note = nil :: string?,
		}),
		stats = RoGrid.savedState({ playtime = 0 }),
		lyra = RoGrid.mirrorState({ gems = 0 }),
	}

	RoGrid._internal.registerServerModule("Match", Match, DataSchema)
	RoGrid._internal.registerServerModule("Data", Data, DataSchema)
	RoGrid._internal.markServerReady()

	-- Client boots immediately without blocking on DataStore loads!
	env.setLocalPlayer(alice)
	RoGrid._internal.initClient(DataSchema)
	local matchProxy = RoGrid._internal.createGlobalStateProxy("Match", "info")
	local profileProxy = RoGrid._internal.createManagedStateProxy("Data", "profile")
	local lyraProxy = RoGrid._internal.createManagedStateProxy("Data", "lyra")

	assertEqual(matchProxy.get().phase, "lobby", "global state hydrated immediately before savedState attach")
	assertFalse(profileProxy.isReady(), "savedState client proxy isReady is false before attach")
	assertFalse(lyraProxy.isReady(), "mirrorState client proxy isReady is false before sync")
	assertEqual(Data.profile.status(alice), "pending", "server savedState status starts pending")
	assertFalse(Data.profile.canWrite(alice), "canWrite is false while pending")

	-- Non-blocking client watcher + waiting get()
	local watchEvents: { any } = {}
	local watchConn = profileProxy.watch(function(val, prev)
		table.insert(watchEvents, { val = val, prev = prev })
	end)
	assertEqual(#watchEvents, 0, "watch() does not fire before attach")

	local gotViaYield: any = nil
	task.spawn(function()
		gotViaYield = profileProxy.get()
	end)
	assertEqual(gotViaYield, nil, "client .get() yields until attach")

	-- Server get/set/update throw while pending
	assertFalse(pcall(Data.profile.get, alice), "get throws while pending")
	assertFalse(pcall(Data.profile.update, alice, function() end), "update throws while pending")

	-- Invalid data on attach does NOT call release() so caller can migrate & retry
	local releaseCount = 0
	local backing = {
		profile = nil :: any,
		stats = nil :: any,
		alive = true,
	}
	local sharedSession = {
		alive = function()
			return backing.alive
		end,
		release = function()
			releaseCount += 1
		end,
	}

	-- Invalid UTF-8 rejected without calling release
	local okBadUtf8, reasonBadUtf8 = Data.profile.attach(alice, {
		coins = 5,
		inventory = { "\255\254" },
		settings = { music = true },
	}, {
		commit = function(v) backing.profile = v end,
		session = sharedSession,
	})
	assertFalse(okBadUtf8, "invalid UTF-8 rejected on attach")
	assertEqual(reasonBadUtf8, "invalid_data", "invalid UTF-8 reason is invalid_data")
	assertEqual(releaseCount, 0, "invalid_data must not call release()")

	-- Metatable rejected without calling release
	local withMeta = setmetatable({ coins = 5, inventory = {}, settings = { music = true } }, {})
	local okMeta, reasonMeta = Data.profile.attach(alice, withMeta, {
		commit = function(v) backing.profile = v end,
		session = sharedSession,
	})
	assertFalse(okMeta, "table with metatable rejected on attach")
	assertEqual(reasonMeta, "invalid_data", "metatable reason is invalid_data")
	assertEqual(releaseCount, 0, "metatable rejection must not call release()")

	-- Circular table rejected safely without stack overflow
	local cyclic: any = { coins = 5, inventory = {}, settings = { music = true } }
	cyclic.selfRef = cyclic
	local okCyc, reasonCyc = Data.profile.attach(alice, cyclic, {
		commit = function(v) backing.profile = v end,
		session = sharedSession,
	})
	assertFalse(okCyc, "cyclic table rejected on attach")
	assertEqual(reasonCyc, "invalid_data", "cyclic reason is invalid_data")

	-- Successful attach reconciles missing required record fields ONLY (does NOT fill optional `note` or append to empty `inventory`)
	local okAttach, attachReason = Data.profile.attach(alice, {
		inventory = {},
		settings = {},
	}, {
		commit = function(v) backing.profile = v end,
		read = function() return backing.profile end,
		session = sharedSession,
	})
	assertTrue(okAttach, "valid attach succeeds: " .. tostring(attachReason))
	assertEqual(Data.profile.get(alice).coins, 10, "reconciled missing top-level required field")
	assertEqual(#Data.profile.get(alice).inventory, 0, "reconcile must NOT overwrite existing empty array with defaults")
	assertEqual(Data.profile.get(alice).settings.music, true, "reconciled missing nested required field")
	assertEqual(Data.profile.get(alice).note, nil, "reconcile must NOT touch optional field")
	assertEqual(backing.profile, Data.profile.get(alice), "commit received frozen snapshot")
	assertTrue(Data.profile.canWrite(alice), "canWrite is true after attach")

	-- Attach second store sharing the SAME session
	local okStats = Data.stats.attach(alice, {}, {
		commit = function(v) backing.stats = v end,
		read = function() return backing.stats end,
		session = sharedSession,
	})
	assertTrue(okStats, "second store sharing session attaches cleanly")

	-- Flush delivers attach frame to client, waking .get() and firing .watch()
	RoGrid._internal.flushStates()
	task.wait(0.01)
	assertTrue(profileProxy.isReady(), "client isReady is true after attach flush")
	assertEqual(gotViaYield.coins, 10, "yielding client .get() woke up with attached snapshot")
	assertEqual(#watchEvents, 1, "non-blocking watch() fired once on attach")
	assertEqual(watchEvents[1].prev, nil, "first watch callback has nil previous")

	-- Normal update commits synchronously and replicates delta
	Data.profile.update(alice, function(d)
		d.coins += 25
		table.insert(d.inventory, "Sword")
	end)
	assertEqual(backing.profile.coins, 35, "update wrote through synchronously to backing store")
	RoGrid._internal.flushStates()
	task.wait(0.01)
	assertEqual(profileProxy.get().coins, 35, "client received delta update")
	assertEqual(#watchEvents, 2, "watch fired on update")

	-- Two-phase shared session detach: Store A beforeDetach hook writes to Store B before both lock, and release() runs ONCE!
	Data.profile.beforeDetach(alice, function()
		Data.stats.update(alice, function(s)
			s.playtime += 120
		end)
	end)
	-- finalize() runs hooks once without calling release()
	Data.profile.finalize(alice)
	assertEqual(backing.stats.playtime, 120, "finalize ran beforeDetach hook and wrote to sibling store")
	assertEqual(releaseCount, 0, "finalize must not call release()")
	assertEqual(Data.profile.status(alice), "attached", "finalize keeps store attached until detach")

	-- Mirror state (Lyra style): sync -> update -> detach, no .set/.update
	assertEqual((Data.lyra :: any).set, nil, "mirrorState must not expose .set")
	assertEqual((Data.lyra :: any).update, nil, "mirrorState must not expose .update")
	local okSync = Data.lyra.sync(alice, { gems = 42 })
	assertTrue(okSync, "mirrorState.sync succeeds")
	RoGrid._internal.flushStates()
	assertTrue(lyraProxy.isReady(), "mirrorState client proxy ready after sync")
	assertEqual(lyraProxy.get().gems, 42, "mirrorState client sees synced gems")

	-- Now RoGrid.detach(alice) locks all managed stores (profile, stats, lyra) and calls shared release() ONCE
	RoGrid.detach(alice)
	task.wait(0.01)
	assertEqual(Data.profile.status(alice), "detached", "profile detached")
	assertEqual(Data.stats.status(alice), "detached", "stats detached")
	assertEqual(Data.lyra.status(alice), "detached", "lyra detached by player-level RoGrid.detach")
	assertEqual(releaseCount, 1, "shared session release() called exactly once")
	assertFalse(pcall(Data.profile.update, alice, function(d) d.coins += 1 end), "writes throw after detach")
	assertFalse((Data.lyra.sync(alice, { gems = 99 })), "mirrorState.sync refuses after detach")

	-- Flush sends detach frames to client
	RoGrid._internal.flushStates()
	assertFalse(profileProxy.isReady(), "client proxy isReady resets to false after detach")
	assertFalse(lyraProxy.isReady(), "mirrorState client proxy cleared on detach")
	watchConn:Disconnect()

	-- Yielding commit() is cancelled immediately & detaches store (C5 fix)
	local yieldResumedAfterCancel = false
	local bobReleaseCount = 0
	local bobBacking: any = nil
	local okBob = Data.profile.attach(bob, { coins = 1, inventory = {}, settings = { music = true } }, {
		commit = function(v)
			if bobBacking ~= nil then
				task.wait(0.02)
				yieldResumedAfterCancel = true
			end
			bobBacking = v
		end,
		alive = function() return true end,
		release = function()
			bobReleaseCount += 1
		end,
	})
	assertTrue(okBob, "bob attached")
	local okYieldCommit = pcall(Data.profile.update, bob, function(d) d.coins += 1 end)
	assertFalse(okYieldCommit, "yielding commit must throw and detach")
	assertEqual(Data.profile.status(bob), "detached", "yielding commit detaches store")
	task.wait(0.05)
	assertFalse(yieldResumedAfterCancel, "cancelled yielding commit coroutine must NOT resume later")
	assertEqual(bobReleaseCount, 1, "bob release called once after commit failure detach")

	-- BindToClose drains async releases & detaches active players
	local charlie = env.addPlayer("Charlie", 503)
	local asyncReleaseDone = false
	local okCharlie = Data.stats.attach(charlie, { playtime = 5 }, {
		commit = function() end,
		alive = function() return true end,
		release = function()
			task.wait(0.02)
			asyncReleaseDone = true
		end,
	})
	assertTrue(okCharlie, "charlie attached")
	assertTrue(#bindToCloseCbs >= 1, "initServer registered BindToClose callback")
	bindToCloseCbs[#bindToCloseCbs]()
	assertEqual(Data.stats.status(charlie), "detached", "BindToClose detached charlie")
	assertTrue(asyncReleaseDone, "BindToClose drained in-flight async release")

	-- Departed tombstone: attach after PlayerRemoving refuses with player_left and calls release once
	local dave = env.addPlayer("Dave", 504)
	env.removePlayer(dave)
	task.wait(0.02)
	local lateReleaseCount = 0
	local okLate, lateReason = Data.stats.attach(dave, { playtime = 1 }, {
		commit = function() end,
		alive = function() return true end,
		release = function() lateReleaseCount += 1 end,
	})
	task.wait(0.01)
	assertFalse(okLate, "attach after PlayerRemoving must fail")
	assertEqual(lateReason, "player_left", "late attach reason is player_left")
	assertEqual(lateReleaseCount, 1, "late attach calls release() once to avoid leaking session lock")

	RoGrid._internal.resetEnv()
end)

test("savedState/mirrorState Mythos 5.2 audit regressions: H1 BindToClose onLeave, H2 re-entrant detach, M1 shared sibling detach, M2/L3 departed status, M5 read divergence detach, L1 post-finalize hook, L8 plain validator throw", function()
	local env = createMockEnv()
	local bindToCloseCbs: { () -> () } = {}
	env.bindToClose = function(cb: () -> ())
		table.insert(bindToCloseCbs, cb)
	end
	local p1 = env.addPlayer("P1", 601)
	local p2 = env.addPlayer("P2", 602)
	local p3 = env.addPlayer("P3", 603)
	local p4 = env.addPlayer("P4", 604)
	RoGrid._internal.setEnv(env)

	local V = RoGrid.Validators
	local Schema = {
		revision = "audit-rev-1",
		server = {},
		client = {},
		savedState = {
			Vault = {
				profile = {
					kind = "savedState",
					managed = true,
					validateValue = V.plainRecord({ coins = V.number }),
					reconcileShape = { coins = true },
				},
				stats = {
					kind = "savedState",
					managed = true,
					validateValue = V.plainRecord({ xp = V.number }),
					reconcileShape = { xp = true },
				},
			},
		},
		mirrorState = {
			Vault = {
				lyra = {
					kind = "mirrorState",
					managed = true,
					validateValue = V.plainRecord({ gems = V.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(Schema)
	local Vault = {
		profile = RoGrid.savedState({ coins = 0 }),
		stats = RoGrid.savedState({ xp = 0 }),
		lyra = RoGrid.mirrorState({ gems = 0 }),
	}
	RoGrid._internal.registerServerModule("Vault", Vault, Schema)
	RoGrid._internal.markServerReady()

	env.setLocalPlayer(p2)
	RoGrid._internal.initClient(Schema)
	local p2Proxy = RoGrid._internal.createManagedStateProxy("Vault", "profile")

	-- H2: Re-entrant detach inside mutator must discard write, NOT commit after release, and send DETACH to client
	local p2Log: { string } = {}
	local p2Ok = Vault.profile.attach(p2, { coins = 1 }, {
		commit = function(v) table.insert(p2Log, "commit:" .. tostring(v.coins)) end,
		alive = function() return true end, -- intentionally lagging alive() like DocumentService!
		release = function() table.insert(p2Log, "release") end,
	})
	assertTrue(p2Ok, "H2: p2 attached")
	RoGrid._internal.flushStates()
	assertTrue(p2Proxy.isReady(), "H2: p2 client ready before re-entrant detach")

	local okReent = pcall(Vault.profile.update, p2, function(d)
		d.coins = 999
		RoGrid.detach(p2)
	end)
	task.wait(0.01)
	assertFalse(okReent, "H2: update with re-entrant detach must throw")
	assertEqual(Vault.profile.status(p2), "detached", "H2: status is detached")
	assertEqual(table.concat(p2Log, ","), "commit:1,release", "H2: must NOT commit 999 after release")
	RoGrid._internal.flushStates()
	assertFalse(p2Proxy.isReady(), "H2: client must receive DETACH and clear isReady")

	-- M1: Per-store detach on a shared session finalizes & locks sibling stores BEFORE calling release()
	local p3Store = { profile = nil :: any, stats = nil :: any, releases = 0 }
	local p3Session = {
		alive = function() return p3Store.releases == 0 end,
		release = function() p3Store.releases += 1 end,
	}
	assertTrue((Vault.profile.attach(p3, { coins = 10 }, {
		commit = function(v) p3Store.profile = v end,
		session = p3Session,
	})), "M1: p3 profile attached")
	assertTrue((Vault.stats.attach(p3, { xp = 5 }, {
		commit = function(v) p3Store.stats = v end,
		session = p3Session,
	})), "M1: p3 stats attached")
	Vault.stats.beforeDetach(p3, function()
		Vault.stats.update(p3, function(s) s.xp += 100 end)
	end)
	Vault.profile.detach(p3)
	task.wait(0.01)
	assertEqual(p3Store.stats.xp, 105, "M1: sibling stats beforeDetach hook ran & committed before shared release")
	assertEqual(Vault.stats.status(p3), "detached", "M1: sibling stats locked on profile.detach")
	assertEqual(p3Store.releases, 1, "M1: shared release called once")

	-- M5: read() divergence detaches store cleanly so canWrite() flips to false (no wedged store)
	local p4Backing: any = nil
	local p4Releases = 0
	assertTrue((Vault.profile.attach(p4, { coins = 20 }, {
		commit = function(v) p4Backing = v end,
		read = function() return p4Backing end,
		alive = function() return true end,
		release = function() p4Releases += 1 end,
	})), "M5: p4 attached")
	-- L1: beforeDetach after finalize warns and returns no-op
	Vault.profile.finalize(p4)
	local postFinalizeRan = false
	Vault.profile.beforeDetach(p4, function() postFinalizeRan = true end)
	p4Backing = { coins = 999 } -- out-of-band divergence!
	local okDiv = pcall(Vault.profile.update, p4, function(d) d.coins += 1 end)
	task.wait(0.01)
	assertFalse(okDiv, "M5: read() divergence throws")
	assertFalse(Vault.profile.canWrite(p4), "M5: canWrite is false after divergence detach")
	assertEqual(Vault.profile.status(p4), "detached", "M5: status is detached after divergence")
	assertEqual(p4Releases, 1, "M5: release called once on divergence detach")
	assertFalse(postFinalizeRan, "L1: hook registered after finalize must not run")

	-- H1: BindToClose runs RoGrid.onLeave final savedState.update() BEFORE detaching!
	local p1Backing: any = nil
	assertTrue((Vault.profile.attach(p1, { coins = 50 }, {
		commit = function(v) p1Backing = v end,
		alive = function() return true end,
		release = function() end,
	})), "H1: p1 attached")
	RoGrid.onLeave(p1, function()
		Vault.profile.update(p1, function(d)
			d.coins += 25
		end)
	end)
	bindToCloseCbs[#bindToCloseCbs]()
	assertEqual(p1Backing.coins, 75, "H1: BindToClose must run onLeave final write before detach")
	assertEqual(Vault.profile.status(p1), "detached", "H1: p1 detached after BindToClose")

	-- M2 + L3: Departed player status reads "detached" after drop, and late detach() does not leak tombstone
	local p5 = env.addPlayer("P5", 605)
	env.removePlayer(p5)
	task.wait(0.02)
	assertEqual(Vault.profile.status(p5), "detached", "L3: departed player status is detached after drop")
	assertEqual(Vault.lyra.status(p5), "detached", "L3: mirrorState departed player status is detached after drop")
	Vault.profile.detach(p5)
	Vault.lyra.detach(p5)
	Vault.profile.beforeDetach(p5, function() end)
	assertEqual(Vault.profile.status(p5), "detached", "M2/L3: late detach keeps detached status cleanly")

	-- L8: Throwing child validator inside plainRecord does not leak activePlainDepth/activePlainSeen
	local throwingRec = V.plainRecord({
		boom = function()
			error("boom validator")
		end,
	})
	local tSample = { boom = 1 }
	local okBoom = throwingRec(tSample)
	assertFalse(okBoom, "L8: throwing child validator returns false")
	local okGood = V.plainRecord({ boom = V.number })(tSample)
	assertTrue(okGood, "L8: activePlainSeen and activePlainDepth cleaned up after throwing child validator")

	RoGrid._internal.resetEnv()
end)

test("v0.8.0 feedback fixes: buffer-wire callEndpoint args, client log bridge, watch tracebacks", function()
	local env = createMockEnv()
	env.isStudio = true
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-fb-1",
		server = {
			Shop = {
				getStock = {
					kind = "request" :: "request",
					wire = "buffer" :: "buffer",
					encodeArgs = function(tab: any, count: any): (boolean, any)
						if tab ~= "guts" and tab ~= "boosts" then
							return false, "expected 'guts' | 'boosts'"
						end
						if type(count) ~= "number" then
							return false, "expected number"
						end
						local b = buffer.create(2)
						buffer.writeu8(b, 0, if tab == "guts" then 0 else 1)
						buffer.writeu8(b, 1, count)
						return true, b
					end,
					decodeArgs = function(rawBuf: any, startOff: number): (boolean, any, any, any)
						local tag = buffer.readu8(rawBuf, startOff)
						local cnt = buffer.readu8(rawBuf, startOff + 1)
						return true, nil, (if tag == 0 then "guts" else "boosts"), cnt
					end,
					validateReturn = Validators.string,
				},
			},
		},
		client = {},
		state = {
			Match = {
				info = {
					kind = "state" :: "state",
					validateValue = Validators.record({ phase = Validators.string }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	local insp = RoGrid._internal.attachInspector(Inspector, {
		projectName = "FeedbackDemo",
		buildId = 1,
		revision = "rev-fb-1",
		commandKey = "fb-cmd-key",
	})
	assertTrue(insp ~= nil, "inspector should attach in Studio")

	local receivedTab: any = nil
	local receivedCount: any = nil
	local Shop = {
		getStock = RoGrid.request(function(_p: any, tab: string, count: number): string
			receivedTab = tab
			receivedCount = count
			return tab .. ":" .. tostring(count)
		end),
	}
	local Match = {
		info = RoGrid.state({ phase = "lobby" }),
	}
	RoGrid._internal.registerServerModule("Shop", Shop, schema)
	RoGrid._internal.registerServerModule("Match", Match, schema)
	RoGrid._internal.markServerReady()

	local bf = env.ServerStorage:FindFirstChild("__RoGridInspector")
	assertTrue(bf ~= nil, "__RoGridInspector bindable should exist")

	-- 1. Issue 2: buffer-wire request invoked via Inspector callEndpoint passes arg1/arg2 cleanly (not nil!)
	local rStock = bf:Invoke("exec", {
		commandKey = "fb-cmd-key",
		kind = "callEndpoint",
		endpoint = "Shop::getStock",
		player = { k = "player", v = "Alice" },
		args = {
			{ k = "str", v = "guts" },
			{ k = "num", v = 5 },
		},
		argCount = 2,
	})
	assertTrue(rStock.ok, "callEndpoint on buffer-wire request must succeed")
	assertEqual(rStock.result.outcome, "ok")
	assertEqual(receivedTab, "guts", "arg1 must be 'guts', not nil from decPack[2]")
	assertEqual(receivedCount, 5, "arg2 must be 5")
	assertEqual(rStock.result.reply, "guts:5")

	-- 2. Issue 3: Studio-only __RoGridDevClientLogs remote relays client logs into drain().clientLogs
	local netRoot = env.ReplicatedStorage:FindFirstChild("__RoGridNet")
	assertTrue(netRoot ~= nil, "__RoGridNet must exist")
	local clientLogRemote = netRoot:FindFirstChild("__RoGridDevClientLogs")
	assertTrue(clientLogRemote ~= nil, "__RoGridDevClientLogs must be attached in Studio dev mode")
	clientLogRemote:FireServer({
		{ level = "output", message = "[Client] booted HUD" },
		{ level = "warning", message = "[Client] low fps" },
		{ level = "output", message = "\255\254bad-utf8" },
		{ level = "output", message = string.rep("\195\169", 5000) }, -- 10,000 bytes of 2-byte UTF-8 'é'
	})
	local drained = bf:Invoke("drain", 0)
	assertTrue(type(drained.clientLogs) == "table" and #drained.clientLogs == 4, "drain must include all 4 clientLogs")
	assertEqual(drained.clientLogs[1].message, "[Client] booted HUD")
	assertEqual(drained.clientLogs[1].player, "Alice", "clientLogs entry must record player.Name")
	assertEqual(drained.clientLogs[2].level, "warning")
	assertTrue(
		utf8.len(drained.clientLogs[3].message) ~= nil
			and string.find(drained.clientLogs[3].message, "non-utf8", 1, true) ~= nil,
		"non-UTF-8 client log must be sanitized to valid UTF-8"
	)
	assertTrue(
		utf8.len(drained.clientLogs[4].message) ~= nil and #drained.clientLogs[4].message <= 8192,
		"overlong multi-byte client log must truncate cleanly on UTF-8 boundary"
	)

	-- Re-attaching attachNetRoot after old remote is destroyed recreates the remote cleanly
	clientLogRemote:Destroy()
	local inspAnyAttach: any = insp
	inspAnyAttach.attachNetRoot(netRoot)
	assertTrue(
		netRoot:FindFirstChild("__RoGridDevClientLogs") ~= nil,
		"attachNetRoot must recreate remote if previous remote was destroyed"
	)

	-- 3. Issue 4: Client .watch callback error logs full traceback with file/line info
	RoGrid._internal.initClient(schema)
	local MatchNet = {
		info = RoGrid._internal.createGlobalStateProxy("Match", "info"),
	}
	local conn = MatchNet.info.watch(function(_val: any)
		error("watch-kaboom")
	end)
	task.wait(0.02)
	local sawTraceback = false
	for _, w in ipairs(env.warnings) do
		if
			string.find(w, "watch-kaboom", 1, true)
			and string.find(w, "runtime.spec:", 1, true)
			and string.find(w, "\n", 1, true)
		then
			sawTraceback = true
			break
		end
	end
	assertTrue(
		sawTraceback,
		"client .watch error warning must include traceback with script file/line; got: "
			.. table.concat(env.warnings, " | ")
	)
	conn:Disconnect()

	-- Detaching inspector cleans up __RoGridDevClientLogs
	local inspAny: any = insp
	inspAny.detach()
	assertEqual(netRoot:FindFirstChild("__RoGridDevClientLogs"), nil, "detach must clean up __RoGridDevClientLogs")

	RoGrid._internal.resetEnv()
end)

test("State.deepClone: buffers nested inside RoGrid.state and RoGrid.playerState never alias and replicate in-place updates", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	local bob = env.addPlayer("Bob")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local recordValidator = Validators.record({
		blob = Validators.buffer,
		nested = Validators.record({
			raw = Validators.buffer,
		}),
	})

	local schema = {
		revision = "rev-nested-buffer-clone-1",
		server = {},
		client = {},
		state = {
			World = {
				chunks = {
					kind = "state" :: "state",
					validateValue = recordValidator,
				},
			},
		},
		playerState = {
			Profile = {
				data = {
					kind = "playerState" :: "playerState",
					validateValue = recordValidator,
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)

	local globalBlob = buffer.create(4)
	buffer.writeu8(globalBlob, 0, 11)
	local globalRaw = buffer.create(4)
	buffer.writeu8(globalRaw, 0, 22)

	local playerBlob = buffer.create(4)
	buffer.writeu8(playerBlob, 0, 33)
	local playerRaw = buffer.create(4)
	buffer.writeu8(playerRaw, 0, 44)

	local World = {
		chunks = RoGrid.state({
			blob = globalBlob,
			nested = { raw = globalRaw },
		}),
	}
	local Profile = {
		data = RoGrid.playerState({
			blob = playerBlob,
			nested = { raw = playerRaw },
		}),
	}
	RoGrid._internal.registerServerModule("World", World, schema)
	RoGrid._internal.registerServerModule("Profile", Profile, schema)
	RoGrid._internal.markServerReady()

	-- Mutating the caller's original buffers after construction must not affect stored state
	buffer.writeu8(globalBlob, 0, 250)
	buffer.writeu8(playerBlob, 0, 251)
	assertEqual(buffer.readu8(World.chunks.get().blob, 0), 11, "global state must clone initial nested buffer")
	assertEqual(buffer.readu8(Profile.data.get(alice).blob, 0), 33, "playerState must clone template nested buffer")
	assertEqual(buffer.readu8(Profile.data.get(bob).blob, 0), 33, "Bob must receive unmutated template nested buffer")

	-- Hydrate Alice client
	RoGrid._internal.initClient(schema)
	local WorldClient = {
		chunks = RoGrid._internal.createGlobalStateProxy("World", "chunks"),
	}
	local ProfileClient = {
		data = RoGrid._internal.createPlayerStateProxy("Profile", "data"),
	}
	assertEqual(buffer.readu8(WorldClient.chunks.get().blob, 0), 11)
	assertEqual(buffer.readu8(WorldClient.chunks.get().nested.raw, 0), 22)
	assertEqual(buffer.readu8(ProfileClient.data.get().blob, 0), 33)
	assertEqual(buffer.readu8(ProfileClient.data.get().nested.raw, 0), 44)

	-- 1. In-place buffer.writeu8 in RoGrid.state.update() must not mutate prior snapshot and must replicate
	local prevGlobal = World.chunks.get()
	World.chunks.update(function(d: any)
		buffer.writeu8(d.blob, 0, 77)
		buffer.writeu8(d.nested.raw, 0, 88)
	end)
	assertEqual(buffer.readu8(prevGlobal.blob, 0), 11, "prior global snapshot buffer must not be mutated in place")
	assertEqual(buffer.readu8(prevGlobal.nested.raw, 0), 22, "prior global nested buffer must not be mutated in place")
	assertEqual(buffer.readu8(World.chunks.get().blob, 0), 77)
	assertEqual(buffer.readu8(World.chunks.get().nested.raw, 0), 88)

	RoGrid._internal.flushStates()
	task.wait()
	assertEqual(
		buffer.readu8(WorldClient.chunks.get().blob, 0),
		77,
		"in-place buffer.writeu8 in global state.update() must produce a patch and replicate"
	)
	assertEqual(
		buffer.readu8(WorldClient.chunks.get().nested.raw, 0),
		88,
		"in-place nested buffer.writeu8 in global state.update() must replicate"
	)

	-- 2. In-place buffer.writeu8 in RoGrid.playerState.update(alice) must not mutate Bob or prior snapshot and must replicate
	local prevAlice = Profile.data.get(alice)
	Profile.data.update(alice, function(d: any)
		buffer.writeu8(d.blob, 0, 99)
		buffer.writeu8(d.nested.raw, 0, 123)
	end)
	assertEqual(buffer.readu8(prevAlice.blob, 0), 33, "prior Alice snapshot buffer must not be mutated in place")
	assertEqual(buffer.readu8(Profile.data.get(bob).blob, 0), 33, "Bob's nested buffer must not alias Alice's buffer")
	assertEqual(buffer.readu8(Profile.data.get(bob).nested.raw, 0), 44, "Bob's deep nested buffer must not alias Alice")

	RoGrid._internal.flushStates()
	task.wait()
	assertEqual(
		buffer.readu8(ProfileClient.data.get().blob, 0),
		99,
		"in-place buffer.writeu8 in playerState.update() must produce a patch and replicate"
	)
	assertEqual(
		buffer.readu8(ProfileClient.data.get().nested.raw, 0),
		123,
		"in-place deep nested buffer.writeu8 in playerState.update() must replicate"
	)

	RoGrid._internal.resetEnv()
end)

test("All runtime Luau modules compile cleanly at optimizationLevel = 2 and debugLevel = 2", function()
	local runtimeDir = "crates/rogrid/luau/runtime"
	local entries = fs.readDir(runtimeDir)
	local compiledCount = 0
	for _, entry in ipairs(entries) do
		if string.sub(entry, -5) == ".luau" then
			local src = fs.readFile(runtimeDir .. "/" .. entry)
			local ok, err = pcall(luau.compile, src, { optimizationLevel = 2, debugLevel = 2 })
			assertTrue(
				ok,
				string.format("failed to compile %s at O2/D2 (check 200-local register ceiling): %s", entry, tostring(err))
			)
			compiledCount += 1
		end
	end
	assertTrue(compiledCount >= 15, "expected at least 15 runtime .luau files, compiled " .. tostring(compiledCount))
end)

--------------------------------------------------------------------------------
-- Summary
--------------------------------------------------------------------------------

print(string.format("\nRoGrid Runtime Test Summary: %d passed, %d failed", passed, failed))
if failed > 0 then
	for _, f in ipairs(failures) do
		print(string.format("  - %s: %s", f.name, f.err))
	end
	process.exit(1)
end
process.exit(0)
