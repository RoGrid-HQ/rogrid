--!strict

local process = require("@lune/process")
local roblox = require("@lune/roblox")
local task = require("@lune/task")

local RoGrid = require("../../crates/rogrid/luau/runtime")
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
	Players: any,
	CollectionService: any,
	Heartbeat: any,
	clock: () -> number,
	advanceClock: (dt: number) -> (),
	InstanceNew: (className: string) -> any,
	task: any,
	warn: (...any) -> (),
	typeof: (v: any) -> string,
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
	local players = createInstance("Players", "Players")
	local playerRemoving = createSignal()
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
			p.Parent = players
			table.insert(playersList, p)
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

	local proxy = RoGrid._internal.createServerRequestProxy("Shop/Api", "buyItem", 2)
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

test("RoGrid.request: timeout rejects and cleans up pending entry", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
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

	local proxy = RoGrid._internal.createServerRequestProxy("Slow/Api", "hang", 0.05)

	local ok, err = pcall(proxy.invoke, true)
	assertFalse(ok, "hanging request must time out")
	assertTrue(
		string.find(tostring(err), "RoGrid request timed out", 1, true) ~= nil,
		"expected timeout message, got: " .. tostring(err)
	)

	-- Resume stuck handler to simulate a late reply after timeout; should not crash
	for _, th in ipairs(stuckThreads) do
		task.spawn(th)
	end
	task.wait()

	-- Subsequent fast request still works cleanly
	local ok2, res2 = pcall(proxy.invoke, false)
	assertTrue(ok2, "request after timeout should succeed: " .. tostring(res2))
	assertEqual(res2, "fast-reply")

	RoGrid._internal.resetEnv()
end)

test("RoGrid.request: per-player concurrent in-flight cap (default 16 & custom cap)", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	local bob = env.addPlayer("Bob")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-cap-1",
		server = {
			["Work/Api"] = {
				defaultCap = {
					kind = "request" :: "request",
					validateArgs = Validators.tuple({ Validators.number }),
					validateReturn = Validators.number,
				},
				customCap = {
					kind = "request" :: "request",
					maxInFlight = 2,
					validateArgs = Validators.tuple({ Validators.number }),
					validateReturn = Validators.number,
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)

	local heldDefault: { thread } = {}
	local heldCustom: { thread } = {}

	RoGrid._internal.registerServerModule("Work/Api", {
		defaultCap = RoGrid.request(function(_player: any, n: number)
			table.insert(heldDefault, coroutine.running())
			coroutine.yield()
			return n * 10
		end),
		customCap = RoGrid.request(function(_player: any, n: number)
			table.insert(heldCustom, coroutine.running())
			coroutine.yield()
			return n * 100
		end),
	}, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local defaultProxy = RoGrid._internal.createServerRequestProxy("Work/Api", "defaultCap", 2)

	-- Launch 16 concurrent yielding requests for Alice
	local results: { [number]: { ok: boolean, value: any } } = {}
	for i = 1, 16 do
		task.spawn(function()
			local ok, val = pcall(defaultProxy.invoke, i)
			results[i] = { ok = ok, value = val }
		end)
	end
	task.wait()
	assertEqual(#heldDefault, 16, "all 16 concurrent requests should be in flight")

	-- 17th concurrent request for Alice MUST immediately reject WITHOUT running handler
	local ok17, err17 = pcall(defaultProxy.invoke, 17)
	assertFalse(ok17, "17th concurrent request must be rejected")
	assertTrue(
		string.find(tostring(err17), "Too many concurrent requests", 1, true) ~= nil,
		"expected cap rejection error, got: " .. tostring(err17)
	)
	assertEqual(#heldDefault, 16, "17th request must NOT invoke handler")

	-- Release all 16 held requests
	local toResume = table.clone(heldDefault)
	table.clear(heldDefault)
	for _, th in ipairs(toResume) do
		task.spawn(th)
	end
	task.wait()

	for i = 1, 16 do
		assertTrue(results[i] ~= nil and results[i].ok, "request #" .. tostring(i) .. " must succeed")
		assertEqual(results[i].value, i * 10)
	end

	-- After earlier requests finish, new requests for Alice succeed again
	local okAfter = false
	local valAfter: any = nil
	task.spawn(function()
		okAfter, valAfter = pcall(defaultProxy.invoke, 99)
	end)
	task.wait()
	assertEqual(#heldDefault, 1)
	task.spawn(heldDefault[1])
	table.clear(heldDefault)
	task.wait()
	assertTrue(okAfter)
	assertEqual(valAfter, 990)

	-- Custom cap = 2 test
	local customProxy = RoGrid._internal.createServerRequestProxy("Work/Api", "customCap", 2)
	local customDone: { [number]: { ok: boolean, val: any } } = {}
	for i = 1, 2 do
		task.spawn(function()
			local ok, val = pcall(customProxy.invoke, i)
			customDone[i] = { ok = ok, val = val }
		end)
	end
	task.wait()
	assertEqual(#heldCustom, 2)

	local ok3, err3 = pcall(customProxy.invoke, 3)
	assertFalse(ok3, "3rd concurrent request under custom cap=2 must fail")
	assertTrue(string.find(tostring(err3), "Too many concurrent requests", 1, true) ~= nil)
	assertEqual(#heldCustom, 2)

	-- Verify a different player (Bob) is NOT blocked by Alice's cap
	env.setLocalPlayer(bob)
	local bobOk = false
	local bobVal: any = nil
	task.spawn(function()
		bobOk, bobVal = pcall(customProxy.invoke, 7)
	end)
	task.wait()
	assertEqual(#heldCustom, 3, "Bob should not be blocked by Alice's in-flight cap")

	-- Resume Bob while Bob is the active mock local client
	local bobThread = heldCustom[3]
	local aliceThreads = { heldCustom[1], heldCustom[2] }
	table.clear(heldCustom)
	task.spawn(bobThread)
	task.wait()
	assertTrue(bobOk)
	assertEqual(bobVal, 700)

	-- Switch back to Alice and resume Alice's 2 held requests
	env.setLocalPlayer(alice)
	for _, th in ipairs(aliceThreads) do
		task.spawn(th)
	end
	task.wait()
	assertTrue(customDone[1] ~= nil and customDone[1].ok and customDone[1].val == 100)
	assertTrue(customDone[2] ~= nil and customDone[2].ok and customDone[2].val == 200)

	-- PlayerRemoving clears inFlight[player]
	env.setLocalPlayer(bob)
	task.spawn(function()
		pcall(customProxy.invoke, 8)
	end)
	task.wait()
	assertEqual(#heldCustom, 1)
	env.removePlayer(bob)
	-- Resuming handler after player left should safely finish without error
	task.spawn(heldCustom[1])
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

	local crashProxy = RoGrid._internal.createServerRequestProxy("Secure/Api", "crash", 2)
	local badRetProxy = RoGrid._internal.createServerRequestProxy("Secure/Api", "badReturn", 2)
	local healthyProxy = RoGrid._internal.createServerRequestProxy("Secure/Api", "healthy", 2)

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

	-- Verify inFlight counter was properly decremented after errors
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
	end, { timeout = 5 })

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
		state = RoGrid.state(function()
			return {
				phase = "lobby",
				timeLeft = 30,
				banner = "Warmup",
				scores = { 1, 2 },
			}
		end),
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
		data = RoGrid.playerState(function(_player: any)
			return {
				coins = 0,
				inventory = {},
			}
		end),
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
		state = RoGrid.state(function()
			return { phase = "lobby" }
		end),
	}
	local Profile = {
		data = RoGrid.playerState(function(_p: any)
			return { coins = 100 }
		end),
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
		buy = RoGrid._internal.createServerRequestProxy("Shop", "buy", 2),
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

	local st = RoGrid.state(function()
		return { count = 1 }
	end)
	local ps = RoGrid.playerState(function(_p: any)
		return { coins = 10 }
	end)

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
		data = RoGrid.playerState(function(_p: any)
			return { coins = 0 }
		end),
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
		state = RoGrid.state(function()
			return { phase = "lobby" }
		end),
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
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("Chat", {
		send = RoGrid.event(function(_player: any, _msg: string) end),
	}, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxy = RoGrid._internal.createServerEventProxy("Chat", "send", "event")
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
		state = RoGrid.state(function()
			return { phase = "lobby" }
		end),
	}
	local Profile = {
		data = RoGrid.playerState(function(_p: any)
			return { coins = 10 }
		end),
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

test("RoGrid.request: isolates in-flight cap per endpoint and never leaks slots on invalid args", function()
	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local schema = {
		revision = "rev-iso-1",
		server = {
			Work = {
				slowA = {
					kind = "request" :: "request",
					maxInFlight = 1,
					validateArgs = Validators.tuple({ Validators.number }),
					validateReturn = Validators.number,
				},
				fastB = {
					kind = "request" :: "request",
					maxInFlight = 1,
					validateArgs = Validators.tuple({ Validators.number }),
					validateReturn = Validators.number,
				},
			},
		},
		client = {},
	}

	RoGrid._internal.initServer(schema)
	local heldA: { thread } = {}
	RoGrid._internal.registerServerModule("Work", {
		slowA = RoGrid.request(function(_player: any, n: number)
			table.insert(heldA, coroutine.running())
			coroutine.yield()
			return n * 2
		end),
		fastB = RoGrid.request(function(_player: any, n: number)
			return n + 1
		end),
	}, schema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)

	local proxyA = RoGrid._internal.createServerRequestProxy("Work", "slowA", 2)
	local proxyB = RoGrid._internal.createServerRequestProxy("Work", "fastB", 2)

	-- Repeated invalid args must never consume or leak the single in-flight slot
	for _ = 1, 5 do
		local okBad = pcall(proxyB.invoke, "not-a-number")
		assertFalse(okBad)
	end
	local okValidB, resValidB = pcall(proxyB.invoke, 41)
	assertTrue(okValidB, "valid call must succeed after invalid args")
	assertEqual(resValidB, 42)

	-- Saturate slowA (maxInFlight = 1)
	local okA1 = false
	local resA1: any = nil
	task.spawn(function()
		okA1, resA1 = pcall(proxyA.invoke, 5)
	end)
	task.wait()
	assertEqual(#heldA, 1)

	-- Second concurrent call on slowA is rejected
	local okA2, errA2 = pcall(proxyA.invoke, 6)
	assertFalse(okA2)
	assertTrue(string.find(tostring(errA2), "Too many concurrent requests", 1, true) ~= nil)

	-- Meanwhile fastB for the SAME player is completely unaffected
	local okIsoB, resIsoB = pcall(proxyB.invoke, 9)
	assertTrue(okIsoB, "saturating endpoint A must not block endpoint B: " .. tostring(resIsoB))
	assertEqual(resIsoB, 10)

	-- Release slowA and confirm it finishes cleanly
	task.spawn(heldA[1])
	task.wait()
	assertTrue(okA1)
	assertEqual(resA1, 10)

	RoGrid._internal.resetEnv()
end)

test("RoGrid.Validators: hides internal typeof test hook from public surface", function()
	assertTrue(table.isfrozen(RoGrid.Validators), "public RoGrid.Validators must be frozen")
	assertEqual((RoGrid.Validators :: any).setTypeof, nil, "setTypeof must not be publicly exposed")
	assertEqual((RoGrid.Validators :: any)._setTypeof, nil, "_setTypeof must not be publicly exposed")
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
