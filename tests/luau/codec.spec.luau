--!strict
-- Comprehensive unit, end-to-end (real compiler-generated Schema.luau),
-- runtime/Inspector integration, and adversarial fuzz tests for RoGrid
-- buffer-packed wire codecs (`[network] wire = "buffer"`).

local fs = require("@lune/fs")
local luau = require("@lune/luau")
local process = require("@lune/process")
local roblox = require("@lune/roblox")

local RoGrid = require("../../crates/rogrid/luau/runtime")
local Validators = require("../../crates/rogrid/luau/runtime/Validators")
local Codec = require("../../crates/rogrid/luau/runtime/Codec")
local Inspector = require("../../crates/rogrid/luau/runtime/Inspector")

local passed = 0
local failed = 0
local failures: { string } = {}

local function test(name: string, fn: () -> ())
	local ok, err = pcall(fn)
	if ok then
		passed += 1
		print(`[PASS] {name}`)
	else
		failed += 1
		table.insert(failures, `{name}: {err}`)
		print(`[FAIL] {name}\n       {err}`)
	end
end

local function expect(cond: boolean, msg: string)
	if not cond then
		error(msg, 2)
	end
end

local function expectEq(actual: any, expected: any, label: string)
	if actual ~= expected then
		error(`{label}: expected {tostring(expected)}, got {tostring(actual)}`, 2)
	end
end

local function expectNear(actual: number, expected: number, eps: number, label: string)
	if math.abs(actual - expected) > eps then
		error(`{label}: expected {expected} (+/- {eps}), got {actual}`, 2)
	end
end

-- Mock DateTime since @lune/roblox does not expose DateTime
local MockDateTime = {}
function MockDateTime.fromUnixTimestampMillis(ms: number)
	return {
		__mockType = "DateTime",
		UnixTimestampMillis = ms,
	}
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
	DateTime = MockDateTime,
	Faces = roblox.Faces,
	Axes = roblox.Axes,
	Region3int16 = roblox.Region3int16,
}

local function codecTypeof(v: any): string
	if type(v) == "table" and type(v.__mockType) == "string" then
		return v.__mockType
	end
	return typeof(v)
end

local function installCodecEnv()
	Validators._setTypeof(codecTypeof)
	Codec._setEnv(codecTypeof, ROBLOX_CTORS, roblox.Enum)
end

-- Helper to create lightweight mock Roblox network & runtime environment
local function createMockEnv()
	local warnings: { string } = {}
	local now = 100.0
	local playersList: { any } = {}
	local localPlayer: any = nil

	local function makeSignal()
		local listeners: { (...any) -> () } = {}
		local sig = {}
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
					if idx then
						table.remove(listeners, idx)
					end
				end,
			}
		end
		function sig:_fire(...: any)
			local snap = table.clone(listeners)
			for _, fn in ipairs(snap) do
				fn(...)
			end
		end
		return sig
	end

	local function makeInstance(className: string)
		local children: { any } = {}
		local attrs: { [string]: any } = {}
		local attrSignals: { [string]: any } = {}
		local inst: any = {
			__mockType = "Instance",
			ClassName = className,
			Name = className,
			Parent = nil,
		}
		function inst:IsA(target: string): boolean
			if self.ClassName == target or target == "Instance" then
				return true
			end
			if self.ClassName == "Part" and target == "BasePart" then
				return true
			end
			return false
		end
		function inst:GetFullName(): string
			return self.Name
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
			inst._c2sCount = 0
			inst._s2cCount = 0
			inst._fireAllCount = 0
			inst._lastServerArgs = nil
			inst._lastClientArgs = nil
			inst._s2cLog = {}
			function inst:FireServer(...: any)
				inst._c2sCount += 1
				inst._lastServerArgs = table.pack(...)
				inst.OnServerEvent:_fire(localPlayer, ...)
			end
			function inst:FireClient(player: any, ...: any)
				inst._s2cCount += 1
				local packed = table.pack(...)
				inst._lastClientArgs = packed
				table.insert(inst._s2cLog, { player = player, args = packed })
				if player == localPlayer then
					inst.OnClientEvent:_fire(...)
				end
			end
			function inst:FireAllClients(...: any)
				inst._fireAllCount += 1
				inst._s2cCount += #playersList
				inst._lastClientArgs = table.pack(...)
				inst.OnClientEvent:_fire(...)
			end
		end

		local mt = {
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
		}
		inst._children = children
		return setmetatable(inst, mt)
	end

	local replicatedStorage = makeInstance("ReplicatedStorage")
	local serverStorage = makeInstance("ServerStorage")
	local playerAdded = makeSignal()
	local playerRemoving = makeSignal()
	local heartbeat = makeSignal()

	local playersSvc = {
		PlayerAdded = playerAdded,
		PlayerRemoving = playerRemoving,
		GetPlayers = function()
			return table.clone(playersList)
		end,
	}

	local env: any = {
		ReplicatedStorage = replicatedStorage,
		ServerStorage = serverStorage,
		Players = playersSvc,
		Heartbeat = heartbeat,
		isStudio = true,
		clock = function()
			return now
		end,
		advanceClock = function(dt: number)
			now += dt
		end,
		InstanceNew = makeInstance,
		typeof = codecTypeof,
		constructors = ROBLOX_CTORS,
		Enum = roblox.Enum,
		warn = function(...: any)
			local parts = {}
			for i = 1, select("#", ...) do
				parts[i] = tostring(select(i, ...))
			end
			table.insert(warnings, table.concat(parts, " "))
		end,
		task = {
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
			delay = function(_dur: number, fn: any, ...: any): thread
				return coroutine.create(fn)
			end,
			cancel = function(_co: thread) end,
		},
		warnings = warnings,
		addPlayer = function(name: string, userId: number?)
			local p = makeInstance("Player")
			p.Name = name
			p.UserId = userId or (#playersList + 1)
			table.insert(playersList, p)
			return p
		end,
		setLocalPlayer = function(p: any)
			localPlayer = p
		end,
	}
	return env
end

-- ============================================================================
-- PART 1: Direct Codec.luau Unit Tests
-- ============================================================================

test("Codec.writeLen / readLen and writeU32Compact / readU32Compact boundary values", function()
	installCodecEnv()
	for _, n in ipairs({ 0, 1, 127, 253, 254, 255, 256, 1024, 65535, 65536, 200000 }) do
		local ok, buf = Codec.encodeDynamic(262144, false, function(b, off)
			return Codec.writeLen(b, off, n, 262144)
		end)
		expect(ok == true, `writeLen({n}) failed`)
		local expectedLen = if n < 254 then 1 elseif n < 65536 then 3 else 5
		expectEq(buffer.len(buf), expectedLen, `writeLen({n}) byte length`)
		local got, nextOff = Codec.readLen(buf, 0)
		expectEq(got, n, `readLen({n})`)
		expectEq(nextOff, expectedLen, `readLen({n}) nextOff`)
	end

	local okBadNeg = Codec.encodeDynamic(64, false, function(b, off)
		return Codec.writeLen(b, off, -1, 64)
	end)
	local okBadBig = Codec.encodeDynamic(64, false, function(b, off)
		return Codec.writeLen(b, off, 65, 64)
	end)
	expect(okBadNeg == false and okBadBig == false, "out-of-range writeLen must fail")

	-- >64 KiB string round-trip when max_packet_bytes is raised
	local bigStr = string.rep("Z", 70000)
	local okBig, bigBuf = Codec.encodeDynamic(131072, false, function(b, off)
		return Codec.writeString(b, off, bigStr, 131072)
	end)
	expect(okBig == true, ">64 KiB string encode must succeed when maxBytes allows")
	local decBig, decBigOff = Codec.readString(bigBuf, 0)
	expectEq(#decBig, 70000, ">64 KiB string length")
	expectEq(decBigOff, buffer.len(bigBuf), ">64 KiB string exact offset")

	for _, n in ipairs({ 0, 1, 253, 254, 255, 65535, 65536, 1000000, 4294967295 }) do
		local ok, buf = Codec.encodeDynamic(64, false, function(b, off)
			return Codec.writeU32Compact(b, off, n, 64)
		end)
		expect(ok == true, `writeU32Compact({n}) failed`)
		local expectedLen = if n < 254 then 1 elseif n < 65536 then 3 else 5
		expectEq(buffer.len(buf), expectedLen, `writeU32Compact({n}) byte length`)
		local got, nextOff = Codec.readU32Compact(buf, 0)
		expectEq(got, n, `readU32Compact({n})`)
		expectEq(nextOff, expectedLen, `readU32Compact({n}) nextOff`)
	end
end)

test("Codec: request & reply envelope round-trip and malformed header rejection", function()
	installCodecEnv()
	local payload = buffer.create(4)
	buffer.writeu32(payload, 0, 0xDEADBEEF)

	for _, reqId in ipairs({ 1, 253, 254, 70000 }) do
		local reqBuf = Codec.encodeRequestEnvelope(reqId, payload, Codec.MAX_RELIABLE_BYTES)
		local ok, gotId, startOff = Codec.readRequestHeader(reqBuf, Codec.MAX_RELIABLE_BYTES)
		expect(ok == true, `readRequestHeader({reqId}) failed`)
		expectEq(gotId, reqId, "requestId")
		expectEq(buffer.readu32(reqBuf, startOff), 0xDEADBEEF, "request payload")

		local okReply = Codec.encodeReplyOk(reqId, payload)
		local valid, rId, statusOk, payOff, errMsg = Codec.readReplyHeader(okReply)
		expect(valid == true and statusOk == true and errMsg == nil, "readReplyHeader ok failed")
		expectEq(rId, reqId, "reply ok reqId")
		expectEq(buffer.readu32(okReply, payOff), 0xDEADBEEF, "reply ok payload")

		local errReply = Codec.encodeReplyErr(reqId, "Not authorized")
		local validE, rIdE, statusOkE, _, errMsgE = Codec.readReplyHeader(errReply)
		expect(validE == true and statusOkE == false, "readReplyHeader err failed")
		expectEq(rIdE, reqId, "reply err reqId")
		expectEq(errMsgE, "Not authorized", "reply err message")
	end

	-- Corrupt headers
	local h0 = Codec.readRequestHeader(buffer.create(0), Codec.MAX_RELIABLE_BYTES)
	expect(h0 == false, "empty request header must fail")
	local hZeroId = buffer.create(1)
	buffer.writeu8(hZeroId, 0, 0)
	local hZ = Codec.readRequestHeader(hZeroId, Codec.MAX_RELIABLE_BYTES)
	expect(hZ == false, "requestId 0 must fail")
	local hNotBuf = Codec.readRequestHeader("not-a-buffer", Codec.MAX_RELIABLE_BYTES)
	expect(hNotBuf == false, "non-buffer request header must fail")
	local rBadStatus = buffer.create(2)
	buffer.writeu8(rBadStatus, 0, 1)
	buffer.writeu8(rBadStatus, 1, 99)
	local rValid = Codec.readReplyHeader(rBadStatus)
	expect(rValid == false, "invalid reply status byte must fail")

	-- Standalone error reply edge cases: empty reason, truncated body, and trailing bytes
	local emptyErrReply = Codec.encodeReplyErr(7, "")
	local vEmpty, idEmpty, okEmpty, _, msgEmpty = Codec.readReplyHeader(emptyErrReply)
	expect(vEmpty == true and okEmpty == false, "empty error reply must decode cleanly")
	expectEq(idEmpty, 7, "empty error reply reqId")
	expectEq(msgEmpty, "", "empty error reply preserves empty string reason")

	-- Construct truncated & trailing replies directly from encodeReplyErr so header framing matches
	local fullErr = Codec.encodeReplyErr(9, "abcdef")
	local truncBuf = buffer.create(buffer.len(fullErr) - 2)
	buffer.copy(truncBuf, 0, fullErr, 0, buffer.len(truncBuf))
	local vTrunc, idTrunc, okTrunc, _, msgTrunc = Codec.readReplyHeader(truncBuf)
	expect(vTrunc == true and okTrunc == false, "truncated standalone error reply must still reject caller instead of hanging")
	expectEq(idTrunc, 9, "truncated standalone error reply reqId")
	expectEq(msgTrunc, "Internal server error", "truncated standalone error reply falls back to Internal server error")
	local vTruncAt = Codec.readReplyHeaderAt(truncBuf, 0, buffer.len(truncBuf))
	expect(vTruncAt == false, "batched readReplyHeaderAt rejects truncated error reply")

	local trailBuf = buffer.create(buffer.len(fullErr) + 2)
	buffer.copy(trailBuf, 0, fullErr, 0, buffer.len(fullErr))
	local vTrail, idTrail, okTrail, _, msgTrail = Codec.readReplyHeader(trailBuf)
	expect(vTrail == true and okTrail == false, "standalone error reply with trailing bytes rejects cleanly")
	expectEq(idTrail, 9, "trailing-bytes standalone error reply reqId")
	expectEq(msgTrail, "Internal server error", "trailing-bytes standalone error reply falls back to Internal server error")
end)

test("Codec: CFrame 4-mode lossless encoding (identity, all 24 axis-aligned, arbitrary orthonormal, skewed)", function()
	installCodecEnv()
	local CFrame = roblox.CFrame

	local function roundTripCFrame(cf: any): (any, number)
		local ok, buf = Codec.encodeDynamic(64, false, function(b, off)
			return Codec.writeCFrame(b, off, cf, 64)
		end)
		expect(ok == true, "writeCFrame failed: " .. tostring(buf))
		local decoded, nextOff = Codec.readCFrame(buf, 0)
		expectEq(nextOff, buffer.len(buf), "readCFrame consumed exact bytes")
		return decoded, buffer.len(buf)
	end

	local function assertCFrameClose(a: any, b: any, eps: number, label: string)
		local ax, ay, az, ar00, ar01, ar02, ar10, ar11, ar12, ar20, ar21, ar22 = a:GetComponents()
		local bx, by, bz, br00, br01, br02, br10, br11, br12, br20, br21, br22 = b:GetComponents()
		local ac = { ax, ay, az, ar00, ar01, ar02, ar10, ar11, ar12, ar20, ar21, ar22 }
		local bc = { bx, by, bz, br00, br01, br02, br10, br11, br12, br20, br21, br22 }
		for i = 1, 12 do
			expectNear(ac[i], bc[i], eps, `{label}[{i}]`)
		end
	end

	-- Mode 0: Identity rotation (13 bytes)
	local cfId = CFrame.new(12.5, -4.25, 100.75)
	local decId, lenId = roundTripCFrame(cfId)
	expectEq(lenId, 13, "identity CFrame byte size")
	assertCFrameClose(decId, cfId, 1e-5, "identity")

	-- Mode 1: All 24 axis-aligned orthogonal rotations (14 bytes each, except identity which is 13)
	local halfPi = math.pi / 2
	local axisCount = 0
	local seenMatrices: { [string]: boolean } = {}
	for rx = 0, 3 do
		for ry = 0, 3 do
			for rz = 0, 3 do
				local cf = CFrame.new(1, 2, 3) * CFrame.fromEulerAnglesXYZ(rx * halfPi, ry * halfPi, rz * halfPi)
				local _, _, _, r00, r01, r02, r10, r11, r12, r20, r21, r22 = cf:GetComponents()
				local key = string.format(
					"%d,%d,%d,%d,%d,%d,%d,%d,%d",
					math.round(r00),
					math.round(r01),
					math.round(r02),
					math.round(r10),
					math.round(r11),
					math.round(r12),
					math.round(r20),
					math.round(r21),
					math.round(r22)
				)
				if not seenMatrices[key] then
					seenMatrices[key] = true
					axisCount += 1
					local dec, len = roundTripCFrame(cf)
					expect(len == 13 or len == 14, `axis-aligned CFrame #{axisCount} should be 13 or 14 bytes, got {len}`)
					assertCFrameClose(dec, cf, 1e-5, `axis-aligned #{axisCount}`)
				end
			end
		end
	end
	expectEq(axisCount, 24, "tested all 24 axis-aligned rotation matrices")

	-- Mode 2: Arbitrary orthonormal rotations (25 bytes), including near-pi and exact-pi
	local arbitraryCases = {
		CFrame.new(3, -7, 19) * CFrame.fromEulerAnglesXYZ(0.37, -1.23, 2.41),
		CFrame.new(-50, 0, 25) * CFrame.fromAxisAngle(roblox.Vector3.new(1, 2, 3).Unit, math.pi),
		CFrame.new(0, 10, 0) * CFrame.fromAxisAngle(roblox.Vector3.new(0, 1, 0), math.pi - 1e-4),
		CFrame.new(4, 5, 6) * CFrame.fromAxisAngle(roblox.Vector3.new(1, 0, 0), 1e-4),
	}
	for idx, cf in ipairs(arbitraryCases) do
		local dec, len = roundTripCFrame(cf)
		expectEq(len, 25, `arbitrary CFrame #{idx} byte size`)
		assertCFrameClose(dec, cf, 2e-4, `arbitrary #{idx}`)
	end

	-- Mode 3: Non-orthonormal / skewed / scaled CFrame (49 bytes, lossless fallback)
	local skewed = CFrame.new(5, 6, 7, 2, 0.5, 0, 0, 3, 0.25, 0.1, 0, 1.5)
	local decSkew, lenSkew = roundTripCFrame(skewed)
	expectEq(lenSkew, 49, "skewed CFrame byte size")
	assertCFrameClose(decSkew, skewed, 1e-5, "skewed")

	-- NaN CFrame rejected
	local okNaN = Codec.encodeDynamic(64, false, function(b, off)
		return Codec.writeCFrame(b, off, CFrame.new(0 / 0, 0, 0), 64)
	end)
	expect(okNaN == false, "CFrame with NaN must be rejected")
end)

test("Codec: all native Roblox datatypes, BrickColor/Enum validation, and scratch exception safety", function()
	installCodecEnv()

	local function rt(writeFn: any, readFn: any, val: any, expectedBytes: number?)
		local ok, buf = Codec.encodeDynamic(128, false, function(b, off)
			return writeFn(b, off, val, 128)
		end)
		expect(ok == true, "encode failed: " .. tostring(buf))
		if expectedBytes ~= nil then
			expectEq(buffer.len(buf), expectedBytes, "encoded byte size")
		end
		local dec, nextOff = readFn(buf, 0)
		expectEq(nextOff, buffer.len(buf), "exact read offset")
		return dec
	end

	local v3 = roblox.Vector3.new(1.5, -2.25, 3.75)
	local dv3 = rt(Codec.writeVector3, Codec.readVector3, v3, 12)
	expect(dv3 == v3, "Vector3 round-trip")

	local v2 = roblox.Vector2.new(-10.5, 42.25)
	local dv2 = rt(Codec.writeVector2, Codec.readVector2, v2, 8)
	expect(dv2 == v2, "Vector2 round-trip")

	local v3i = roblox.Vector3int16.new(-32000, 0, 32000)
	local dv3i = rt(Codec.writeVector3int16, Codec.readVector3int16, v3i, 6)
	expect(dv3i == v3i, "Vector3int16 round-trip")

	local v2i = roblox.Vector2int16.new(-1234, 5678)
	local dv2i = rt(Codec.writeVector2int16, Codec.readVector2int16, v2i, 4)
	expect(dv2i == v2i, "Vector2int16 round-trip")

	local c3 = roblox.Color3.new(0.25, 0.5, 0.75)
	local dc3 = rt(Codec.writeColor3, Codec.readColor3, c3, 12)
	expectNear(dc3.R, c3.R, 1e-6, "Color3.R")
	expectNear(dc3.G, c3.G, 1e-6, "Color3.G")
	expectNear(dc3.B, c3.B, 1e-6, "Color3.B")

	local bc = roblox.BrickColor.new(21) -- Bright red
	local dbc = rt(Codec.writeBrickColor, Codec.readBrickColor, bc, 2)
	expectEq(dbc.Number, 21, "BrickColor round-trip")

	-- Invalid BrickColor number (9999 silently falls back to 194 in Roblox -> Codec.readBrickColor must reject!)
	local badBcBuf = buffer.create(2)
	buffer.writeu16(badBcBuf, 0, 9999)
	local okBadBc = pcall(Codec.readBrickColor, badBcBuf, 0)
	expect(okBadBc == false, "invalid BrickColor number 9999 must be rejected")

	local u1 = roblox.UDim.new(0.5, -12)
	local du1 = rt(Codec.writeUDim, Codec.readUDim, u1, 8)
	expectNear(du1.Scale, 0.5, 1e-6, "UDim.Scale")
	expectEq(du1.Offset, -12, "UDim.Offset")

	local u2 = roblox.UDim2.new(0.25, 10, 0.75, -20)
	local du2 = rt(Codec.writeUDim2, Codec.readUDim2, u2, 16)
	expectNear(du2.X.Scale, 0.25, 1e-6, "UDim2.X.Scale")
	expectEq(du2.Y.Offset, -20, "UDim2.Y.Offset")

	local dt = MockDateTime.fromUnixTimestampMillis(1700000000123)
	local ddt = rt(Codec.writeDateTime, Codec.readDateTime, dt, 8)
	expectEq(ddt.UnixTimestampMillis, 1700000000123, "DateTime round-trip")

	local fc = roblox.Faces.new(roblox.Enum.NormalId.Top, roblox.Enum.NormalId.Front, roblox.Enum.NormalId.Right)
	local dfc = rt(Codec.writeFaces, Codec.readFaces, fc, 1)
	expect(dfc.Top and dfc.Front and dfc.Right and not dfc.Bottom and not dfc.Back and not dfc.Left, "Faces round-trip")

	local ax = roblox.Axes.new(roblox.Enum.Axis.X, roblox.Enum.Axis.Z)
	local dax = rt(Codec.writeAxes, Codec.readAxes, ax, 1)
	expect(dax.X and not dax.Y and dax.Z, "Axes round-trip")

	local r3i = roblox.Region3int16.new(roblox.Vector3int16.new(-10, -20, -30), roblox.Vector3int16.new(10, 20, 30))
	local dr3i = rt(Codec.writeRegion3int16, Codec.readRegion3int16, r3i, 12)
	expect(dr3i.Min == r3i.Min and dr3i.Max == r3i.Max, "Region3int16 round-trip")

	-- Enum valid + invalid value + wrong EnumType
	local okEnum, enumBuf = Codec.encodeDynamic(64, false, function(b, off)
		return Codec.writeEnum(b, off, roblox.Enum.KeyCode.E, roblox.Enum.KeyCode, "KeyCode", 64)
	end)
	expect(okEnum == true, "writeEnum KeyCode.E failed")
	local decEnum, eOff = Codec.readEnum(enumBuf, 0, roblox.Enum.KeyCode, "KeyCode")
	expect(decEnum == roblox.Enum.KeyCode.E and eOff == buffer.len(enumBuf), "readEnum KeyCode.E round-trip")

	local okWrongEnum = Codec.encodeDynamic(64, false, function(b, off)
		return Codec.writeEnum(b, off, roblox.Enum.Material.Neon, roblox.Enum.KeyCode, "KeyCode", 64)
	end)
	expect(okWrongEnum == false, "mismatched EnumType must fail")

	local badEnumBuf = buffer.create(5)
	buffer.writeu8(badEnumBuf, 0, 255)
	buffer.writeu32(badEnumBuf, 1, 999999)
	local okBadEnum = pcall(Codec.readEnum, badEnumBuf, 0, roblox.Enum.KeyCode, "KeyCode")
	expect(okBadEnum == false, "unknown Enum value must fail")

	-- Scratch buffer exception safety: throwing __index must NOT wedge scratchInUse
	local bomb = setmetatable({}, {
		__index = function()
			error("boom from __index")
		end,
	})
	local okBomb, errBomb = Codec.encodeDynamic(64, false, function(b, off)
		local _ = bomb.x
		return b, off
	end)
	expect(okBomb == false and string.find(tostring(errBomb), "boom from __index", 1, true) ~= nil, "throwing __index must return error")
	local okAfter, bufAfter = Codec.encodeDynamic(64, false, function(b, off)
		return Codec.writeString(b, off, "recovered", 64)
	end)
	expect(okAfter == true, "scratch buffer must recover cleanly after throw")
	local decAfter = Codec.readString(bufAfter, 0)
	expectEq(decAfter, "recovered", "post-throw round-trip")
end)

-- ============================================================================
-- PART 2: Real Compiler-Generated Schema.luau End-to-End & Fuzz Suite
-- ============================================================================

local TMP_DIR = ".rogrid-codec-spec-tmp"

local function removeDirRecursive(path: string)
	if fs.isDir(path) then
		fs.removeDir(path)
	elseif fs.isFile(path) then
		fs.removeFile(path)
	end
end

local function writeText(path: string, content: string)
	local parts = string.split(path, "/")
	local cur = ""
	for i = 1, #parts - 1 do
		cur = if cur == "" then parts[i] else (cur .. "/" .. parts[i])
		if not fs.isDir(cur) then
			fs.writeDir(cur)
		end
	end
	fs.writeFile(path, content)
end

local function compileTempBufferSchema(): any
	removeDirRecursive(TMP_DIR)
	writeText(
		`{TMP_DIR}/rogrid.toml`,
		[[
[project]
name = "CodecE2E"
[network]
wire = "buffer"
]]
	)
	writeText(
		`{TMP_DIR}/src/shared/Types.luau`,
		[[--!strict
local RoGrid = require("@rogrid")

export type Rarity = "common" | "rare" | "epic"

export type Loadout = {
	id: number,
	name: string,
	rarity: Rarity,
	icon: string?,
	tags: { string },
	stats: { [string]: number },
}

export type FastEntity = {
	id: RoGrid.u16,
	pos: Vector3,
	hp: RoGrid.f32,
	state: "idle" | "run" | "jump",
}

export type PackedState = {
	id: RoGrid.u16,
	alive: boolean,
	crouching: boolean,
	sprinting: boolean,
	note: string?,
	target: BasePart?,
}

export type ArrFirstUnion = { number } | { x: number? }
export type RecFirstUnion = { x: number? } | { number }

export type BaseItem = {
	id: RoGrid.u16,
	name: string,
}

export type Weapon = BaseItem & {
	damage: RoGrid.u16,
}

export type Result<T, E = string> = { ok: true, data: T } | { ok: false, reason: E }

return {}
]]
	)
	writeText(
		`{TMP_DIR}/src/server/Lab.luau`,
		[[--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Lab = {}

Lab.ping = RoGrid.event(function(_player: Player) end)

Lab.aim = RoGrid.unreliable(function(_player: Player, dir: Vector3, cf: CoordinateFrame)
	local _ = dir
	local _2 = cf
end)

Lab.bigUnreliable = RoGrid.unreliable(function(_player: Player, data: string)
	local _ = data
end)

Lab.sendAll = RoGrid.event(function(
	_player: Player,
	b: boolean,
	n: number,
	s: string,
	buf: buffer,
	kc: Enum.KeyCode,
	part: BasePart?,
	icon: Content,
	optRarity: Types.Rarity?
)
	local _ = { b, n, s, buf, kc, part, icon, optRarity }
end)

Lab.zeroSizeArr = RoGrid.event(function(_player: Player, items: { nil })
	local _ = items
end)

Lab.unionOrder = RoGrid.event(function(_player: Player, a: Types.ArrFirstUnion, b: Types.RecFirstUnion)
	local _ = a
	local _2 = b
end)

Lab.getLoadout = RoGrid.request(function(_player: Player, slot: number): Types.Loadout
	return {
		id = slot,
		name = "Kit",
		rarity = "rare",
		icon = nil,
		tags = { "a", "b" },
		stats = { dmg = 42 },
	}
end)

Lab.zeroArgReq = RoGrid.request(function(_player: Player): boolean
	return true
end)

Lab.getPart = RoGrid.request(function(_player: Player, target: BasePart): BasePart
	return target
end)

Lab.arrayAndMap = RoGrid.event(function(_player: Player, nums: { number }, strs: { string }, m: { [string]: number })
	local _ = { nums, strs, m }
end)

Lab.compactNums = RoGrid.event(function(
	_player: Player,
	a: RoGrid.u8,
	b: RoGrid.u16,
	c: RoGrid.u32,
	d: RoGrid.i8,
	e: RoGrid.i16,
	f: RoGrid.i32,
	g: RoGrid.f32
)
	local _ = { a, b, c, d, e, f, g }
end)

Lab.bitpackArgs = RoGrid.unreliable(function(
	_player: Player,
	seq: RoGrid.u32,
	pos: Vector3,
	jump: boolean,
	sprint: boolean
)
	local _ = { seq, pos, jump, sprint }
end)

Lab.bitpackRecord = RoGrid.event(function(_player: Player, state: Types.PackedState)
	local _ = state
end)

Lab.fastArray = RoGrid.unreliable(function(_player: Player, items: { Types.FastEntity })
	local _ = items
end)

Lab.syncCFrames = RoGrid.unreliable(function(_player: Player, frames: { CFrame })
	local _ = frames
end)

return Lab
]]
	)
	writeText(
		`{TMP_DIR}/src/server/Shop.luau`,
		[[--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Shop = {}

Shop.buyWeapon = RoGrid.request(function(_player: Player, weapon: Types.Weapon): Types.Result<Types.Weapon>
	return { ok = true, data = weapon }
end)

return Shop
]]
	)
	writeText(
		`{TMP_DIR}/src/client/Notice.luau`,
		[[--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Notice = {}

Notice.show = RoGrid.event(function(title: string, loadout: Types.Loadout, part: BasePart?)
	local _ = { title, loadout, part }
end)

Notice.pulse = RoGrid.unreliable(function(pos: Vector3)
	local _ = pos
end)

return Notice
]]
	)

	-- Prefer already-built debug binary for speed; fallback to `cargo run`
	local exePath = if process.os == "windows" then "target/debug/rogrid.exe" else "target/debug/rogrid"
	local res
	if fs.isFile(exePath) then
		res = process.exec(exePath, { "check", TMP_DIR })
	else
		res = process.exec("cargo", { "run", "-q", "-p", "rogrid", "--", "check", TMP_DIR })
	end
	if not res.ok then
		error(`rogrid check failed on temp buffer fixture:\nstdout: {res.stdout}\nstderr: {res.stderr}`)
	end

	local schemaSrc = fs.readFile(`{TMP_DIR}/.rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau`)
	local bytecode = luau.compile(schemaSrc, { optimizationLevel = 2, debugLevel = 1 })
	local env = setmetatable({
		require = function(path: string): any
			if path == "./Validators" then
				return Validators
			elseif path == "./Codec" then
				return Codec
			end
			error("unexpected require in Schema.luau: " .. tostring(path))
		end,
	}, { __index = _G })
	local chunk = luau.load(bytecode, { debugName = "GeneratedBufferSchema", environment = env })
	return chunk()
end

local okCompile, generatedSchemaOrErr = pcall(compileTempBufferSchema)
if not okCompile then
	removeDirRecursive(TMP_DIR)
	error("Failed to compile generated buffer schema fixture: " .. tostring(generatedSchemaOrErr))
end
local GeneratedSchema = generatedSchemaOrErr

test("Generated Schema.luau: end-to-end C->S event, unreliable, refs, StreamingEnabled nil, and union parity", function()
	local mock = createMockEnv()
	local alice = mock.addPlayer("Alice", 101)
	mock.setLocalPlayer(alice)
	RoGrid._internal.setEnv(mock)

	RoGrid._internal.initServer(GeneratedSchema)

	local pingCount = 0
	local lastAim: { dir: any, cf: any }? = nil
	local lastAll: { any }? = nil
	local lastUnion: { any }? = nil

	RoGrid._internal.registerServerModule("Lab", {
		ping = RoGrid.event(function(_p: any)
			pingCount += 1
		end),
		aim = RoGrid.unreliable(function(_p: any, dir: any, cf: any)
			lastAim = { dir = dir, cf = cf }
		end),
		bigUnreliable = RoGrid.unreliable(function(_p: any, _data: string) end),
		sendAll = RoGrid.event(function(_p: any, ...: any)
			lastAll = table.pack(...)
		end),
		zeroSizeArr = RoGrid.event(function(_p: any, _items: any) end),
		unionOrder = RoGrid.event(function(_p: any, a: any, b: any)
			lastUnion = { a, b }
		end),
		getLoadout = RoGrid.request(function(_p: any, slot: number)
			return {
				id = slot,
				name = "Starter",
				rarity = "epic",
				icon = "rbxassetid://1",
				tags = { "pvp", "fast" },
				stats = { dmg = 25, crit = 0.5 },
			}
		end),
		zeroArgReq = RoGrid.request(function(_p: any)
			return true
		end),
		getPart = RoGrid.request(function(_p: any, target: any)
			return target
		end),
		arrayAndMap = RoGrid.event(function(_p: any, _nums: any, _strs: any, _m: any) end),
		compactNums = RoGrid.event(function() end),
		bitpackArgs = RoGrid.unreliable(function() end),
		bitpackRecord = RoGrid.event(function() end),
		fastArray = RoGrid.unreliable(function() end),
		syncCFrames = RoGrid.unreliable(function() end),
	}, GeneratedSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(GeneratedSchema)

	-- Zero-arg event
	local pingProxy = RoGrid._internal.createServerEventProxy("Lab", "ping", "event", GeneratedSchema.server.Lab.ping)
	pingProxy.fire()
	mock.Heartbeat:_fire()
	expectEq(pingCount, 1, "zero-arg event delivered")

	-- Unreliable with Vector3 + CFrame
	local aimProxy = RoGrid._internal.createServerEventProxy("Lab", "aim", "unreliable", GeneratedSchema.server.Lab.aim)
	local dir = roblox.Vector3.new(0, 1, 0)
	local cf = roblox.CFrame.new(10, 20, 30) * roblox.CFrame.fromEulerAnglesXYZ(0.2, 0.5, -0.3)
	aimProxy.fire(dir, cf)
	expect(lastAim ~= nil and lastAim.dir == dir, "aim Vector3 delivered")
	local aimRemote = mock.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("Server"):FindFirstChild("Lab::aim")
	expectEq(buffer.len(aimRemote._lastServerArgs[1]), 12 + 25, "Vector3(12) + orthonormal CFrame(25) = 37 bytes")

	-- Mixed types + refs + optional Instance + Content + Enum + optional string-literal union
	local sendAllProxy = RoGrid._internal.createServerEventProxy("Lab", "sendAll", "event", GeneratedSchema.server.Lab.sendAll)
	local part = mock.InstanceNew("Part")
	local contentRef = { __mockType = "Content", Uri = "rbxassetid://99" }
	local payloadBuf = buffer.fromstring("hello-buf")
	sendAllProxy.fire(true, 123.5, "hi", payloadBuf, roblox.Enum.KeyCode.Space, part, contentRef, "rare")
	mock.Heartbeat:_fire()
	expect(lastAll ~= nil, "sendAll delivered")
	expectEq(lastAll[1], true, "bool")
	expectEq(lastAll[2], 123.5, "number")
	expectEq(lastAll[3], "hi", "string")
	expectEq(buffer.tostring(lastAll[4]), "hello-buf", "buffer")
	expect(lastAll[5] == roblox.Enum.KeyCode.Space, "Enum.KeyCode")
	expect(lastAll[6] == part, "BasePart ref")
	expect(lastAll[7] == contentRef, "Content ref")
	expectEq(lastAll[8], "rare", "optional union")

	-- Optional Instance = nil AND Optional(Union) = nil
	sendAllProxy.fire(false, -1, "", buffer.create(0), roblox.Enum.KeyCode.E, nil, contentRef, nil)
	mock.Heartbeat:_fire()
	expect(lastAll[6] == nil and lastAll[8] == nil, "nil optionals round-trip")

	-- StreamingEnabled parity: Optional(Instance) wire flag=1 with streamed-out nil ref decodes cleanly as nil!
	local okEnc, encodedBuf, encodedRefs, encodedRc = GeneratedSchema.server.Lab.sendAll.encodeArgs(
		true,
		7,
		"streamed",
		buffer.create(0),
		roblox.Enum.KeyCode.E,
		part,
		contentRef,
		nil
	)
	expect(okEnc == true and encodedRc == 2, "expected 2 trailing refs (part, contentRef)")
	local decOk, decErr, _, _, _, _, _, decPart, decContent =
		GeneratedSchema.server.Lab.sendAll.decodeArgs(encodedBuf, nil, encodedRefs[2])
	expect(decOk == true, "streamed-out Optional(Instance) nil ref must decode cleanly: " .. tostring(decErr))
	expect(decPart == nil and decContent == contentRef, "streamed-out part decoded as nil while Content preserved")

	-- Union declaration-order parity for `{}`
	local unionProxy = RoGrid._internal.createServerEventProxy("Lab", "unionOrder", "event", GeneratedSchema.server.Lab.unionOrder)
	unionProxy.fire({}, {})
	mock.Heartbeat:_fire()
	expect(lastUnion ~= nil and type(lastUnion[1]) == "table" and type(lastUnion[2]) == "table", "empty table union parity")

	-- Unreliable Studio send warning when payload >= 850 bytes
	local warnsBefore = #mock.warnings
	local bigUnrel = RoGrid._internal.createServerEventProxy("Lab", "bigUnreliable", "unreliable", GeneratedSchema.server.Lab.bigUnreliable)
	bigUnrel.fire(string.rep("x", 900))
	expect(#mock.warnings > warnsBefore, "expected Studio warning for >=850B unreliable send")

	-- Oversized >1024B unreliable send throws cleanly on client proxy
	local okOver = pcall(bigUnrel.fire, string.rep("x", 1100))
	expect(okOver == false, "oversized unreliable send must error")

	RoGrid._internal.resetEnv()
end)

test("Generated Schema.luau: buffer requests (ok, zero-arg, Instance ref reply, checks, errors, corrupt reply)", function()
	local mock = createMockEnv()
	local alice = mock.addPlayer("Alice", 201)
	mock.setLocalPlayer(alice)
	RoGrid._internal.setEnv(mock)

	RoGrid._internal.initServer(GeneratedSchema)

	local rejectNext = false
	local throwNext = false
	local badReturnNext = false

	RoGrid._internal.registerServerModule("Lab", {
		ping = RoGrid.event(function() end),
		aim = RoGrid.unreliable(function() end),
		bigUnreliable = RoGrid.unreliable(function() end),
		sendAll = RoGrid.event(function() end),
		zeroSizeArr = RoGrid.event(function() end),
		unionOrder = RoGrid.event(function() end),
		getLoadout = RoGrid.request(function(_p: any, slot: number)
			if throwNext then
				error("secret db password")
			end
			if badReturnNext then
				return { id = "wrong-type" } :: any
			end
			return {
				id = slot,
				name = "Kit-" .. tostring(slot),
				rarity = "rare",
				icon = nil,
				tags = { "t1" },
				stats = { atk = 99 },
			}
		end, {
			checks = {
				function(_p: any, _ep: any)
					if rejectNext then
						return false, "Cooldown active"
					end
					return true
				end,
			},
		}),
		zeroArgReq = RoGrid.request(function(_p: any)
			return true
		end),
		getPart = RoGrid.request(function(_p: any, target: any)
			return target
		end),
		arrayAndMap = RoGrid.event(function() end),
		compactNums = RoGrid.event(function() end),
		bitpackArgs = RoGrid.unreliable(function() end),
		bitpackRecord = RoGrid.event(function() end),
		fastArray = RoGrid.unreliable(function() end),
		syncCFrames = RoGrid.unreliable(function() end),
	}, GeneratedSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(GeneratedSchema)

	local loadoutProxy = RoGrid._internal.createServerRequestProxy("Lab", "getLoadout", GeneratedSchema.server.Lab.getLoadout)
	local zeroProxy = RoGrid._internal.createServerRequestProxy("Lab", "zeroArgReq", GeneratedSchema.server.Lab.zeroArgReq)
	local partProxy = RoGrid._internal.createServerRequestProxy("Lab", "getPart", GeneratedSchema.server.Lab.getPart)

	local function invokeFlush(fn: (...any) -> any, ...: any): (boolean, any)
		local done = false
		local okRes = false
		local outVal: any = nil
		local args = table.pack(...)
		mock.task.spawn(function()
			okRes, outVal = pcall(fn, table.unpack(args, 1, args.n))
			done = true
		end)
		-- 1st Heartbeat flushes client request -> server runs handler & queues reply; 2nd Heartbeat flushes reply!
		if not done then
			mock.Heartbeat:_fire()
		end
		if not done then
			mock.Heartbeat:_fire()
		end
		expect(done == true, "batched invoke did not complete within 2 Heartbeat flushes")
		return okRes, outVal
	end

	-- Normal struct request + reply
	local okL, res = invokeFlush(loadoutProxy.invoke, 3)
	expect(okL == true, "loadout invoke ok: " .. tostring(res))
	expectEq(res.id, 3, "loadout.id")
	expectEq(res.name, "Kit-3", "loadout.name")
	expectEq(res.rarity, "rare", "loadout.rarity")
	expectEq(res.tags[1], "t1", "loadout.tags[1]")
	expectEq(res.stats.atk, 99, "loadout.stats.atk")

	-- Zero-arg request
	local okZ, zVal = invokeFlush(zeroProxy.invoke)
	expect(okZ == true and zVal == true, "zeroArgReq reply")

	-- Instance ref in both request args AND reply!
	local p1 = mock.InstanceNew("Part")
	p1.Name = "HeroPart"
	local okP, gotPart = invokeFlush(partProxy.invoke, p1)
	expect(okP == true and gotPart == p1, "getPart returned same Instance ref")

	-- Check rejection
	rejectNext = true
	local okRej, errRej = invokeFlush(loadoutProxy.invoke, 1)
	rejectNext = false
	expect(okRej == false and string.find(tostring(errRej), "Cooldown active", 1, true) ~= nil, "check rejection reason")

	-- Handler error -> sanitized "Internal server error"
	throwNext = true
	local okThrow, errThrow = invokeFlush(loadoutProxy.invoke, 1)
	throwNext = false
	expect(okThrow == false and string.find(tostring(errThrow), "Internal server error", 1, true) ~= nil, "handler throw sanitized")
	expect(string.find(tostring(errThrow), "secret", 1, true) == nil, "no error leak")

	-- Invalid return -> sanitized "Internal server error"
	badReturnNext = true
	local okBadRet, errBadRet = invokeFlush(loadoutProxy.invoke, 1)
	badReturnNext = false
	expect(okBadRet == false and string.find(tostring(errBadRet), "Internal server error", 1, true) ~= nil, "bad return sanitized")

	-- Client-side encode failure throws synchronously
	local okBadArg = pcall(loadoutProxy.invoke, "not-a-number" :: any)
	expect(okBadArg == false, "bad request arg must fail synchronously on client")

	-- Corrupt server reply must reject `invoke()` cleanly (never hang!)
	local reliableRemote = mock.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("__RoGridReliable")
	local origFireServer = reliableRemote.FireServer
	local zeroReplyId = GeneratedSchema.server.Lab.zeroArgReq.replyBatchId
	reliableRemote.FireServer = function(self: any, rawBuf: any)
		-- rawBuf = [epId (1B)][reqId (1B)]
		local okId, reqId = Codec.readU32CompactAt(rawBuf, 1, buffer.len(rawBuf))
		expect(okId == true, "client sent valid batched request header")
		-- Send corrupt status=1 batched reply: [replyBatchId][128 + reqId][bad bool byte = 99]
		local corruptReply = buffer.create(3)
		buffer.writeu8(corruptReply, 0, zeroReplyId)
		buffer.writeu8(corruptReply, 1, 128 + reqId)
		buffer.writeu8(corruptReply, 2, 99)
		self.OnClientEvent:_fire(corruptReply)
	end
	local okCorrupt, errCorrupt = invokeFlush(zeroProxy.invoke)
	reliableRemote.FireServer = origFireServer
	expect(
		okCorrupt == false and string.find(tostring(errCorrupt), "Invalid reply payload", 1, true) ~= nil,
		"corrupt reply must reject invoke cleanly: " .. tostring(errCorrupt)
	)

	RoGrid._internal.resetEnv()
end)

test("Generated Schema.luau: S->C encode-once broadcasts & Inspector exact byte reporting", function()
	local mock = createMockEnv()
	local alice = mock.addPlayer("Alice", 301)
	local bob = mock.addPlayer("Bob", 302)
	mock.setLocalPlayer(alice)
	RoGrid._internal.setEnv(mock)

	RoGrid._internal.initServer(GeneratedSchema)
	local inspector = RoGrid._internal.attachInspector(Inspector, {
		projectName = "CodecE2E",
		buildId = 1,
		revision = GeneratedSchema.revision,
	})
	expect(inspector ~= nil, "inspector attached")

	RoGrid._internal.registerServerModule("Lab", {
		ping = RoGrid.event(function() end),
		aim = RoGrid.unreliable(function() end),
		bigUnreliable = RoGrid.unreliable(function() end),
		sendAll = RoGrid.event(function() end),
		zeroSizeArr = RoGrid.event(function() end),
		unionOrder = RoGrid.event(function() end),
		getLoadout = RoGrid.request(function(_p: any, slot: number)
			return { id = slot, name = "A", rarity = "common", icon = nil, tags = {}, stats = {} }
		end),
		zeroArgReq = RoGrid.request(function()
			return true
		end),
		getPart = RoGrid.request(function(_p: any, target: any)
			return target
		end),
		arrayAndMap = RoGrid.event(function() end),
		compactNums = RoGrid.event(function() end),
		bitpackArgs = RoGrid.unreliable(function() end),
		bitpackRecord = RoGrid.event(function() end),
		fastArray = RoGrid.unreliable(function() end),
		syncCFrames = RoGrid.unreliable(function() end),
	}, GeneratedSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(GeneratedSchema)

	local receivedShow: { any }? = nil
	local receivedPulse: any = nil
	RoGrid._internal.registerClientModule("Notice", {
		show = RoGrid.event(function(title: string, loadout: any, part: any)
			receivedShow = { title, loadout, part }
		end),
		pulse = RoGrid.unreliable(function(pos: any)
			receivedPulse = pos
		end),
	}, GeneratedSchema)

	local showProxy = RoGrid._internal.createClientEventProxy("Notice", "show", "event", GeneratedSchema.client.Notice.show)
	local pulseProxy = RoGrid._internal.createClientEventProxy("Notice", "pulse", "unreliable", GeneratedSchema.client.Notice.pulse)

	local loadout = {
		id = 7,
		name = "Gold",
		rarity = "epic",
		icon = nil,
		tags = { "vip" },
		stats = { power = 50 },
	}
	local part = mock.InstanceNew("Part")
	showProxy.fireAll("Hello", loadout, part)
	mock.Heartbeat:_fire()
	expect(receivedShow ~= nil and receivedShow[1] == "Hello" and receivedShow[2].id == 7 and receivedShow[3] == part, "S->C fireAll decoded")

	-- Encode-once guarantee: invalid broadcast payload throws BEFORE any player is sent a packet!
	local reliableRemote = mock.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("__RoGridReliable")
	local countBefore = reliableRemote._s2cCount
	local okBadList = pcall(showProxy.fireList, { alice, bob }, 12345 :: any, loadout, nil)
	mock.Heartbeat:_fire()
	expect(okBadList == false, "invalid fireList payload must throw")
	expectEq(reliableRemote._s2cCount, countBefore, "zero FireClient calls on encode error")

	-- S->C unreliable exact wire bytes (Vector3 = 12 bytes)
	pulseProxy.fire(alice, roblox.Vector3.new(1, 2, 3))
	expect(receivedPulse == roblox.Vector3.new(1, 2, 3), "S->C pulse decoded")

	-- C->S unreliable burst + exact wire bytes (Vector3 12 + identity CFrame 13 = 25 bytes)
	local aimProxy = RoGrid._internal.createServerEventProxy("Lab", "aim", "unreliable", GeneratedSchema.server.Lab.aim)
	for _ = 1, 10 do
		aimProxy.fire(roblox.Vector3.new(1, 0, 0), roblox.CFrame.new(0, 5, 0))
	end

	-- C->S corrupt buffer arrives -> Inspector records "invalid" with raw buffer preview & exact bytes
	local aimRemote = mock.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("Server"):FindFirstChild("Lab::aim")
	local corrupt = buffer.fromstring("BAD!")
	aimRemote.OnServerEvent:_fire(alice, corrupt)

	local drained = inspector.drain(0)
	local sawPulse12 = false
	local sawAim25 = false
	local sawAimAgg25 = false
	local sawAimInvalid = false
	for _, ev in ipairs(drained.events) do
		if ev.endpoint == "Notice::pulse" and ev.approxBytes == 12 then
			sawPulse12 = true
		elseif ev.endpoint == "Lab::aim" and ev.outcome == "ok" and not ev.aggregated and ev.approxBytes == 25 then
			sawAim25 = true
		elseif ev.endpoint == "Lab::aim" and ev.outcome == "ok" and ev.aggregated and ev.approxBytes == 25 then
			sawAimAgg25 = true
		elseif ev.endpoint == "Lab::aim" and ev.outcome == "invalid" and ev.approxBytes == 4 then
			expect(type(ev.args) == "table" and type(ev.args[1]) == "table" and ev.args[1].t == "buffer", "invalid event should log raw buffer preview")
			sawAimInvalid = true
		end
	end
	expect(sawPulse12, "Inspector must report exact 12 wire bytes for Notice::pulse")
	expect(sawAim25, "Inspector must report exact 25 wire bytes for discrete Lab::aim")
	expect(sawAimAgg25, "Inspector must report exact 25 wire bytes for burst-aggregated Lab::aim")
	expect(sawAimInvalid, "Inspector must report invalid Lab::aim with 4 exact bytes and buffer preview")

	RoGrid._internal.resetEnv()
end)

test("Adversarial & fuzz testing on real generated decodeArgs / decodeReturn", function()
	installCodecEnv()

	-- 1. Truncated prefixes & trailing garbage on real encoded packets
	local loadout = {
		id = 42,
		name = "Shield",
		rarity = "epic",
		icon = "icon",
		tags = { "heavy", "armor" },
		stats = { def = 100, wt = 12.5 },
	}
	local okS, showBuf = GeneratedSchema.client.Notice.show.encodeArgs("Title", loadout, nil)
	expect(okS == true, "encode Notice.show failed")
	local fullLen = buffer.len(showBuf)
	for cut = 0, fullLen - 1 do
		local trunc = buffer.create(cut)
		if cut > 0 then
			buffer.copy(trunc, 0, showBuf, 0, cut)
		end
		local ok = GeneratedSchema.client.Notice.show.decodeArgs(trunc)
		expect(ok == false, `truncated prefix {cut}/{fullLen} must be rejected`)
	end
	local trailing = buffer.create(fullLen + 1)
	buffer.copy(trailing, 0, showBuf, 0, fullLen)
	buffer.writeu8(trailing, fullLen, 0)
	local okTrail = GeneratedSchema.client.Notice.show.decodeArgs(trailing)
	expect(okTrail == false, "trailing extra byte must be rejected")

	-- 2. Allocation-bomb counts (65535 & 1M elements on Array<number>, Array<string>, Map, and Array<nil> zero-size budget!)
	local bombBuf = buffer.create(3)
	buffer.writeu8(bombBuf, 0, 254)
	buffer.writeu16(bombBuf, 1, 65535)
	local okBombArr = GeneratedSchema.server.Lab.arrayAndMap.decodeArgs(bombBuf)
	expect(okBombArr == false, "65535-element array bomb must be rejected")

	local okBombZero = GeneratedSchema.server.Lab.zeroSizeArr.decodeArgs(bombBuf)
	expect(okBombZero == false, "65535-element zero-size Array<nil> bomb must be rejected by budget")

	local bomb32 = buffer.create(5)
	buffer.writeu8(bomb32, 0, 255)
	buffer.writeu32(bomb32, 1, 1000000)
	expect(GeneratedSchema.server.Lab.arrayAndMap.decodeArgs(bomb32) == false, "1M-element u32 array bomb must be rejected")
	expect(GeneratedSchema.server.Lab.zeroSizeArr.decodeArgs(bomb32) == false, "1M-element u32 zero-size bomb must be rejected")

	-- 3. NaN / +Inf / -Inf injected into f64 slot
	local nanBuf = buffer.create(8)
	buffer.writef64(nanBuf, 0, 0 / 0)
	local okNaN = GeneratedSchema.server.Lab.getLoadout.decodeArgs(nanBuf, 0)
	expect(okNaN == false, "NaN in f64 must be rejected")
	buffer.writef64(nanBuf, 0, math.huge)
	local okInf = GeneratedSchema.server.Lab.getLoadout.decodeArgs(nanBuf, 0)
	expect(okInf == false, "+Inf in f64 must be rejected")

	-- 4. Wrong Instance class & extra trailing non-nil refs
	local okPart, partBuf = GeneratedSchema.server.Lab.getPart.encodeArgs({
		__mockType = "Instance",
		ClassName = "Part",
		IsA = function(_self: any, c: string)
			return c == "BasePart" or c == "Instance"
		end,
	})
	expect(okPart == true, "encode getPart failed")
	local wrongInst = {
		__mockType = "Instance",
		ClassName = "Folder",
		IsA = function(_self: any, c: string)
			return c == "Folder" or c == "Instance"
		end,
	}
	local okWrongCls = GeneratedSchema.server.Lab.getPart.decodeArgs(partBuf, 0, wrongInst)
	expect(okWrongCls == false, "wrong Instance class ref must be rejected")
	local okExtraRef = GeneratedSchema.server.Lab.getPart.decodeArgs(partBuf, 0, {
		__mockType = "Instance",
		ClassName = "Part",
		IsA = function()
			return true
		end,
	}, "unexpected-extra")
	expect(okExtraRef == false, "extra trailing non-nil ref must be rejected")

	-- 5. 500 deterministic PRNG fuzz buffers across multiple generated decoders
	local seed = 0x5EED1234
	local function nextByte(): number
		seed = bit32.band(seed * 1664525 + 1013904223, 0xFFFFFFFF)
		return bit32.rshift(seed, 24)
	end

	local decoders = {
		function(b: buffer)
			return GeneratedSchema.server.Lab.aim.decodeArgs(b)
		end,
		function(b: buffer)
			return GeneratedSchema.server.Lab.arrayAndMap.decodeArgs(b)
		end,
		function(b: buffer)
			return GeneratedSchema.server.Lab.zeroSizeArr.decodeArgs(b)
		end,
		function(b: buffer)
			return GeneratedSchema.server.Lab.unionOrder.decodeArgs(b)
		end,
		function(b: buffer)
			return GeneratedSchema.client.Notice.show.decodeArgs(b)
		end,
		function(b: buffer)
			return GeneratedSchema.server.Lab.getLoadout.decodeReturn(b, 0)
		end,
		function(b: buffer)
			return GeneratedSchema.server.Lab.compactNums.decodeArgs(b)
		end,
		function(b: buffer)
			return GeneratedSchema.server.Lab.bitpackArgs.decodeArgs(b)
		end,
		function(b: buffer)
			return GeneratedSchema.server.Lab.bitpackRecord.decodeArgs(b)
		end,
		function(b: buffer)
			return GeneratedSchema.server.Lab.fastArray.decodeArgs(b)
		end,
	}

	for iter = 1, 500 do
		local sz = nextByte() % 48
		local b = buffer.create(sz)
		for i = 0, sz - 1 do
			buffer.writeu8(b, i, nextByte())
		end
		local dec = decoders[(iter % #decoders) + 1]
		local callOk, resOk = pcall(dec, b)
		expect(callOk == true, `fuzz iter {iter} threw uncaught error`)
		expect(type(resOk) == "boolean", `fuzz iter {iter} must return boolean status`)
	end
end)

test("Compact numeric types (u8..f32), boolean/optional bitpacking, and inlined fixed-record arrays", function()
	-- 1. Standard Validators.u8..f32 exact boundary checks
	expect((Validators.u8(0)) == true and (Validators.u8(255)) == true, "Validators.u8 bounds")
	expect((Validators.u8(-1)) == false and (Validators.u8(256)) == false and (Validators.u8(1.5)) == false, "Validators.u8 rejects out of range/fractional")
	expect((Validators.u16(0)) == true and (Validators.u16(65535)) == true and (Validators.u16(65536)) == false, "Validators.u16 bounds")
	expect((Validators.u32(0)) == true and (Validators.u32(4294967295)) == true and (Validators.u32(-1)) == false, "Validators.u32 bounds")
	expect((Validators.i8(-128)) == true and (Validators.i8(127)) == true and (Validators.i8(128)) == false, "Validators.i8 bounds")
	expect((Validators.i16(-32768)) == true and (Validators.i16(32767)) == true and (Validators.i16(-32769)) == false, "Validators.i16 bounds")
	expect((Validators.i32(-2147483648)) == true and (Validators.i32(2147483647)) == true, "Validators.i32 bounds")
	expect((Validators.f32(1.5)) == true and (Validators.f32(0 / 0)) == false and (Validators.f32(1e39)) == false, "Validators.f32 bounds")
	for _, k in { "u8", "u16", "u32", "i8", "i16", "i32", "f32" } do
		expect((RoGrid.Validators :: any)[k] == (Validators :: any)[k], `RoGrid.Validators.{k} must be exported`)
	end

	-- 2. Compact numeric codec exact wire size (1+2+4+1+2+4+4 = 18 B) & round-trip
	local okC, bufC = GeneratedSchema.server.Lab.compactNums.encodeArgs(255, 65535, 4294967295, -128, -32768, -2147483648, 12.5)
	expect(okC == true, "compactNums encode failed")
	expectEq(buffer.len(bufC), 18, "compactNums exact wire bytes")
	local okD, _, d1, d2, d3, d4, d5, d6, d7 = GeneratedSchema.server.Lab.compactNums.decodeArgs(bufC)
	expect(okD == true, "compactNums decode failed")
	expectEq(d1, 255, "u8 round-trip")
	expectEq(d2, 65535, "u16 round-trip")
	expectEq(d3, 4294967295, "u32 round-trip")
	expectEq(d4, -128, "i8 round-trip")
	expectEq(d5, -32768, "i16 round-trip")
	expectEq(d6, -2147483648, "i32 round-trip")
	expectEq(d7, 12.5, "f32 round-trip")

	-- Out-of-range / fractional rejected on encode
	expect((GeneratedSchema.server.Lab.compactNums.encodeArgs(256, 0, 0, 0, 0, 0, 0)) == false, "u8 > 255 rejected")
	expect((GeneratedSchema.server.Lab.compactNums.encodeArgs(1.25, 0, 0, 0, 0, 0, 0)) == false, "u8 fractional rejected")
	expect((GeneratedSchema.server.Lab.compactNums.encodeArgs(0, 0, 0, -129, 0, 0, 0)) == false, "i8 < -128 rejected")
	expect((GeneratedSchema.server.Lab.compactNums.encodeArgs(0, 0, 0, 0, 0, 0, 1e39)) == false, "f32 overflow rejected")

	-- Forged NaN f32 rejected on decode
	local nanBuf = buffer.create(18)
	buffer.copy(nanBuf, 0, bufC, 0, 18)
	buffer.writeu32(nanBuf, 14, 0x7FC00000) -- quiet NaN
	expect((GeneratedSchema.server.Lab.compactNums.decodeArgs(nanBuf)) == false, "forged f32 NaN rejected on decode")

	-- 3. Bitpacked top-level booleans (1B mask + 4B u32 + 12B Vector3 = 17 B)
	local pos = roblox.Vector3.new(10, 5, -3)
	local okBp, bufBp = GeneratedSchema.server.Lab.bitpackArgs.encodeArgs(42, pos, true, false)
	expect(okBp == true, "bitpackArgs encode failed")
	expectEq(buffer.len(bufBp), 17, "bitpackArgs exact wire bytes (booleans packed into 1 byte)")
	local okBpD, _, seqD, posD, jD, sD = GeneratedSchema.server.Lab.bitpackArgs.decodeArgs(bufBp)
	expect(okBpD == true, "bitpackArgs decode failed")
	expectEq(seqD, 42, "bitpackArgs seq")
	expect(posD == pos, "bitpackArgs pos")
	expectEq(jD, true, "bitpackArgs jump")
	expectEq(sD, false, "bitpackArgs sprint")

	-- Tampered unused high bits in boolean bitmask rejected
	local badMask = buffer.create(17)
	buffer.copy(badMask, 0, bufBp, 0, 17)
	buffer.writeu8(badMask, 0, bit32.bor(buffer.readu8(badMask, 0), 0x80))
	expect((GeneratedSchema.server.Lab.bitpackArgs.decodeArgs(badMask)) == false, "tampered unused boolean mask bit rejected")

	-- 4. Bitpacked record (3 bools + 2 optionals packed into 1 mask byte + 2B u16 = 3B when optionals are nil!)
	local okPr, bufPr, refsPr, rcPr = GeneratedSchema.server.Lab.bitpackRecord.encodeArgs({
		id = 7,
		alive = true,
		crouching = false,
		sprinting = true,
		note = nil,
		target = nil,
	})
	expect(okPr == true, "bitpackRecord encode (nil optionals) failed")
	expectEq(buffer.len(bufPr), 3, "bitpackRecord exact bytes (1B mask + 2B u16)")
	expectEq(rcPr, 0, "bitpackRecord 0 refs when target nil")
	local okPrD, _, recD = GeneratedSchema.server.Lab.bitpackRecord.decodeArgs(bufPr)
	expect(okPrD == true, "bitpackRecord decode failed")
	expectEq(recD.id, 7, "bitpackRecord id")
	expectEq(recD.alive, true, "bitpackRecord alive")
	expectEq(recD.crouching, false, "bitpackRecord crouching")
	expectEq(recD.sprinting, true, "bitpackRecord sprinting")
	expectEq(recD.note, nil, "bitpackRecord note nil")
	expectEq(recD.target, nil, "bitpackRecord target nil")

	-- StreamingEnabled parity on bitpacked Optional(BasePart): flag bit = 1 + nil ref decodes cleanly as nil
	local mockPart = {
		__mockType = "Instance",
		ClassName = "Part",
		IsA = function(_self: any, c: string)
			return c == "BasePart" or c == "Instance"
		end,
	}
	local okPr2, bufPr2, refsPr2, rcPr2 = GeneratedSchema.server.Lab.bitpackRecord.encodeArgs({
		id = 9,
		alive = false,
		crouching = true,
		sprinting = false,
		note = "hi",
		target = mockPart,
	})
	expect(okPr2 == true and rcPr2 == 1 and refsPr2 ~= nil and refsPr2[1] == mockPart, "bitpackRecord encode with ref")
	local okStreamD, _, recStream = GeneratedSchema.server.Lab.bitpackRecord.decodeArgs(bufPr2, nil)
	expect(okStreamD == true and recStream.note == "hi" and recStream.target == nil, "bitpackRecord StreamingEnabled nil ref parity")

	-- Extra key rejected on bitpacked record
	expect(
		(GeneratedSchema.server.Lab.bitpackRecord.encodeArgs({
			id = 1,
			alive = true,
			crouching = false,
			sprinting = false,
			rogue = 123,
		})) == false,
		"extra key rejected on bitpacked record"
	)

	-- 5. Fast inlined fixed-record array (1B count + 2 * 19B = 39 B)
	local okFa, bufFa = GeneratedSchema.server.Lab.fastArray.encodeArgs({
		{ id = 10, pos = roblox.Vector3.new(1, 2, 3), hp = 99.5, state = "run" },
		{ id = 11, pos = roblox.Vector3.new(-4, 5, 6), hp = 50.0, state = "jump" },
	})
	expect(okFa == true, "fastArray encode failed")
	expectEq(buffer.len(bufFa), 1 + 2 * 19, "fastArray exact wire size")
	local okFaD, _, arrD = GeneratedSchema.server.Lab.fastArray.decodeArgs(bufFa)
	expect(okFaD == true and #arrD == 2, "fastArray decode failed")
	expectEq(arrD[1].id, 10, "fastArray[1].id")
	expectEq(arrD[1].hp, 99.5, "fastArray[1].hp")
	expectEq(arrD[1].state, "run", "fastArray[1].state")
	expectEq(arrD[2].id, 11, "fastArray[2].id")
	expectEq(arrD[2].state, "jump", "fastArray[2].state")

	-- Extra key inside array element rejected
	expect(
		(GeneratedSchema.server.Lab.fastArray.encodeArgs({
			{ id = 10, pos = roblox.Vector3.new(1, 2, 3), hp = 99.5, state = "run", extra = true },
		})) == false,
		"extra key inside fastArray element rejected"
	)
end)

test("Codec & Schema: uniform CFrame arrays, folded reply headers, 1-pass >=254 maps, and small-union bitpacking", function()
	installCodecEnv()
	local CFrame = roblox.CFrame
	local Vector3 = roblox.Vector3

	local function assertCFClose(a: any, b: any, eps: number, label: string)
		local ax, ay, az, ar00, ar01, ar02, ar10, ar11, ar12, ar20, ar21, ar22 = a:GetComponents()
		local bx, by, bz, br00, br01, br02, br10, br11, br12, br20, br21, br22 = b:GetComponents()
		local ac = { ax, ay, az, ar00, ar01, ar02, ar10, ar11, ar12, ar20, ar21, ar22 }
		local bc = { bx, by, bz, br00, br01, br02, br10, br11, br12, br20, br21, br22 }
		for i = 1, 12 do
			expectNear(ac[i], bc[i], eps, `{label}[{i}]`)
		end
	end

	-- 1. Uniform Mode 2 CFrame array (5 rotated CFrames -> 1B len + 1B mode + 5 * 24B = 122B)
	local rotFrames = {}
	for i = 1, 5 do
		rotFrames[i] = CFrame.new(i * 3, -i * 2, i * 0.5) * CFrame.Angles(i * 0.4, i * 0.7, -i * 0.3)
	end
	local okR, bufR = GeneratedSchema.server.Lab.syncCFrames.encodeArgs(rotFrames)
	expect(okR == true, "syncCFrames rotated encode failed: " .. tostring(bufR))
	expectEq(buffer.len(bufR), 1 + 1 + 5 * 24, "syncCFrames uniform Mode 2 exact bytes")
	local okRD, _, decRot = GeneratedSchema.server.Lab.syncCFrames.decodeArgs(bufR)
	expect(okRD == true and #decRot == 5, "syncCFrames rotated decode failed")
	for i = 1, 5 do
		assertCFClose(rotFrames[i], decRot[i], 2e-4, `rotFrames[{i}]`)
	end

	-- 2. Uniform Mode 0 CFrame array (4 identity CFrames -> 1B len + 1B mode + 4 * 12B = 50B)
	local idFrames = {
		CFrame.new(1, 2, 3),
		CFrame.new(-4, 5, -6),
		CFrame.new(0, 0, 0),
		CFrame.new(100, 200, 300),
	}
	local okI, bufI = GeneratedSchema.server.Lab.syncCFrames.encodeArgs(idFrames)
	expect(okI == true, "syncCFrames identity encode failed")
	expectEq(buffer.len(bufI), 1 + 1 + 4 * 12, "syncCFrames uniform Mode 0 exact bytes")
	local okID, _, decId = GeneratedSchema.server.Lab.syncCFrames.decodeArgs(bufI)
	expect(okID == true and #decId == 4, "syncCFrames identity decode failed")
	for i = 1, 4 do
		assertCFClose(idFrames[i], decId[i], 1e-4, `idFrames[{i}]`)
	end

	-- 3. Mixed Mode 255 CFrame array (identity + axis-aligned + rotated + oblique 180 deg + skewed)
	local mixedFrames = {
		CFrame.new(1, 2, 3),
		CFrame.new(4, 5, 6) * CFrame.Angles(0, math.pi / 2, 0),
		CFrame.new(7, 8, 9) * CFrame.Angles(0.3, 0.9, -0.5),
		CFrame.new(-2, 3, -4) * CFrame.fromAxisAngle(Vector3.new(1, 2, -3).Unit, math.pi),
		CFrame.new(10, 20, 30, 2, 0.1, 0, 0, 3, 0.2, 0, 0, 4),
	}
	local okM, bufM = GeneratedSchema.server.Lab.syncCFrames.encodeArgs(mixedFrames)
	expect(okM == true, "syncCFrames mixed encode failed: " .. tostring(bufM))
	local okMD, _, decMix = GeneratedSchema.server.Lab.syncCFrames.decodeArgs(bufM)
	expect(okMD == true and #decMix == 5, "syncCFrames mixed decode failed")
	for i = 1, 5 do
		assertCFClose(mixedFrames[i], decMix[i], 2e-4, `mixedFrames[{i}]`)
	end

	-- 4. Empty CFrame array & adversarial buffers
	local okE, bufE = GeneratedSchema.server.Lab.syncCFrames.encodeArgs({})
	expect(okE == true and buffer.len(bufE) == 1, "syncCFrames empty encode")
	local okED, _, decEmpty = GeneratedSchema.server.Lab.syncCFrames.decodeArgs(bufE)
	expect(okED == true and #decEmpty == 0, "syncCFrames empty decode")

	local badMode = buffer.create(2)
	buffer.writeu8(badMode, 0, 1)
	buffer.writeu8(badMode, 1, 7)
	expect((GeneratedSchema.server.Lab.syncCFrames.decodeArgs(badMode)) == false, "invalid CFrame array mode rejected")

	local badTrunc = buffer.create(10)
	buffer.writeu8(badTrunc, 0, 1)
	buffer.writeu8(badTrunc, 1, 2)
	expect((GeneratedSchema.server.Lab.syncCFrames.decodeArgs(badTrunc)) == false, "truncated Mode 2 CFrame array rejected")

	local badNaN = buffer.create(26)
	buffer.writeu8(badNaN, 0, 1)
	buffer.writeu8(badNaN, 1, 2)
	buffer.writef32(badNaN, 14, 0 / 0)
	expect((GeneratedSchema.server.Lab.syncCFrames.decodeArgs(badNaN)) == false, "NaN in Mode 2 CFrame array rejected")

	-- 5. Folded 1-byte OK reply header (1..125) vs extended (126+) & malformed reqId 0
	local foldedVoid = Codec.encodeReplyOk(1, nil)
	expectEq(buffer.len(foldedVoid), 1, "folded void OK reply for reqId=1 must be 1 byte")
	expectEq(buffer.readu8(foldedVoid, 0), 129, "folded OK reply byte 0 = 0x80 + 1")

	local pay4 = buffer.create(4)
	buffer.writeu32(pay4, 0, 0x12345678)
	local folded125 = Codec.encodeReplyOk(125, pay4)
	expectEq(buffer.len(folded125), 5, "folded OK reply for reqId=125 must be 1 + 4 bytes")
	local v125, id125, ok125, off125 = Codec.readReplyHeader(folded125)
	expect(v125 == true and id125 == 125 and ok125 == true and off125 == 1, "readReplyHeader folded 125")

	local ext126 = Codec.encodeReplyOk(126, pay4)
	expectEq(buffer.len(ext126), 8, "extended OK reply for reqId=126 must be 4 + 4 bytes")
	local v126, id126, ok126, off126 = Codec.readReplyHeader(ext126)
	expect(v126 == true and id126 == 126 and ok126 == true and off126 == 4, "readReplyHeader extended 126")

	local badZeroExt = buffer.create(4)
	buffer.writeu8(badZeroExt, 0, 254)
	buffer.writeu16(badZeroExt, 1, 0)
	buffer.writeu8(badZeroExt, 3, 1)
	expect((Codec.readReplyHeader(badZeroExt)) == false, "extended reply reqId=0 rejected")

	-- 6. Small-union + optional bitpacking & invalid bit-pattern rejection on Loadout reply
	local loadout = {
		id = 42,
		name = "Blade",
		rarity = "epic",
		icon = nil,
		tags = { "fire" },
		stats = { atk = 99 },
	}
	local okL, replyBuf = GeneratedSchema.server.Lab.getLoadout.encodeReplyOk(7, loadout)
	expect(okL == true, "getLoadout.encodeReplyOk failed: " .. tostring(replyBuf))
	local validL, rIdL, statusL, payOffL = Codec.readReplyHeader(replyBuf)
	expect(validL == true and rIdL == 7 and statusL == true and payOffL == 1, "getLoadout folded 1B reply header")
	local okLD, _, decL = GeneratedSchema.server.Lab.getLoadout.decodeReturn(replyBuf, payOffL)
	expect(okLD == true and decL.rarity == "epic" and decL.icon == nil and decL.stats.atk == 99, "getLoadout decodeReturn")

	-- Tamper 2-bit rarity slot to invalid index 3 (bits 1..2 = 0b11 = 6; only 3 variants: 0, 1, 2)
	local badRarityBuf = buffer.create(buffer.len(replyBuf))
	buffer.copy(badRarityBuf, 0, replyBuf, 0, buffer.len(replyBuf))
	buffer.writeu8(badRarityBuf, payOffL, bit32.bor(buffer.readu8(badRarityBuf, payOffL), 6))
	expect((GeneratedSchema.server.Lab.getLoadout.decodeReturn(badRarityBuf, payOffL)) == false, "invalid packed 2-bit union tag rejected")

	-- Tamper unused high mask bit (bit 3 = 8)
	local badUnusedBit = buffer.create(buffer.len(replyBuf))
	buffer.copy(badUnusedBit, 0, replyBuf, 0, buffer.len(replyBuf))
	buffer.writeu8(badUnusedBit, payOffL, bit32.bor(buffer.readu8(badUnusedBit, payOffL), 8))
	expect((GeneratedSchema.server.Lab.getLoadout.decodeReturn(badUnusedBit, payOffL)) == false, "unused mask bit on union-packed record rejected")

	-- 7. 1-pass backpatch Map writer across >= 254 threshold (260 entries in both _w_* and _wnt_*)
	local bigMap: { [string]: number } = {}
	for i = 1, 260 do
		bigMap[`k{i}`] = i * 3
	end
	local okBm, bufBm = GeneratedSchema.server.Lab.arrayAndMap.encodeArgs({ 1 }, { "a" }, bigMap)
	expect(okBm == true, "260-entry map encodeArgs failed: " .. tostring(bufBm))
	local okBmD, _, _, _, decBm = GeneratedSchema.server.Lab.arrayAndMap.decodeArgs(bufBm)
	expect(okBmD == true, "260-entry map decodeArgs failed")
	local cntBm = 0
	for k, v in decBm do
		cntBm += 1
		expectEq(v, bigMap[k], `bigMap[{k}]`)
	end
	expectEq(cntBm, 260, "260-entry map exact key count (_w_*)")

	local bigLoadout = {
		id = 1,
		name = "Mega",
		rarity = "common",
		icon = "ico",
		tags = { "t1" },
		stats = bigMap,
	}
	local okBl, bufBl = GeneratedSchema.server.Lab.getLoadout.encodeReplyOk(2, bigLoadout)
	expect(okBl == true, "260-entry map encodeReplyOk failed: " .. tostring(bufBl))
	local vBl, _, sBl, offBl = Codec.readReplyHeader(bufBl)
	expect(vBl == true and sBl == true, "260-entry map reply header")
	local okBlD, _, decBl = GeneratedSchema.server.Lab.getLoadout.decodeReturn(bufBl, offBl)
	expect(okBlD == true, "260-entry map decodeReturn failed")
	local cntBl = 0
	for k, v in decBl.stats do
		cntBl += 1
		expectEq(v, bigMap[k], `bigLoadout.stats[{k}]`)
	end
	expectEq(cntBl, 260, "260-entry map exact key count (_wnt_*)")
end)

test("Binary State Wire: snapshots, bitmask deltas, nested records/maps, refs, privacy, and >64KiB chunking", function()
	local STATE_TMP = ".rogrid-state-wire-tmp"
	removeDirRecursive(STATE_TMP)
	writeText(
		`{STATE_TMP}/rogrid.toml`,
		[[
[project]
name = "StateWireLab"
]]
	)
	writeText(
		`{STATE_TMP}/src/shared/Types.luau`,
		[[--!strict
local RoGrid = require("@rogrid")

export type UnitState = {
	hp: RoGrid.u16,
	pos: Vector3,
	alive: boolean,
}

export type BonusState = {
	label: string,
	mult: RoGrid.f32,
}

export type MatchState = {
	phase: "lobby" | "playing" | "ended",
	timeLeft: RoGrid.u16,
	meta: {
		map: string,
		round: RoGrid.u8,
	},
	bonus: BonusState?,
	units: { [string]: UnitState },
	tags: { string },
	sig: buffer,
	anchor: BasePart?,
	bigBlob: string,
}

export type WorldFlags = {
	storm: boolean,
	gravity: RoGrid.f32,
}

export type PlayerData = {
	coins: RoGrid.u32,
	scores: { [string]: RoGrid.u16 },
	title: string?,
}

return {}
]]
	)
	writeText(
		`{STATE_TMP}/src/server/Match.luau`,
		[[--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")
local Match = {}
Match.state = RoGrid.state({
	phase = "lobby",
	timeLeft = 60,
	meta = { map = "Arena", round = 1 },
	bonus = nil,
	units = {},
	tags = { "ranked" },
	sig = buffer.create(4),
	anchor = nil,
	bigBlob = "",
} :: Types.MatchState)
return Match
]]
	)
	writeText(
		`{STATE_TMP}/src/server/World.luau`,
		[[--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")
local World = {}
World.flags = RoGrid.state({ storm = false, gravity = 196.2 } :: Types.WorldFlags)
return World
]]
	)
	writeText(
		`{STATE_TMP}/src/server/Profile.luau`,
		[[--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")
local Profile = {}
Profile.data = RoGrid.playerState({ coins = 100, scores = { wins = 0 }, title = nil } :: Types.PlayerData)
return Profile
]]
	)

	local exePath = if process.os == "windows" then "target/debug/rogrid.exe" else "target/debug/rogrid"
	local res = if fs.isFile(exePath)
		then process.exec(exePath, { "check", STATE_TMP })
		else process.exec("cargo", { "run", "-q", "-p", "rogrid", "--", "check", STATE_TMP })
	if not res.ok then
		removeDirRecursive(STATE_TMP)
		error(`rogrid check failed on state wire fixture:\nstdout: {res.stdout}\nstderr: {res.stderr}`)
	end

	local schemaSrc = fs.readFile(`{STATE_TMP}/.rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau`)
	removeDirRecursive(STATE_TMP)
	local bytecode = luau.compile(schemaSrc, { optimizationLevel = 2, debugLevel = 1 })
	local loadEnv = setmetatable({
		require = function(path: string): any
			if path == "./Validators" then
				return Validators
			elseif path == "./Codec" then
				return Codec
			end
			error("unexpected require: " .. tostring(path))
		end,
	}, { __index = _G })
	local StateSchema = luau.load(bytecode, { debugName = "BinaryStateSchema", environment = loadEnv })()

	expectEq(StateSchema.stateWire, "buffer", "stateWire should auto-select buffer")
	expectEq(StateSchema.globalStateCount, 2, "globalStateCount = 2 (Match.state, World.flags)")

	local env = createMockEnv()
	local alice = env.addPlayer("Alice")
	local bob = env.addPlayer("Bob")
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local mockPartA = setmetatable({
		__mockType = "Instance",
		ClassName = "Part",
		IsA = function(_self: any, c: string)
			return c == "BasePart" or c == "Instance"
		end,
	}, {})
	local mockPartB = setmetatable({
		__mockType = "Instance",
		ClassName = "Part",
		IsA = function(_self: any, c: string)
			return c == "BasePart" or c == "Instance"
		end,
	}, {})
	local sigInit = buffer.create(4)
	buffer.writeu32(sigInit, 0, 0xCAFEBABE)

	local Match = {
		state = RoGrid.state({
			phase = "lobby",
			timeLeft = 60,
			meta = { map = "Arena", round = 1 },
			bonus = nil,
			units = {
				hero = { hp = 100, pos = roblox.Vector3.new(1, 2, 3), alive = true },
			},
			tags = { "ranked" },
			sig = sigInit,
			anchor = mockPartA,
			bigBlob = "",
		}),
	}
	local World = {
		flags = RoGrid.state({ storm = false, gravity = 196.2 }),
	}
	local Profile = {
		data = RoGrid.playerState({
			coins = 100,
			scores = { wins = 1 },
			title = nil,
		}),
	}

	RoGrid._internal.initServer(StateSchema)
	RoGrid._internal.registerServerModule("Match", Match, StateSchema)
	RoGrid._internal.registerServerModule("World", World, StateSchema)
	RoGrid._internal.registerServerModule("Profile", Profile, StateSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(StateSchema)

	local stateRemote = env.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("__RoGridState")
	local matchProxy = RoGrid._internal.createGlobalStateProxy("Match", "state")
	local worldProxy = RoGrid._internal.createGlobalStateProxy("World", "flags")
	local profileProxy = RoGrid._internal.createPlayerStateProxy("Profile", "data")

	-- 1. Verify binary snapshot hydration (op=0x01) + deep freeze + ref parity
	local snap1 = matchProxy.get()
	expect(table.isfrozen(snap1) and table.isfrozen(snap1.meta) and table.isfrozen(snap1.units.hero), "binary snapshot deeply frozen")
	expectEq(snap1.phase, "lobby", "snap1.phase")
	expectEq(snap1.timeLeft, 60, "snap1.timeLeft")
	expectEq(snap1.units.hero.hp, 100, "snap1.units.hero.hp")
	expectEq(buffer.readu32(snap1.sig, 0), 0xCAFEBABE, "snap1.sig buffer")
	expectEq(snap1.anchor, mockPartA, "snap1.anchor Instance ref")
	expectEq(profileProxy.get().coins, 100, "Alice hydrated coins")

	-- Also hydrate Bob on the server so we can verify multi-player encode-once broadcast & privacy
	stateRemote.OnServerEvent:_fire(bob, "hello")

	-- 2. Single-field mutation (timeLeft: u16) -> 6 bytes ([0x02][id=1][dm0][dm1][u16]) + structural sharing!
	local watchCalls = 0
	local watchConn = matchProxy.watch(function(_v, _prev)
		watchCalls += 1
	end)
	expectEq(watchCalls, 1, "initial watch call")

	table.clear(stateRemote._s2cLog)
	Match.state.update(function(d: any)
		d.timeLeft = 59
	end)
	RoGrid._internal.flushStates()

	expectEq(#stateRemote._s2cLog, 2, "global delta sent to both Alice and Bob")
	local aliceBuf = stateRemote._s2cLog[1].args[1]
	local bobBuf = stateRemote._s2cLog[2].args[1]
	expect(type(aliceBuf) == "buffer" and aliceBuf == bobBuf, "encode-once global broadcast shares exact buffer")
	expectEq(buffer.len(aliceBuf), 6, "single u16 delta in 9-field record must be exact 6 bytes")
	expectEq(buffer.readu8(aliceBuf, 0), 2, "single-state delta opcode = 0x02")

	local snap2 = matchProxy.get()
	expectEq(snap2.timeLeft, 59, "snap2.timeLeft updated")
	expectEq(snap2.meta, snap1.meta, "untouched nested record meta structurally shared")
	expectEq(snap2.units, snap1.units, "untouched map units structurally shared")
	expect(table.isfrozen(snap2), "snap2 frozen")
	expectEq(watchCalls, 2, "watcher fired on binary delta")

	-- 3. No-op update (clones everything, changes nothing) -> ZERO bytes sent!
	table.clear(stateRemote._s2cLog)
	Match.state.update(function(_d: any) end)
	RoGrid._internal.flushStates()
	expectEq(#stateRemote._s2cLog, 0, "no-op binary state update must emit 0 packets")

	-- 4. Multi-state global batch (0x03) mutating BOTH Match.state and World.flags
	table.clear(stateRemote._s2cLog)
	Match.state.update(function(d: any)
		d.meta.round = 2
		d.bonus = { label = "2x", mult = 2.5 }
		d.units.hero.hp = 85
		d.units.boss = { hp = 500, pos = roblox.Vector3.new(9, 0, -4), alive = true }
		local nextSig = buffer.create(4)
		buffer.writeu32(nextSig, 0, 0xDEADC0DE)
		d.sig = nextSig
	end)
	World.flags.update(function(w: any)
		w.storm = true
	end)
	RoGrid._internal.flushStates()

	expectEq(#stateRemote._s2cLog, 2, "multi-state batch sent once per hydrated player")
	expectEq(buffer.readu8(stateRemote._s2cLog[1].args[1], 0), 3, "multi-state delta batch opcode = 0x03")
	local snap3 = matchProxy.get()
	expectEq(snap3.meta.round, 2, "nested record meta.round updated")
	expectEq(snap3.meta.map, "Arena", "untouched meta.map preserved")
	expect(snap3.bonus ~= nil and snap3.bonus.label == "2x", "Optional<Record> nil->record")
	expectNear(snap3.bonus.mult, 2.5, 1e-4, "Optional<Record> f32 mult")
	expectEq(snap3.units.hero.hp, 85, "Map<string, Record> nested delta hp")
	expect(snap3.units.hero.pos == roblox.Vector3.new(1, 2, 3) and snap3.units.hero.alive == true, "Map<string, Record> untouched sibling fields preserved")
	expect(snap3.units.boss ~= nil and snap3.units.boss.hp == 500, "Map<string, Record> inserted key")
	expectEq(buffer.readu32(snap3.sig, 0), 0xDEADC0DE, "buffer field delta updated")
	expectEq(worldProxy.get().storm, true, "second global state updated in same batch")

	-- 5. Optional<Record> nested delta -> then clear back to nil + Map key removal + StreamingEnabled nil-ref delta
	Match.state.update(function(d: any)
		d.bonus.mult = 3.0
		d.units.boss = nil
		d.anchor = mockPartB
	end)
	RoGrid._internal.flushStates()
	local snap4 = matchProxy.get()
	expect(snap4.bonus ~= nil and snap4.bonus.label == "2x", "Optional<Record> nested delta preserved label")
	expectNear(snap4.bonus.mult, 3.0, 1e-4, "Optional<Record> nested delta updated mult")
	expectEq(snap4.units.boss, nil, "Map key removed")
	expectEq(snap4.anchor, mockPartB, "Instance ref delta updated")

	-- Simulate StreamingEnabled nil ref arriving for Optional<BasePart> delta
	table.clear(stateRemote._s2cLog)
	Match.state.update(function(d: any)
		d.bonus = nil
		d.anchor = mockPartA
	end)
	RoGrid._internal.flushStates()
	expectEq(matchProxy.get().bonus, nil, "Optional<Record> cleared to nil")
	-- Replay that exact delta buffer with streamed-out nil ref directly to client
	local streamDeltaBuf = stateRemote._s2cLog[1].args[1]
	stateRemote.OnClientEvent:_fire(streamDeltaBuf, nil)
	expectEq(matchProxy.get().anchor, nil, "StreamingEnabled nil ref in binary state delta decodes cleanly as nil")

	-- 6. Strict per-player privacy: Alice's Profile.data delta NEVER sent to Bob
	table.clear(stateRemote._s2cLog)
	Profile.data.update(alice, function(p: any)
		p.coins = 250
		p.scores.kills = 7
		p.title = "Champion"
	end)
	RoGrid._internal.flushStates()
	expectEq(#stateRemote._s2cLog, 1, "private playerState delta sent to exactly 1 player")
	expectEq(stateRemote._s2cLog[1].player, alice, "private delta delivered only to Alice")
	expectEq(profileProxy.get().coins, 250, "Alice coins updated")
	expectEq(profileProxy.get().scores.kills, 7, "Alice scores map updated")
	expectEq(profileProxy.get().title, "Champion", "Alice optional title updated")

	-- 7. Automatic byte-level Delta Chunking (0x05) with small chunk size (48 B)
	env.stateChunkBytes = 48
	table.clear(stateRemote._s2cLog)
	local bigPayload = string.rep("RoGridBinaryStateChunk!", 20) -- 460 bytes -> ~10 chunks!
	Match.state.update(function(d: any)
		d.bigBlob = bigPayload
		d.anchor = mockPartB
	end)
	RoGrid._internal.flushStates()
	local aliceChunks = 0
	for _, entry in ipairs(stateRemote._s2cLog) do
		if entry.player == alice then
			aliceChunks += 1
			expectEq(buffer.readu8(entry.args[1], 0), 5, "chunked delta opcode = 0x05")
		end
	end
	expect(aliceChunks > 2, "large delta must split into multiple 0x05 chunks")
	expectEq(matchProxy.get().bigBlob, bigPayload, "chunked delta reassembled losslessly")
	expectEq(matchProxy.get().anchor, mockPartB, "ref on final delta chunk preserved")

	-- 8. Automatic byte-level Snapshot Chunking (0x04) at BOTH small chunk size (48 B) AND real >64 KiB (75 KiB at default 56 KiB chunks!)
	env.stateChunkBytes = nil -- default 56_000 B chunks!
	local huge75k = string.rep("X", 75_000)
	Match.state.update(function(d: any)
		d.bigBlob = huge75k
		d.anchor = mockPartA
	end)
	RoGrid._internal.flushStates()
	expectEq(#matchProxy.get().bigBlob, 75_000, "75 KiB delta chunked and applied cleanly at default 56 KiB limit")

	-- Fresh client hydration of the 75 KiB snapshot (2 x 0x04 chunks + Instance ref on final chunk!)
	table.clear(stateRemote._s2cLog)
	env.advanceClock(20) -- clear hello rate window
	RoGrid._internal.initClient(StateSchema)
	local snapChunks = 0
	for _, entry in ipairs(stateRemote._s2cLog) do
		if entry.player == alice then
			snapChunks += 1
			expectEq(buffer.readu8(entry.args[1], 0), 4, "75 KiB snapshot chunk opcode = 0x04")
		end
	end
	expectEq(snapChunks, 2, "75 KiB snapshot split into 2 x 0x04 chunks")
	expectEq(#matchProxy.get().bigBlob, 75_000, "75 KiB snapshot hydrated losslessly")
	expectEq(matchProxy.get().anchor, mockPartA, "75 KiB snapshot preserved Instance ref on final chunk")

	-- 9. Corrupted / tampered delta rejected without corrupting state
	local beforeCorrupt = matchProxy.get()
	local badDelta = buffer.create(4)
	buffer.writeu8(badDelta, 0, 2) -- single delta
	buffer.writeu8(badDelta, 1, 1) -- Match.state
	buffer.writeu8(badDelta, 2, 0)
	buffer.writeu8(badDelta, 3, 0x80) -- unused high bit in 2-byte mask for 9-field record!
	stateRemote.OnClientEvent:_fire(badDelta)
	expectEq(matchProxy.get(), beforeCorrupt, "tampered state delta must not mutate client state")

	watchConn:Disconnect()
	RoGrid._internal.resetEnv()
end)

test("Reliable Frame-Batcher: unified binary batching, RLE bursts, O(1) fireAll, embedded state, causal FIFO, auto-split, anti-DoS, and batch=false/flush()", function()
	local batchDir = TMP_DIR .. "/batch_lab"
	removeDirRecursive(batchDir)
	writeText(
		batchDir .. "/rogrid.toml",
		"[project]\nname = \"BatchLab\"\n[network]\nmax_packet_bytes = 2048\nmax_batch_messages = 64\n"
	)
	writeText(
		batchDir .. "/src/shared/Types.luau",
		[[--!strict
local RoGrid = require("@rogrid")
export type MatchState = {
	phase: "lobby" | "playing",
	round: RoGrid.u16,
}
return {}
]]
	)
	writeText(
		batchDir .. "/src/server/Game.luau",
		[[--!strict
local RoGrid = require("@rogrid")
local Types = require("@shared/Types")

local Game = {}

Game.state = RoGrid.state({ phase = "lobby", round = 1 } :: Types.MatchState)

Game.setReady = RoGrid.event(function(_p: Player, ready: boolean)
	local _ = ready
end)

Game.hit = RoGrid.event(function(_p: Player, targetId: RoGrid.u16, dmg: RoGrid.u16, crit: boolean)
	local _ = targetId + dmg
	local _c = crit
end)

Game.bigMsg = RoGrid.event(function(_p: Player, payload: string)
	local _ = payload
end)

Game.addOne = RoGrid.request(function(_p: Player, n: RoGrid.u16): RoGrid.u16
	return n + 1
end)

return Game
]]
	)
	writeText(
		batchDir .. "/src/client/Feed.luau",
		[[--!strict
local RoGrid = require("@rogrid")

local Feed = {}

Feed.banner = RoGrid.event(function(msg: string)
	local _ = msg
end)

Feed.damage = RoGrid.event(function(targetId: RoGrid.u16, amount: RoGrid.u16, crit: boolean)
	local _ = targetId + amount
	local _c = crit
end)

Feed.kickNotice = RoGrid.event(function(reason: string)
	local _ = reason
end, { batch = false })

return Feed
]]
	)

	local exePath = if process.os == "windows" then "target/debug/rogrid.exe" else "target/debug/rogrid"
	local chk = if fs.isFile(exePath)
		then process.exec(exePath, { "check", batchDir })
		else process.exec("cargo", { "run", "-q", "-p", "rogrid", "--", "check", batchDir })
	expect(chk.ok, "BatchLab rogrid check failed: " .. chk.stderr)
	local schemaSrc = fs.readFile(batchDir .. "/.rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau")
	local bc = luau.compile(schemaSrc, { optimizationLevel = 2, debugLevel = 1 })
	local schemaEnv = setmetatable({
		require = function(path: string): any
			if path == "./Validators" then
				return Validators
			elseif path == "./Codec" then
				return Codec
			end
			error("unexpected require: " .. path)
		end,
	}, { __index = _G })
	local BatchSchema = luau.load(bc, { debugName = "BatchLabSchema", environment = schemaEnv })()
	expect(BatchSchema.reliableBatch == true, "BatchSchema.reliableBatch must be true")
	expectEq(BatchSchema.maxPacketBytes, 2048, "BatchSchema.maxPacketBytes")
	expectEq(BatchSchema.maxBatchMessages, 64, "BatchSchema.maxBatchMessages")

	local env = createMockEnv()
	local alice = env.addPlayer("Alice", 901)
	local bob = env.addPlayer("Bob", 902)
	env.setLocalPlayer(alice)
	RoGrid._internal.setEnv(env)

	local readyLog: { boolean } = {}
	local hitLog: { number } = {}
	local bigLog: { number } = {}
	local Game = {
		state = RoGrid.state({ phase = "lobby", round = 1 }),
		setReady = RoGrid.event(function(_p: any, r: boolean)
			table.insert(readyLog, r)
		end),
		hit = RoGrid.event(function(_p: any, tid: number, dmg: number, crit: boolean)
			table.insert(hitLog, tid * 1000 + dmg + (if crit then 1 else 0))
		end),
		bigMsg = RoGrid.event(function(_p: any, s: string)
			table.insert(bigLog, #s)
		end),
		addOne = RoGrid.request(function(_p: any, n: number)
			return n + 1
		end),
	}

	local feedOrder: { string } = {}
	local dmgLog: { number } = {}
	local kickLog: { string } = {}
	local stateInsideBanner: string? = nil

	RoGrid._internal.initServer(BatchSchema)
	RoGrid._internal.registerServerModule("Game", Game, BatchSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(BatchSchema)

	local matchProxy = RoGrid._internal.createGlobalStateProxy("Game", "state")
	RoGrid._internal.registerClientModule("Feed", {
		banner = RoGrid.event(function(msg: string)
			table.insert(feedOrder, msg)
			stateInsideBanner = matchProxy.get().phase .. ":" .. tostring(matchProxy.get().round)
		end),
		damage = RoGrid.event(function(tid: number, amt: number, crit: boolean)
			table.insert(dmgLog, tid * 1000 + amt + (if crit then 1 else 0))
		end),
		kickNotice = RoGrid.event(function(reason: string)
			table.insert(kickLog, reason)
		end, { batch = false }),
	}, BatchSchema)

	local netRoot = env.ReplicatedStorage:FindFirstChild("__RoGridNet")
	local reliableRemote = netRoot:FindFirstChild("__RoGridReliable")
	local setReadyRemote = netRoot:FindFirstChild("Server"):FindFirstChild("Game::setReady")
	local stateRemote = netRoot:FindFirstChild("__RoGridState")
	-- Also hydrate Bob on stateRemote
	stateRemote.OnServerEvent:_fire(bob, "hello")

	local setReadyProxy = RoGrid._internal.createServerEventProxy("Game", "setReady", "event", BatchSchema.server.Game.setReady)
	local hitProxy = RoGrid._internal.createServerEventProxy("Game", "hit", "event", BatchSchema.server.Game.hit)
	local bigProxy = RoGrid._internal.createServerEventProxy("Game", "bigMsg", "event", BatchSchema.server.Game.bigMsg)
	local addOneProxy = RoGrid._internal.createServerRequestProxy("Game", "addOne", BatchSchema.server.Game.addOne)
	local bannerProxy = RoGrid._internal.createClientEventProxy("Feed", "banner", "event", BatchSchema.client.Feed.banner)
	local damageProxy = RoGrid._internal.createClientEventProxy("Feed", "damage", "event", BatchSchema.client.Feed.damage)
	local kickProxy = RoGrid._internal.createClientEventProxy("Feed", "kickNotice", "event", BatchSchema.client.Feed.kickNotice)

	-- 1. N=1 standard reliable event -> unified __RoGridReliable binary batch path (no dedicated RemoteEvent!)
	expectEq(setReadyRemote, nil, "batched standard event must not allocate a dedicated RemoteEvent")
	local relC2SBefore = reliableRemote._c2sCount
	setReadyProxy.fire(true)
	expectEq(#readyLog, 0, "queued until Heartbeat")
	env.Heartbeat:_fire()
	expectEq(#readyLog, 1, "N=1 setReady delivered")
	expectEq(readyLog[1], true, "N=1 setReady value")
	expectEq(reliableRemote._c2sCount, relC2SBefore + 1, "N=1 standard event used __RoGridReliable")
	local singleBuf = reliableRemote._lastServerArgs[1]
	expectEq(buffer.len(singleBuf), 2, "N=1 boolean batch buffer must be exact 2 bytes (1 tag + 1 payload)")
	expectEq(buffer.readu8(singleBuf, 0), BatchSchema.server.Game.setReady.batchId, "single tag matches batchId")

	-- 2. N=20 same-endpoint burst -> __RoGridReliable with RLE ([epId|0x80][20][20x1B] = exact 22 bytes!)
	table.clear(readyLog)
	relC2SBefore = reliableRemote._c2sCount
	for i = 1, 20 do
		setReadyProxy.fire(i % 2 == 1)
	end
	env.Heartbeat:_fire()
	expectEq(#readyLog, 20, "all 20 batched setReady delivered")
	expectEq(reliableRemote._c2sCount, relC2SBefore + 1, "20 fires coalesced into 1 FireServer")
	local burstBuf = reliableRemote._lastServerArgs[1]
	expectEq(buffer.len(burstBuf), 22, "20x boolean RLE buffer must be exact 22 bytes (1 tag + 1 count + 20 payload)")
	expectEq(buffer.readu8(burstBuf, 0), BatchSchema.server.Game.setReady.batchId + 128, "RLE tag set")
	expectEq(buffer.readu8(burstBuf, 1), 20, "RLE count = 20")

	-- 3. 10 concurrent batched .invoke() requests -> 1 FireServer + 1 FireClient with RLE!
	relC2SBefore = reliableRemote._c2sCount
	local relS2CBefore = reliableRemote._s2cCount
	local rpcResults: { number } = {}
	for i = 1, 10 do
		env.task.spawn(function()
			rpcResults[i] = addOneProxy.invoke(i * 10)
		end)
	end
	env.Heartbeat:_fire() -- flushes all 10 requests in 1 FireServer; server queues all 10 replies
	env.Heartbeat:_fire() -- flushes all 10 replies in 1 FireClient
	expectEq(reliableRemote._c2sCount, relC2SBefore + 1, "10 concurrent invokes sent in 1 FireServer")
	expectEq(reliableRemote._s2cCount, relS2CBefore + 1, "10 concurrent replies sent in 1 FireClient")
	for i = 1, 10 do
		expectEq(rpcResults[i], i * 10 + 1, `concurrent RPC #{i} exact return`)
	end

	-- 4. O(1) S->C fireAll burst (20x 5-byte damage events) -> 1 single FireAllClients with RLE (exact 102 bytes!)
	table.clear(dmgLog)
	local relFireAllBefore = reliableRemote._fireAllCount
	for i = 1, 20 do
		damageProxy.fireAll(i, i * 10, i % 3 == 0)
	end
	env.Heartbeat:_fire()
	expectEq(#dmgLog, 20, "all 20 fireAll damage events delivered")
	expectEq(reliableRemote._fireAllCount, relFireAllBefore + 1, "20x fireAll coalesced into 1 single FireAllClients")
	local dmgBuf = reliableRemote._lastClientArgs[1]
	expectEq(buffer.len(dmgBuf), 102, "20x 5B damage RLE buffer must be exact 102 bytes (1 tag + 1 count + 100 payload)")

	-- 5. Unified state + fireAll in 1 single FireAllClients packet (embedded 0x00 state delta, state-first!)
	table.clear(feedOrder)
	stateInsideBanner = nil
	local stateS2CBefore = stateRemote._s2cCount
	relFireAllBefore = reliableRemote._fireAllCount
	Game.state.update(function(d: any)
		d.phase = "playing"
		d.round = 7
	end)
	bannerProxy.fireAll("Round 7 GO!")
	env.Heartbeat:_fire()
	expectEq(stateRemote._s2cCount, stateS2CBefore, "state delta embedded in __RoGridReliable, 0 extra __RoGridState packets")
	expectEq(reliableRemote._fireAllCount, relFireAllBefore + 1, "state + fireAll delivered in 1 single FireAllClients packet")
	expectEq(stateInsideBanner, "playing:7", "client saw updated state INSIDE banner handler")

	-- 6. Strict causal FIFO fence: fire(alice, A) -> fireAll(B) -> fire(alice, C)
	table.clear(feedOrder)
	bannerProxy.fire(alice, "A")
	bannerProxy.fireAll("B")
	bannerProxy.fire(alice, "C")
	env.Heartbeat:_fire()
	expectEq(#feedOrder, 3, "all 3 interleaved events delivered")
	expectEq(feedOrder[1] .. feedOrder[2] .. feedOrder[3], "ABC", "strict causal FIFO order preserved across fire + fireAll")

	-- 7. Escape hatches: `{ batch = false }` fires immediately without Heartbeat; `RoGrid.flush()` flushes immediately!
	kickProxy.fire(alice, "Kicked for AFK")
	expectEq(#kickLog, 1, "batch = false delivered immediately without Heartbeat")
	expectEq(kickLog[1], "Kicked for AFK", "batch = false payload intact")

	table.clear(hitLog)
	hitProxy.fire(5, 42, true)
	expectEq(#hitLog, 0, "batched hit not yet flushed")
	RoGrid.flush()
	expectEq(#hitLog, 1, "RoGrid.flush() synchronously delivered queued event before Heartbeat")

	-- 8. Auto-split on huge bursts exceeding max_packet_bytes (2048 B): 5 x 700 B = 3500 B -> splits into 2 packets, 0 lost!
	table.clear(bigLog)
	relC2SBefore = reliableRemote._c2sCount
	for _ = 1, 5 do
		bigProxy.fire(string.rep("A", 700))
	end
	env.Heartbeat:_fire()
	expectEq(#bigLog, 5, "all 5 x 700B messages delivered across auto-split")
	expect(reliableRemote._c2sCount >= relC2SBefore + 2, "oversized burst auto-split into >=2 packets")

	-- 9. Anti-DoS: crafted packet exceeding max_batch_messages (64) or using reserved tag 0x00 is rejected cleanly!
	table.clear(readyLog)
	local warnsBefore = #env.warnings
	local bomb = buffer.create(2 + 70)
	buffer.writeu8(bomb, 0, BatchSchema.server.Game.setReady.batchId + 128)
	buffer.writeu8(bomb, 1, 70) -- 70 > 64 max_batch_messages
	reliableRemote.OnServerEvent:_fire(alice, bomb)
	expectEq(#readyLog, 0, "anti-DoS >max_batch_messages bomb must execute 0 handlers")
	expect(#env.warnings > warnsBefore, "anti-DoS bomb logged warning")

	local forgedState = buffer.create(3)
	buffer.writeu8(forgedState, 0, 0) -- reserved S->C state tag 0x00 sent by client!
	buffer.writeu8(forgedState, 1, 1)
	buffer.writeu8(forgedState, 2, 2)
	local warnsBefore2 = #env.warnings
	reliableRemote.OnServerEvent:_fire(alice, forgedState)
	expect(#env.warnings > warnsBefore2, "forged client state tag 0x00 rejected with warning")

	-- 10. Regression test for 4-arg Codec.grow: alternating S->C .fire() calls crossing exact 256 B and 512 B boundaries!
	--     Each banner("ab") is 4 B (1B tag + 1B len + 2B str) and each damage(...) is 6 B (1B tag + 5B payload).
	--     After 25 pairs (250 B) + 1 damage (6 B) = exact 256 B, the next banner triggers Codec.grow in writeBatchTagSingle.
	table.clear(feedOrder)
	table.clear(dmgLog)
	for i = 1, 25 do
		bannerProxy.fire(alice, "ab")
		damageProxy.fire(alice, i, i, false)
	end
	-- Hit exact 256 B capacity, then continue crossing 512 B as well (70+ fires total in one frame)
	damageProxy.fire(alice, 26, 26, false)
	for i = 27, 65 do
		bannerProxy.fire(alice, "ab")
		damageProxy.fire(alice, i, i, false)
	end
	env.Heartbeat:_fire()
	expectEq(#feedOrder, 25 + 39, "all 64 alternating banner fires delivered across 256B/512B buffer growth")
	expectEq(#dmgLog, 65, "all 65 alternating damage fires delivered across 256B/512B buffer growth")
	expectEq(dmgLog[26], 26 * 1000 + 26, "exact 256B boundary damage payload intact")
	expectEq(dmgLog[65], 65 * 1000 + 65, "post-512B boundary damage payload intact")

	-- 11. Regression test for fireList/fireExcept pre-encoded boundary overflow (sliceLen == maxPacketBytes -> tag + slice > maxPacketBytes):
	--     Must throw cleanly instead of silently dropping and reporting success.
	local okOverflowList, errOverflowList = pcall(bannerProxy.fireList, { alice }, string.rep("X", 2045))
	expect(okOverflowList == false, "fireList at exact maxPacketBytes (tag + slice > limit) must throw")
	expect(
		type(errOverflowList) == "string" and string.find(errOverflowList, "max packet size", 1, true) ~= nil,
		"fireList overflow error mentions max packet size, got: " .. tostring(errOverflowList)
	)
	local okOverflowExcept, errOverflowExcept = pcall(bannerProxy.fireExcept, bob, string.rep("X", 2045))
	expect(okOverflowExcept == false, "fireExcept at exact maxPacketBytes (tag + slice > limit) must throw")
	expect(
		type(errOverflowExcept) == "string" and string.find(errOverflowExcept, "max packet size", 1, true) ~= nil,
		"fireExcept overflow error mentions max packet size, got: " .. tostring(errOverflowExcept)
	)

	RoGrid._internal.resetEnv()
end)

--------------------------------------------------------------------------------
-- 13. Real Compiled Binary State Wire for RoGrid.publicMap & RoGrid.privateMap
--------------------------------------------------------------------------------
test("Binary State Wire: compiled publicMap & privateMap snapshots, per-field deltas, add/remove, and viewer isolation", function()
	local mapDir = `{TMP_DIR}/maps_binary_proj`
	fs.writeDir(mapDir)
	fs.writeDir(`{mapDir}/src`)
	fs.writeDir(`{mapDir}/src/server`)
	fs.writeDir(`{mapDir}/src/client`)
	fs.writeDir(`{mapDir}/src/shared`)
	fs.writeFile(
		`{mapDir}/rogrid.toml`,
		[[
[project]
name = "maps_binary_test"

[network]
wire = "auto"
]]
	)
	fs.writeFile(
		`{mapDir}/src/server/Arena.luau`,
		[[local RoGrid = require("@rogrid")

local Arena = {}

Arena.stats = RoGrid.publicMap("Player", {
	kills = 0,
	team = "Lobby" :: "Lobby" | "Red" | "Blue",
	alive = true,
})

Arena.teams = RoGrid.publicMap("string", {
	score = 0,
	flagTaken = false,
})

Arena.plans = RoGrid.privateMap("string", {
	target = "",
	priority = 0,
})

return Arena
]]
	)
	fs.writeFile(
		`{mapDir}/src/client/main.luau`,
		[[local Arena = require("@net/server/Arena")
local _ = Arena.stats.all()
]]
	)

	local exePath = if process.os == "windows" then "target/debug/rogrid.exe" else "target/debug/rogrid"
	local checkRes = if fs.isFile(exePath)
		then process.exec(exePath, { "check", mapDir })
		else process.exec("cargo", { "run", "-q", "-p", "rogrid", "--", "check", mapDir })
	expect(checkRes.ok, `rogrid check maps_binary_test failed: {checkRes.stderr}`)

	local schemaSrc = fs.readFile(`{mapDir}/.rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau`)
	local bytecode = luau.compile(schemaSrc, { optimizationLevel = 2, debugLevel = 1 })
	local loadEnv = setmetatable({
		require = function(path: string): any
			if path == "./Validators" then
				return Validators
			elseif path == "./Codec" then
				return Codec
			end
			error("unexpected require: " .. tostring(path))
		end,
	}, { __index = _G })
	local MapSchema = luau.load(bytecode, { debugName = "BinaryMapSchema", environment = loadEnv })()

	expectEq(MapSchema.stateWire, "buffer", "map project uses binary state wire")
	expectEq(MapSchema.globalStateCount, 2, "2 publicMaps in global binary IDs")
	expect(MapSchema.publicMap ~= nil and MapSchema.publicMap.Arena ~= nil, "publicMap schema emitted")
	expect(MapSchema.privateMap ~= nil and MapSchema.privateMap.Arena ~= nil, "privateMap schema emitted")

	local env = createMockEnv()
	local alice = env.addPlayer("Alice", 1001)
	local bob = env.addPlayer("Bob", 1002)
	RoGrid._internal.setEnv(env)
	RoGrid._internal.initServer(MapSchema)

	local Arena = {
		stats = RoGrid.publicMap("Player", { kills = 0, team = "Lobby", alive = true }),
		teams = RoGrid.publicMap("string", { score = 0, flagTaken = false }),
		plans = RoGrid.privateMap("string", { target = "", priority = 0 }),
	}
	RoGrid._internal.registerServerModule("Arena", Arena, MapSchema)
	RoGrid._internal.markServerReady()

	Arena.teams.add("Red")
	Arena.teams.update("Red", function(t: any)
		t.score = 3
	end)
	Arena.plans.add("Red")
	Arena.plans.update("Red", function(p: any)
		p.target = "Bridge"
		p.priority = 1
	end)
	Arena.plans.setViewers("Red", { alice })

	-- Hydrate Alice as local client
	env.setLocalPlayer(alice)
	RoGrid._internal.initClient(MapSchema)
	local statsProxy = RoGrid._internal.createPublicMapProxy("Arena", "stats", "Player")
	local teamsProxy = RoGrid._internal.createPublicMapProxy("Arena", "teams", "string")
	local plansProxy = RoGrid._internal.createPrivateMapProxy("Arena", "plans", "string")

	expectEq(statsProxy.get(alice).kills, 0, "Alice hydrated binary publicMap('Player')")
	expectEq(statsProxy.get(bob).kills, 0, "Alice sees Bob in binary publicMap('Player')")
	expectEq(teamsProxy.get("Red").score, 3, "Alice sees Red team in binary publicMap('string')")
	expectEq(plansProxy.get("Red").target, "Bridge", "Alice sees Red private plan in binary privateMap")

	-- Hydrate Bob via raw hello (Bob must NOT see Red private plan)
	local stateRemote = env.ReplicatedStorage:FindFirstChild("__RoGridNet"):FindFirstChild("__RoGridState")
	table.clear(stateRemote._s2cLog)
	stateRemote.OnServerEvent:_fire(bob, "hello")
	expectEq(#stateRemote._s2cLog, 1, "Bob received binary snapshot")

	-- Per-field binary delta on publicMap('Player') + publicMap('string')
	table.clear(stateRemote._s2cLog)
	Arena.stats.update(alice, function(s: any)
		s.kills += 2
		s.team = "Red"
	end)
	Arena.teams.update("Red", function(t: any)
		t.flagTaken = true
	end)
	RoGrid._internal.flushStates()

	expectEq(#stateRemote._s2cLog, 2, "publicMap binary delta broadcast to both players")
	expectEq(statsProxy.get(alice).kills, 2, "binary delta updated alice kills")
	expectEq(statsProxy.get(alice).team, "Red", "binary delta updated alice team")
	expectEq(statsProxy.get(alice).alive, true, "untouched alice alive field preserved")
	expectEq(teamsProxy.get("Red").score, 3, "untouched team score preserved")
	expectEq(teamsProxy.get("Red").flagTaken, true, "binary delta updated flagTaken")

	-- Private map binary delta sent ONLY to Alice, never to Bob
	table.clear(stateRemote._s2cLog)
	Arena.plans.update("Red", function(p: any)
		p.priority = 9
	end)
	RoGrid._internal.flushStates()
	expectEq(#stateRemote._s2cLog, 1, "privateMap binary delta sent only to Alice")
	expectEq(stateRemote._s2cLog[1].player, alice, "privateMap recipient is Alice")
	expectEq(plansProxy.get("Red").priority, 9, "Alice sees updated privateMap priority")
	expectEq(plansProxy.get("Red").target, "Bridge", "untouched privateMap target preserved")

	-- Revoke Alice from viewers -> binary map op=0 deletes "Red" on Alice
	table.clear(stateRemote._s2cLog)
	Arena.plans.setViewers("Red", { bob })
	RoGrid._internal.flushStates()
	expectEq(#stateRemote._s2cLog, 2, "both Alice (remove) and Bob (add) receive private binary delta")
	expectEq(plansProxy.get("Red"), nil, "Alice no longer sees Red plan after binary removal delta")

	-- Remove team "Red" from publicMap
	Arena.teams.remove("Red")
	RoGrid._internal.flushStates()
	expectEq(teamsProxy.get("Red"), nil, "Red removed via binary map delta")

	RoGrid._internal.resetEnv()
end)

test("Generated Schema.luau: binary wire for RoGrid.savedState (all-optional + rich) and RoGrid.mirrorState", function()
	local SAVED_TMP = `{TMP_DIR}_saved`
	writeText(`{SAVED_TMP}/rogrid.toml`, '[project]\nname = "SavedBinary"\n')
	writeText(
		`{SAVED_TMP}/src/server/Vault.luau`,
		[[--!strict
local RoGrid = require("@rogrid")

local Vault = {}
Vault.profile = RoGrid.savedState({
	coins = 0,
	inventory = {} :: { string },
})
Vault.emptyOpt = RoGrid.savedState({
	title = nil :: string?,
})
Vault.mirror = RoGrid.mirrorState({
	gems = 0,
})

return Vault
]]
	)

	local exePath = if process.os == "windows" then "target/debug/rogrid.exe" else "target/debug/rogrid"
	local res
	if fs.isFile(exePath) then
		res = process.exec(exePath, { "check", SAVED_TMP })
	else
		res = process.exec("cargo", { "run", "-q", "-p", "rogrid", "--", "check", SAVED_TMP })
	end
	if not res.ok then
		removeDirRecursive(SAVED_TMP)
		error(`rogrid check failed on savedState binary fixture:\n{res.stdout}\n{res.stderr}`)
	end

	local schemaSrc = fs.readFile(`{SAVED_TMP}/.rogrid/out/ReplicatedStorage/RoGrid/Runtime/Schema.luau`)
	removeDirRecursive(SAVED_TMP)
	local bytecode = luau.compile(schemaSrc, { optimizationLevel = 2, debugLevel = 1 })
	local loadEnv = setmetatable({
		require = function(path: string): any
			if path == "./Validators" then
				return Validators
			elseif path == "./Codec" then
				return Codec
			end
			error("unexpected require: " .. tostring(path))
		end,
	}, { __index = _G })
	local SavedSchema = luau.load(bytecode, { debugName = "GeneratedSavedSchema", environment = loadEnv })()

	local env = createMockEnv()
	local alice = env.addPlayer("Alice", 701)
	RoGrid._internal.setEnv(env)
	RoGrid._internal.initServer(SavedSchema)

	local Vault = {
		profile = RoGrid.savedState({ coins = 0, inventory = {} :: { string } }),
		emptyOpt = RoGrid.savedState({ title = nil :: string? }),
		mirror = RoGrid.mirrorState({ gems = 0 }),
	}
	RoGrid._internal.registerServerModule("Vault", Vault, SavedSchema)
	RoGrid._internal.markServerReady()

	-- Hydrate Alice BEFORE attaching any managed store -> 1-byte `0` presence flags in binary snapshot
	env.setLocalPlayer(alice)
	RoGrid._internal.initClient(SavedSchema)
	local profileProxy = RoGrid._internal.createManagedStateProxy("Vault", "profile")
	local emptyOptProxy = RoGrid._internal.createManagedStateProxy("Vault", "emptyOpt")
	local mirrorProxy = RoGrid._internal.createManagedStateProxy("Vault", "mirror")

	expectEq(profileProxy.isReady(), false, "binary savedState starts not ready")
	expectEq(emptyOptProxy.isReady(), false, "binary all-optional savedState starts not ready")
	expectEq(mirrorProxy.isReady(), false, "binary mirrorState starts not ready")

	-- Attach all-optional empty record `{}` -> MANAGED_DELTA_ATTACH must deliver full value and mark ready!
	local okOpt = Vault.emptyOpt.attach(alice, {}, {
		commit = function() end,
		alive = function() return true end,
		release = function() end,
	})
	expect(okOpt, "all-optional savedState attached")
	local okProf = Vault.profile.attach(alice, { coins = 50, inventory = { "Bow" } }, {
		commit = function() end,
		alive = function() return true end,
		release = function() end,
	})
	expect(okProf, "rich savedState attached")
	local okMir = Vault.mirror.sync(alice, { gems = 9 })
	expect(okMir, "mirrorState synced")
	RoGrid._internal.flushStates()

	expectEq(emptyOptProxy.isReady(), true, "binary attach wakes all-optional empty record proxy")
	expectEq(emptyOptProxy.get().title, nil, "all-optional empty record decoded cleanly")
	expectEq(profileProxy.isReady(), true, "binary attach wakes profile proxy")
	expectEq(profileProxy.get().coins, 50, "binary attach delivered coins")
	expectEq(profileProxy.get().inventory[1], "Bow", "binary attach delivered inventory")
	expectEq(mirrorProxy.isReady(), true, "binary mirror sync wakes proxy")
	expectEq(mirrorProxy.get().gems, 9, "binary mirror sync delivered gems")

	-- Binary delta patch
	Vault.profile.update(alice, function(d: any)
		d.coins = 75
	end)
	Vault.emptyOpt.update(alice, function(d: any)
		d.title = "Champion"
	end)
	Vault.mirror.sync(alice, { gems = 12 })
	RoGrid._internal.flushStates()
	expectEq(profileProxy.get().coins, 75, "binary delta updated coins")
	expectEq(emptyOptProxy.get().title, "Champion", "binary delta updated optional field")
	expectEq(mirrorProxy.get().gems, 12, "binary mirror delta updated gems")

	-- Binary detach clears readiness on client
	RoGrid.detach(alice)
	RoGrid._internal.flushStates()
	expectEq(profileProxy.isReady(), false, "binary detach cleared profile proxy")
	expectEq(emptyOptProxy.isReady(), false, "binary detach cleared emptyOpt proxy")
	expectEq(mirrorProxy.isReady(), false, "binary detach cleared mirror proxy")

	RoGrid._internal.resetEnv()
end)

test("Batched S->C event arriving after initClient and before registerClientModule queues cleanly without warning", function()
	local mock = createMockEnv()
	local alice = mock.addPlayer("Alice", 901)
	mock.setLocalPlayer(alice)
	RoGrid._internal.setEnv(mock)

	RoGrid._internal.initServer(GeneratedSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(GeneratedSchema)

	-- Server fires a batched S->C event (e.g. during PlayerAdded) before registerClientModule runs
	local warnCountBefore = #mock.warnings
	local showProxy = RoGrid._internal.createClientEventProxy("Notice", "show", "event", GeneratedSchema.client.Notice.show)
	local loadout1 = {
		id = 1,
		name = "First",
		rarity = "common",
		icon = nil,
		tags = { "starter" },
		stats = { power = 10 },
	}
	local loadout2 = {
		id = 2,
		name = "Second",
		rarity = "epic",
		icon = nil,
		tags = { "vip" },
		stats = { power = 99 },
	}
	showProxy.fire(alice, "Welcome first!", loadout1, nil)
	showProxy.fire(alice, "Welcome second!", loadout2, nil)
	mock.Heartbeat:_fire()

	expectEq(#mock.warnings, warnCountBefore, "pre-registration batched S->C event must not warn or drop")

	-- Now registerClientModule attaches the handler and drains queued events in FIFO order
	local received: { { text: string, id: number } } = {}
	RoGrid._internal.registerClientModule("Notice", {
		show = RoGrid.event(function(text: string, loadout: any, _target: any)
			table.insert(received, { text = text, id = loadout.id })
		end),
		pulse = RoGrid.unreliable(function() end),
	}, GeneratedSchema)

	expectEq(#received, 2, "both pre-registration batched events delivered")
	expectEq(received[1].text, "Welcome first!", "first queued event text preserved")
	expectEq(received[1].id, 1, "first queued event payload preserved")
	expectEq(received[2].text, "Welcome second!", "second queued event text preserved")
	expectEq(received[2].id, 2, "second queued event payload preserved")

	-- Subsequent events continue delivering directly without re-firing old queue
	showProxy.fire(alice, "Live event", loadout1, nil)
	mock.Heartbeat:_fire()
	expectEq(#received, 3, "live event delivered after drain")
	expectEq(received[3].text, "Live event", "live event text preserved")

	RoGrid._internal.resetEnv()
end)

test("Record intersections and generic aliases validate and round-trip over buffer wire", function()
	local mock = createMockEnv()
	local alice = mock.addPlayer("Alice", 902)
	mock.setLocalPlayer(alice)
	RoGrid._internal.setEnv(mock)

	local epSchema = GeneratedSchema.server.Shop.buyWeapon
	expect(epSchema ~= nil, "Shop.buyWeapon schema compiled")

	-- Compiled buffer codec validates merged fields from BaseItem & { damage: RoGrid.u16 }
	local okValid = epSchema.encodeArgs({ id = 7, name = "Claymore", damage = 45 })
	expectEq(okValid, true, "valid intersected Weapon passes encodeArgs")
	local okMissing = epSchema.encodeArgs({ id = 7, name = "Claymore" })
	expectEq(okMissing, false, "Weapon missing intersected damage field rejected")
	local okExtra = epSchema.encodeArgs({ id = 7, name = "Claymore", damage = 45, extra = true })
	expectEq(okExtra, false, "Weapon with extra unknown key rejected")
	local okRange = epSchema.encodeArgs({ id = 7, name = "Claymore", damage = 70000 })
	expectEq(okRange, false, "Weapon with out-of-range u16 damage rejected")

	-- Compiled return codec validates generic union Result<Weapon>
	local okRet1 = epSchema.encodeReturn({ ok = true, data = { id = 7, name = "Claymore", damage = 45 } })
	expectEq(okRet1, true, "Result ok branch passes encodeReturn")
	local okRet2 = epSchema.encodeReturn({ ok = false, reason = "out_of_stock" })
	expectEq(okRet2, true, "Result err branch passes encodeReturn")
	local okRetBad = epSchema.encodeReturn({ ok = true, data = { id = 7, name = "Claymore" } })
	expectEq(okRetBad, false, "Result ok branch missing damage rejected")

	-- End-to-end request/reply round-trip over compiled buffer wire for both Result<Weapon> branches
	RoGrid._internal.initServer(GeneratedSchema)
	RoGrid._internal.registerServerModule("Shop", {
		buyWeapon = RoGrid.request(function(_p: any, weapon: any)
			if weapon.damage > 100 then
				return { ok = false, reason = "too_strong" }
			end
			return { ok = true, data = weapon }
		end),
	}, GeneratedSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(GeneratedSchema)

	local buyProxy = RoGrid._internal.createServerRequestProxy("Shop", "buyWeapon", epSchema)
	local function callBuy(w: any): (boolean, any)
		local done, okRes, outVal = false, false, nil
		mock.task.spawn(function()
			okRes, outVal = pcall(buyProxy.invoke, w)
			done = true
		end)
		if not done then
			mock.Heartbeat:_fire()
		end
		if not done then
			mock.Heartbeat:_fire()
		end
		expect(done, "buyWeapon invoke completed")
		return okRes, outVal
	end

	local ok1, res1 = callBuy({ id = 7, name = "Claymore", damage = 45 })
	expectEq(ok1, true, "buyWeapon ok branch succeeded")
	expectEq(res1.ok, true, "Result.ok == true")
	expectEq(res1.data.id, 7, "Result.data.id preserved")
	expectEq(res1.data.name, "Claymore", "Result.data.name preserved")
	expectEq(res1.data.damage, 45, "Result.data.damage preserved")

	local ok2, res2 = callBuy({ id = 8, name = "BFG", damage = 999 })
	expectEq(ok2, true, "buyWeapon err branch succeeded")
	expectEq(res2.ok, false, "Result.ok == false")
	expectEq(res2.reason, "too_strong", "Result.reason preserved")

	RoGrid._internal.resetEnv()
end)

test("Validators.datatype genuine typeof fast-path & readEvents 4-mode batched dispatch", function()
	-- 1. Exercise Validators.datatype with customTypeof == nil (real typeof, non-pcall shipping branch)
	Validators._setTypeof(nil)
	local v3Val = Validators.datatype("Vector3")
	local cfVal = Validators.datatype("CFrame")
	expectEq((v3Val(roblox.Vector3.new(1, 2, 3))), true, "real Vector3 passes genuine typeof branch")
	expectEq((v3Val(roblox.Vector3.new(0 / 0, 1, 2))), false, "real NaN Vector3 rejected on genuine typeof branch")
	expectEq((v3Val(roblox.Vector3.new(math.huge, 1, 2))), false, "real Inf Vector3 rejected on genuine typeof branch")
	expectEq((cfVal(roblox.CFrame.new(1, 2, 3))), true, "real CFrame passes genuine typeof branch")
	expectEq((cfVal(roblox.CFrame.new(math.huge, 0, 0))), false, "real Inf CFrame rejected on genuine typeof branch")

	-- 2. Verify readEvents (events) vs readArgs (requests) separation on generated Schema
	expect(GeneratedSchema.server.Lab.ping.readEvents ~= nil, "server batched event emits readEvents")
	expect(GeneratedSchema.server.Lab.ping.readArgs == nil, "server batched event does not emit readArgs")
	expect(GeneratedSchema.server.Lab.getLoadout.readArgs ~= nil, "server batched request emits readArgs")
	expect(GeneratedSchema.server.Lab.getLoadout.readEvents == nil, "server batched request does not emit readEvents")
	expect(GeneratedSchema.client.Notice.show.readEvents ~= nil, "client batched event emits readEvents")

	local mock = createMockEnv()
	local alice = mock.addPlayer("Alice", 903)
	mock.setLocalPlayer(alice)
	RoGrid._internal.setEnv(mock)
	RoGrid._internal.initServer(GeneratedSchema)

	local serverHits: { number } = {}
	local labMod: { [string]: any } = {}
	for epName, epSchema in pairs(GeneratedSchema.server.Lab) do
		if epSchema.kind == "unreliable" then
			labMod[epName] = RoGrid.unreliable(function() end)
		elseif epSchema.kind == "request" then
			labMod[epName] = RoGrid.request(function()
				return true
			end)
		else
			labMod[epName] = RoGrid.event(function() end)
		end
	end
	labMod.ping = RoGrid.event(function(_p: any)
		local idx = #serverHits + 1
		table.insert(serverHits, idx)
		if idx == 2 then
			error("boom-server-2")
		end
	end)
	RoGrid._internal.registerServerModule("Lab", labMod, GeneratedSchema)
	RoGrid._internal.markServerReady()
	RoGrid._internal.initClient(GeneratedSchema)

	-- Mode A: Server fast path (onErr ~= nil) continues RLE run after throwing handler
	local pingProxy = RoGrid._internal.createServerEventProxy("Lab", "ping", "event", GeneratedSchema.server.Lab.ping)
	pingProxy.fire()
	pingProxy.fire()
	pingProxy.fire()
	mock.Heartbeat:_fire()
	expectEq(#serverHits, 3, "server fast readEvents continues RLE run after throwing handler")

	-- Mode B: Client registered handler (onErr ~= nil) continues RLE run after throwing handler
	local clientShows: { string } = {}
	RoGrid._internal.registerClientModule("Notice", {
		show = RoGrid.event(function(text: string)
			table.insert(clientShows, text)
			if text == "second" then
				error("boom-client-2")
			end
		end),
		pulse = RoGrid.unreliable(function() end),
	}, GeneratedSchema)

	local loadout = {
		id = 1,
		name = "Basic",
		rarity = "common",
		icon = nil,
		tags = { "t" },
		stats = { power = 1 },
	}
	local showProxy = RoGrid._internal.createClientEventProxy("Notice", "show", "event", GeneratedSchema.client.Notice.show)
	showProxy.fire(alice, "first", loadout, nil)
	showProxy.fire(alice, "second", loadout, nil)
	showProxy.fire(alice, "third", loadout, nil)
	mock.Heartbeat:_fire()
	expectEq(#clientShows, 3, "client readEvents continues RLE run after throwing handler")
	expectEq(clientShows[3], "third", "client readEvents delivered item after throw")

	-- Mode C: Server slow/inspector path (onErr == nil) delivers with exactBytes
	local insp = RoGrid._internal.attachInspector(Inspector, { projectName = "Modes", buildId = 1 })
	pingProxy.fire()
	mock.Heartbeat:_fire()
	expectEq(#serverHits, 4, "server slow/inspector readEvents delivered event")
	insp.detach()

	RoGrid._internal.resetEnv()
end)

-- Cleanup temp fixture dir
removeDirRecursive(TMP_DIR)

print(`\nRoGrid Codec Test Summary: {passed} passed, {failed} failed`)
if failed > 0 then
	for _, f in ipairs(failures) do
		print("  - " .. f)
	end
	process.exit(1)
end
