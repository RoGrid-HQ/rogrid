--!strict
-- RoGrid vs Raw Roblox vs Blink vs Zap Benchmark Harness
-- Compiles and runs ACTUAL unmodified generated Luau code from:
--   - RoGrid (`wire = "auto"`, default)
--   - Blink (when `blink` is available via PATH / `benchmarks/rokit.toml`)
--   - Zap   (when `zap` is available via PATH / `benchmarks/rokit.toml`)
--
-- Measures real end-to-end client -> RemoteEvent -> server (+ reply for S6):
--   1. On-wire byte size (including Roblox's +2B/+3B buffer wrapper AND +2B empty instances table when passed)
--   2. End-to-end CPU time in microseconds (Luau `--!optimize 2` in Lune)
--
-- Usage:
--   lune run benchmarks/run.luau
--   lune run benchmarks/run.luau --json
--   lune run benchmarks/run.luau --rounds 11

local datetime = require("@lune/datetime")
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local process = require("@lune/process")
local roblox = require("@lune/roblox")
local serde = require("@lune/serde")

local RoGrid = require("../crates/rogrid/luau/runtime")
local Validators = require("../crates/rogrid/luau/runtime/Validators")
local Codec = require("../crates/rogrid/luau/runtime/Codec")

local jsonMode = false
local rounds = 7
do
	local i = 1
	while i <= #process.args do
		local arg = process.args[i]
		if arg == "--json" then
			jsonMode = true
		elseif arg == "--rounds" and process.args[i + 1] ~= nil then
			local parsed = tonumber(process.args[i + 1])
			if parsed ~= nil and parsed >= 1 then
				rounds = math.floor(parsed)
			end
			i += 1
		end
		i += 1
	end
end

local ROBLOX_CTORS: { [string]: any } = {
	Vector3 = roblox.Vector3,
	Vector2 = roblox.Vector2,
	Vector3int16 = roblox.Vector3int16,
	Vector2int16 = roblox.Vector2int16,
	Color3 = roblox.Color3,
	BrickColor = roblox.BrickColor,
	UDim = roblox.UDim,
	UDim2 = roblox.UDim2,
	CFrame = roblox.CFrame,
	Faces = roblox.Faces,
	Axes = roblox.Axes,
	Region3int16 = roblox.Region3int16,
}

-- 1. Roblox Variant wire size model (matches Roblox RemoteEvent serialization)
local function varintLen(n: number): number
	return if n < 128 then 1 elseif n < 16384 then 2 else 3
end

local function bufferWireTotal(payloadBytes: number): number
	return 1 + varintLen(payloadBytes) + payloadBytes
end

local function stdStr(s: string): number
	return 1 + varintLen(#s) + #s
end

local function stdBool(): number
	return 2
end

local function stdNum(): number
	return 9
end

local function stdV3(): number
	return 13
end

local function stdCFrameArbitrary(): number
	return 50
end

-- Exact wire bytes sent across a mock RemoteEvent:FireServer(...) or FireClient(...)
local function measureFireArgsWireBytes(...: any): number
	local total = 0
	local n = select("#", ...)
	for i = 1, n do
		local v = (select(i, ...))
		local t = type(v)
		if v == nil then
			total += 1
		elseif t == "boolean" then
			total += 2
		elseif t == "number" then
			total += 9
		elseif t == "string" then
			total += stdStr(v)
		elseif t == "buffer" then
			total += bufferWireTotal(buffer.len(v))
		elseif t == "table" then
			-- Empty instances table passed by Blink/Zap (`FireServer(buf, {})`) costs 2B on Roblox wire
			local count = 0
			for _ in pairs(v) do
				count += 1
			end
			total += 1 + varintLen(count)
		else
			local rt = typeof(v)
			if rt == "Vector3" then
				total += 13
			elseif rt == "CFrame" then
				total += 50
			else
				total += 8
			end
		end
	end
	return total
end

-- 2. Shared mock Roblox DataModel harness (works for RoGrid, Blink, AND Zap!)
local function createMockWorld()
	local lastC2SBytes = 0
	local lastS2CBytes = 0
	local totalC2SBytes = 0
	local totalS2CBytes = 0
	local totalLocalS2CBytes = 0

	local function makeSignal()
		local listeners: { (...any) -> () } = {}
		local sig = {}
		function sig:Connect(fn: (...any) -> ())
			table.insert(listeners, fn)
			return {
				Disconnect = function()
					local idx = table.find(listeners, fn)
					if idx then
						table.remove(listeners, idx)
					end
				end,
			}
		end
		function sig:_fire(...: any)
			for i = 1, #listeners do
				listeners[i](...)
			end
		end
		return sig
	end

	local localPlayer: any = nil

	local function makeInstance(className: string)
		local children: { any } = {}
		local attrs: { [string]: any } = {}
		local attrSignals: { [string]: any } = {}
		local inst: any = {
			ClassName = className,
			Name = className,
			Parent = nil,
			_children = children,
		}
		function inst:IsA(target: string): boolean
			return self.ClassName == target or target == "Instance"
		end
		function inst:FindFirstChild(name: string): any
			for _, c in ipairs(children) do
				if c.Name == name then
					return c
				end
			end
			return nil
		end
		function inst:WaitForChild(name: string): any
			local found = self:FindFirstChild(name)
			if found == nil then
				error("WaitForChild missing: " .. name, 2)
			end
			return found
		end
		function inst:GetChildren(): { any }
			return table.clone(children)
		end
		function inst:SetAttribute(k: string, v: any)
			attrs[k] = v
			if attrSignals[k] ~= nil then
				attrSignals[k]:_fire()
			end
		end
		function inst:GetAttribute(k: string): any
			return attrs[k]
		end
		function inst:GetAttributeChangedSignal(k: string): any
			if attrSignals[k] == nil then
				attrSignals[k] = makeSignal()
			end
			return attrSignals[k]
		end
		function inst:Destroy()
			self.Parent = nil
		end

		if className == "RemoteEvent" or className == "UnreliableRemoteEvent" then
			inst.OnServerEvent = makeSignal()
			inst.OnClientEvent = makeSignal()
			function inst:FireServer(...: any)
				local b = measureFireArgsWireBytes(...)
				lastC2SBytes = b
				totalC2SBytes += b
				inst.OnServerEvent:_fire(localPlayer, ...)
			end
			function inst:FireClient(player: any, ...: any)
				local b = measureFireArgsWireBytes(...)
				lastS2CBytes = b
				totalS2CBytes += b
				if player == localPlayer then
					totalLocalS2CBytes += b
					inst.OnClientEvent:_fire(...)
				end
			end
			function inst:FireAllClients(...: any)
				local b = measureFireArgsWireBytes(...)
				lastS2CBytes = b
				totalS2CBytes += b
				totalLocalS2CBytes += b
				inst.OnClientEvent:_fire(...)
			end
		end

		return setmetatable(inst, {
			__newindex = function(t: any, k: any, v: any)
				if k == "Parent" then
					local oldParent = rawget(t, "Parent")
					if oldParent ~= nil and oldParent._children ~= nil then
						local idx = table.find(oldParent._children, t)
						if idx then
							table.remove(oldParent._children, idx)
						end
					end
					rawset(t, "Parent", v)
					if v ~= nil and v._children ~= nil then
						table.insert(v._children, t)
					end
				else
					rawset(t, k, v)
				end
			end,
		})
	end

	localPlayer = makeInstance("Player")
	localPlayer.Name = "BenchPlayer"
	localPlayer.UserId = 1

	local allPlayers: { any } = { localPlayer }
	for i = 2, 20 do
		local p = makeInstance("Player")
		p.Name = "Bot" .. tostring(i)
		p.UserId = i
		table.insert(allPlayers, p)
	end

	local replicatedStorage = makeInstance("ReplicatedStorage")
	local serverStorage = makeInstance("ServerStorage")
	local heartbeat = makeSignal()
	local playerAdded = makeSignal()
	local playerRemoving = makeSignal()

	local playersSvc = {
		PlayerAdded = playerAdded,
		PlayerRemoving = playerRemoving,
		LocalPlayer = localPlayer,
		GetPlayers = function()
			return allPlayers
		end,
	}

	local taskMock = {
		spawn = function(fnOrThread: any, ...: any): thread
			if type(fnOrThread) == "thread" then
				local ok, err = coroutine.resume(fnOrThread, ...)
				if not ok then
					error(err, 0)
				end
				return fnOrThread
			end
			local co = coroutine.create(fnOrThread)
			local ok, err = coroutine.resume(co, ...)
			if not ok then
				error(err, 0)
			end
			return co
		end,
		defer = function(fnOrThread: any, ...: any): thread
			if type(fnOrThread) == "thread" then
				local ok, err = coroutine.resume(fnOrThread, ...)
				if not ok then
					error(err, 0)
				end
				return fnOrThread
			end
			local co = coroutine.create(fnOrThread)
			local ok, err = coroutine.resume(co, ...)
			if not ok then
				error(err, 0)
			end
			return co
		end,
		delay = function(_dur: number, fn: any): thread
			return coroutine.create(fn)
		end,
		cancel = function(_co: thread) end,
	}

	local function makeGame(isServer: boolean)
		local runService = {
			Heartbeat = heartbeat,
			IsServer = function()
				return isServer
			end,
			IsClient = function()
				return not isServer
			end,
			IsRunning = function()
				return true
			end,
			IsStudio = function()
				return false
			end,
		}
		return {
			GetService = function(_self: any, name: string): any
				if name == "ReplicatedStorage" then
					return replicatedStorage
				elseif name == "ServerStorage" then
					return serverStorage
				elseif name == "Players" then
					return playersSvc
				elseif name == "RunService" then
					return runService
				end
				error("Unexpected GetService: " .. name, 2)
			end,
		}
	end

	local function loadModule(src: string, debugName: string, isServer: boolean, sharedG: any): any
		local bytecode = luau.compile(src, { optimizationLevel = 2, debugLevel = 0 })
		local env = setmetatable({
			_G = sharedG,
			game = makeGame(isServer),
			Instance = { new = makeInstance },
			task = taskMock,
			Vector3 = roblox.Vector3,
			Vector2 = roblox.Vector2,
			CFrame = roblox.CFrame,
			Color3 = roblox.Color3,
			BrickColor = roblox.BrickColor,
			UDim = roblox.UDim,
			UDim2 = roblox.UDim2,
			Enum = roblox.Enum,
			warn = function() end,
		}, { __index = _G })
		return luau.load(bytecode, { debugName = debugName, environment = env })()
	end

	return {
		ReplicatedStorage = replicatedStorage,
		ServerStorage = serverStorage,
		Players = playersSvc,
		Heartbeat = heartbeat,
		InstanceNew = makeInstance,
		task = taskMock,
		localPlayer = localPlayer,
		loadModule = loadModule,
		resetBytes = function()
			lastC2SBytes = 0
			lastS2CBytes = 0
			totalC2SBytes = 0
			totalS2CBytes = 0
			totalLocalS2CBytes = 0
		end,
		getLastC2SBytes = function()
			return lastC2SBytes
		end,
		getLastS2CBytes = function()
			return lastS2CBytes
		end,
		getTotalC2SBytes = function()
			return totalC2SBytes
		end,
		getTotalS2CBytes = function()
			return totalS2CBytes
		end,
		getTotalLocalS2CBytes = function()
			return totalLocalS2CBytes
		end,
	}
end

-- 3. Compile RoGrid, Blink, and Zap
local PROJECT_DIR = "benchmarks/rogrid_project"
local function compileRoGrid(): any
	local candidates = if process.os == "windows"
		then { "target/debug/rogrid.exe", "target/release/rogrid.exe" }
		else { "target/debug/rogrid", "target/release/rogrid" }
	local exe: string? = nil
	for _, c in ipairs(candidates) do
		if fs.isFile(c) then
			exe = c
			break
		end
	end
	local res = if exe ~= nil
		then process.exec(exe, { "check", PROJECT_DIR })
		else process.exec("cargo", { "run", "-q", "-p", "rogrid", "--", "check", PROJECT_DIR })
	if not res.ok then
		error(`rogrid check failed:\n{res.stdout}\n{res.stderr}`)
	end
	local schemaSrc = fs.readFile(`{PROJECT_DIR}/.rogrid/out/ReplicatedStorage/RoGrid/Schema.luau`)
	local bytecode = luau.compile(schemaSrc, { optimizationLevel = 2, debugLevel = 0 })
	local env = setmetatable({
		require = function(path: string): any
			if path == "./Validators" then
				return Validators
			elseif path == "./Codec" then
				return Codec
			end
			error("unexpected require: " .. tostring(path))
		end,
	}, { __index = _G })
	return luau.load(bytecode, { debugName = "RoGridBenchSchema", environment = env })()
end

local function trim(s: string): string
	return (string.gsub(string.gsub(s, "^%s+", ""), "%s+$", ""))
end

local function extractSemver(s: string): string?
	return string.match(s, "%d+%.%d+%.%d+[%w%.%-]*")
end

local function detectRoGridVersion(): string
	if fs.isFile("Cargo.toml") then
		local src = fs.readFile("Cargo.toml")
		local inWsPkg = false
		for line in string.gmatch(src, "[^\r\n]+") do
			local trimmed = trim(line)
			if string.sub(trimmed, 1, 1) == "[" then
				inWsPkg = (trimmed == "[workspace.package]")
			elseif inWsPkg then
				local v = string.match(trimmed, '^version%s*=%s*"([^"]+)"')
				if v ~= nil then
					return v
				end
			end
		end
	end
	return "unknown"
end

local function detectLuneVersion(): string
	local ok, res = pcall(process.exec, "lune", { "--version" })
	if ok and res.ok then
		local v = extractSemver(res.stdout)
		if v ~= nil then
			return v
		end
		return trim(res.stdout)
	end
	return "unknown"
end

local function detectCpuModel(): string
	if process.os == "windows" then
		local ok, res = pcall(process.exec, "powershell", {
			"-NoProfile",
			"-Command",
			"(Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name)",
		})
		if ok and res.ok then
			local name = trim(res.stdout)
			if #name > 0 then
				return name
			end
		end
	elseif process.os == "linux" then
		if fs.isFile("/proc/cpuinfo") then
			local info = fs.readFile("/proc/cpuinfo")
			local name = string.match(info, "model name%s*:%s*([^\r\n]+)")
			if name ~= nil and #trim(name) > 0 then
				return trim(name)
			end
		end
	elseif process.os == "macos" then
		local ok, res = pcall(process.exec, "sysctl", { "-n", "machdep.cpu.brand_string" })
		if ok and res.ok then
			local name = trim(res.stdout)
			if #name > 0 then
				return name
			end
		end
	end
	return `{process.os}/{process.arch}`
end

local function tryCompileBlink(): (string?, string?, string?)
	if not fs.isDir("benchmarks/blink/out") then
		fs.writeDir("benchmarks/blink/out")
	end
	local okExec, res = pcall(process.exec, "blink", { "blink/bench.blink", "--yes" }, { cwd = "benchmarks" })
	if okExec and res.ok and fs.isFile("benchmarks/blink/out/client.luau") and fs.isFile("benchmarks/blink/out/server.luau") then
		local vOk, vRes = pcall(process.exec, "blink", { "--version" }, { cwd = "benchmarks" })
		local ver = if vOk and vRes.ok then (extractSemver(vRes.stdout) or trim(vRes.stdout)) else "unknown"
		return fs.readFile("benchmarks/blink/out/server.luau"), fs.readFile("benchmarks/blink/out/client.luau"), ver
	end
	return nil, nil, nil
end

local function tryCompileZap(): (string?, string?, string?)
	local okExec, res = pcall(process.exec, "zap", { "zap/bench.zap" }, { cwd = "benchmarks" })
	if okExec and res.ok and fs.isFile("benchmarks/zap/out/client.luau") and fs.isFile("benchmarks/zap/out/server.luau") then
		local vOk, vRes = pcall(process.exec, "zap", { "--version" }, { cwd = "benchmarks" })
		local ver = if vOk and vRes.ok then (extractSemver(vRes.stdout) or trim(vRes.stdout)) else "unknown"
		return fs.readFile("benchmarks/zap/out/server.luau"), fs.readFile("benchmarks/zap/out/client.luau"), ver
	end
	return nil, nil, nil
end

local RoGridSchema = compileRoGrid()
local blinkServerSrc, blinkClientSrc, blinkVersion = tryCompileBlink()
local zapServerSrc, zapClientSrc, zapVersion = tryCompileZap()

-- 4. Build deterministic test payloads
local aimVec = roblox.Vector3.new(0, 0, -1)
local tickPos = roblox.Vector3.new(10, 5, -3)
local tickDir = roblox.Vector3.new(0, 0, -1)

local frames20: { any } = table.create(20)
for i = 1, 20 do
	frames20[i] = roblox.CFrame.new(i * 3.5, 10 + i * 0.25, -i * 2.0)
		* roblox.CFrame.fromEulerAnglesXYZ(0.15 * i, -0.22 * i, 0.08 * i)
end

local rgStates = { "idle", "run", "jump" }
local idlStates = { "Idle", "Run", "Jump" }
local entities20RG: { any } = table.create(20)
local entities20IDL: { any } = table.create(20)
for i = 1, 20 do
	entities20RG[i] = {
		id = 1000 + i,
		pos = roblox.Vector3.new(i * 4.25, 2.0, -i * 1.5),
		hp = 100 - (i % 40),
		state = rgStates[(i % 3) + 1],
	}
	entities20IDL[i] = {
		id = 1000 + i,
		pos = roblox.Vector3.new(i * 4.25, 2.0, -i * 1.5),
		hp = 100 - (i % 40),
		state = idlStates[(i % 3) + 1],
	}
end

local loadoutRG = {
	id = 1,
	name = "Starter Kit",
	rarity = "common",
	icon = nil,
	tags = { "default", "pvp" },
	stats = { damage = 10, speed = 16 },
}

local loadoutIDL = {
	id = 1,
	name = "Starter Kit",
	rarity = "Common",
	icon = nil,
	tags = { "default", "pvp" },
	stats = { damage = 10, speed = 16 },
}

-- Raw Roblox Variant wire bytes
local rawBytesMap: { [string]: number } = {
	S1 = stdBool(),
	S2 = stdV3(),
	S3 = stdNum() + stdV3() + stdV3() + stdBool() + stdBool(),
	S4 = 2 + 20 * (stdNum() + stdCFrameArbitrary()),
	S5 = 2
		+ 20
			* (
				stdNum()
				+ 2
				+ (stdStr("id") + stdNum())
				+ (stdStr("pos") + stdV3())
				+ (stdStr("hp") + stdNum())
				+ (stdStr("state") + stdStr("run"))
			),
	S6 = (stdNum() + stdNum())
		+ (
			stdNum()
			+ stdBool()
			+ 2
			+ (stdStr("id") + stdNum())
			+ (stdStr("name") + stdStr("Starter Kit"))
			+ (stdStr("rarity") + stdStr("common"))
			+ (stdStr("tags") + 2 + (stdNum() + stdStr("default")) + (stdNum() + stdStr("pvp")))
			+ (stdStr("stats") + 2 + (stdStr("damage") + stdNum()) + (stdStr("speed") + stdNum()))
		),
	-- S7: 20x C->S reliable (targetId: number, dmg: number, crit: boolean) = 20 x (9 + 9 + 2) = 400 B args
	S7 = 20 * (stdNum() + stdNum() + stdBool()),
	-- S8: 20x S->C reliable FireAll (targetId: number, dmg: number, crit: boolean) per player = 400 B args
	S8 = 20 * (stdNum() + stdNum() + stdBool()),
}

local function timePassUs(iters: number, fn: () -> ()): number
	local t0 = os.clock()
	for _ = 1, iters do
		fn()
	end
	return ((os.clock() - t0) / iters) * 1e6
end

local function computeMedian(values: { number }): number
	local sorted = table.clone(values)
	table.sort(sorted)
	local n = #sorted
	if n == 0 then
		return 0
	end
	if n % 2 == 1 then
		return sorted[(n + 1) / 2]
	end
	return (sorted[n / 2] + sorted[n / 2 + 1]) / 2
end

type ToolSample = {
	wireBytes: number,
	usPerOp: number,
	madPct: number,
	minUs: number,
	maxUs: number,
}

type ScenarioRow = {
	id: string,
	name: string,
	description: string,
	rogridAuto: string,
	rawBytes: number,
	rogrid: ToolSample,
	blink: ToolSample?,
	zap: ToolSample?,
}

type LibRunner = {
	name: string,
	scenarios: { [string]: () -> () },
	measureWire: (id: string, mode: string) -> number,
	cleanup: () -> (),
}

-- 5. Build isolated runners so all libraries can be interleaved round-by-round
local function createRoGridRunner(): LibRunner
	local w = createMockWorld()
	RoGrid._internal.setEnv({
		ReplicatedStorage = w.ReplicatedStorage,
		ServerStorage = w.ServerStorage,
		Players = w.Players,
		Heartbeat = w.Heartbeat,
		InstanceNew = w.InstanceNew,
		task = w.task,
		typeof = typeof,
		constructors = ROBLOX_CTORS,
		Enum = roblox.Enum,
		isStudio = false,
		warn = function() end,
	})
	RoGrid._internal.initServer(RoGridSchema)

	local sink = 0
	RoGrid._internal.registerServerModule("Bench", {
		setReady = RoGrid.event(function(_p: any, _ready: boolean)
			sink += 1
		end),
		aim = RoGrid.unreliable(function(_p: any, _dir: Vector3)
			sink += 1
		end),
		moveTick = RoGrid.unreliable(function(_p: any, _s: number, _pos: Vector3, _d: Vector3, _j: boolean, _sp: boolean)
			sink += 1
		end),
		syncCFrames = RoGrid.unreliable(function(_p: any, _frames: { CFrame })
			sink += 1
		end),
		snapshot = RoGrid.unreliable(function(_p: any, _entities: any)
			sink += 1
		end),
		getLoadout = RoGrid.request(function(_p: any, _slot: number)
			sink += 1
			return loadoutRG
		end),
		hitBurst = RoGrid.event(function(_p: any, _tid: number, _dmg: number, _crit: boolean)
			sink += 1
		end),
	}, RoGridSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(RoGridSchema)
	RoGrid._internal.registerClientModule("Feed", {
		damageBroadcast = RoGrid.event(function(_tid: number, _dmg: number, _crit: boolean)
			sink += 1
		end),
	}, RoGridSchema)

	local pSetReady = RoGrid._internal.createServerEventProxy("Bench", "setReady", "event", RoGridSchema.server.Bench.setReady)
	local pAim = RoGrid._internal.createServerEventProxy("Bench", "aim", "unreliable", RoGridSchema.server.Bench.aim)
	local pMoveTick = RoGrid._internal.createServerEventProxy("Bench", "moveTick", "unreliable", RoGridSchema.server.Bench.moveTick)
	local pSyncCF = RoGrid._internal.createServerEventProxy("Bench", "syncCFrames", "unreliable", RoGridSchema.server.Bench.syncCFrames)
	local pSnap = RoGrid._internal.createServerEventProxy("Bench", "snapshot", "unreliable", RoGridSchema.server.Bench.snapshot)
	local pLoadout = RoGrid._internal.createServerRequestProxy("Bench", "getLoadout", RoGridSchema.server.Bench.getLoadout)
	local pHitBurst = RoGrid._internal.createServerEventProxy("Bench", "hitBurst", "event", RoGridSchema.server.Bench.hitBurst)
	local pDmgBcast = RoGrid._internal.createClientEventProxy("Feed", "damageBroadcast", "event", RoGridSchema.client.Feed.damageBroadcast)

	local fns: { [string]: () -> () } = {
		S1 = function()
			pSetReady.fire(true)
			w.Heartbeat:_fire()
		end,
		S2 = function()
			pAim.fire(aimVec)
		end,
		S3 = function()
			pMoveTick.fire(42, tickPos, tickDir, true, false)
		end,
		S4 = function()
			pSyncCF.fire(frames20)
		end,
		S5 = function()
			pSnap.fire(entities20RG)
		end,
		S6 = function()
			local done = false
			local got: any = nil
			w.task.spawn(function()
				got = pLoadout.invoke(1)
				done = true
			end)
			w.Heartbeat:_fire()
			w.Heartbeat:_fire()
			assert(done and got.id == 1)
		end,
		S7 = function()
			for i = 1, 20 do
				pHitBurst.fire(i, 50 + i, i % 4 == 0)
			end
			w.Heartbeat:_fire()
		end,
		S8 = function()
			for i = 1, 20 do
				pDmgBcast.fireAll(i, 50 + i, i % 4 == 0)
			end
			w.Heartbeat:_fire()
		end,
	}

	return {
		name = "rogrid",
		scenarios = fns,
		measureWire = function(id: string, mode: string): number
			w.resetBytes()
			fns[id]()
			if mode == "req" then
				return w.getTotalC2SBytes() + w.getTotalLocalS2CBytes()
			elseif mode == "s2c" then
				return w.getTotalLocalS2CBytes()
			end
			return w.getTotalC2SBytes()
		end,
		cleanup = function()
			RoGrid._internal.resetEnv()
			assert(sink > 0)
		end,
	}
end

-- 6. Real Blink runner
local function createBlinkRunner(serverSrc: string, clientSrc: string): LibRunner
	local w = createMockWorld()
	local blinkServer = w.loadModule(serverSrc, "BlinkServer", true, {})
	local blinkClient = w.loadModule(clientSrc, "BlinkClient", false, {})

	local sink = 0
	blinkServer.SetReady.On(function(_p: any, _v: boolean)
		sink += 1
	end)
	blinkServer.Aim.On(function(_p: any, _v: Vector3)
		sink += 1
	end)
	blinkServer.MoveTick.On(function(_p: any, _a: number, _b: Vector3, _c: Vector3, _d: boolean, _e: boolean)
		sink += 1
	end)
	blinkServer.SyncCFrames.On(function(_p: any, _v: { CFrame })
		sink += 1
	end)
	blinkServer.Snapshot.On(function(_p: any, _v: any)
		sink += 1
	end)
	blinkServer.GetLoadout.On(function(_p: any, _slot: number)
		sink += 1
		return loadoutIDL
	end)
	blinkServer.HitBurst.On(function(_p: any, _tid: number, _dmg: number, _crit: boolean)
		sink += 1
	end)
	blinkClient.DamageBroadcast.On(function(_tid: number, _dmg: number, _crit: boolean)
		sink += 1
	end)

	local fns: { [string]: () -> () } = {
		S1 = function()
			blinkClient.SetReady.Fire(true)
			blinkClient.StepReplication()
		end,
		S2 = function()
			blinkClient.Aim.Fire(aimVec)
		end,
		S3 = function()
			blinkClient.MoveTick.Fire(42, tickPos, tickDir, true, false)
		end,
		S4 = function()
			blinkClient.SyncCFrames.Fire(frames20)
		end,
		S5 = function()
			blinkClient.Snapshot.Fire(entities20IDL)
		end,
		S6 = function()
			local done = false
			local got: any = nil
			w.task.spawn(function()
				got = blinkClient.GetLoadout.Invoke(1)
				done = true
			end)
			blinkClient.StepReplication()
			blinkServer.StepReplication()
			assert(done and got.id == 1)
		end,
		S7 = function()
			for i = 1, 20 do
				blinkClient.HitBurst.Fire(i, 50 + i, i % 4 == 0)
			end
			blinkClient.StepReplication()
		end,
		S8 = function()
			for i = 1, 20 do
				blinkServer.DamageBroadcast.FireAll(i, 50 + i, i % 4 == 0)
			end
			blinkServer.StepReplication()
		end,
	}

	return {
		name = "blink",
		scenarios = fns,
		measureWire = function(id: string, mode: string): number
			w.resetBytes()
			fns[id]()
			if mode == "req" then
				return w.getTotalC2SBytes() + w.getTotalLocalS2CBytes()
			elseif mode == "s2c" then
				return w.getTotalLocalS2CBytes()
			end
			return w.getTotalC2SBytes()
		end,
		cleanup = function()
			assert(sink > 0)
		end,
	}
end

-- 7. Real Zap runner
local function createZapRunner(serverSrc: string, clientSrc: string): LibRunner
	local w = createMockWorld()
	local zapServer = w.loadModule(serverSrc, "ZapServer", true, {})
	local zapClient = w.loadModule(clientSrc, "ZapClient", false, {})

	local sink = 0
	zapServer.SetReady.SetCallback(function(_p: any, _v: boolean)
		sink += 1
	end)
	zapServer.Aim.SetCallback(function(_p: any, _v: Vector3)
		sink += 1
	end)
	zapServer.MoveTick.SetCallback(function(_p: any, _a: number, _b: Vector3, _c: Vector3, _d: boolean, _e: boolean)
		sink += 1
	end)
	zapServer.SyncCFrames.SetCallback(function(_p: any, _v: { CFrame })
		sink += 1
	end)
	zapServer.Snapshot.SetCallback(function(_p: any, _v: any)
		sink += 1
	end)
	zapServer.GetLoadout.SetCallback(function(_p: any, _slot: number)
		sink += 1
		return loadoutIDL
	end)
	zapServer.HitBurst.SetCallback(function(_p: any, _tid: number, _dmg: number, _crit: boolean)
		sink += 1
	end)
	zapClient.DamageBroadcast.SetCallback(function(_tid: number, _dmg: number, _crit: boolean)
		sink += 1
	end)

	local fns: { [string]: () -> () } = {
		S1 = function()
			zapClient.SetReady.Fire(true)
			w.Heartbeat:_fire()
		end,
		S2 = function()
			zapClient.Aim.Fire(aimVec)
		end,
		S3 = function()
			zapClient.MoveTick.Fire(42, tickPos, tickDir, true, false)
		end,
		S4 = function()
			zapClient.SyncCFrames.Fire(frames20)
		end,
		S5 = function()
			zapClient.Snapshot.Fire(entities20IDL)
		end,
		S6 = function()
			local done = false
			local got: any = nil
			w.task.spawn(function()
				got = zapClient.GetLoadout.Call(1)
				done = true
			end)
			w.Heartbeat:_fire()
			zapServer.SendEvents()
			assert(done and got.id == 1)
		end,
		S7 = function()
			for i = 1, 20 do
				zapClient.HitBurst.Fire(i, 50 + i, i % 4 == 0)
			end
			w.Heartbeat:_fire()
		end,
		S8 = function()
			for i = 1, 20 do
				zapServer.DamageBroadcast.FireAll(i, 50 + i, i % 4 == 0)
			end
			zapServer.SendEvents()
		end,
	}

	return {
		name = "zap",
		scenarios = fns,
		measureWire = function(id: string, mode: string): number
			w.resetBytes()
			fns[id]()
			if mode == "req" then
				return w.getTotalC2SBytes() + w.getTotalLocalS2CBytes()
			elseif mode == "s2c" then
				return w.getTotalLocalS2CBytes()
			end
			return w.getTotalC2SBytes()
		end,
		cleanup = function()
			assert(sink > 0)
		end,
	}
end

local runners: { LibRunner } = { createRoGridRunner() }
local hasBlink = false
local hasZap = false
if blinkServerSrc ~= nil and blinkClientSrc ~= nil then
	table.insert(runners, createBlinkRunner(blinkServerSrc, blinkClientSrc))
	hasBlink = true
end
if zapServerSrc ~= nil and zapClientSrc ~= nil then
	table.insert(runners, createZapRunner(zapServerSrc, zapClientSrc))
	hasZap = true
end

local scenarios = {
	{
		id = "S1",
		name = "setReady(boolean)",
		description = "Reliable event, 1 boolean argument",
		ep = RoGridSchema.server.Bench.setReady,
		itersPerRound = 5000,
		warmup = 300,
		mode = "c2s",
	},
	{
		id = "S2",
		name = "aim(Vector3)",
		description = "Unreliable event, 1 Vector3 argument",
		ep = RoGridSchema.server.Bench.aim,
		itersPerRound = 5000,
		warmup = 300,
		mode = "c2s",
	},
	{
		id = "S3",
		name = "moveTick(5 args)",
		description = "Unreliable movement tick (seq, pos, dir, jump, sprint)",
		ep = RoGridSchema.server.Bench.moveTick,
		itersPerRound = 3000,
		warmup = 200,
		mode = "c2s",
	},
	{
		id = "S4",
		name = "syncCFrames(20 CFrames)",
		description = "Unreliable array of 20 rotated CFrames",
		ep = RoGridSchema.server.Bench.syncCFrames,
		itersPerRound = 500,
		warmup = 50,
		mode = "c2s",
	},
	{
		id = "S5",
		name = "snapshot(20 entities)",
		description = "Unreliable array of 20 typed entity records",
		ep = RoGridSchema.server.Bench.snapshot,
		itersPerRound = 500,
		warmup = 50,
		mode = "c2s",
	},
	{
		id = "S6",
		name = "getLoadout(req + reply)",
		description = "Reliable RPC returning a nested typed struct",
		ep = RoGridSchema.server.Bench.getLoadout,
		itersPerRound = 1200,
		warmup = 100,
		mode = "req",
	},
	{
		id = "S7",
		name = "hitBurst(20x reliable)",
		description = "20 reliable C->S hit events batched in 1 frame",
		ep = RoGridSchema.server.Bench.hitBurst,
		itersPerRound = 800,
		warmup = 80,
		mode = "c2s",
	},
	{
		id = "S8",
		name = "damageBroadcast(20x all, 20p)",
		description = "20 reliable S->C FireAll events across 20 players in 1 frame",
		ep = RoGridSchema.client.Feed.damageBroadcast,
		itersPerRound = 400,
		warmup = 40,
		mode = "s2c",
	},
}

local function round2(v: number): number
	return math.floor(v * 100 + 0.5) / 100
end

local rows: { ScenarioRow } = {}
for _, s in ipairs(scenarios) do
	-- 1. Measure exact deterministic wire bytes
	local wireByLib: { [string]: number } = {}
	for _, runner in ipairs(runners) do
		wireByLib[runner.name] = runner.measureWire(s.id, s.mode)
	end

	-- 2. Warm up each library on this scenario
	for _, runner in ipairs(runners) do
		local fn = runner.scenarios[s.id]
		for _ = 1, s.warmup do
			fn()
		end
	end

	-- 3. Run interleaved rounds with rotating start order to neutralize OS/GC drift
	local samplesByLib: { [string]: { number } } = {}
	for _, runner in ipairs(runners) do
		samplesByLib[runner.name] = table.create(rounds)
	end

	local libCount = #runners
	for r = 1, rounds do
		local offset = (r - 1) % libCount
		for idx = 1, libCount do
			local runner = runners[((idx - 1 + offset) % libCount) + 1]
			local us = timePassUs(s.itersPerRound, runner.scenarios[s.id])
			table.insert(samplesByLib[runner.name], us)
		end
	end

	-- 4. Summarize with median + relative MAD spread
	local summaryByLib: { [string]: ToolSample } = {}
	for _, runner in ipairs(runners) do
		local samples = samplesByLib[runner.name]
		local med = computeMedian(samples)
		local deviations: { number } = table.create(#samples)
		local minV = samples[1]
		local maxV = samples[1]
		for i = 1, #samples do
			local v = samples[i]
			deviations[i] = math.abs(v - med)
			if v < minV then
				minV = v
			end
			if v > maxV then
				maxV = v
			end
		end
		local mad = computeMedian(deviations)
		local madPct = if med > 0 then (mad / med) * 100 else 0
		summaryByLib[runner.name] = {
			wireBytes = wireByLib[runner.name],
			usPerOp = round2(med),
			madPct = round2(madPct),
			minUs = round2(minV),
			maxUs = round2(maxV),
		}
	end

	table.insert(rows, {
		id = s.id,
		name = s.name,
		description = s.description,
		rogridAuto = if s.ep.wire == "buffer" then "buffer" else "standard",
		rawBytes = rawBytesMap[s.id],
		rogrid = summaryByLib["rogrid"],
		blink = summaryByLib["blink"],
		zap = summaryByLib["zap"],
	})
end

for _, runner in ipairs(runners) do
	runner.cleanup()
end

local meta = {
	date = datetime.now():formatUniversalTime("%Y-%m-%d"),
	os = process.os,
	arch = process.arch,
	cpu = detectCpuModel(),
	rounds = rounds,
	luneVersion = detectLuneVersion(),
	rogridVersion = detectRoGridVersion(),
	blinkVersion = blinkVersion,
	zapVersion = zapVersion,
}

if jsonMode then
	print(serde.encode("json", {
		meta = meta,
		blinkAvailable = hasBlink,
		zapAvailable = hasZap,
		results = rows,
	}, true))
	return
end

print("RoGrid vs Raw Roblox vs Blink vs Zap (Real Generated Luau @ --!optimize 2)")
print("==========================================================================")
print(
	string.format(
		"Env: %s (%s/%s) | Lune %s | RoGrid v%s | Blink %s | Zap %s | %d interleaved rounds (median)\n",
		meta.cpu,
		meta.os,
		meta.arch,
		meta.luneVersion,
		meta.rogridVersion,
		meta.blinkVersion or "n/a",
		meta.zapVersion or "n/a",
		meta.rounds
	)
)
if not hasBlink or not hasZap then
	print("Note: install Blink/Zap via `cd benchmarks && rokit install` to include live Blink/Zap numbers.\n")
end

print("1. On-Wire Bytes (includes Roblox buffer wrapper + any extra `{}` instances table):\n")
print(
	string.format(
		"  %-3s  %-24s  %-8s  %8s  %10s  %10s  %10s",
		"ID",
		"SCENARIO",
		"RG AUTO",
		"RAW (B)",
		"ROGRID (B)",
		"BLINK (B)",
		"ZAP (B)"
	)
)
print(
	string.format(
		"  %s  %s  %s  %s  %s  %s  %s",
		string.rep("-", 3),
		string.rep("-", 24),
		string.rep("-", 8),
		string.rep("-", 8),
		string.rep("-", 10),
		string.rep("-", 10),
		string.rep("-", 10)
	)
)
for _, r in ipairs(rows) do
	local bStr = if r.blink ~= nil then string.format("%10d", r.blink.wireBytes) else string.format("%10s", "n/a")
	local zStr = if r.zap ~= nil then string.format("%10d", r.zap.wireBytes) else string.format("%10s", "n/a")
	print(
		string.format(
			"  %-3s  %-24s  %-8s  %8d  %10d  %s  %s",
			r.id,
			r.name,
			r.rogridAuto,
			r.rawBytes,
			r.rogrid.wireBytes,
			bStr,
			zStr
		)
	)
end

print(
	string.format(
		"\n2. End-to-End CPU Time (median of %d interleaved rounds, us/op +/- MAD%%):\n",
		meta.rounds
	)
)
print(
	string.format(
		"  %-3s  %-24s  %-8s  %17s  %17s  %17s",
		"ID",
		"SCENARIO",
		"RG AUTO",
		"ROGRID (us)",
		"BLINK (us)",
		"ZAP (us)"
	)
)
print(
	string.format(
		"  %s  %s  %s  %s  %s  %s",
		string.rep("-", 3),
		string.rep("-", 24),
		string.rep("-", 8),
		string.rep("-", 17),
		string.rep("-", 17),
		string.rep("-", 17)
	)
)
local function fmtCpu(s: ToolSample?): string
	if s == nil then
		return string.format("%17s", "n/a")
	end
	return string.format("%7.2f (+/-%4.1f%%)", s.usPerOp, s.madPct)
end
for _, r in ipairs(rows) do
	print(
		string.format(
			"  %-3s  %-24s  %-8s  %s  %s  %s",
			r.id,
			r.name,
			r.rogridAuto,
			fmtCpu(r.rogrid),
			fmtCpu(r.blink),
			fmtCpu(r.zap)
		)
	)
end
