--!strict

local process = require("@lune/process")
local task = require("@lune/task")

local RoGrid = require("../../crates/rogrid/luau/runtime")
local Codec = require("../../crates/rogrid/luau/runtime/Codec")
local Validators = RoGrid.Validators

local ReactMod = require("../../crates/rogrid/luau/modules/react")
local FusionMod = require("../../crates/rogrid/luau/modules/fusion")
local VideMod = require("../../crates/rogrid/luau/modules/vide")
local ProfileStoreMod = require("../../crates/rogrid/luau/modules/profilestore")
local LapisMod = require("../../crates/rogrid/luau/modules/lapis")
local LyraMod = require("../../crates/rogrid/luau/modules/lyra")
local BootMod = require("../../crates/rogrid/luau/modules/boot")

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

local function assertThrows(fn: () -> (), pattern: string?, msg: string?)
	local ok, err = pcall(fn)
	if ok then
		error(msg or "expected function to throw, but it succeeded", 2)
	end
	if pattern ~= nil and not string.find(tostring(err), pattern, 1, true) then
		error(
			string.format(
				"%s: error '%s' did not contain '%s'",
				msg or "error mismatch",
				tostring(err),
				pattern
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
-- Mock Roblox Environment
--------------------------------------------------------------------------------

type Signal = {
	Connect: (self: Signal, fn: (...any) -> ()) -> { Disconnect: (self: any) -> () },
	Fire: (self: Signal, ...any) -> (),
	_listeners: { (...any) -> () },
}

local function createSignal(): Signal
	local listeners: { (...any) -> () } = {}
	local sig: any = { _listeners = listeners }
	function sig:Connect(fn: (...any) -> ())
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
	function sig:Fire(...: any)
		local snap = table.clone(listeners)
		local args = table.pack(...)
		for _, fn in ipairs(snap) do
			task.spawn(fn, table.unpack(args, 1, args.n))
		end
	end
	return sig :: Signal
end

local CLASS_PARENTS: { [string]: string } = {
	Folder = "Instance",
	RemoteEvent = "Instance",
	UnreliableRemoteEvent = "Instance",
	Player = "Instance",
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

local function createMockInstance(className: string, name: string?): any
	local inst: any = {
		__mock_instance = true,
		ClassName = className,
		Name = name or className,
		_parent = nil,
		_children = {},
		_attrs = {},
		_attrSignals = {},
		ChildAdded = createSignal(),
	}

	function inst:IsA(target: string): boolean
		return classInherits(self.ClassName, target)
	end

	function inst:FindFirstChild(childName: string): any
		for _, c in ipairs(self._children) do
			if c.Name == childName then
				return c
			end
		end
		return nil
	end

	function inst:WaitForChild(childName: string): any
		local found = self:FindFirstChild(childName)
		if found ~= nil then
			return found
		end
		local running = coroutine.running()
		local conn: any = nil
		conn = self.ChildAdded:Connect(function(child: any)
			if child.Name == childName then
				conn:Disconnect()
				task.spawn(running, child)
			end
		end)
		return coroutine.yield()
	end

	function inst:GetChildren(): { any }
		return table.clone(self._children)
	end

	function inst:GetAttribute(k: string): any
		return self._attrs[k]
	end

	function inst:SetAttribute(k: string, v: any)
		self._attrs[k] = v
		local sig = self._attrSignals[k]
		if sig ~= nil then
			sig:Fire()
		end
	end

	function inst:GetAttributeChangedSignal(k: string): Signal
		local sig = self._attrSignals[k]
		if sig == nil then
			sig = createSignal()
			self._attrSignals[k] = sig
		end
		return sig
	end

	function inst:Destroy()
		self.Parent = nil
		table.clear(self._children)
	end

	setmetatable(inst, {
		__index = function(self, key)
			if key == "Parent" then
				return rawget(self, "_parent")
			end
			return nil
		end,
		__newindex = function(self, key, value)
			if key == "Parent" then
				local oldParent = rawget(self, "_parent")
				if oldParent ~= nil then
					local idx = table.find(oldParent._children, self)
					if idx ~= nil then
						table.remove(oldParent._children, idx)
					end
				end
				rawset(self, "_parent", value)
				if value ~= nil then
					table.insert(value._children, self)
					value.ChildAdded:Fire(self)
				end
				return
			end
			rawset(self, key, value)
		end,
		__tostring = function(self)
			return self.Name
		end,
	})

	if className == "RemoteEvent" or className == "UnreliableRemoteEvent" then
		inst.OnServerEvent = createSignal()
		inst.OnClientEvent = createSignal()
		function inst:FireServer(...: any)
			if inst._localPlayer == nil then
				error("Mock RemoteEvent missing _localPlayer")
			end
			inst.OnServerEvent:Fire(inst._localPlayer, ...)
		end
		function inst:FireClient(player: any, ...: any)
			if inst._localPlayer == nil or player == inst._localPlayer then
				inst.OnClientEvent:Fire(...)
			end
		end
		function inst:FireAllClients(...: any)
			inst.OnClientEvent:Fire(...)
		end
	end

	return inst
end

type Harness = {
	replicatedStorage: any,
	players: any,
	localPlayer: any,
	warnings: { string },
	bindToCloseCallbacks: { () -> () },
	createPlayer: (name: string, userId: number) -> any,
	addPlayer: (player: any) -> (),
	removePlayer: (player: any) -> (),
	runBindToClose: () -> (),
	getStateRemote: () -> any,
}

local function setupHarness(customTask: any?, isStudio: boolean?): Harness
	local rs = createMockInstance("ReplicatedStorage", "ReplicatedStorage")
	local players = createMockInstance("Players", "Players")
	players.PlayerAdded = createSignal()
	players.PlayerRemoving = createSignal()
	local activePlayers: { any } = {}
	function players:GetPlayers(): { any }
		return table.clone(activePlayers)
	end
	function players:GetPlayerByUserId(uid: number): any
		for _, p in ipairs(activePlayers) do
			if p.UserId == uid then
				return p
			end
		end
		return nil
	end

	local warnings: { string } = {}
	local bindToCloseCallbacks: { () -> () } = {}
	local localPlayer: any = nil

	local function createPlayer(name: string, userId: number): any
		local p = createMockInstance("Player", name)
		p.UserId = userId
		p.kicks = {} :: { string }
		function p:Kick(reason: string?)
			table.insert(self.kicks, reason or "")
		end
		return p
	end

	local function addPlayer(p: any)
		p.Parent = players
		if table.find(activePlayers, p) == nil then
			table.insert(activePlayers, p)
		end
		players.PlayerAdded:Fire(p)
	end

	local function removePlayer(p: any)
		local idx = table.find(activePlayers, p)
		if idx ~= nil then
			table.remove(activePlayers, idx)
		end
		p.Parent = nil
		players.PlayerRemoving:Fire(p)
	end

	localPlayer = createPlayer("LocalHero", 101)
	localPlayer.Parent = players
	table.insert(activePlayers, localPlayer)

	local env = {
		ReplicatedStorage = rs,
		Players = players,
		isStudio = isStudio,
		InstanceNew = function(className: string)
			local obj = createMockInstance(className, className)
			if className == "RemoteEvent" or className == "UnreliableRemoteEvent" then
				obj._localPlayer = localPlayer
			end
			return obj
		end,
		task = customTask or task,
		warn = function(...: any)
			local parts = {}
			for i = 1, select("#", ...) do
				table.insert(parts, tostring(select(i, ...)))
			end
			table.insert(warnings, table.concat(parts, " "))
		end,
		typeof = function(v: any): string
			if type(v) == "table" and rawget(v, "__mock_instance") then
				return "Instance"
			end
			return typeof(v)
		end,
		bindToClose = function(cb: () -> ())
			table.insert(bindToCloseCallbacks, cb)
		end,
	}

	RoGrid._internal.setEnv(env)

	return {
		replicatedStorage = rs,
		players = players,
		localPlayer = localPlayer,
		warnings = warnings,
		bindToCloseCallbacks = bindToCloseCallbacks,
		createPlayer = createPlayer,
		addPlayer = addPlayer,
		removePlayer = removePlayer,
		runBindToClose = function()
			for _, cb in ipairs(bindToCloseCallbacks) do
				cb()
			end
		end,
		getStateRemote = function()
			local root = rs:FindFirstChild("__RoGridNet")
			return if root ~= nil then root:FindFirstChild("__RoGridState") else nil
		end,
	}
end

-- Simple binary codecs for tests (plain record `{ coins: number }` and map `{ [string]: { score: number } }`)
local function makeCoinsBinaryCodec()
	local function writeVal(buf: buffer, off: number, _refs: any, rc: number, val: any, maxB: number)
		buf = Codec.ensure(buf, off, 8, maxB)
		buffer.writef64(buf, off, val.coins)
		return buf, off + 8, rc
	end
	local function readVal(buf: buffer, off: number, _len: number, _refs: any, ri: number, _rc: number, budget: number)
		local coins = buffer.readf64(buf, off)
		return { coins = coins }, off + 8, ri, budget
	end
	local function writeDelta(buf: buffer, off: number, _refs: any, rc: number, prev: any, cur: any, maxB: number)
		if prev ~= nil and prev.coins == cur.coins then
			return false, buf, off, rc
		end
		buf = Codec.ensure(buf, off, 8, maxB)
		buffer.writef64(buf, off, cur.coins)
		return true, buf, off + 8, rc
	end
	local function applyDelta(buf: buffer, off: number, _len: number, _refs: any, ri: number, _rc: number, budget: number, _cur: any)
		local coins = buffer.readf64(buf, off)
		return table.freeze({ coins = coins }), off + 8, ri, budget
	end
	return writeVal, readVal, writeDelta, applyDelta
end

--------------------------------------------------------------------------------
-- Stage 1 Tests: Non-yielding isReady / peek / peekAll / subscribe / subscribeKey
--------------------------------------------------------------------------------

test("Stage 1: plain state, managed state, and map non-yielding primitives + pre-hydration + updates (standard wire)", function()
	local h = setupHarness()

	local roundState = RoGrid.state({ phase = "lobby", count = 1 })
	local bagState = RoGrid.playerState({ coins = 10 })
	local profileState = RoGrid.savedState({ coins = 50 })
	local scoreMap = RoGrid.publicMap("string", { pts = 0 })

	local schema: any = {
		revision = "sub-std-1",
		server = {},
		client = {},
		state = {
			Game = {
				round = {
					kind = "state",
					validateValue = Validators.record({
						phase = Validators.string,
						count = Validators.number,
					}),
				},
			},
		},
		playerState = {
			Game = {
				bag = {
					kind = "playerState",
					validateValue = Validators.record({ coins = Validators.number }),
				},
			},
		},
		savedState = {
			Game = {
				profile = {
					kind = "savedState",
					managed = true,
					validateValue = Validators.plainRecord({ coins = Validators.number }),
				},
			},
		},
		publicMap = {
			Game = {
				scores = {
					kind = "publicMap",
					keyKind = "string",
					validateValue = Validators.record({ pts = Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("Game", {
		round = roundState,
		bag = bagState,
		profile = profileState,
		scores = scoreMap,
	}, schema)
	scoreMap.set("red", { pts = 5 })
	RoGrid._internal.markServerReady()

	-- Create proxies BEFORE client hydration
	local roundProxy = RoGrid._internal.createGlobalStateProxy("Game", "round")
	local bagProxy = RoGrid._internal.createPlayerStateProxy("Game", "bag")
	local profileProxy = RoGrid._internal.createManagedStateProxy("Game", "profile")
	local scoresProxy = RoGrid._internal.createPublicMapProxy("Game", "scores", "string")

	-- Pre-hydration checks: non-yielding, not ready, peek nil
	assertFalse(roundProxy.isReady(), "roundProxy should not be ready before hydration")
	assertEqual(roundProxy.peek(), nil)
	assertFalse(bagProxy.isReady())
	assertEqual(bagProxy.peek(), nil)
	assertFalse(profileProxy.isReady())
	assertEqual(profileProxy.peek(), nil)
	assertFalse(scoresProxy.isReady())
	assertEqual(scoresProxy.peek("red"), nil)
	assertEqual(scoresProxy.peekAll(), nil)

	-- Subscribe BEFORE hydration (must not yield, must not fire synchronously)
	local roundEvents: { { val: any, ready: boolean, readyAtCall: boolean } } = {}
	local bagEvents: { { val: any, ready: boolean } } = {}
	local profileEvents: { { val: any, ready: boolean } } = {}
	local profileWatchCalls: { any } = {}
	local mapAllEvents: { { val: any, ready: boolean } } = {}
	local mapRedEvents: { { val: any, ready: boolean } } = {}
	local mapBlueEvents: { { val: any, ready: boolean } } = {}

	local c1 = roundProxy.subscribe(function(val, ready)
		table.insert(roundEvents, { val = val, ready = ready, readyAtCall = roundProxy.isReady() })
	end)
	local c2 = bagProxy.subscribe(function(val, ready)
		table.insert(bagEvents, { val = val, ready = ready })
	end)
	local c3 = profileProxy.subscribe(function(val, ready)
		table.insert(profileEvents, { val = val, ready = ready })
	end)
	local w3 = profileProxy.watch(function(val)
		table.insert(profileWatchCalls, val)
	end)
	local c4 = scoresProxy.subscribe(function(all, ready)
		table.insert(mapAllEvents, { val = all, ready = ready })
	end)
	local c5 = scoresProxy.subscribeKey("red", function(val, ready)
		table.insert(mapRedEvents, { val = val, ready = ready })
	end)
	local c6 = scoresProxy.subscribeKey("blue", function(val, ready)
		table.insert(mapBlueEvents, { val = val, ready = ready })
	end)

	assertEqual(#roundEvents, 0, "subscribe must not fire synchronously")
	assertEqual(#bagEvents, 0)
	assertEqual(#profileEvents, 0)
	assertEqual(#mapAllEvents, 0)
	assertEqual(#mapRedEvents, 0)
	assertEqual(#mapBlueEvents, 0)

	-- Hydrate client
	RoGrid._internal.initClient(schema)
	task.wait(0.01)

	assertTrue(roundProxy.isReady())
	assertEqual((roundProxy.peek() :: any).phase, "lobby")
	assertEqual(#roundEvents, 1)
	assertTrue(roundEvents[1].ready)
	assertTrue(roundEvents[1].readyAtCall, "isReady() must already be true inside hydration subscriber")
	assertEqual(roundEvents[1].val.phase, "lobby")

	assertTrue(bagProxy.isReady())
	assertEqual(#bagEvents, 1)
	assertEqual(bagEvents[1].val.coins, 10)

	-- Managed state not yet attached
	assertFalse(profileProxy.isReady())
	assertEqual(profileProxy.peek(), nil)
	assertEqual(#profileEvents, 0)
	assertEqual(#profileWatchCalls, 0)

	-- Map hydrated and notified pre-registered subscribe & subscribeKey
	assertTrue(scoresProxy.isReady())
	assertEqual((scoresProxy.peek("red") :: any).pts, 5)
	assertEqual(scoresProxy.peek("blue"), nil)
	assertEqual(#mapAllEvents, 1)
	assertTrue(mapAllEvents[1].ready)
	assertEqual(mapAllEvents[1].val.red.pts, 5)
	assertEqual(mapAllEvents[1].val, scoresProxy.peekAll(), "peekAll must return cached frozen ref")
	assertEqual(#mapRedEvents, 1)
	assertEqual(mapRedEvents[1].val.pts, 5)
	assertTrue(mapRedEvents[1].ready)
	assertEqual(#mapBlueEvents, 1)
	assertEqual(mapBlueEvents[1].val, nil)
	assertTrue(mapBlueEvents[1].ready)

	-- Updates fire subscribe
	roundState.set({ phase = "playing", count = 2 })
	scoreMap.set("blue", { pts = 9 })
	scoreMap.set("red", { pts = 7 })
	RoGrid._internal.flushStates()
	task.wait(0.01)

	assertEqual(#roundEvents, 2)
	assertEqual(roundEvents[2].val.phase, "playing")
	assertEqual(#mapAllEvents, 2, "batched map update fires subscribe once")
	assertEqual(mapAllEvents[2].val, scoresProxy.peekAll())
	assertEqual(mapAllEvents[2].val.red.pts, 7)
	assertEqual(mapAllEvents[2].val.blue.pts, 9)
	assertEqual(#mapRedEvents, 2)
	assertEqual(mapRedEvents[2].val.pts, 7)
	assertEqual(#mapBlueEvents, 2)
	assertEqual(mapBlueEvents[2].val.pts, 9)

	-- Managed attach -> patch -> detach (standard delta detach site)
	local alive = true
	local okAttach = profileState.attach(h.localPlayer, { coins = 50 }, {
		commit = function() end,
		alive = function()
			return alive
		end,
		release = function()
			alive = false
		end,
	})
	assertTrue(okAttach)
	RoGrid._internal.flushStates()
	task.wait(0.01)

	assertTrue(profileProxy.isReady())
	assertEqual((profileProxy.peek() :: any).coins, 50)
	assertEqual(#profileEvents, 1)
	assertEqual(profileEvents[1].val.coins, 50)
	assertTrue(profileEvents[1].ready)
	assertEqual(#profileWatchCalls, 1)

	profileState.set(h.localPlayer, { coins = 75 })
	RoGrid._internal.flushStates()
	task.wait(0.01)

	assertEqual(#profileEvents, 2)
	assertEqual(profileEvents[2].val.coins, 75)
	assertTrue(profileEvents[2].ready)
	assertEqual(#profileWatchCalls, 2)

	-- Detach via standard delta
	profileState.detach(h.localPlayer)
	RoGrid._internal.flushStates()
	task.wait(0.01)

	assertFalse(profileProxy.isReady())
	assertEqual(profileProxy.peek(), nil)
	assertEqual(#profileEvents, 3)
	assertEqual(profileEvents[3].val, nil)
	assertFalse(profileEvents[3].ready)
	-- CRITICAL: .watch() MUST NEVER receive nil on detach!
	assertEqual(#profileWatchCalls, 2, ".watch() must never fire on detach")

	-- Standard re-snapshot detach site (re-attach via fake snapshot then detach via re-snapshot)
	local stateRemote = h.getStateRemote()
	stateRemote:FireClient(h.localPlayer, "snapshot", {
		global = { ["Game::round"] = { phase = "playing", count = 2 }, ["Game::scores"] = {} },
		player = { ["Game::bag"] = { coins = 10 }, ["Game::profile"] = { coins = 99 } },
		managedReady = { ["Game::profile"] = true },
	})
	task.wait(0.01)
	assertTrue(profileProxy.isReady())
	assertEqual(#profileEvents, 4)
	assertEqual(profileEvents[4].val.coins, 99)
	assertEqual(#profileWatchCalls, 3)

	stateRemote:FireClient(h.localPlayer, "snapshot", {
		global = { ["Game::round"] = { phase = "playing", count = 2 }, ["Game::scores"] = {} },
		player = { ["Game::bag"] = { coins = 10 } },
		managedReady = { ["Game::profile"] = false },
	})
	task.wait(0.01)
	assertFalse(profileProxy.isReady())
	assertEqual(#profileEvents, 5)
	assertEqual(profileEvents[5].val, nil)
	assertFalse(profileEvents[5].ready)
	assertEqual(#profileWatchCalls, 3, ".watch() must never fire on re-snapshot detach")

	c1:Disconnect()
	c2:Disconnect()
	c3:Disconnect()
	w3:Disconnect()
	c4:Disconnect()
	c5:Disconnect()
	c6:Disconnect()
end)

test("Stage 1: binary wire initial hydration + both binary managed detach sites (delta & re-snapshot)", function()
	local h = setupHarness()
	local writeCoins, readCoins, writeCoinsDelta, applyCoinsDelta = makeCoinsBinaryCodec()

	local profileState = RoGrid.savedState({ coins = 0 })
	local globalState = RoGrid.state({ coins = 1 })

	local schema: any = {
		revision = "sub-bin-1",
		stateWire = "buffer",
		globalStateCount = 1,
		server = {},
		client = {},
		state = {
			Bin = {
				pool = {
					id = 1,
					key = "Bin::pool",
					kind = "state",
					validateValue = Validators.record({ coins = Validators.number }),
					writeValue = writeCoins,
					readValue = readCoins,
					writeDelta = writeCoinsDelta,
					applyDelta = applyCoinsDelta,
				},
			},
		},
		savedState = {
			Bin = {
				profile = {
					id = 2,
					key = "Bin::profile",
					kind = "savedState",
					managed = true,
					validateValue = Validators.plainRecord({ coins = Validators.number }),
					writeValue = writeCoins,
					readValue = readCoins,
					writeDelta = writeCoinsDelta,
					applyDelta = applyCoinsDelta,
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("Bin", {
		pool = globalState,
		profile = profileState,
	}, schema)
	RoGrid._internal.markServerReady()

	local poolProxy = RoGrid._internal.createGlobalStateProxy("Bin", "pool")
	local profileProxy = RoGrid._internal.createManagedStateProxy("Bin", "profile")

	local poolEvents: { { val: any, ready: boolean } } = {}
	local profileEvents: { { val: any, ready: boolean } } = {}
	local watchEvents: { any } = {}

	local c1 = poolProxy.subscribe(function(v, r)
		table.insert(poolEvents, { val = v, ready = r })
	end)
	local c2 = profileProxy.subscribe(function(v, r)
		table.insert(profileEvents, { val = v, ready = r })
	end)
	local w2 = profileProxy.watch(function(v)
		table.insert(watchEvents, v)
	end)

	RoGrid._internal.initClient(schema)
	task.wait(0.01)

	assertEqual(#poolEvents, 1)
	assertEqual(poolEvents[1].val.coins, 1)
	assertTrue(poolEvents[1].ready)
	assertEqual(#profileEvents, 0)

	-- Attach & detach via binary MANAGED_DELTA_DETACH
	local alive = true
	assertTrue(profileState.attach(h.localPlayer, { coins = 42 }, {
		commit = function() end,
		alive = function()
			return alive
		end,
		release = function()
			alive = false
		end,
	}))
	RoGrid._internal.flushStates()
	task.wait(0.01)

	assertEqual(#profileEvents, 1)
	assertEqual(profileEvents[1].val.coins, 42)
	assertTrue(profileEvents[1].ready)
	assertEqual(#watchEvents, 1)

	profileState.detach(h.localPlayer)
	RoGrid._internal.flushStates()
	task.wait(0.01)

	assertFalse(profileProxy.isReady())
	assertEqual(#profileEvents, 2)
	assertEqual(profileEvents[2].val, nil)
	assertFalse(profileEvents[2].ready)
	assertEqual(#watchEvents, 1, ".watch() must never fire on binary delta detach")

	-- Binary re-snapshot attach (present = 1) then binary re-snapshot detach (present = 0)
	local stateRemote = h.getStateRemote()
	local attachSnap = buffer.create(1 + 8 + 1 + 8)
	buffer.writeu8(attachSnap, 0, 1) -- STATE_OP_SNAPSHOT
	buffer.writef64(attachSnap, 1, 1)
	buffer.writeu8(attachSnap, 9, 1) -- present = 1
	buffer.writef64(attachSnap, 10, 88)
	stateRemote:FireClient(h.localPlayer, attachSnap)
	task.wait(0.01)

	assertTrue(profileProxy.isReady())
	assertEqual(#profileEvents, 3)
	assertEqual(profileEvents[3].val.coins, 88)
	assertEqual(#watchEvents, 2)

	local detachSnap = buffer.create(1 + 8 + 1)
	buffer.writeu8(detachSnap, 0, 1) -- STATE_OP_SNAPSHOT
	buffer.writef64(detachSnap, 1, 1)
	buffer.writeu8(detachSnap, 9, 0) -- present = 0
	stateRemote:FireClient(h.localPlayer, detachSnap)
	task.wait(0.01)

	assertFalse(profileProxy.isReady())
	assertEqual(#profileEvents, 4)
	assertEqual(profileEvents[4].val, nil)
	assertFalse(profileEvents[4].ready)
	assertEqual(#watchEvents, 2, ".watch() must never fire on binary re-snapshot detach")

	c1:Disconnect()
	c2:Disconnect()
	w2:Disconnect()
end)

test("Stage 1: disconnect guard suppresses same-frame queued subscriber calls", function()
	-- Custom deferred task.spawn queue to simulate same-frame queued callbacks before execution
	local queue: { () -> () } = {}
	local deferredTask = {
		spawn = function(fnOrThread: any, ...: any)
			if type(fnOrThread) == "thread" then
				return task.spawn(fnOrThread, ...)
			end
			local args = table.pack(...)
			table.insert(queue, function()
				fnOrThread(table.unpack(args, 1, args.n))
			end)
			return coroutine.create(function() end)
		end,
		defer = task.defer,
		delay = task.delay,
		cancel = task.cancel,
		wait = task.wait,
	}
	local function drainQueue()
		while #queue > 0 do
			local batch = table.clone(queue)
			table.clear(queue)
			for _, fn in ipairs(batch) do
				fn()
			end
		end
	end

	setupHarness(deferredTask)

	local st = RoGrid.state({ n = 1 })
	local mapSt = RoGrid.publicMap("string", { v = 1 })
	local schema: any = {
		revision = "sub-guard-1",
		server = {},
		client = {},
		state = {
			G = {
				st = {
					kind = "state",
					validateValue = Validators.record({ n = Validators.number }),
				},
			},
		},
		publicMap = {
			G = {
				m = {
					kind = "publicMap",
					keyKind = "string",
					validateValue = Validators.record({ v = Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("G", { st = st, m = mapSt }, schema)
	mapSt.set("k", { v = 1 })
	RoGrid._internal.markServerReady()

	local proxy = RoGrid._internal.createGlobalStateProxy("G", "st")
	local mapProxy = RoGrid._internal.createPublicMapProxy("G", "m", "string")

	-- Hydrate using real task.spawn inside signal then drain queue
	RoGrid._internal.initClient(schema)
	drainQueue()

	local staleStateCalls = 0
	local staleMapAllCalls = 0
	local staleMapKeyCalls = 0

	local connSt = proxy.subscribe(function()
		staleStateCalls += 1
	end)
	local connMapAll = mapProxy.subscribe(function()
		staleMapAllCalls += 1
	end)
	local connMapKey = mapProxy.subscribeKey("k", function()
		staleMapKeyCalls += 1
	end)

	-- Trigger updates -> callbacks are queued in `queue`
	st.set({ n = 2 })
	mapSt.set("k", { v = 2 })
	RoGrid._internal.flushStates()
	task.wait(0.01)

	-- Disconnect ALL before the queued callbacks run!
	connSt:Disconnect()
	connMapAll:Disconnect()
	connMapKey:Disconnect()

	-- Now drain the queued callbacks -> NONE should run!
	drainQueue()

	assertEqual(staleStateCalls, 0, "disconnected state subscriber must not run")
	assertEqual(staleMapAllCalls, 0, "disconnected map.subscribe must not run")
	assertEqual(staleMapKeyCalls, 0, "disconnected map.subscribeKey must not run")
end)

--------------------------------------------------------------------------------
-- Stage 3 Client Submodule Tests: react, fusion, vide
--------------------------------------------------------------------------------

test("@rogrid/react: single useState batching, render-to-effect gap, useMap/useMapEntry, create(), validation", function()
	-- Build a minimal deterministic React hooks harness
	local function makeMockReact()
		local useStateCallCount = 0
		local currentState: any = nil
		local hasState = false
		local setStateCalls = 0
		local pendingEffect: (() -> (() -> ())?)? = nil
		local activeCleanup: (() -> ())? = nil
		local lastDeps: { any }? = nil

		local React: any = {}
		function React.useState(initial: any)
			useStateCallCount += 1
			if not hasState then
				hasState = true
				currentState = if type(initial) == "function" then initial() else initial
			end
			local function setState(updater: any)
				local nextVal = if type(updater) == "function" then updater(currentState) else updater
				if nextVal ~= currentState then
					currentState = nextVal
					setStateCalls += 1
				end
			end
			return currentState, setState
		end

		function React.useEffect(effectFn: () -> (() -> ())?, deps: { any }?)
			local changed = lastDeps == nil or deps == nil or #deps ~= #(lastDeps :: { any })
			if not changed and deps ~= nil and lastDeps ~= nil then
				for i = 1, #deps do
					if deps[i] ~= (lastDeps :: { any })[i] then
						changed = true
						break
					end
				end
			end
			if changed then
				lastDeps = deps
				pendingEffect = effectFn
			end
		end

		local function flushEffect()
			if pendingEffect ~= nil then
				if activeCleanup ~= nil then
					activeCleanup()
					activeCleanup = nil
				end
				local fn = pendingEffect
				pendingEffect = nil
				activeCleanup = fn()
			end
		end

		local function unmount()
			if activeCleanup ~= nil then
				activeCleanup()
				activeCleanup = nil
			end
		end

		return React, {
			flushEffect = flushEffect,
			unmount = unmount,
			getUseStateCount = function()
				return useStateCallCount
			end,
			resetUseStateCount = function()
				useStateCallCount = 0
			end,
			getSetStateCalls = function()
				return setStateCalls
			end,
		}
	end

	-- Invalid React throws
	assertThrows(function()
		ReactMod.create({} :: any)
	end, "expected a React module")

	-- 1. Single useState + render-to-effect gap closure on managed state
	local val: any = nil
	local ready = false
	local listener: ((any, boolean) -> ())? = nil
	local disconnected = false
	local managedProxy: any = {
		isReady = function()
			return ready
		end,
		peek = function()
			return val
		end,
		get = function()
			return val
		end,
		watch = function()
			return { Disconnect = function() end }
		end,
		subscribe = function(fn: (any, boolean) -> ())
			listener = fn
			return {
				Disconnect = function()
					disconnected = true
					listener = nil
				end,
			}
		end,
	}

	local React, ctrl = makeMockReact()
	local hooks = ReactMod.create(React)

	-- Render 1 before attach
	local v1, r1 = hooks.useManagedState(managedProxy)
	assertEqual(ctrl.getUseStateCount(), 1, "must use a SINGLE React.useState call")
	assertEqual(v1, nil)
	assertFalse(r1)

	-- State attaches BETWEEN render and useEffect!
	val = { coins = 100 }
	ready = true

	-- Flush useEffect -> must catch the render-to-effect gap in ONE state update!
	ctrl.flushEffect()
	assertEqual(ctrl.getSetStateCalls(), 1, "render-to-effect gap closes in 1 atomic setState")

	-- Render 2 sees attached state
	ctrl.resetUseStateCount()
	local v2, r2 = hooks.useManagedState(managedProxy)
	assertEqual(ctrl.getUseStateCount(), 1)
	assertEqual((v2 :: any).coins, 100)
	assertTrue(r2)

	-- Detach via subscriber fires ONE atomic update -> (nil, false)
	val = nil
	ready = false
	assertTrue(listener ~= nil)
	local fireManaged = listener :: (any, boolean) -> ()
	fireManaged(nil, false)
	assertEqual(ctrl.getSetStateCalls(), 2, "detach must be 1 atomic setState (no tearing)")

	local v3, r3 = hooks.useManagedState(managedProxy)
	assertEqual(v3, nil)
	assertFalse(r3)

	ctrl.unmount()
	assertTrue(disconnected)

	-- 2. useMap returns exact peekAll() table reference (no cloning) + useMapEntry
	local frozenAll = table.freeze({ red = table.freeze({ pts = 3 }) })
	local mapListener: ((any, boolean) -> ())? = nil
	local keyListener: ((any, boolean) -> ())? = nil
	local mapProxy: any = {
		isReady = function()
			return true
		end,
		peekAll = function()
			return frozenAll
		end,
		peek = function(k: string)
			return frozenAll[k]
		end,
		subscribe = function(fn: (any, boolean) -> ())
			mapListener = fn
			return { Disconnect = function() end }
		end,
		subscribeKey = function(_k: string, fn: (any, boolean) -> ())
			keyListener = fn
			return { Disconnect = function() end }
		end,
	}

	local ReactMap, ctrlMap = makeMockReact()
	local gotAll = ReactMod.useMap(ReactMap, mapProxy)
	assertEqual(gotAll, frozenAll, "useMap must return exact map.peekAll() ref without cloning")
	ctrlMap.flushEffect()
	local nextAll = table.freeze({ red = table.freeze({ pts = 4 }) })
	frozenAll = nextAll
	local fireMap = mapListener :: (any, boolean) -> ()
	fireMap(nextAll, true)
	assertEqual(ReactMod.useMap(ReactMap, mapProxy), nextAll)

	local ReactEntry, ctrlEntry = makeMockReact()
	local gotEntry = ReactMod.useMapEntry(ReactEntry, mapProxy, "red")
	assertEqual((gotEntry :: any).pts, 4)
	ctrlEntry.flushEffect()
	local nextRow = table.freeze({ pts = 10 })
	local fireKey = keyListener :: (any, boolean) -> ()
	fireKey(nextRow, true)
	assertEqual((ReactMod.useMapEntry(ReactEntry, mapProxy, "red") :: any).pts, 10)
end)

test("@rogrid/fusion: pushes cleanup to scope BEFORE initial onChange, idempotent cleanup, all 4 binders", function()
	local h = setupHarness()
	local st = RoGrid.state({ hp = 100 })
	local managed = RoGrid.savedState({ level = 1 })
	local scores = RoGrid.publicMap("string", { pts = 0 })

	local schema: any = {
		revision = "sub-fusion-1",
		server = {},
		client = {},
		state = { F = { st = { kind = "state", validateValue = Validators.record({ hp = Validators.number }) } } },
		savedState = {
			F = {
				managed = {
					kind = "savedState",
					managed = true,
					validateValue = Validators.plainRecord({ level = Validators.number }),
				},
			},
		},
		publicMap = {
			F = {
				scores = {
					kind = "publicMap",
					keyKind = "string",
					validateValue = Validators.record({ pts = Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("F", { st = st, managed = managed, scores = scores }, schema)
	scores.set("a", { pts = 5 })
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(schema)
	task.wait(0.01)

	local stProxy = RoGrid._internal.createGlobalStateProxy("F", "st")
	local managedProxy = RoGrid._internal.createManagedStateProxy("F", "managed")
	local mapProxy = RoGrid._internal.createPublicMapProxy("F", "scores", "string")

	-- Verify cleanup is pushed onto scope BEFORE initial onChange runs
	local scope: { () -> () } = {}
	local scopeLenDuringInitial = -1
	local seenHp: { number } = {}
	local cleanup = FusionMod.bindState(scope, stProxy, function(val: any, ready: boolean)
		if scopeLenDuringInitial == -1 then
			scopeLenDuringInitial = #scope
		end
		if ready and val ~= nil then
			table.insert(seenHp, val.hp)
		end
	end)
	assertEqual(scopeLenDuringInitial, 1, "cleanup must be in scope BEFORE initial onChange runs")
	assertEqual(#seenHp, 1)
	assertEqual(seenHp[1], 100)

	-- Verify throwing initial onChange STILL leaves cleanup in scope
	local errScope: { () -> () } = {}
	assertThrows(function()
		FusionMod.bindState(errScope, stProxy, function()
			error("boom in initial onChange")
		end)
	end, "boom in initial onChange")
	assertEqual(#errScope, 1, "cleanup must remain in scope even if initial onChange throws")
	errScope[1]() -- clean up

	-- Updates flow until cleanup
	st.set({ hp = 80 })
	RoGrid._internal.flushStates()
	task.wait(0.01)
	assertEqual(#seenHp, 2)
	assertEqual(seenHp[2], 80)

	-- Idempotent cleanup
	cleanup()
	scope[1]()
	st.set({ hp = 60 })
	RoGrid._internal.flushStates()
	task.wait(0.01)
	assertEqual(#seenHp, 2, "no updates after cleanup")

	-- bindManagedState + bindMap + bindMapEntry
	local scope2: { () -> () } = {}
	local managedLog: { { level: number?, ready: boolean } } = {}
	local mapAllLog: { number } = {}
	local mapEntryLog: { number? } = {}

	FusionMod.bindManagedState(scope2, managedProxy, function(v: any, r: boolean)
		table.insert(managedLog, { level = if v ~= nil then v.level else nil, ready = r })
	end)
	FusionMod.bindMap(scope2, mapProxy, function(all: any, r: boolean)
		if r and all ~= nil and all.a ~= nil then
			table.insert(mapAllLog, all.a.pts)
		end
	end)
	FusionMod.bindMapEntry(scope2, mapProxy, "a", function(v: any)
		table.insert(mapEntryLog, if v ~= nil then v.pts else nil)
	end)
	assertEqual(#scope2, 3)
	assertEqual(#managedLog, 1)
	assertFalse(managedLog[1].ready)
	assertEqual(mapAllLog[1], 5)
	assertEqual(mapEntryLog[1], 5)

	assertTrue(managed.attach(h.localPlayer, { level = 7 }, {
		commit = function() end,
		alive = function()
			return true
		end,
		release = function() end,
	}))
	scores.set("a", { pts = 12 })
	RoGrid._internal.flushStates()
	task.wait(0.01)

	assertEqual(#managedLog, 2)
	assertEqual(managedLog[2].level, 7)
	assertTrue(managedLog[2].ready)
	assertEqual(mapAllLog[2], 12)
	assertEqual(mapEntryLog[2], 12)

	for _, fn in ipairs(scope2) do
		fn()
	end
end)

test("@rogrid/vide: read-only getters, table-ref dedupe, never calls Vide.cleanup, all 4 sources", function()
	local cleanupCalled = false
	local sourceWrites: { [any]: number } = {}
	local Vide = {
		cleanup = function()
			cleanupCalled = true
		end,
		source = function(initial: any)
			local current = initial
			local src: any
			src = function(...: any)
				if select("#", ...) > 0 then
					current = select(1, ...)
					sourceWrites[src] = (sourceWrites[src] or 0) + 1
					return current
				end
				return current
			end
			sourceWrites[src] = 0
			return src
		end,
	}

	local sameTable = table.freeze({ coins = 10 })
	local subFn: ((any, boolean) -> ())? = nil
	local disconnected = false
	local fakeProxy: any = {
		isReady = function()
			return true
		end,
		peek = function()
			return sameTable
		end,
		subscribe = function(fn: (any, boolean) -> ())
			subFn = fn
			return {
				Disconnect = function()
					disconnected = true
				end,
			}
		end,
	}

	-- Track source writes via wrapper
	local writeCount = 0
	local CountingVide = {
		cleanup = Vide.cleanup,
		source = function(initial: any)
			local current = initial
			return function(...: any)
				if select("#", ...) > 0 then
					writeCount += 1
					current = select(1, ...)
					return current
				end
				return current
			end
		end,
	}

	local getVal, disconnect, getReady = VideMod.toSource(CountingVide, fakeProxy)
	assertFalse(cleanupCalled, "Vide.cleanup must NEVER be auto-called")
	assertEqual(getVal(), sameTable)
	assertTrue(getReady())
	assertEqual(writeCount, 0)

	-- Getter must be read-only (passing an arg must NOT mutate internal source)
	local attemptedWrite = (getVal :: any)({ coins = 999 })
	assertEqual(attemptedWrite, sameTable, "getter must be read-only")
	assertEqual(getVal(), sameTable)
	assertEqual(writeCount, 0)

	-- Firing subscriber with the SAME table ref and same ready flag MUST be deduped!
	local fireSub = subFn :: (any, boolean) -> ()
	fireSub(sameTable, true)
	assertEqual(writeCount, 0, "same table ref must be deduped to avoid Vide redraw storm")

	-- Firing with a NEW table ref updates valSrc once (readySrc unchanged)
	local nextTable = table.freeze({ coins = 20 })
	fireSub(nextTable, true)
	assertEqual(writeCount, 1)
	assertEqual(getVal(), nextTable)

	-- Firing with detach (nil, false) updates both valSrc and readySrc
	fireSub(nil, false)
	assertEqual(writeCount, 3)
	assertEqual(getVal(), nil)
	assertFalse(getReady())

	disconnect()
	disconnect() -- idempotent
	assertTrue(disconnected)
	assertFalse(cleanupCalled)

	-- Verify toManagedSource, toMapSource, toMapEntrySource
	local allSnap = table.freeze({ k = table.freeze({ pts = 1 }) })
	local mapSub: ((any, boolean) -> ())? = nil
	local keySub: ((any, boolean) -> ())? = nil
	local fakeMap: any = {
		isReady = function()
			return true
		end,
		peekAll = function()
			return allSnap
		end,
		peek = function(k: string)
			return allSnap[k]
		end,
		subscribe = function(fn: (any, boolean) -> ())
			mapSub = fn
			return { Disconnect = function() end }
		end,
		subscribeKey = function(_k: string, fn: (any, boolean) -> ())
			keySub = fn
			return { Disconnect = function() end }
		end,
	}

	local getManaged, discM, getMReady = VideMod.toManagedSource(Vide, fakeProxy)
	assertEqual(getManaged(), sameTable)
	assertTrue(getMReady())
	discM()

	local getMap, discMap, getMapReady = VideMod.toMapSource(Vide, fakeMap)
	assertEqual(getMap(), allSnap)
	assertTrue(getMapReady())
	local nextAllSnap = table.freeze({ k = table.freeze({ pts = 2 }) })
	local fireMapSub = mapSub :: (any, boolean) -> ()
	fireMapSub(nextAllSnap, true)
	assertEqual(getMap(), nextAllSnap)
	discMap()

	local getEntry, discEntry = VideMod.toMapEntrySource(Vide, fakeMap, "k")
	assertEqual((getEntry() :: any).pts, 1)
	local fireKeySub = keySub :: (any, boolean) -> ()
	fireKeySub(table.freeze({ pts = 9 }), true)
	assertEqual((getEntry() :: any).pts, 9)
	discEntry()
end)

--------------------------------------------------------------------------------
-- Stage 3 Server Submodule Tests: profilestore, lapis, lyra
--------------------------------------------------------------------------------

test("@rogrid/profilestore: migrations in beforeAttach, OnLastSave->finalize, unexpected OnSessionEnd kick, guards", function()
	local h = setupHarness()

	local profileState = RoGrid.savedState({ coins = 0, version = 2 })
	local mirrorState = RoGrid.mirrorState({ coins = 0 })

	local schema: any = {
		revision = "sub-ps-1",
		server = {},
		client = {},
		savedState = {
			Data = {
				profile = {
					kind = "savedState",
					managed = true,
					validateValue = Validators.plainRecord({
						coins = Validators.number,
						version = Validators.number,
					}),
					reconcileShape = { coins = true, version = true },
				},
			},
		},
		mirrorState = {
			Data = {
				mirror = {
					kind = "mirrorState",
					managed = true,
					validateValue = Validators.plainRecord({ coins = Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("Data", {
		profile = profileState,
		mirror = mirrorState,
	}, schema)
	RoGrid._internal.markServerReady()

	-- Wrong state kind throws
	assertThrows(function()
		ProfileStoreMod.bind(mirrorState :: any, { StartSessionAsync = function() end })
	end, "expected a RoGrid.savedState")

	-- Build realistic mock ProfileStore
	local createdProfiles: { [string]: any } = {}
	local mockStore: any = {
		StartSessionAsync = function(_self: any, key: string)
			local active = true
			local reconciled = false
			local order: { string } = {}
			local prof: any = {
				Data = { coins = 50, legacyGold = 25 },
				OnLastSave = createSignal(),
				OnSessionEnd = createSignal(),
				_order = order,
				_endCount = 0,
				_userIds = {},
			}
			function prof:AddUserId(uid: number)
				table.insert(self._userIds, uid)
			end
			function prof:Reconcile()
				reconciled = true
				table.insert(order, "Reconcile")
				if self.Data.version == nil then
					self.Data.version = 2
				end
				if self.Data.coins == nil then
					self.Data.coins = 0
				end
			end
			function prof:IsActive(): boolean
				return active
			end
			function prof:EndSession()
				if not active then
					return
				end
				self._endCount += 1
				self.OnLastSave:Fire("Manual")
				active = false
				self.OnSessionEnd:Fire()
			end
			function prof:_simulateUnexpectedEnd()
				active = false
				self.OnSessionEnd:Fire()
			end
			function prof:_wasReconciled(): boolean
				return reconciled
			end
			createdProfiles[key] = prof
			return prof
		end,
	}

	local attachedPlayers: { any } = {}
	local failBeforeAttachForUserId: number? = nil

	local binding = ProfileStoreMod.bind(profileState, mockStore, {
		key = function(player: Player)
			return "Custom_" .. tostring(player.UserId)
		end,
		beforeAttach = function(player: Player, prof: any)
			table.insert(prof._order, "beforeAttach")
			if player.UserId == failBeforeAttachForUserId then
				error("migration failed")
			end
			-- Migrate legacyGold -> coins BEFORE Reconcile()
			if prof.Data.legacyGold ~= nil then
				prof.Data.coins += prof.Data.legacyGold
				prof.Data.legacyGold = nil
			end
		end,
		onAttached = function(player: Player, prof: any)
			table.insert(prof._order, "onAttached")
			table.insert(attachedPlayers, player)
		end,
	})

	-- Double-bind guards on BOTH state and store
	assertThrows(function()
		ProfileStoreMod.bind(profileState, { StartSessionAsync = function() end })
	end, "already bound")
	assertThrows(function()
		local otherSaved = RoGrid.savedState({ coins = 0 })
		ProfileStoreMod.bind(otherSaved, mockStore)
	end, "already bound")

	-- Local player was already in game -> loaded & migrated!
	task.wait(0.01)
	local p1 = h.localPlayer
	local prof1 = createdProfiles["Custom_101"]
	assertTrue(prof1 ~= nil, "custom key must be used")
	assertFalse(prof1:_wasReconciled(), "adapter must not call profile:Reconcile() (RoGrid reconciles required fields safely)")
	assertEqual(prof1._order[1], "beforeAttach", "beforeAttach must run BEFORE attach/onAttached")
	assertEqual(prof1._order[2], "onAttached")
	assertEqual(profileState.get(p1).coins, 75, "migration in beforeAttach must apply")
	assertEqual(profileState.get(p1).version, 2, "RoGrid attach must fill missing required defaults")
	assertEqual(binding.getSession(p1), prof1)
	assertEqual(#attachedPlayers, 1)

	-- Register beforeDetach hook -> OnLastSave runs finalize() while still writable!
	local finalizedRan = false
	profileState.beforeDetach(p1, function()
		finalizedRan = true
		profileState.update(p1, function(draft)
			draft.coins += 10
		end)
	end)
	prof1.OnLastSave:Fire("Manual")
	assertTrue(finalizedRan, "OnLastSave must run state.finalize()")
	assertEqual(prof1.Data.coins, 85, "final write in beforeDetach must commit into profile.Data")

	-- Unexpected OnSessionEnd while player is still connected -> detaches and kicks!
	prof1:_simulateUnexpectedEnd()
	task.wait(0.01)
	assertEqual(profileState.status(p1), "detached")
	assertEqual(binding.getSession(p1), nil)
	assertEqual(#p1.kicks, 1, "unexpected session end must kick still-connected player by default")

	-- beforeAttach error -> ends session & kicks player
	local p2 = h.createPlayer("FailMig", 202)
	failBeforeAttachForUserId = 202
	h.addPlayer(p2)
	task.wait(0.01)
	local prof2 = createdProfiles["Custom_202"]
	assertTrue(prof2 ~= nil)
	assertFalse(prof2:IsActive(), "failed beforeAttach must call EndSession()")
	assertEqual(#p2.kicks, 1, "failed beforeAttach must kick still-connected player")
	assertEqual(binding.getSession(p2), nil)

	-- Normal player leave -> detaches, ends session, does NOT kick!
	failBeforeAttachForUserId = nil
	local p3 = h.createPlayer("NormalLeaver", 303)
	h.addPlayer(p3)
	task.wait(0.01)
	local prof3 = createdProfiles["Custom_303"]
	assertEqual(profileState.status(p3), "attached")
	assertEqual(binding.getSession(p3), prof3)

	h.removePlayer(p3)
	task.wait(0.02)
	assertFalse(prof3:IsActive(), "player leave must release session via EndSession()")
	assertEqual(#p3.kicks, 0, "normal player leave must NOT kick")
end)

test("@rogrid/lapis: beforeAttach migration, beforeClose race (finalize + detach without double-close), guards", function()
	local h = setupHarness()

	local profileState = RoGrid.savedState({ coins = 0, rank = "bronze" })
	local schema: any = {
		revision = "sub-lapis-1",
		server = {},
		client = {},
		savedState = {
			Data = {
				profile = {
					kind = "savedState",
					managed = true,
					validateValue = Validators.plainRecord({
						coins = Validators.number,
						rank = Validators.string,
					}),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("Data", { profile = profileState }, schema)
	RoGrid._internal.markServerReady()

	local function resolvedPromise(val: any)
		return {
			await = function()
				return true, val
			end,
			catch = function(self)
				return self
			end,
		}
	end

	local docsByKey: { [string]: any } = {}
	local mockCollection: any = {
		load = function(_self: any, key: string)
			local data: any = { coins = 20, oldRank = "silver" }
			local beforeCloseFns: { () -> () } = {}
			local closeCalls = 0
			local doc: any = {}
			function doc:read()
				return data
			end
			function doc:write(nextData: any)
				data = nextData
			end
			function doc:beforeClose(fn: () -> ())
				table.insert(beforeCloseFns, fn)
			end
			function doc:close()
				closeCalls += 1
				for _, fn in ipairs(beforeCloseFns) do
					fn()
				end
				return resolvedPromise(nil)
			end
			function doc:_getCloseCalls(): number
				return closeCalls
			end
			docsByKey[key] = doc
			return resolvedPromise(doc)
		end,
	}

	local onAttachedCount = 0
	local binding = LapisMod.bind(profileState, mockCollection, {
		beforeAttach = function(_player: Player, doc: any)
			local raw = doc:read()
			if raw.oldRank ~= nil then
				doc:write({ coins = raw.coins, rank = raw.oldRank })
			end
		end,
		onAttached = function()
			onAttachedCount += 1
		end,
	})

	-- Double-bind guards
	assertThrows(function()
		LapisMod.bind(profileState, { load = function() end })
	end, "already bound")
	assertThrows(function()
		local other = RoGrid.savedState({ coins = 0 })
		LapisMod.bind(other, mockCollection)
	end, "already bound")

	task.wait(0.01)
	local p1 = h.localPlayer
	local doc1 = docsByKey["Player_101"]
	assertTrue(doc1 ~= nil)
	assertEqual(onAttachedCount, 1)
	assertEqual(profileState.get(p1).rank, "silver", "beforeAttach doc:write must feed into attach()")
	assertEqual(binding.getSession(p1), doc1)

	-- External doc:close() (Lapis beforeClose race!):
	-- Must run beforeDetach hooks via finalize() while still writable, mark detached, and NEVER double-close!
	local beforeDetachRan = false
	profileState.beforeDetach(p1, function()
		beforeDetachRan = true
		profileState.update(p1, function(draft)
			draft.coins += 5
		end)
	end)

	doc1:close():await()
	task.wait(0.01)

	assertTrue(beforeDetachRan, "doc:beforeClose must run beforeDetach finalize hooks")
	assertEqual(doc1:read().coins, 25, "final write in beforeDetach must commit before close")
	assertEqual(profileState.status(p1), "detached", "doc:beforeClose must detach savedState")
	assertEqual(binding.getSession(p1), nil)
	assertEqual(doc1:_getCloseCalls(), 1, "doc:close() must NOT be called twice on beforeClose race")

	-- Normal leave path closes doc once
	local p2 = h.createPlayer("LapisLeaver", 202)
	h.addPlayer(p2)
	task.wait(0.01)
	local doc2 = docsByKey["Player_202"]
	assertEqual(profileState.status(p2), "attached")
	h.removePlayer(p2)
	task.wait(0.02)
	assertEqual(doc2:_getCloseCalls(), 1, "normal leave must close doc exactly once")
end)

test("@rogrid/lyra: preserves changedCallbacks, defaults schema to state.validate, BindToClose & closing guard, guards", function()
	local h = setupHarness()

	local mirrorState = RoGrid.mirrorState({ coins = 0 })
	local savedState = RoGrid.savedState({ coins = 0 })

	local schema: any = {
		revision = "sub-lyra-1",
		server = {},
		client = {},
		mirrorState = {
			Data = {
				profile = {
					kind = "mirrorState",
					managed = true,
					validateValue = Validators.plainRecord({ coins = Validators.number }),
				},
			},
		},
		savedState = {
			Data = {
				saved = {
					kind = "savedState",
					managed = true,
					validateValue = Validators.plainRecord({ coins = Validators.number }),
				},
			},
		},
	}

	RoGrid._internal.initServer(schema)
	RoGrid._internal.registerServerModule("Data", {
		profile = mirrorState,
		saved = savedState,
	}, schema)
	RoGrid._internal.markServerReady()

	-- Wrong state kind throws
	assertThrows(function()
		LyraMod.createPlayerStore({ createPlayerStore = function() end }, savedState :: any, { name = "x" })
	end, "expected a RoGrid.mirrorState")

	local capturedConfig: any = nil
	local unloadCalls: { any } = {}
	local closeCalls = 0
	local userCallbackCalls: { { uid: string, coins: number } } = {}

	local mockLyra = {
		createPlayerStore = function(cfg: any)
			capturedConfig = cfg
			local dataByUserId: { [number]: any } = {}
			local store: any = {}
			function store:loadAsync(player: Player)
				local initial = { coins = 10 }
				dataByUserId[player.UserId] = initial
				for _, cb in ipairs(cfg.changedCallbacks) do
					cb(tostring(player.UserId), initial)
				end
			end
			function store:updateAsync(player: Player, mutator: (draft: any) -> boolean): boolean
				local draft = table.clone(dataByUserId[player.UserId])
				local res = mutator(draft)
				assert(type(res) == "boolean", "Lyra transformFunction must return a boolean")
				if not res then
					return false
				end
				local okSchema, schemaErr = cfg.schema(draft)
				assert(okSchema, "Lyra schema rejected draft: " .. tostring(schemaErr))
				dataByUserId[player.UserId] = draft
				for _, cb in ipairs(cfg.changedCallbacks) do
					cb(tostring(player.UserId), draft)
				end
				return true
			end
			function store:unloadAsync(player: Player)
				table.insert(unloadCalls, player)
				dataByUserId[player.UserId] = nil
			end
			function store:closeAsync()
				closeCalls += 1
			end
			return store
		end,
	}

	local userCallbacks = {
		function(uid: string, data: any)
			table.insert(userCallbackCalls, { uid = uid, coins = data.coins })
		end,
	}
	local userConfig = {
		name = "PlayerData_v1",
		template = { coins = 0 },
		changedCallbacks = userCallbacks,
	}

	local handle = LyraMod.createPlayerStore(mockLyra, mirrorState, userConfig)

	-- Caller's config and changedCallbacks array must NOT be mutated
	assertEqual(userConfig.schema, nil, "must shallow-clone config without mutating userConfig")
	assertEqual(#userCallbacks, 1, "must not mutate user's changedCallbacks array")

	-- Defaulted schema to state.validate
	assertEqual(capturedConfig.schema, mirrorState.validate, "config.schema must default to state.validate")
	local okValid = capturedConfig.schema({ coins = 5 })
	local okInvalid = capturedConfig.schema({ coins = "bad" })
	assertTrue(okValid)
	assertFalse(okInvalid)

	-- Double-bind guard on state
	assertThrows(function()
		LyraMod.createPlayerStore(mockLyra, mirrorState, { name = "dup" })
	end, "already bound")

	-- Double-bind guard on returned store object
	assertThrows(function()
		local mirror2 = RoGrid.mirrorState({ coins = 0 })
		local sameStoreLyra = {
			createPlayerStore = function()
				return handle.store
			end,
		}
		LyraMod.createPlayerStore(sameStoreLyra, mirror2, { name = "dup2" })
	end, "already bound")

	task.wait(0.01)
	local p1 = h.localPlayer
	assertEqual(mirrorState.status(p1), "attached")
	assertEqual(mirrorState.get(p1).coins, 10)
	assertEqual(#userCallbackCalls, 1, "existing user changedCallbacks must still run")
	assertEqual(userCallbackCalls[1].coins, 10)

	-- handle.update mutates and mirrors to mirrorState
	local updated = handle.update(p1, function(draft)
		draft.coins += 25
		return true
	end)
	assertTrue(updated)
	assertEqual(mirrorState.get(p1).coins, 35)
	assertEqual(#userCallbackCalls, 2)
	assertEqual(userCallbackCalls[2].coins, 35)

	-- Normal player leave calls unloadAsync
	local p2 = h.createPlayer("LyraLeaver", 202)
	h.addPlayer(p2)
	task.wait(0.01)
	assertEqual(mirrorState.get(p2).coins, 10)
	h.removePlayer(p2)
	task.wait(0.01)
	assertEqual(#unloadCalls, 1)
	assertEqual(unloadCalls[1], p2)

	-- BindToClose sets closing = true and calls store:closeAsync(); subsequent leave skips unloadAsync!
	h.runBindToClose()
	assertEqual(closeCalls, 1, "BindToClose must call store:closeAsync()")
	h.removePlayer(p1)
	task.wait(0.01)
	assertEqual(#unloadCalls, 1, "unloadAsync must be skipped once BindToClose sets closing = true")
end)

--------------------------------------------------------------------------------
-- 10. XHigh Review Regressions (Hydration Order, React Key Switch, Vide Ordering, Adapters)
--------------------------------------------------------------------------------

test("Regressions (H1/H2/M8): hydration wake order preserves pre-hydration map subs, prevents double-fires, and hydrates nil state", function()
	local h = setupHarness()

	local schema: any = {
		revision = "rev-regress-hydrate",
		server = {},
		client = {},
		state = {
			Game = {
				banner = { kind = "state", validateValue = Validators.optional(Validators.string) },
			},
		},
		publicMap = {
			Board = {
				scores = { kind = "publicMap", keyKind = "string", validateValue = Validators.record({ pts = Validators.number }) },
			},
		},
		savedState = {
			Data = {
				profile = { kind = "savedState", managed = true, validateValue = Validators.plainRecord({ coins = Validators.number }) },
			},
		},
	}

	RoGrid._internal.initServer(schema)
	local bannerState = RoGrid.state(nil :: string?)
	local scoresMap = RoGrid.publicMap("string", { pts = 0 })
	local profileState = RoGrid.savedState({ coins = 0 })
	RoGrid._internal.registerServerModule("Game", { banner = bannerState }, schema)
	RoGrid._internal.registerServerModule("Board", { scores = scoresMap }, schema)
	RoGrid._internal.registerServerModule("Data", { profile = profileState }, schema)
	RoGrid._internal.markServerReady()

	scoresMap.set("alpha", { pts = 42 })
	local rawData = { coins = 100 }
	assertTrue(profileState.attach(h.localPlayer, rawData, {
		commit = function(v)
			rawData = v
		end,
		read = function()
			return rawData
		end,
		alive = function()
			return true
		end,
		release = function() end,
	}))

	-- Pre-hydration subscribers (before initClient snapshot lands)
	local bannerProxy = RoGrid._internal.createGlobalStateProxy("Game", "banner")
	local scoresProxy = RoGrid._internal.createPublicMapProxy("Board", "scores", "string")
	local profileProxy = RoGrid._internal.createManagedStateProxy("Data", "profile")

	local preBannerEvents = 0
	local preBannerReady = false
	bannerProxy.subscribe(function(val, ready)
		preBannerEvents += 1
		preBannerReady = ready
		assertEqual(val, nil)
	end)

	local preMapAllEvents = 0
	local preMapKeyEvents = 0
	scoresProxy.subscribe(function(all, ready)
		preMapAllEvents += 1
		assertTrue(ready)
		assertEqual(all and all.alpha and all.alpha.pts, 42)
	end)
	scoresProxy.subscribeKey("alpha", function(row, ready)
		preMapKeyEvents += 1
		assertTrue(ready)
		assertEqual(row and row.pts, 42)
	end)

	-- Parked pre-hydration reader on map (must NOT suppress pre-hydration map subscribers!)
	local parkedAlphaPts: number? = nil
	task.spawn(function()
		local r = scoresProxy.get("alpha")
		parkedAlphaPts = if r then r.pts else nil
	end)

	-- Realistic client boot: initClient yields until snapshot, then IMMEDIATELY registers watch/subscribe/Fusion
	local postWatchCount = 0
	local postPlainSubCount = 0
	local postManagedSubCount = 0
	local fusionCalls = 0
	task.spawn(function()
		RoGrid._internal.initClient(schema)
		-- Immediately post-hydration (same turn as wake):
		profileProxy.watch(function(_val)
			postWatchCount += 1
		end)
		bannerProxy.subscribe(function()
			postPlainSubCount += 1
		end)
		profileProxy.subscribe(function()
			postManagedSubCount += 1
		end)
		FusionMod.bindState({}, bannerProxy, function()
			fusionCalls += 1
		end)
	end)

	task.wait(0.02)
	assertEqual(parkedAlphaPts, 42, "parked pre-hydration map.get must resolve")
	assertEqual(preBannerEvents, 1, "nil-valued plain state must fire (nil, true) on standard wire")
	assertTrue(preBannerReady)
	assertEqual(preMapAllEvents, 1, "pre-hydration map.subscribe must not be dropped")
	assertEqual(preMapKeyEvents, 1, "pre-hydration map.subscribeKey must not be dropped")
	assertEqual(postWatchCount, 1, "post-hydration managed.watch must fire exactly once (no double-fire)")
	assertEqual(postPlainSubCount, 0, "post-hydration plain subscribe must not get spurious double-fire")
	assertEqual(postManagedSubCount, 0, "post-hydration managed subscribe must not get spurious double-fire")
	assertEqual(fusionCalls, 1, "post-hydration Fusion.bindState must fire initial callback exactly once")
end)

test("Regressions (React key/nil switch, Vide detach ordering/batching, Fusion frozen scope)", function()
	-- 1. React: useMapEntry immediate value on key change (no stale 1-frame flash) + nil key safety
	local stateSlot: any = nil
	local hasSlot = false
	local effectFn: (() -> (() -> ())?)? = nil
	local mockReact = {
		useState = function(init: any)
			if not hasSlot then
				hasSlot = true
				stateSlot = if type(init) == "function" then init() else init
			end
			local function setState(updater: any)
				stateSlot = if type(updater) == "function" then updater(stateSlot) else updater
			end
			return stateSlot, setState
		end,
		useEffect = function(fn: any, _deps: any)
			effectFn = fn
		end,
	}
	local rows: { [string]: { hp: number } } = { a = { hp = 10 }, b = { hp = 99 } }
	local fakeMap: any = {
		isReady = function()
			return true
		end,
		peek = function(k: string)
			return rows[k]
		end,
		peekAll = function()
			return rows
		end,
		subscribe = function()
			return { Disconnect = function() end }
		end,
		subscribeKey = function()
			return { Disconnect = function() end }
		end,
	}

	local r1 = ReactMod.useMapEntry(mockReact, fakeMap, "a")
	assertEqual(r1 and r1.hp, 10)
	assertTrue(effectFn ~= nil)
	-- Switch key a -> b BEFORE useEffect re-runs: render must return b's value immediately!
	local r2 = ReactMod.useMapEntry(mockReact, fakeMap, "b")
	assertEqual(r2 and r2.hp, 99, "useMapEntry must not flash previous key's row on key change")
	-- Nil key must return nil cleanly without throwing
	local rNil = ReactMod.useMapEntry(mockReact, fakeMap, nil)
	assertEqual(rNil, nil, "useMapEntry(nil) must return nil cleanly")

	-- 2. Vide: detach writes ready=false BEFORE value=nil and uses Vide.batch when available
	local writeOrder: { string } = {}
	local batchCalls = 0
	local fakeVide = {
		batch = function(fn: () -> ())
			batchCalls += 1
			fn()
		end,
		source = function(initial: any)
			local current = initial
			local tag = if type(initial) == "boolean" then "ready" else "val"
			return function(...: any): any
				if select("#", ...) > 0 then
					current = select(1, ...)
					table.insert(writeOrder, tag .. "=" .. tostring(current))
				end
				return current
			end
		end,
	}
	local subFn: ((any, boolean) -> ())? = nil
	local fakeManaged: any = {
		isReady = function()
			return true
		end,
		peek = function()
			return { coins = 5 }
		end,
		subscribe = function(fn: any)
			subFn = fn
			return { Disconnect = function() end }
		end,
	}
	local _getV, discV, _getR = VideMod.toManagedSource(fakeVide, fakeManaged)
	assertTrue(subFn ~= nil)
	local fireSub: any = subFn
	fireSub(nil, false)
	assertEqual(batchCalls, 1, "Vide detach must wrap dual update in Vide.batch")
	assertEqual(writeOrder[1], "ready=false", "Vide detach must mark ready=false before clearing value")
	assertEqual(writeOrder[2], "val=nil")
	discV()

	-- 3. Fusion: frozen scope rejects cleanly before subscribing
	local subCount = 0
	local countProxy: any = {
		isReady = function()
			return true
		end,
		peek = function()
			return 1
		end,
		subscribe = function()
			subCount += 1
			return { Disconnect = function() end }
		end,
	}
	assertThrows(function()
		FusionMod.bindState(table.freeze({}), countProxy, function() end)
	end, "frozen")
	assertEqual(subCount, 0, "frozen scope must fail before subscribing")
end)

test("Regressions (ProfileStore force-detach kick & shutdown, Lapis beforeClose chain, Lyra bindToClose=false & nil callback)", function()
	-- 1. ProfileStore: RoGrid integrity force-detach STILL invokes onSessionEnd; shutdown does NOT
	local h = setupHarness()
	local schema: any = {
		revision = "rev-ps-regress",
		server = {},
		client = {},
		state = {},
		savedState = {
			Data = {
				profile = { kind = "savedState", managed = true, validateValue = Validators.plainRecord({ coins = Validators.number }) },
			},
		},
	}
	RoGrid._internal.initServer(schema)
	local savedState = RoGrid.savedState({ coins = 0 })
	RoGrid._internal.registerServerModule("Data", { profile = savedState }, schema)
	RoGrid._internal.markServerReady()

	local profilesByPlayer: { [any]: any } = {}
	local mockStore = {
		StartSessionAsync = function(_self: any, _key: string)
			local onEnd = createSignal()
			local onLastSave = createSignal()
			local active = true
			local p: any = {
				Data = { coins = 10 },
				OnSessionEnd = onEnd,
				OnLastSave = onLastSave,
				AddUserId = function() end,
				Reconcile = function() end,
				IsActive = function()
					return active
				end,
				EndSession = function()
					if active then
						active = false
						onLastSave:Fire("Manual")
						onEnd:Fire()
					end
				end,
			}
			return p
		end,
	}
	local sessionEndCalls: { any } = {}
	local psBinding = ProfileStoreMod.bind(savedState, mockStore, {
		onSessionEnd = function(player)
			table.insert(sessionEndCalls, player)
		end,
	})
	task.wait(0.01)
	profilesByPlayer[h.localPlayer] = psBinding.getSession(h.localPlayer)
	assertTrue(profilesByPlayer[h.localPlayer] ~= nil)

	-- Force-detach while connected (simulates integrity divergence): MUST still run onSessionEnd!
	savedState.detach(h.localPlayer)
	assertEqual(#sessionEndCalls, 1, "RoGrid force-detach while connected must still trigger onSessionEnd")

	-- Join a second player, then run BindToClose: shutdown MUST NOT trigger onSessionEnd!
	local p2 = h.createPlayer("ShutDownUser", 301)
	h.addPlayer(p2)
	task.wait(0.01)
	h.runBindToClose()
	assertEqual(#sessionEndCalls, 1, "BindToClose shutdown must NOT trigger unexpected onSessionEnd")

	-- 2. Lapis: options.beforeClose chains cleanly inside single doc:beforeClose slot
	local h2 = setupHarness()
	RoGrid._internal.initServer(schema)
	local lapisState = RoGrid.savedState({ coins = 0 })
	RoGrid._internal.registerServerModule("Data", { profile = lapisState }, schema)
	RoGrid._internal.markServerReady()

	local userBeforeCloseRan = false
	local lapisCol = {
		load = function()
			return {
				await = function()
					local data: any = { coins = 5 }
					local cb: (() -> ())? = nil
					local doc: any = {
						read = function()
							return data
						end,
						write = function(_s: any, nextD: any)
							data = nextD
						end,
						beforeClose = function(_s: any, fn: () -> ())
							assert(cb == nil, "Lapis allows only one beforeClose callback")
							cb = fn
						end,
						close = function()
							if cb ~= nil then
								cb()
							end
							return {
								await = function()
									return true
								end,
								catch = function() end,
							}
						end,
					}
					return true, doc
				end,
			}
		end,
	}
	LapisMod.bind(lapisState, lapisCol, {
		beforeClose = function()
			userBeforeCloseRan = true
		end,
	})
	task.wait(0.01)
	h2.removePlayer(h2.localPlayer)
	task.wait(0.01)
	assertTrue(userBeforeCloseRan, "Lapis options.beforeClose must run inside single doc:beforeClose slot")

	-- 3. Lyra: bindToClose = false respects RoGrid shutdown AND changedCallbacks(uid, nil) detaches cleanly
	local h3 = setupHarness()
	local lyraSchema: any = {
		revision = "rev-lyra-regress",
		server = {},
		client = {},
		state = {},
		mirrorState = {
			Data = {
				mirror = { kind = "mirrorState", managed = true, validateValue = Validators.plainRecord({ coins = Validators.number }) },
			},
		},
	}
	RoGrid._internal.initServer(lyraSchema)
	local mirrorState = RoGrid.mirrorState({ coins = 0 })
	RoGrid._internal.registerServerModule("Data", { mirror = mirrorState }, lyraSchema)
	RoGrid._internal.markServerReady()

	local capturedCbs: { any } = {}
	local unloadCount = 0
	local mockLyra = {
		createPlayerStore = function(cfg: any)
			capturedCbs = cfg.changedCallbacks
			return {
				loadAsync = function(_s: any, p: Player)
					for _, cb in ipairs(capturedCbs) do
						cb(tostring(p.UserId), { coins = 20 })
					end
				end,
				updateAsync = function(_s: any, _p: Player, mutator: (any) -> boolean)
					local res = mutator({ coins = 20 })
					assert(type(res) == "boolean", "Lyra transformFunction must return a boolean")
					return res
				end,
				unloadAsync = function()
					unloadCount += 1
				end,
				closeAsync = function() end,
			}
		end,
	}
	LyraMod.createPlayerStore(mockLyra, mirrorState, { name = "v1" }, { bindToClose = false })
	task.wait(0.01)
	assertEqual(mirrorState.status(h3.localPlayer), "attached")

	-- changedCallbacks(uid, nil) detaches cleanly without warning spam
	local warnsBefore = #h3.warnings
	for _, cb in ipairs(capturedCbs) do
		cb(tostring(h3.localPlayer.UserId), nil)
	end
	assertEqual(mirrorState.status(h3.localPlayer), "detached", "nil changedCallback must detach mirrorState")
	assertEqual(#h3.warnings, warnsBefore, "nil changedCallback must not log sync validation warnings")

	-- RoGrid BindToClose sets isClosing() -> even with bindToClose = false, leave skips unloadAsync!
	h3.runBindToClose()
	h3.removePlayer(h3.localPlayer)
	task.wait(0.01)
	assertEqual(unloadCount, 0, "bindToClose = false must still skip unloadAsync once RoGrid shutdown begins")
end)

--------------------------------------------------------------------------------
-- 10. Single-call .store() APIs + state.defaults()
--------------------------------------------------------------------------------

test("@rogrid/{profilestore,lapis,lyra}.store() + state.defaults()", function()
	-- 1. savedState.defaults() and mirrorState.defaults() return fresh unfrozen deep clones
	local s0 = RoGrid.savedState({ coins = 10, bag = { "sword" } })
	local d1 = s0.defaults()
	assertFalse(table.isfrozen(d1), "savedState.defaults() must return an unfrozen table")
	d1.coins = 999
	table.insert(d1.bag, "shield")
	local d2 = s0.defaults()
	assertEqual(d2.coins, 10, "mutating defaults() clone must not mutate internal template")
	assertEqual(#d2.bag, 1, "mutating nested defaults() clone must not mutate internal template")

	local m0 = RoGrid.mirrorState({ level = 1 })
	local md1 = m0.defaults()
	md1.level = 50
	assertEqual(m0.defaults().level, 1, "mirrorState.defaults() must return a fresh clone")

	-- 2. ProfileStore.store(): mock = "studio" in Studio uses .Mock, and mock = true outside Studio warns
	local h1 = setupHarness(nil, true)
	local psSchema: any = {
		revision = "rev-ps-store",
		server = {},
		client = {},
		state = {},
		savedState = {
			Data = {
				profile = {
					kind = "savedState",
					managed = true,
					validateValue = Validators.plainRecord({
						coins = Validators.number,
						inventory = Validators.plainArray(Validators.string),
					}),
				},
			},
		},
	}
	RoGrid._internal.initServer(psSchema)

	local capturedTemplate: any = nil
	local usedMockStore = false
	local savedData: any = nil
	local mockProfileStoreObj = {
		StartSessionAsync = function(_self: any, _key: string)
			usedMockStore = true
			local p: any = {
				Data = { coins = 5, inventory = {} },
				OnLastSave = createSignal(),
				OnSessionEnd = createSignal(),
				AddUserId = function() end,
				Reconcile = function() end,
				IsActive = function()
					return true
				end,
				EndSession = function() end,
			}
			savedData = p
			return p
		end,
	}
	local mockProfileStoreLib = {
		New = function(name: string, template: any)
			assertEqual(name, "PlayerData_v1")
			assertFalse(table.isfrozen(template), "ProfileStore.New must receive an unfrozen template clone")
			capturedTemplate = template
			return {
				StartSessionAsync = function()
					error("expected .Mock store in studio")
				end,
				Mock = mockProfileStoreObj,
			}
		end,
	}

	local psHandle = ProfileStoreMod.store("PlayerData_v1", {
		coins = 0,
		inventory = {} :: { string },
	}, {
		lib = mockProfileStoreLib,
		mock = "studio",
	})
	assertEqual(psHandle.store, mockProfileStoreObj, "mock = 'studio' must expose .Mock store in Studio")
	assertEqual(capturedTemplate.coins, 0)
	RoGrid._internal.registerServerModule("Data", { profile = psHandle }, psSchema)
	RoGrid._internal.markServerReady()
	task.wait(0.01)

	assertTrue(usedMockStore, "ProfileStore.store() must bind and start sessions after _bind")
	assertEqual(psHandle.get(h1.localPlayer).coins, 5)
	assertEqual(psHandle.getSession(h1.localPlayer), savedData)
	psHandle.update(h1.localPlayer, function(draft)
		draft.coins += 10
	end)
	assertEqual(savedData.Data.coins, 15)
	assertThrows(function()
		(psHandle :: any):get(h1.localPlayer)
	end, "dot (.)", "colon call on ProfileStoreHandle must keep friendly dot error")
	assertThrows(function()
		(psHandle :: any):getSession(h1.localPlayer)
	end, "dot (.)", "colon call on ProfileStoreHandle.getSession must throw friendly dot error")

	-- Non-Studio safety (L3): mock = true outside Studio throws; mock = "studio" uses live store
	local hProd = setupHarness(nil, false)
	local liveStoreObj = { StartSessionAsync = function() return nil end }
	local mockOnlyObj = { StartSessionAsync = function() return nil end }
	local prodLib = {
		New = function()
			return {
				StartSessionAsync = liveStoreObj.StartSessionAsync,
				Mock = mockOnlyObj,
			}
		end,
	}
	assertThrows(function()
		ProfileStoreMod.store("ProdWarn", { coins = 0 }, { lib = prodLib, mock = true })
	end, "outside Studio", "ProfileStore mock = true outside Studio must throw")
	local prodSafeHandle = ProfileStoreMod.store("ProdSafe", { coins = 0 }, { lib = prodLib, mock = "studio" })
	assertFalse(prodSafeHandle.store == mockOnlyObj, "mock = 'studio' outside Studio must NOT use .Mock")
	assertEqual(#hProd.warnings, 0, "mock = 'studio' outside Studio must not warn")

	-- 3. Lapis.store(): does not forward RoGrid-only options into createCollection
	local h2 = setupHarness()
	local lapisSchema: any = {
		revision = "rev-lapis-store",
		server = {},
		client = {},
		state = {},
		savedState = {
			Data = {
				profile = {
					kind = "savedState",
					managed = true,
					validateValue = Validators.plainRecord({ xp = Validators.number }),
				},
			},
		},
	}
	RoGrid._internal.initServer(lapisSchema)

	local capturedLapisOpts: any = nil
	local lapisDocData: any = { xp = 7 }
	local mockLapisCol = {
		load = function()
			return {
				await = function()
					local doc: any = {
						read = function()
							return lapisDocData
						end,
						write = function(_s: any, nextVal: any)
							lapisDocData = nextVal
						end,
						beforeClose = function() end,
						close = function()
							return {
								await = function()
									return true
								end,
							}
						end,
					}
					return true, doc
				end,
			}
		end,
	}
	local mockLapisLib = {
		createCollection = function(name: string, colOpts: any)
			assertEqual(name, "Stats_v1")
			capturedLapisOpts = colOpts
			assertEqual(colOpts.lib, nil, "RoGrid-only opts.lib must not leak to Lapis.createCollection")
			assertEqual(colOpts.beforeClose, nil, "RoGrid-only opts.beforeClose must not leak to Lapis.createCollection")
			assertFalse(table.isfrozen(colOpts.defaultData), "Lapis defaultData must be unfrozen")
			return mockLapisCol
		end,
	}
	local lapisHandle = LapisMod.store("Stats_v1", { xp = 0 }, {
		lib = mockLapisLib,
		migrations = {},
		beforeClose = function() end,
	})
	assertEqual(lapisHandle.collection, mockLapisCol)
	assertTrue(type(capturedLapisOpts.migrations) == "table", "Lapis migrations must be forwarded")
	RoGrid._internal.registerServerModule("Data", { profile = lapisHandle }, lapisSchema)
	RoGrid._internal.markServerReady()
	task.wait(0.01)
	assertEqual(lapisHandle.get(h2.localPlayer).xp, 7)
	lapisHandle.update(h2.localPlayer, function(d)
		d.xp = 42
	end)
	assertEqual(lapisDocData.xp, 42)
	assertTrue(lapisHandle.getSession(h2.localPlayer) ~= nil)
	assertThrows(function()
		(lapisHandle :: any):getSession(h2.localPlayer)
	end, "dot (.)", "colon call on LapisStoreHandle.getSession must throw friendly dot error")

	-- 4. Lyra.store(): unified handle (.get + .update + .store) + mock services + auto-template
	local h3 = setupHarness(nil, true)
	local lyraSchema: any = {
		revision = "rev-lyra-store",
		server = {},
		client = {},
		state = {},
		mirrorState = {
			Data = {
				profile = {
					kind = "mirrorState",
					managed = true,
					validateValue = Validators.plainRecord({ gold = Validators.number }),
				},
			},
		},
	}
	RoGrid._internal.initServer(lyraSchema)

	local lyraCbs: { any } = {}
	local lyraSchemaFn: any = nil
	local lyraCurrent: any = { gold = 12 }
	local createdMockDs = false
	local createdMockMs = false
	local mockLyraLib = {
		MockDataStoreService = {
			new = function()
				createdMockDs = true
				return { kind = "MockDS" }
			end,
		},
		MockMemoryStoreService = {
			new = function()
				createdMockMs = true
				return { kind = "MockMS" }
			end,
		},
		createPlayerStore = function(cfg: any)
			assertEqual(cfg.name, "Gold_v1")
			assertEqual(cfg.template.gold, 0)
			assertFalse(table.isfrozen(cfg.template), "Lyra template must be unfrozen")
			assertTrue(cfg.dataStoreService ~= nil and cfg.memoryStoreService ~= nil, "mock='studio' must wire Lyra mock services")
			lyraSchemaFn = cfg.schema
			assertTrue(type(lyraSchemaFn) == "function", "Lyra.store must wire schema validator")
			assertTrue(lyraSchemaFn(cfg.template), "pre-_bind schema check on template must succeed")
			lyraCbs = cfg.changedCallbacks
			return {
				loadAsync = function(_s: any, p: Player)
					for _, cb in ipairs(lyraCbs) do
						cb(tostring(p.UserId), lyraCurrent)
					end
				end,
				updateAsync = function(_s: any, p: Player, mutator: (any) -> boolean)
					local draft = { gold = lyraCurrent.gold }
					local ok = mutator(draft)
					if ok then
						lyraCurrent = draft
						for _, cb in ipairs(lyraCbs) do
							cb(tostring(p.UserId), lyraCurrent)
						end
					end
					return ok
				end,
				unloadAsync = function() end,
				closeAsync = function() end,
			}
		end,
	}

	local lyraHandle = LyraMod.store("Gold_v1", { gold = 0 }, {
		lib = mockLyraLib,
		mock = "studio",
	})
	assertTrue(createdMockDs and createdMockMs, "Lyra mock services must be created")
	assertTrue(lyraHandle.store ~= nil)
	RoGrid._internal.registerServerModule("Data", { profile = lyraHandle }, lyraSchema)
	RoGrid._internal.markServerReady()
	task.wait(0.01)

	assertEqual(lyraHandle.get(h3.localPlayer).gold, 12)
	local updated = lyraHandle.update(h3.localPlayer, function(draft)
		draft.gold += 8
		return true
	end)
	assertTrue(updated)
	assertEqual(lyraHandle.get(h3.localPlayer).gold, 20)
	local okValid = lyraSchemaFn({ gold = 20 })
	assertTrue(okValid, "post-_bind Lyra schema must accept valid data")
	local okBad = lyraSchemaFn({ gold = "not-a-number" })
	assertFalse(okBad, "post-_bind Lyra schema must enforce compiled validator")
	assertThrows(function()
		(lyraHandle :: any):update(h3.localPlayer, function()
			return true
		end)
	end, "dot (.)", "colon call on LyraPlayerStoreHandle.update must throw friendly dot error")

	-- 5. Lyra.createPlayerStore auto-fills template from state.defaults() and guards colon calls
	local m2 = RoGrid.mirrorState({ gems = 3 })
	local seenAutoTemplate: any = nil
	local lyraManual = LyraMod.createPlayerStore({
		createPlayerStore = function(cfg: any)
			seenAutoTemplate = cfg.template
			return {
				loadAsync = function() end,
				updateAsync = function()
					return true
				end,
				unloadAsync = function() end,
				closeAsync = function() end,
			}
		end,
	}, m2, { name = "Gems_v1" }, { bindToClose = false })
	assertEqual(seenAutoTemplate.gems, 3, "Lyra.createPlayerStore must default template from state.defaults()")
	assertThrows(function()
		(lyraManual :: any):update(h3.localPlayer, function()
			return true
		end)
	end, "dot (.)", "colon call on Lyra.createPlayerStore handle.update must throw friendly dot error")
end)

--------------------------------------------------------------------------------
-- 11. Security & Data-Loss Regressions (H1, M2, M3, M4, L1, L2, L3)
--------------------------------------------------------------------------------

test("DataStore security & race regressions (H1, M2, M3, M4, L1, L2, L3)", function()
	-- H1: ProfileStore must NOT re-add deleted map entries or cleared optional fields on rejoin
	local h1 = setupHarness(nil, true)
	local h1Schema: any = {
		revision = "rev-h1",
		server = {},
		client = {},
		state = {},
		savedState = {
			Data = {
				profile = {
					kind = "savedState",
					managed = true,
					validateValue = Validators.plainRecord({
						coins = Validators.number,
						bag = Validators.plainMap(Validators.string, Validators.number),
						pet = Validators.optional(Validators.string),
					}),
					reconcileShape = { coins = true, bag = true },
				},
			},
		},
	}
	RoGrid._internal.initServer(h1Schema)
	local h1Prof: any = {
		Data = { coins = 3, bag = {} }, -- player sold starter sword and cleared pet
		OnLastSave = createSignal(),
		OnSessionEnd = createSignal(),
		AddUserId = function() end,
		Reconcile = function(self: any)
			-- Upstream ProfileStore:Reconcile() would re-add starter items!
			self.Data.bag.sword = 1
			self.Data.pet = "dog"
		end,
		IsActive = function()
			return true
		end,
		EndSession = function() end,
	}
	local h1Handle = ProfileStoreMod.store("H1_v1", {
		coins = 0,
		bag = { sword = 1 } :: { [string]: number },
		pet = "dog" :: string?,
	}, {
		lib = {
			New = function()
				return {
					StartSessionAsync = function()
						return h1Prof
					end,
				}
			end,
		},
	})
	RoGrid._internal.registerServerModule("Data", { profile = h1Handle }, h1Schema)
	RoGrid._internal.markServerReady()
	task.wait(0.01)
	assertEqual(h1Handle.get(h1.localPlayer).bag.sword, nil, "H1: deleted starter map entry must stay deleted on rejoin")
	assertEqual(h1Handle.get(h1.localPlayer).pet, nil, "H1: cleared optional field must stay nil on rejoin")

	-- M2 + L1: Lyra defers unloadAsync so earlier-registered onLeave writes succeed AND cancels in-flight loads
	local h2 = setupHarness(nil, true)
	local m2Schema: any = {
		revision = "rev-m2",
		server = {},
		client = {},
		state = {},
		mirrorState = {
			Data = {
				profile = {
					kind = "mirrorState",
					managed = true,
					validateValue = Validators.plainRecord({ coins = Validators.number }),
				},
			},
		},
	}
	RoGrid._internal.initServer(m2Schema)
	local lyraUnloaded = false
	local lyraFinalCoins = 10
	local lyraCbs: { any } = {}
	local lyraHandle: any = nil
	-- Register user onPlayer BEFORE Lyra binds (LIFO means user onLeave runs AFTER adapter's onLeave callback)
	RoGrid.onPlayer(function(p: Player)
		RoGrid.onLeave(p, function()
			if lyraHandle ~= nil then
				lyraHandle.update(p, function(d: any)
					d.coins = 99
					return true
				end)
			end
		end)
	end)
	lyraHandle = LyraMod.store("M2_v1", { coins = 0 }, {
		lib = {
			createPlayerStore = function(cfg: any)
				lyraCbs = cfg.changedCallbacks
				return {
					loadAsync = function(_s: any, p: Player)
						for _, cb in ipairs(lyraCbs) do
							cb(tostring(p.UserId), { coins = lyraFinalCoins })
						end
					end,
					updateAsync = function(_s: any, _p: Player, mutator: (any) -> boolean)
						assert(not lyraUnloaded, "Session is closed")
						local draft = { coins = lyraFinalCoins }
						if mutator(draft) then
							lyraFinalCoins = draft.coins
							return true
						end
						return false
					end,
					unloadAsync = function()
						lyraUnloaded = true
					end,
					closeAsync = function() end,
				}
			end,
		},
	})
	RoGrid._internal.registerServerModule("Data", { profile = lyraHandle }, m2Schema)
	RoGrid._internal.markServerReady()
	task.wait(0.01)
	h2.removePlayer(h2.localPlayer)
	task.wait(0.01)
	assertEqual(lyraFinalCoins, 99, "M2: earlier-registered onLeave write must land before deferred unloadAsync")
	assertTrue(lyraUnloaded, "M2: deferred unloadAsync must still run")

	-- L1: leave while loadAsync is still yielding must still invoke unloadAsync to cancel in-flight load
	local hL1 = setupHarness(nil, true)
	RoGrid._internal.initServer(m2Schema)
	local cancelUnloadCalled = false
	local l1Handle = LyraMod.store("L1_v1", { coins = 0 }, {
		lib = {
			createPlayerStore = function()
				return {
					loadAsync = function()
						task.wait(0.02)
					end,
					updateAsync = function()
						return true
					end,
					unloadAsync = function()
						cancelUnloadCalled = true
					end,
					closeAsync = function() end,
				}
			end,
		},
	})
	RoGrid._internal.registerServerModule("Data", { profile = l1Handle }, m2Schema)
	RoGrid._internal.markServerReady()
	task.wait(0.005)
	hL1.removePlayer(hL1.localPlayer)
	task.wait(0.03)
	assertTrue(cancelUnloadCalled, "L1: leaving during an in-flight Lyra loadAsync must call unloadAsync")

	-- L3: Lyra mock = true outside Studio throws
	setupHarness(nil, false)
	assertThrows(function()
		LyraMod.store("L3_v1", { coins = 0 }, {
			lib = {
				createPlayerStore = function()
					return {}
				end,
			},
			mock = true,
		})
	end, "outside Studio", "L3: Lyra mock = true outside Studio must throw")

	-- M3 + M4 + L2: Lapis yielding beforeClose does not abort save, force-detach kicks player, and close() throw retries
	local h3 = setupHarness(nil, true)
	local lapisSchema: any = {
		revision = "rev-lapis-sec",
		server = {},
		client = {},
		state = {},
		savedState = {
			Data = {
				profile = {
					kind = "savedState",
					managed = true,
					validateValue = Validators.plainRecord({ coins = Validators.number }),
				},
			},
		},
	}
	RoGrid._internal.initServer(lapisSchema)
	local closeAttempts = 0
	local closeSucceeded = false
	local beforeCloseSlot: (() -> ())? = nil
	local lapisData = { coins = 50 }
	local lapisHandle = LapisMod.store("LapisSec_v1", { coins = 0 }, {
		lib = {
			createCollection = function()
				return {
					load = function()
						return {
							await = function()
								return true, {
									read = function()
										return lapisData
									end,
									write = function(_s: any, nextVal: any)
										lapisData = nextVal
									end,
									beforeClose = function(_s: any, fn: () -> ())
										beforeCloseSlot = fn
									end,
									close = function()
										closeAttempts += 1
										-- L2: throw synchronously on 1st attempt (e.g. inside beforeSave)
										if closeAttempts == 1 then
											error("cannot close during save")
										end
										-- M3: Lapis enforces no-yield inside beforeCloseSlot
										if beforeCloseSlot ~= nil then
											local co = coroutine.create(beforeCloseSlot)
											local okRun, errRun = coroutine.resume(co)
											assert(okRun, tostring(errRun))
											assert(coroutine.status(co) == "dead", "Attempted to yield inside beforeClose")
										end
										closeSucceeded = true
										return {
											await = function()
												return true
											end,
										}
									end,
								}
							end,
						}
					end,
				}
			end,
		},
		beforeClose = function()
			-- M3: deliberate yield inside user beforeClose must be isolated, not abort doc:close()
			task.wait(0.01)
		end,
	})
	RoGrid._internal.registerServerModule("Data", { profile = lapisHandle }, lapisSchema)
	RoGrid._internal.markServerReady()
	task.wait(0.01)

	-- M4: simulate out-of-band tamper -> RoGrid force-detaches -> player must be kicked & L2 retries close cleanly
	lapisData = { coins = 9999 }
	assertThrows(function()
		lapisHandle.update(h3.localPlayer, function(d)
			d.coins += 1
		end)
	end, "out-of-band mutation")
	task.wait(0.02)
	assertEqual(#h3.localPlayer.kicks, 1, "M4: Lapis force-detach must kick still-connected player")
	assertEqual(closeAttempts, 2, "L2: Lapis release must retry doc:close() on next tick after sync throw")
	assertTrue(closeSucceeded, "M3: yielding user beforeClose must not abort Lapis doc:close()")
end)

--------------------------------------------------------------------------------
-- 12. Non-yielding .watch()/.watchAll() + active guards + no double-fire
--------------------------------------------------------------------------------

test("Client .watch()/.watchAll(): non-yielding pre-hydration (standard + binary), active guards, no double-fire, tracebacks", function()
	local function runWireCheck(useBinary: boolean)
		local h = setupHarness(nil, true)
		local schema: any = {
			revision = if useBinary then "rev-watch-bin" else "rev-watch-std",
			server = {},
			client = {},
			state = {
				Match = {
					state = {
						kind = "state",
						validateValue = Validators.plainRecord({ phase = Validators.string }),
						writeValue = if useBinary
							then function(buf: buffer, off: number, _refs: any, rc: number, val: any)
								buf, off = Codec.writeString(buf, off, val.phase, 4096)
								return buf, off, rc
							end
							else nil,
						readValue = if useBinary
							then function(buf: buffer, off: number, len: number, _refs: any, ri: number, _rc: number, budget: number)
								local phase: string
								phase, off = Codec.readString(buf, off, len)
								return { phase = phase }, off, ri, budget
							end
							else nil,
					},
				},
			},
			publicMap = {
				Board = {
					scores = {
						kind = "publicMap",
						keyKind = "string",
						validateValue = Validators.plainRecord({ points = Validators.number }),
						writeValue = if useBinary
							then function(buf: buffer, off: number, _refs: any, rc: number, val: any)
								local keys: { string } = {}
								for k in pairs(val) do
									table.insert(keys, k)
								end
								buf, off = Codec.writeU32Compact(buf, off, #keys, 4096)
								for _, k in ipairs(keys) do
									buf, off = Codec.writeString(buf, off, k, 4096)
									buf = Codec.ensure(buf, off, 8, 4096)
									buffer.writef64(buf, off, val[k].points)
									off += 8
								end
								return buf, off, rc
							end
							else nil,
						readValue = if useBinary
							then function(buf: buffer, off: number, len: number, _refs: any, ri: number, _rc: number, budget: number)
								local n: number
								n, off = Codec.readU32Compact(buf, off, len)
								local out: { [string]: any } = {}
								for _ = 1, n do
									local k: string
									k, off = Codec.readString(buf, off, len)
									local pts = buffer.readf64(buf, off)
									off += 8
									out[k] = { points = pts }
								end
								return out, off, ri, budget
							end
							else nil,
					},
				},
			},
			savedState = {
				Data = {
					profile = {
						kind = "savedState",
						managed = true,
						validateValue = Validators.plainRecord({ coins = Validators.number }),
						writeValue = if useBinary
							then function(buf: buffer, off: number, _refs: any, rc: number, val: any)
								buf = Codec.ensure(buf, off, 8, 4096)
								buffer.writef64(buf, off, val.coins)
								return buf, off + 8, rc
							end
							else nil,
						readValue = if useBinary
							then function(buf: buffer, off: number, _len: number, _refs: any, ri: number, _rc: number, budget: number)
								local coins = buffer.readf64(buf, off)
								return { coins = coins }, off + 8, ri, budget
							end
							else nil,
					},
				},
			},
		}

		local matchState = RoGrid.state({ phase = "Lobby" })
		local scoresMap = RoGrid.publicMap("string", { points = 0 })
		local profileState = RoGrid.savedState({ coins = 0 })
		RoGrid._internal.initServer(schema)
		RoGrid._internal.registerServerModule("Match", { state = matchState }, schema)
		RoGrid._internal.registerServerModule("Board", { scores = scoresMap }, schema)
		RoGrid._internal.registerServerModule("Data", { profile = profileState }, schema)
		RoGrid._internal.markServerReady()

		scoresMap.set("red", { points = 10 })
		scoresMap.set("blue", { points = 20 })
		local okAttach = profileState.attach(h.localPlayer, { coins = 77 }, {
			commit = function() end,
			alive = function()
				return true
			end,
			release = function() end,
		})
		assertTrue(okAttach)

		local matchProxy = RoGrid._internal.createGlobalStateProxy("Match", "state")
		local scoresProxy = RoGrid._internal.createPublicMapProxy("Board", "scores", "string")
		local profileProxy = RoGrid._internal.createManagedStateProxy("Data", "profile")

		-- Pre-hydration: watch / watchAll must return immediately without yielding
		local stateSeen: { any } = {}
		local cancelledFired = false
		local redSeen: { any } = {}
		local missingSeenCount = 0
		local missingLastVal: any = "sentinel"
		local allRows: { [string]: number } = {}
		local savedWatchFromSubCount = 0

		local cState = matchProxy.watch(function(v: any)
			table.insert(stateSeen, v)
		end)
		local cCancel = matchProxy.watch(function()
			cancelledFired = true
		end)
		cCancel:Disconnect()

		local cRed = scoresProxy.watch("red", function(v: any)
			table.insert(redSeen, v)
		end)
		local cMissing = scoresProxy.watch("green", function(v: any)
			missingSeenCount += 1
			missingLastVal = v
		end)
		local cAll = scoresProxy.watchAll(function(k: string, v: any)
			if v ~= nil then
				allRows[k] = v.points
			end
		end)

		-- Registering savedState.watch inside a hydration-pass subscriber must fire ONCE (no double-fire)
		local cSub = matchProxy.subscribe(function()
			profileProxy.watch(function(p: any)
				assertEqual(p.coins, 77)
				savedWatchFromSubCount += 1
			end)
		end)

		-- Before hydration completes, none of the pre-hydration watchers should have fired
		assertEqual(#stateSeen, 0, "pre-hydration state.watch must not fire (nil, nil)")
		assertEqual(#redSeen, 0, "pre-hydration map.watch must not fire before hydration")
		assertEqual(missingSeenCount, 0)

		-- Now hydrate client
		RoGrid._internal.initClient(schema)
		task.wait(0.01)

		assertEqual(#stateSeen, 1, "pre-hydration state.watch must fire once on hydration")
		assertEqual(stateSeen[1].phase, "Lobby")
		assertFalse(cancelledFired, "Disconnect before hydration must prevent firing")
		assertEqual(#redSeen, 1)
		assertEqual(redSeen[1].points, 10)
		assertEqual(missingSeenCount, 1, "map.watch on absent key must fire (nil, nil) on hydration")
		assertEqual(missingLastVal, nil)
		assertEqual(allRows.red, 10)
		assertEqual(allRows.blue, 20)
		assertEqual(savedWatchFromSubCount, 1, "savedState.watch registered during hydration subscriber must fire once, not twice")

		-- Post-hydration: yielding initial callback must NOT block .watch() or .watchAll()
		local t0 = os.clock()
		local cYield1 = matchProxy.watch(function()
			task.wait(0.03)
		end)
		local cYield2 = scoresProxy.watchAll(function()
			task.wait(0.03)
		end)
		assertTrue(os.clock() - t0 < 0.015, "yielding initial callback must not block .watch()/.watchAll()")

		-- Active guard: disconnecting watcher B inside watcher A during same update skips B
		local bFired = false
		local cB: any = nil
		local cA = matchProxy.watch(function(v: any)
			if v.phase == "Live" and cB ~= nil then
				cB:Disconnect()
			end
		end)
		cB = matchProxy.watch(function(v: any)
			if v.phase == "Live" then
				bFired = true
			end
		end)
		matchState.set({ phase = "Live" })
		RoGrid._internal.flushStates()
		task.wait(0.01)
		assertFalse(bFired, "watcher disconnected by an earlier watcher in the same batch must not fire")

		-- Map initial watcher error preserves stack traceback (xpcall)
		local warnsBefore = #h.warnings
		local cErr = scoresProxy.watch("red", function()
			error("boom-map-trace")
		end)
		task.wait(0.01)
		assertTrue(#h.warnings > warnsBefore)
		assertTrue(
			string.find(h.warnings[#h.warnings], "boom-map-trace", 1, true) ~= nil,
			"map initial watcher error must be logged via xpcall"
		)

		cState:Disconnect()
		cRed:Disconnect()
		cMissing:Disconnect()
		cAll:Disconnect()
		cSub:Disconnect()
		cYield1:Disconnect()
		cYield2:Disconnect()
		cA:Disconnect()
		cB:Disconnect()
		cErr:Disconnect()
		task.wait(0.04)
	end

	runWireCheck(false)
	runWireCheck(true)
end)

--------------------------------------------------------------------------------
-- @rogrid/boot lifecycle coordinator tests
--------------------------------------------------------------------------------

test("@rogrid/boot: monotonic phases, holds, onReady/onPhase replay, failure, timeout, and deadlock guard", function()
	local warnings: { string } = {}
	BootMod._internal.setTask(task)
	BootMod._internal.setWarn(function(msg: string)
		table.insert(warnings, msg)
	end)
	BootMod._internal.setWarnTimeout(0.06)

	-- 1. Full happy path with concurrent + nested Boot.hold() and onPhase / onReady replay
	BootMod._internal.reset("loading")
	assertEqual(BootMod.phase(), "loading")

	local seenPhases: { string } = {}
	local phaseConn = BootMod.onPhase(function(p)
		table.insert(seenPhases, p)
	end)
	task.wait(0.01)
	assertEqual(#seenPhases, 1)
	assertEqual(seenPhases[1], "loading")

	local readyCount = 0
	local readyConn = BootMod.onReady(function()
		readyCount += 1
	end)
	local canceledReadyFired = false
	local cancelConn = BootMod.onReady(function()
		canceledReadyFired = true
	end)
	cancelConn:Disconnect()

	-- Register an early hold during "loading" + a nested hold
	local holdDone = false
	local nestedDone = false
	BootMod.hold(function()
		task.wait(0.03)
		BootMod.hold(function()
			task.wait(0.02)
			nestedDone = true
		end)
		holdDone = true
	end)

	-- Waiter registered before ready
	local waitOk: boolean? = nil
	local waitReason: any = "unset"
	task.spawn(function()
		local ok, reason = BootMod.waitUntilReady(0.2)
		waitOk = ok
		waitReason = reason
	end)

	-- Monotonic advance + ignore backward transitions
	BootMod._internal.setPhase("connecting")
	BootMod._internal.setPhase("loading") -- ignored
	assertEqual(BootMod.phase(), "connecting")
	BootMod._internal.setPhase("hydrating")
	BootMod._internal.beginStarting()
	BootMod._internal.finishStarting()

	-- Must still be in "starting" while holds are active
	assertEqual(BootMod.phase(), "starting")
	assertEqual(readyCount, 0)

	-- Wait for holds to finish -> transitions to "ready"
	task.wait(0.08)
	assertTrue(holdDone and nestedDone, "both outer and nested holds should finish")
	assertEqual(BootMod.phase(), "ready")
	assertEqual(readyCount, 1)
	assertFalse(canceledReadyFired, "disconnected onReady listener must not fire")
	assertEqual(waitOk, true)
	assertEqual(waitReason, nil)

	-- Late waitUntilReady and late onReady return/fire immediately
	local lateOk, lateReason, lateDetail = BootMod.waitUntilReady(1)
	assertEqual(lateOk, true)
	assertEqual(lateReason, nil)
	assertEqual(lateDetail, nil)

	local lateReadyFired = false
	BootMod.onReady(function()
		lateReadyFired = true
	end)
	task.wait(0.01)
	assertTrue(lateReadyFired, "late onReady must replay immediately when already ready")

	-- Late hold after ready must throw
	assertThrows(function()
		BootMod.hold(function() end)
	end, "already reached 'ready'")

	phaseConn:Disconnect()
	readyConn:Disconnect()

	-- 2. Per-call timeout wakes ONLY that waiter without failing global boot
	BootMod._internal.reset("connecting")
	local shortOk: boolean? = nil
	local shortReason: any = nil
	local shortDetail: any = nil
	local longOk: boolean? = nil
	task.spawn(function()
		shortOk, shortReason, shortDetail = BootMod.waitUntilReady(0.02)
	end)
	task.spawn(function()
		longOk = BootMod.waitUntilReady(0.2)
	end)
	task.wait(0.05)
	assertEqual(shortOk, false)
	assertEqual(shortReason, "timeout")
	assertTrue(type(shortDetail) == "string" and string.find(shortDetail, "connecting", 1, true) ~= nil)
	assertEqual(BootMod.phase(), "connecting", "caller timeout must not fail global boot")

	BootMod._internal.beginStarting()
	BootMod._internal.finishStarting()
	task.wait(0.02)
	assertEqual(BootMod.phase(), "ready")
	assertEqual(longOk, true)

	-- Invalid timeout validation
	assertThrows(function()
		BootMod.waitUntilReady(0)
	end, "positive finite")
	assertThrows(function()
		BootMod.waitUntilReady(-1)
	end, "positive finite")

	-- 3. Uncaught error in Boot.hold fails boot cleanly, wakes waiters, never fires onReady
	table.clear(warnings)
	BootMod._internal.reset("connecting")
	local failReadyFired = false
	BootMod.onReady(function()
		failReadyFired = true
	end)
	local failPhase: string? = nil
	local failCode: any = nil
	local failDetail: any = nil
	BootMod.onPhase(function(p, f, d)
		if p == "failed" then
			failPhase = p
			failCode = f
			failDetail = d
		end
	end)
	BootMod._internal.beginStarting()
	BootMod.hold(function()
		task.wait(0.01)
		error("profile-load-boom")
	end)
	BootMod._internal.finishStarting()

	local wOk, wReason, wDetail = BootMod.waitUntilReady(0.2)
	assertEqual(wOk, false)
	assertEqual(wReason, "error")
	assertTrue(type(wDetail) == "string" and string.find(wDetail, "profile-load-boom", 1, true) ~= nil)
	task.wait(0.01)
	assertEqual(BootMod.phase(), "failed")
	assertEqual(failPhase, "failed")
	assertEqual(failCode, "error")
	assertTrue(type(failDetail) == "string" and string.find(failDetail, "profile-load-boom", 1, true) ~= nil)
	assertFalse(failReadyFired, "onReady must never fire on failed boot")
	assertTrue(#warnings >= 1, "hold error must log a warning")

	-- Hold after failed is a clean no-op
	local postFailRan = false
	BootMod.hold(function()
		postFailRan = true
	end)
	task.wait(0.01)
	assertFalse(postFailRan, "hold after failed must no-op")

	-- 4. Runtime deadlock guard inside Boot.hold and startingThread
	BootMod._internal.reset("connecting")
	BootMod._internal.beginStarting()
	assertThrows(function()
		BootMod.waitUntilReady()
	end, "deadlock")
	local holdDeadlockCaught = false
	BootMod.hold(function()
		local ok, err = pcall(function()
			BootMod.waitUntilReady()
		end)
		if not ok and string.find(tostring(err), "deadlock", 1, true) then
			holdDeadlockCaught = true
		end
	end)
	BootMod._internal.finishStarting()
	task.wait(0.02)
	assertTrue(holdDeadlockCaught, "waitUntilReady inside Boot.hold must throw immediate deadlock error")

	-- 5. Security audit regressions (M3 dead waiter, L1 duplicate terminal dispatch, L2 caller site, L4 reset generation, L5 connecting warn)
	-- L2: Boot.hold error warning reports caller site (submodules.spec), not boot.luau itself
	table.clear(warnings)
	BootMod._internal.reset("connecting")
	BootMod._internal.beginStarting()
	BootMod.hold(function()
		error("l2-site-check")
	end)
	BootMod._internal.finishStarting()
	task.wait(0.02)
	assertTrue(#warnings >= 1)
	assertTrue(
		string.find(warnings[1], "submodules.spec", 1, true) ~= nil,
		"L2: Boot.hold warning should report caller site, got: " .. tostring(warnings[1])
	)

	-- M3: Dead/cancelled waiter thread must not prevent subsequent waiters from resuming
	BootMod._internal.reset("connecting")
	local deadThread = task.spawn(function()
		BootMod.waitUntilReady(0.2)
	end)
	task.cancel(deadThread)
	local liveOk: boolean? = nil
	task.spawn(function()
		liveOk = BootMod.waitUntilReady(0.2)
	end)
	BootMod._internal.beginStarting()
	BootMod._internal.finishStarting()
	task.wait(0.02)
	assertEqual(liveOk, true, "M3: live waiter must still wake even if an earlier waiter thread died")

	-- L1: Listener triggering fail synchronously during phase dispatch must not duplicate failed events
	BootMod._internal.reset("connecting")
	local l2Events: { string } = {}
	BootMod.onPhase(function(p)
		if p == "hydrating" then
			BootMod._internal.fail("sync-fail")
		end
	end)
	BootMod.onPhase(function(p)
		table.insert(l2Events, p)
	end)
	task.wait(0.01)
	BootMod._internal.setPhase("hydrating")
	task.wait(0.02)
	local failedCount = 0
	for _, ev in ipairs(l2Events) do
		if ev == "failed" then
			failedCount += 1
		end
	end
	assertEqual(failedCount, 1, "L1: listener must receive 'failed' exactly once")

	-- L4: Stale hold completing after reset() must not corrupt pendingHolds
	BootMod._internal.reset("connecting")
	BootMod.hold(function()
		task.wait(0.03)
	end)
	BootMod._internal.reset("connecting")
	task.wait(0.05)
	BootMod._internal.beginStarting()
	BootMod._internal.finishStarting()
	assertEqual(BootMod.phase(), "ready", "L4: stale hold from previous generation must not block ready")

	-- L5: Stuck connecting phase warns after warnTimeout
	table.clear(warnings)
	BootMod._internal.setWarnTimeout(0.03)
	BootMod._internal.reset("loading")
	BootMod._internal.setPhase("connecting")
	task.wait(0.06)
	local sawConnectingWarn = false
	for _, w in ipairs(warnings) do
		if string.find(w, "in 'connecting'", 1, true) ~= nil then
			sawConnectingWarn = true
		end
	end
	assertTrue(sawConnectingWarn, "L5: connecting hang warning should fire")

	-- 6. Client.initClient optional onHydrating callback skips stateless schemas & fires for stateful schemas
	local h = setupHarness()
	local hydratingCalls = 0
	local statelessSchema: any = { revision = "boot-test-1", server = {}, client = {} }
	RoGrid._internal.initServer(statelessSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(statelessSchema, function()
		hydratingCalls += 1
	end)
	assertEqual(hydratingCalls, 0, "stateless schema must skip hydrating callback")

	local h2 = setupHarness()
	h2.addPlayer(h2.localPlayer)
	local hydratingCalls2 = 0
	local statefulSchema: any = {
		revision = "boot-test-2",
		server = {},
		client = {},
		state = {
			World = {
				info = {
					kind = "state",
					validateValue = Validators.record({ n = Validators.number }),
				},
			},
		},
	}
	RoGrid._internal.initServer(statefulSchema)
	RoGrid._internal.registerServerModule("World", {
		info = RoGrid.state({ n = 1 }),
	}, statefulSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(statefulSchema, function()
		hydratingCalls2 += 1
	end)
	assertEqual(hydratingCalls2, 1, "stateful schema must invoke hydrating callback once")
	local _ = h
	local _ = h2

	-- Cleanup test hooks
	BootMod._internal.setWarn(nil)
	BootMod._internal.setWarnTimeout(nil)
	BootMod._internal.reset("connecting")
end)

--------------------------------------------------------------------------------
-- Summary
--------------------------------------------------------------------------------

RoGrid._internal.resetEnv()
print(string.format("\nRoGrid Submodules Test Summary: %d passed, %d failed", passed, failed))
if failed > 0 then
	for _, f in ipairs(failures) do
		print(string.format("  - %s: %s", f.name, f.err))
	end
	process.exit(1)
end
process.exit(0)
