--!strict
--!optimize 2

-- RoGrid binary buffer codec runtime helper.
-- Provides exception-safe scratch buffer management, compact length/u32 prefixes,
-- lossless Roblox datatype codecs (including 4-mode CFrame), and injectable constructors for Lune tests.

local MAX_RELIABLE_BYTES = 65536
local MAX_UNRELIABLE_BYTES = 1024
local UNRELIABLE_SEND_WARN_BYTES = 850
local SCRATCH_INITIAL_BYTES = 256

local customTypeof: ((value: any) -> string)? = nil
local customConstructors: { [string]: any }? = nil
local customEnum: any = nil

local activeTypeof: (value: any) -> string = typeof
local activeVector3: any = Vector3
local activeCFrame: any = CFrame

local bufEnsureLen = buffer.len
local bufCreate = buffer.create
local bufCopy = buffer.copy
local bufWriteU8 = buffer.writeu8
local bufReadU8 = buffer.readu8
local bufWriteF32 = buffer.writef32
local bufReadF32 = buffer.readf32
local mathAbs = math.abs
local mathSqrt = math.sqrt
local mathCos = math.cos
local mathSin = math.sin
local mathAtan2 = math.atan2

local function getTypeName(v: any): string
	return activeTypeof(v)
end

local function getCtor(name: string, fallback: any): any
	if customConstructors ~= nil and customConstructors[name] ~= nil then
		return customConstructors[name]
	end
	return fallback
end

local function getEnumRoot(): any
	if customEnum ~= nil then
		return customEnum
	end
	return Enum
end

local function isFinite(n: any): boolean
	return type(n) == "number" and n == n and n ~= math.huge and n ~= -math.huge
end

-- Reusable scratch buffer for dynamic-size encodes (reset unconditionally via pcall guard).
local scratchBuf = buffer.create(SCRATCH_INITIAL_BYTES)
local scratchCap = SCRATCH_INITIAL_BYTES
local scratchInUse = false

-- Precomputed 24 right-handed axis-aligned 3x3 rotation matrices (mode 1 CFrame encoding).
-- Each entry is { r00, r01, r02, r10, r11, r12, r20, r21, r22 }.
local AXIS_DIRS = {
	{ 1, 0, 0 },
	{ -1, 0, 0 },
	{ 0, 1, 0 },
	{ 0, -1, 0 },
	{ 0, 0, 1 },
	{ 0, 0, -1 },
}

local AXIS_ROTATIONS: { { number } } = {}
do
	for _, x in ipairs(AXIS_DIRS) do
		for _, y in ipairs(AXIS_DIRS) do
			if x[1] * y[1] + x[2] * y[2] + x[3] * y[3] == 0 then
				-- z = x cross y (right-handed, det = +1)
				local zx = x[2] * y[3] - x[3] * y[2]
				local zy = x[3] * y[1] - x[1] * y[3]
				local zz = x[1] * y[2] - x[2] * y[1]
				table.insert(AXIS_ROTATIONS, {
					x[1], y[1], zx,
					x[2], y[2], zy,
					x[3], y[3], zz,
				})
			end
		end
	end
end

-- Map packed axis-aligned rotation key -> 0..23 index for O(1) encode lookup.
local AXIS_ROT_LOOKUP: { [number]: number } = {}
do
	local function axisCode(a: number, b: number, c: number): number
		if a == 1 then
			return 0
		elseif a == -1 then
			return 1
		elseif b == 1 then
			return 2
		elseif b == -1 then
			return 3
		elseif c == 1 then
			return 4
		else
			return 5
		end
	end
	for idx, m in ipairs(AXIS_ROTATIONS) do
		local xCode = axisCode(m[1], m[4], m[7])
		local yCode = axisCode(m[2], m[5], m[8])
		AXIS_ROT_LOOKUP[xCode * 6 + yCode] = idx - 1
	end
end

local function snapUnitAxis(a: number, b: number, c: number): number?
	local aa, ab, ac = math.abs(a), math.abs(b), math.abs(c)
	if aa > 0.99999 and ab < 1e-5 and ac < 1e-5 then
		return if a > 0 then 0 else 1
	elseif ab > 0.99999 and aa < 1e-5 and ac < 1e-5 then
		return if b > 0 then 2 else 3
	elseif ac > 0.99999 and aa < 1e-5 and ab < 1e-5 then
		return if c > 0 then 4 else 5
	end
	return nil
end

local Codec = {}

Codec.MAX_RELIABLE_BYTES = MAX_RELIABLE_BYTES
Codec.MAX_UNRELIABLE_BYTES = MAX_UNRELIABLE_BYTES
Codec.UNRELIABLE_SEND_WARN_BYTES = UNRELIABLE_SEND_WARN_BYTES

function Codec._setEnv(
	typeofFn: ((value: any) -> string)?,
	constructors: { [string]: any }?,
	enumRoot: any
)
	customTypeof = typeofFn
	customConstructors = constructors
	customEnum = enumRoot
	activeTypeof = typeofFn or typeof
	activeVector3 = if constructors ~= nil and constructors.Vector3 ~= nil then constructors.Vector3 else Vector3
	activeCFrame = if constructors ~= nil and constructors.CFrame ~= nil then constructors.CFrame else CFrame
end

function Codec.typeof(v: any): string
	return activeTypeof(v)
end

function Codec.newVector3(x: number, y: number, z: number): any
	return activeVector3.new(x, y, z)
end

function Codec.getEnum(enumName: string): any
	local root = getEnumRoot()
	if root == nil then
		return nil
	end
	local ok, e = pcall(function()
		return root[enumName]
	end)
	return if ok then e else nil
end

function Codec.ensure(buf: buffer, off: number, needed: number, maxBytes: number): buffer
	local target = off + needed
	if target > maxBytes then
		error("packet exceeds maximum wire size", 0)
	end
	local cap = bufEnsureLen(buf)
	if target <= cap then
		return buf
	end
	local nextCap = cap
	if nextCap < 32 then
		nextCap = 32
	end
	while nextCap < target do
		nextCap *= 2
	end
	if nextCap > maxBytes then
		nextCap = maxBytes
	end
	local grown = bufCreate(nextCap)
	if off > 0 then
		bufCopy(grown, 0, buf, 0, off)
	end
	if buf == scratchBuf then
		scratchBuf = grown
		scratchCap = nextCap
	end
	return grown
end

--- Runs a dynamic-size writer with the reusable scratch buffer and an exception-safe guard.
--- `writerFn(buf, off, refs, ...)` must return `(finalBuf, finalOff, refCount?)`.
function Codec.encodeDynamic(
	maxBytes: number,
	hasRefs: boolean,
	writerFn: (buffer, number, { any }?, ...any) -> (buffer, number, number?),
	...: any
): (boolean, any, { any }?, number)
	local useScratch = not scratchInUse
	local workBuf: buffer
	if useScratch then
		scratchInUse = true
		workBuf = scratchBuf
	else
		workBuf = buffer.create(math.min(SCRATCH_INITIAL_BYTES, maxBytes))
	end

	local refs: { any }? = if hasRefs then {} else nil
	local ok, resBuf, resOff, refCount = pcall(writerFn, workBuf, 0, refs, ...)
	if useScratch then
		scratchInUse = false
	end

	if not ok then
		return false, tostring(resBuf), nil, 0
	end

	local len = resOff :: number
	if len > maxBytes then
		return false, "packet exceeds maximum wire size", nil, 0
	end

	local out = buffer.create(len)
	if len > 0 then
		buffer.copy(out, 0, resBuf :: buffer, 0, len)
	end
	return true, out, refs, if type(refCount) == "number" then refCount else 0
end

--- Runs a fixed-size writer directly into an exact-sized output buffer (zero scratch copy).
function Codec.encodeFixed(
	fixedBytes: number,
	hasRefs: boolean,
	writerFn: (buffer, { any }?, ...any) -> number?,
	...: any
): (boolean, any, { any }?, number)
	local out = buffer.create(fixedBytes)
	local refs: { any }? = if hasRefs then {} else nil
	local ok, refCount = pcall(writerFn, out, refs, ...)
	if not ok then
		return false, tostring(refCount), nil, 0
	end
	return true, out, refs, if type(refCount) == "number" then refCount else 0
end

-- Compact length prefix (supports values up to 1 MiB+ for configurable max_packet_bytes):
--   < 254 -> 1 byte (u8)
--   < 65536 -> 0xFE + u16 (3 bytes)
--   <= 4294967295 -> 0xFF + u32 (5 bytes)
function Codec.writeLen(buf: buffer, off: number, n: number, maxBytes: number): (buffer, number)
	if n < 0 or n > maxBytes then
		error("length out of range", 0)
	end
	if n < 254 then
		buf = Codec.ensure(buf, off, 1, maxBytes)
		buffer.writeu8(buf, off, n)
		return buf, off + 1
	elseif n < 65536 then
		buf = Codec.ensure(buf, off, 3, maxBytes)
		buffer.writeu8(buf, off, 254)
		buffer.writeu16(buf, off + 1, n)
		return buf, off + 3
	end
	buf = Codec.ensure(buf, off, 5, maxBytes)
	buffer.writeu8(buf, off, 255)
	buffer.writeu32(buf, off + 1, n)
	return buf, off + 5
end

function Codec.readLen(buf: buffer, off: number): (number, number)
	local first = buffer.readu8(buf, off)
	if first < 254 then
		return first, off + 1
	elseif first == 254 then
		return buffer.readu16(buf, off + 1), off + 3
	end
	return buffer.readu32(buf, off + 1), off + 5
end

-- Compact u32 prefix (used for requestId and Enum.Value):
--   < 254 -> 1 byte (u8)
--   < 65536 -> 0xFE + u16 (3 bytes)
--   <= 4294967295 -> 0xFF + u32 (5 bytes)
function Codec.writeU32Compact(buf: buffer, off: number, n: number, maxBytes: number): (buffer, number)
	if type(n) ~= "number" or n ~= n or n < 0 or n > 4294967295 or n % 1 ~= 0 then
		error("expected unsigned integer", 0)
	end
	if n < 254 then
		buf = Codec.ensure(buf, off, 1, maxBytes)
		buffer.writeu8(buf, off, n)
		return buf, off + 1
	elseif n < 65536 then
		buf = Codec.ensure(buf, off, 3, maxBytes)
		buffer.writeu8(buf, off, 254)
		buffer.writeu16(buf, off + 1, n)
		return buf, off + 3
	end
	buf = Codec.ensure(buf, off, 5, maxBytes)
	buffer.writeu8(buf, off, 255)
	buffer.writeu32(buf, off + 1, n)
	return buf, off + 5
end

function Codec.readU32Compact(buf: buffer, off: number): (number, number)
	local first = buffer.readu8(buf, off)
	if first < 254 then
		return first, off + 1
	elseif first == 254 then
		return buffer.readu16(buf, off + 1), off + 3
	end
	return buffer.readu32(buf, off + 1), off + 5
end

-- Request envelope helpers:
--   C->S: [requestId: u32Compact][argsPayload...]
--   S->C: [requestId: u32Compact][status: u8 (1=ok, 0=err)][returnPayload | errString]
function Codec.encodeRequestEnvelope(
	requestId: number,
	argsBuf: buffer?,
	maxBytes: number
): buffer
	local payloadLen = if argsBuf ~= nil then buffer.len(argsBuf) else 0
	local idLen = if requestId < 254 then 1 elseif requestId < 65536 then 3 else 5
	if idLen + payloadLen > maxBytes then
		error("request exceeds maximum wire size", 0)
	end
	local out = buffer.create(idLen + payloadLen)
	local _, off = Codec.writeU32Compact(out, 0, requestId, maxBytes)
	if argsBuf ~= nil and payloadLen > 0 then
		buffer.copy(out, off, argsBuf, 0, payloadLen)
	end
	return out
end

function Codec.readRequestHeader(rawBuf: any, maxBytes: number): (boolean, number, number)
	if type(rawBuf) ~= "buffer" then
		return false, 0, 0
	end
	local totalLen = buffer.len(rawBuf)
	if totalLen == 0 or totalLen > maxBytes then
		return false, 0, 0
	end
	local ok, reqId, off = pcall(Codec.readU32Compact, rawBuf, 0)
	if not ok or type(reqId) ~= "number" or reqId < 1 then
		return false, 0, 0
	end
	return true, reqId, off
end

function Codec.encodeReplyOk(requestId: number, retBuf: buffer?, maxBytes: number?): buffer
	local limit = maxBytes or MAX_RELIABLE_BYTES
	local payloadLen = if retBuf ~= nil then buffer.len(retBuf) else 0
	local idLen = if requestId < 254 then 1 elseif requestId < 65536 then 3 else 5
	if idLen + 1 + payloadLen > limit then
		error("reply exceeds maximum wire size", 0)
	end
	local out = buffer.create(idLen + 1 + payloadLen)
	local _, off = Codec.writeU32Compact(out, 0, requestId, limit)
	buffer.writeu8(out, off, 1)
	if retBuf ~= nil and payloadLen > 0 then
		buffer.copy(out, off + 1, retBuf, 0, payloadLen)
	end
	return out
end

function Codec.encodeReplyErr(requestId: number, reason: string, maxBytes: number?): buffer
	local limit = maxBytes or MAX_RELIABLE_BYTES
	local reasonLen = #reason
	if reasonLen > 512 then
		reason = string.sub(reason, 1, 512)
		reasonLen = 512
	end
	local idLen = if requestId < 254 then 1 elseif requestId < 65536 then 3 else 5
	local lenPrefixSize = if reasonLen < 254 then 1 else 3
	local out = buffer.create(idLen + 1 + lenPrefixSize + reasonLen)
	local _, off = Codec.writeU32Compact(out, 0, requestId, limit)
	buffer.writeu8(out, off, 0)
	local _, nextOff = Codec.writeLen(out, off + 1, reasonLen, limit)
	if reasonLen > 0 then
		buffer.writestring(out, nextOff, reason, reasonLen)
	end
	return out
end

function Codec.readReplyHeader(rawBuf: any, maxBytes: number?): (boolean, number, boolean, number, string?)
	local limit = maxBytes or MAX_RELIABLE_BYTES
	if type(rawBuf) ~= "buffer" then
		return false, 0, false, 0, nil
	end
	local totalLen = buffer.len(rawBuf)
	if totalLen < 2 or totalLen > limit then
		return false, 0, false, 0, nil
	end
	local ok, reqId, off = pcall(Codec.readU32Compact, rawBuf, 0)
	if not ok or off >= totalLen then
		return false, 0, false, 0, nil
	end
	local statusByte = buffer.readu8(rawBuf, off)
	if statusByte == 1 then
		return true, reqId, true, off + 1, nil
	elseif statusByte == 0 then
		local okErr, errLen, strOff = pcall(Codec.readLen, rawBuf, off + 1)
		if not okErr or strOff + errLen ~= totalLen then
			return true, reqId, false, totalLen, "Internal server error"
		end
		local msg = if errLen > 0 then buffer.readstring(rawBuf, strOff, errLen) else ""
		return true, reqId, false, totalLen, msg
	end
	return false, reqId, false, 0, nil
end

-- Primitive & Roblox datatype codecs

function Codec.writeBool(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if type(v) ~= "boolean" then
		error("expected boolean", 0)
	end
	buf = Codec.ensure(buf, off, 1, maxBytes)
	buffer.writeu8(buf, off, if v then 1 else 0)
	return buf, off + 1
end

function Codec.readBool(buf: buffer, off: number): (boolean, number)
	local b = buffer.readu8(buf, off)
	if b == 0 then
		return false, off + 1
	elseif b == 1 then
		return true, off + 1
	end
	error("invalid boolean byte", 0)
end

function Codec.writeF64(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if not isFinite(v) then
		error("expected finite number", 0)
	end
	buf = Codec.ensure(buf, off, 8, maxBytes)
	buffer.writef64(buf, off, v)
	return buf, off + 8
end

function Codec.readF64(buf: buffer, off: number): (number, number)
	local v = buffer.readf64(buf, off)
	if not isFinite(v) then
		error("non-finite number", 0)
	end
	return v, off + 8
end

function Codec.writeString(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if type(v) ~= "string" then
		error("expected string", 0)
	end
	local len = #v
	buf, off = Codec.writeLen(buf, off, len, maxBytes)
	if len > 0 then
		buf = Codec.ensure(buf, off, len, maxBytes)
		buffer.writestring(buf, off, v, len)
		off += len
	end
	return buf, off
end

function Codec.readString(buf: buffer, off: number): (string, number)
	local len, nextOff = Codec.readLen(buf, off)
	if len == 0 then
		return "", nextOff
	end
	local s = buffer.readstring(buf, nextOff, len)
	return s, nextOff + len
end

function Codec.writeBuffer(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if type(v) ~= "buffer" then
		error("expected buffer", 0)
	end
	local len = buffer.len(v)
	buf, off = Codec.writeLen(buf, off, len, maxBytes)
	if len > 0 then
		buf = Codec.ensure(buf, off, len, maxBytes)
		buffer.copy(buf, off, v, 0, len)
		off += len
	end
	return buf, off
end

function Codec.readBuffer(buf: buffer, off: number): (buffer, number)
	local len, nextOff = Codec.readLen(buf, off)
	local out = buffer.create(len)
	if len > 0 then
		if nextOff + len > buffer.len(buf) then
			error("truncated buffer", 0)
		end
		buffer.copy(out, 0, buf, nextOff, len)
	end
	return out, nextOff + len
end

function Codec.writeVector3(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if activeTypeof(v) ~= "Vector3" then
		error("expected Vector3", 0)
	end
	local x, y, z = v.X, v.Y, v.Z
	if (x * 0 + y * 0 + z * 0) ~= 0 then
		error("Vector3 contains non-finite component", 0)
	end
	buf = Codec.ensure(buf, off, 12, maxBytes)
	bufWriteF32(buf, off, x)
	bufWriteF32(buf, off + 4, y)
	bufWriteF32(buf, off + 8, z)
	return buf, off + 12
end

function Codec.readVector3(buf: buffer, off: number): (any, number)
	local x = bufReadF32(buf, off)
	local y = bufReadF32(buf, off + 4)
	local z = bufReadF32(buf, off + 8)
	if (x * 0 + y * 0 + z * 0) ~= 0 then
		error("non-finite Vector3", 0)
	end
	return activeVector3.new(x, y, z), off + 12
end

function Codec.writeVector2(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "Vector2" then
		error("expected Vector2", 0)
	end
	local x, y = v.X, v.Y
	if not (isFinite(x) and isFinite(y)) then
		error("Vector2 contains non-finite component", 0)
	end
	buf = Codec.ensure(buf, off, 8, maxBytes)
	buffer.writef32(buf, off, x)
	buffer.writef32(buf, off + 4, y)
	return buf, off + 8
end

function Codec.readVector2(buf: buffer, off: number): (any, number)
	local x = buffer.readf32(buf, off)
	local y = buffer.readf32(buf, off + 4)
	if not (isFinite(x) and isFinite(y)) then
		error("non-finite Vector2", 0)
	end
	local ctor = getCtor("Vector2", Vector2)
	return ctor.new(x, y), off + 8
end

function Codec.writeVector3int16(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "Vector3int16" then
		error("expected Vector3int16", 0)
	end
	buf = Codec.ensure(buf, off, 6, maxBytes)
	buffer.writei16(buf, off, v.X)
	buffer.writei16(buf, off + 2, v.Y)
	buffer.writei16(buf, off + 4, v.Z)
	return buf, off + 6
end

function Codec.readVector3int16(buf: buffer, off: number): (any, number)
	local x = buffer.readi16(buf, off)
	local y = buffer.readi16(buf, off + 2)
	local z = buffer.readi16(buf, off + 4)
	local ctor = getCtor("Vector3int16", Vector3int16)
	return ctor.new(x, y, z), off + 6
end

function Codec.writeVector2int16(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "Vector2int16" then
		error("expected Vector2int16", 0)
	end
	buf = Codec.ensure(buf, off, 4, maxBytes)
	buffer.writei16(buf, off, v.X)
	buffer.writei16(buf, off + 2, v.Y)
	return buf, off + 4
end

function Codec.readVector2int16(buf: buffer, off: number): (any, number)
	local x = buffer.readi16(buf, off)
	local y = buffer.readi16(buf, off + 2)
	local ctor = getCtor("Vector2int16", Vector2int16)
	return ctor.new(x, y), off + 4
end

function Codec.writeColor3(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "Color3" then
		error("expected Color3", 0)
	end
	local r, g, b = v.R, v.G, v.B
	if not (isFinite(r) and isFinite(g) and isFinite(b)) then
		error("Color3 contains non-finite component", 0)
	end
	buf = Codec.ensure(buf, off, 12, maxBytes)
	buffer.writef32(buf, off, r)
	buffer.writef32(buf, off + 4, g)
	buffer.writef32(buf, off + 8, b)
	return buf, off + 12
end

function Codec.readColor3(buf: buffer, off: number): (any, number)
	local r = buffer.readf32(buf, off)
	local g = buffer.readf32(buf, off + 4)
	local b = buffer.readf32(buf, off + 8)
	if not (isFinite(r) and isFinite(g) and isFinite(b)) then
		error("non-finite Color3", 0)
	end
	local ctor = getCtor("Color3", Color3)
	return ctor.new(r, g, b), off + 12
end

function Codec.writeBrickColor(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "BrickColor" then
		error("expected BrickColor", 0)
	end
	local num = v.Number
	if not isFinite(num) or num < 0 or num > 65535 then
		error("invalid BrickColor number", 0)
	end
	buf = Codec.ensure(buf, off, 2, maxBytes)
	buffer.writeu16(buf, off, num)
	return buf, off + 2
end

function Codec.readBrickColor(buf: buffer, off: number): (any, number)
	local num = buffer.readu16(buf, off)
	local ctor = getCtor("BrickColor", BrickColor)
	local bc = ctor.new(num)
	if bc.Number ~= num then
		error("invalid BrickColor number", 0)
	end
	return bc, off + 2
end

function Codec.writeUDim(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "UDim" then
		error("expected UDim", 0)
	end
	local scale, offsetVal = v.Scale, v.Offset
	if not (isFinite(scale) and isFinite(offsetVal)) then
		error("UDim contains non-finite component", 0)
	end
	buf = Codec.ensure(buf, off, 8, maxBytes)
	buffer.writef32(buf, off, scale)
	buffer.writei32(buf, off + 4, offsetVal)
	return buf, off + 8
end

function Codec.readUDim(buf: buffer, off: number): (any, number)
	local scale = buffer.readf32(buf, off)
	local offsetVal = buffer.readi32(buf, off + 4)
	if not isFinite(scale) then
		error("non-finite UDim", 0)
	end
	local ctor = getCtor("UDim", UDim)
	return ctor.new(scale, offsetVal), off + 8
end

function Codec.writeUDim2(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "UDim2" then
		error("expected UDim2", 0)
	end
	local x, y = v.X, v.Y
	if
		x == nil
		or y == nil
		or not (isFinite(x.Scale) and isFinite(x.Offset) and isFinite(y.Scale) and isFinite(y.Offset))
	then
		error("UDim2 contains non-finite component", 0)
	end
	buf = Codec.ensure(buf, off, 16, maxBytes)
	buffer.writef32(buf, off, x.Scale)
	buffer.writei32(buf, off + 4, x.Offset)
	buffer.writef32(buf, off + 8, y.Scale)
	buffer.writei32(buf, off + 12, y.Offset)
	return buf, off + 16
end

function Codec.readUDim2(buf: buffer, off: number): (any, number)
	local xs = buffer.readf32(buf, off)
	local xo = buffer.readi32(buf, off + 4)
	local ys = buffer.readf32(buf, off + 8)
	local yo = buffer.readi32(buf, off + 12)
	if not (isFinite(xs) and isFinite(ys)) then
		error("non-finite UDim2", 0)
	end
	local ctor = getCtor("UDim2", UDim2)
	return ctor.new(xs, xo, ys, yo), off + 16
end

-- 4-mode lossless CFrame codec:
--   0 = identity rotation (13 B)
--   1 = 24 axis-aligned right-handed rotations (14 B)
--   2 = orthonormal scaled axis-angle (25 B)
--   3 = full 12 x f32 matrix for skewed/non-orthonormal CFrames (49 B)
function Codec.writeCFrame(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if activeTypeof(v) ~= "CFrame" then
		error("expected CFrame", 0)
	end
	local px, py, pz, r00, r01, r02, r10, r11, r12, r20, r21, r22 = v:GetComponents()
	if
		(
			px * 0
			+ py * 0
			+ pz * 0
			+ r00 * 0
			+ r01 * 0
			+ r02 * 0
			+ r10 * 0
			+ r11 * 0
			+ r12 * 0
			+ r20 * 0
			+ r21 * 0
			+ r22 * 0
		) ~= 0
	then
		error("CFrame contains non-finite component", 0)
	end

	-- Mode 0: identity rotation
	if
		mathAbs(r00 - 1) < 1e-5
		and mathAbs(r11 - 1) < 1e-5
		and mathAbs(r22 - 1) < 1e-5
		and mathAbs(r01) < 1e-5
		and mathAbs(r02) < 1e-5
		and mathAbs(r10) < 1e-5
		and mathAbs(r12) < 1e-5
		and mathAbs(r20) < 1e-5
		and mathAbs(r21) < 1e-5
	then
		buf = Codec.ensure(buf, off, 13, maxBytes)
		bufWriteU8(buf, off, 0)
		bufWriteF32(buf, off + 1, px)
		bufWriteF32(buf, off + 5, py)
		bufWriteF32(buf, off + 9, pz)
		return buf, off + 13
	end

	-- Mode 1: axis-aligned right-handed rotation
	local xAxis = snapUnitAxis(r00, r10, r20)
	local yAxis = if xAxis ~= nil then snapUnitAxis(r01, r11, r21) else nil
	if xAxis ~= nil and yAxis ~= nil then
		local rotIdx = AXIS_ROT_LOOKUP[xAxis * 6 + yAxis]
		if rotIdx ~= nil then
			local m = AXIS_ROTATIONS[rotIdx + 1]
			if
				mathAbs(r02 - m[3]) < 1e-5
				and mathAbs(r12 - m[6]) < 1e-5
				and mathAbs(r22 - m[9]) < 1e-5
			then
				buf = Codec.ensure(buf, off, 14, maxBytes)
				bufWriteU8(buf, off, 1)
				bufWriteF32(buf, off + 1, px)
				bufWriteF32(buf, off + 5, py)
				bufWriteF32(buf, off + 9, pz)
				bufWriteU8(buf, off + 13, rotIdx)
				return buf, off + 14
			end
		end
	end

	-- Check orthonormality (det ~= +1, unit orthogonal columns) for Mode 2
	local len0 = r00 * r00 + r10 * r10 + r20 * r20
	local len1 = r01 * r01 + r11 * r11 + r21 * r21
	local len2 = r02 * r02 + r12 * r12 + r22 * r22
	local dot01 = r00 * r01 + r10 * r11 + r20 * r21
	local dot02 = r00 * r02 + r10 * r12 + r20 * r22
	local dot12 = r01 * r02 + r11 * r12 + r21 * r22
	local det = r00 * (r11 * r22 - r12 * r21) - r01 * (r10 * r22 - r12 * r20) + r02 * (r10 * r21 - r11 * r20)
	if
		mathAbs(len0 - 1) < 1e-3
		and mathAbs(len1 - 1) < 1e-3
		and mathAbs(len2 - 1) < 1e-3
		and mathAbs(dot01) < 1e-3
		and mathAbs(dot02) < 1e-3
		and mathAbs(dot12) < 1e-3
		and det > 0.99
	then
		-- Fast allocation-free axis-angle extraction for angles away from 180 degrees.
		-- Uses the skew-symmetric off-diagonal norm (2*sin(a)) to avoid cancellation at tiny angles.
		local cosA = (r00 + r11 + r22 - 1) * 0.5
		if cosA > -0.999 then
			local sx = r21 - r12
			local sy = r02 - r20
			local sz = r10 - r01
			local twoSinA = mathSqrt(sx * sx + sy * sy + sz * sz)
			if twoSinA < 2e-6 then
				buf = Codec.ensure(buf, off, 13, maxBytes)
				bufWriteU8(buf, off, 0)
				bufWriteF32(buf, off + 1, px)
				bufWriteF32(buf, off + 5, py)
				bufWriteF32(buf, off + 9, pz)
				return buf, off + 13
			end
			local scale = mathAtan2(twoSinA * 0.5, cosA) / twoSinA
			buf = Codec.ensure(buf, off, 25, maxBytes)
			bufWriteU8(buf, off, 2)
			bufWriteF32(buf, off + 1, px)
			bufWriteF32(buf, off + 5, py)
			bufWriteF32(buf, off + 9, pz)
			bufWriteF32(buf, off + 13, sx * scale)
			bufWriteF32(buf, off + 17, sy * scale)
			bufWriteF32(buf, off + 21, sz * scale)
			return buf, off + 25
		elseif type(v.ToAxisAngle) == "function" then
			local axis, angle = v:ToAxisAngle()
			if axis ~= nil and (angle * 0 + axis.X * 0 + axis.Y * 0 + axis.Z * 0) == 0 then
				buf = Codec.ensure(buf, off, 25, maxBytes)
				bufWriteU8(buf, off, 2)
				bufWriteF32(buf, off + 1, px)
				bufWriteF32(buf, off + 5, py)
				bufWriteF32(buf, off + 9, pz)
				bufWriteF32(buf, off + 13, axis.X * angle)
				bufWriteF32(buf, off + 17, axis.Y * angle)
				bufWriteF32(buf, off + 21, axis.Z * angle)
				return buf, off + 25
			end
		end
	end

	-- Mode 3: full 12 x f32 matrix (non-orthonormal / skewed / scaled)
	buf = Codec.ensure(buf, off, 49, maxBytes)
	bufWriteU8(buf, off, 3)
	bufWriteF32(buf, off + 1, px)
	bufWriteF32(buf, off + 5, py)
	bufWriteF32(buf, off + 9, pz)
	bufWriteF32(buf, off + 13, r00)
	bufWriteF32(buf, off + 17, r01)
	bufWriteF32(buf, off + 21, r02)
	bufWriteF32(buf, off + 25, r10)
	bufWriteF32(buf, off + 29, r11)
	bufWriteF32(buf, off + 33, r12)
	bufWriteF32(buf, off + 37, r20)
	bufWriteF32(buf, off + 41, r21)
	bufWriteF32(buf, off + 45, r22)
	return buf, off + 49
end

function Codec.readCFrame(buf: buffer, off: number): (any, number)
	local mode = bufReadU8(buf, off)
	local px = bufReadF32(buf, off + 1)
	local py = bufReadF32(buf, off + 5)
	local pz = bufReadF32(buf, off + 9)
	if (px * 0 + py * 0 + pz * 0) ~= 0 then
		error("non-finite CFrame position", 0)
	end
	if mode == 0 then
		return activeCFrame.new(px, py, pz), off + 13
	elseif mode == 1 then
		local rotIdx = bufReadU8(buf, off + 13)
		local m = AXIS_ROTATIONS[rotIdx + 1]
		if m == nil then
			error("invalid CFrame rotation index", 0)
		end
		return activeCFrame.new(px, py, pz, m[1], m[2], m[3], m[4], m[5], m[6], m[7], m[8], m[9]), off + 14
	elseif mode == 2 then
		local rx = bufReadF32(buf, off + 13)
		local ry = bufReadF32(buf, off + 17)
		local rz = bufReadF32(buf, off + 21)
		if (rx * 0 + ry * 0 + rz * 0) ~= 0 then
			error("non-finite CFrame rotation", 0)
		end
		local angle = mathSqrt(rx * rx + ry * ry + rz * rz)
		if angle < 1e-6 then
			return activeCFrame.new(px, py, pz), off + 25
		end
		local inv = 1 / angle
		local ux = rx * inv
		local uy = ry * inv
		local uz = rz * inv
		local c = mathCos(angle)
		local s = mathSin(angle)
		local t = 1 - c
		local tx, ty = t * ux, t * uy
		return activeCFrame.new(
			px,
			py,
			pz,
			tx * ux + c,
			tx * uy - s * uz,
			tx * uz + s * uy,
			tx * uy + s * uz,
			ty * uy + c,
			ty * uz - s * ux,
			tx * uz - s * uy,
			ty * uz + s * ux,
			t * uz * uz + c
		),
			off + 25
	elseif mode == 3 then
		local r00 = bufReadF32(buf, off + 13)
		local r01 = bufReadF32(buf, off + 17)
		local r02 = bufReadF32(buf, off + 21)
		local r10 = bufReadF32(buf, off + 25)
		local r11 = bufReadF32(buf, off + 29)
		local r12 = bufReadF32(buf, off + 33)
		local r20 = bufReadF32(buf, off + 37)
		local r21 = bufReadF32(buf, off + 41)
		local r22 = bufReadF32(buf, off + 45)
		if (r00 * 0 + r01 * 0 + r02 * 0 + r10 * 0 + r11 * 0 + r12 * 0 + r20 * 0 + r21 * 0 + r22 * 0) ~= 0 then
			error("non-finite CFrame matrix", 0)
		end
		return activeCFrame.new(px, py, pz, r00, r01, r02, r10, r11, r12, r20, r21, r22), off + 49
	end
	error("invalid CFrame mode", 0)
end

function Codec.writeDateTime(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "DateTime" then
		error("expected DateTime", 0)
	end
	local ms = v.UnixTimestampMillis
	if not isFinite(ms) then
		error("DateTime contains non-finite timestamp", 0)
	end
	buf = Codec.ensure(buf, off, 8, maxBytes)
	buffer.writef64(buf, off, ms)
	return buf, off + 8
end

function Codec.readDateTime(buf: buffer, off: number): (any, number)
	local ms = buffer.readf64(buf, off)
	if not isFinite(ms) then
		error("non-finite DateTime", 0)
	end
	local ctor = getCtor("DateTime", DateTime)
	return ctor.fromUnixTimestampMillis(ms), off + 8
end

function Codec.writeFaces(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "Faces" then
		error("expected Faces", 0)
	end
	local mask = (if v.Right then 1 else 0)
		+ (if v.Top then 2 else 0)
		+ (if v.Back then 4 else 0)
		+ (if v.Left then 8 else 0)
		+ (if v.Bottom then 16 else 0)
		+ (if v.Front then 32 else 0)
	buf = Codec.ensure(buf, off, 1, maxBytes)
	buffer.writeu8(buf, off, mask)
	return buf, off + 1
end

function Codec.readFaces(buf: buffer, off: number): (any, number)
	local mask = buffer.readu8(buf, off)
	if mask >= 64 then
		error("invalid Faces bitmask", 0)
	end
	local enumRoot = getEnumRoot()
	local normalId = enumRoot.NormalId
	local facesList = {}
	if bit32.band(mask, 1) ~= 0 then
		table.insert(facesList, normalId.Right)
	end
	if bit32.band(mask, 2) ~= 0 then
		table.insert(facesList, normalId.Top)
	end
	if bit32.band(mask, 4) ~= 0 then
		table.insert(facesList, normalId.Back)
	end
	if bit32.band(mask, 8) ~= 0 then
		table.insert(facesList, normalId.Left)
	end
	if bit32.band(mask, 16) ~= 0 then
		table.insert(facesList, normalId.Bottom)
	end
	if bit32.band(mask, 32) ~= 0 then
		table.insert(facesList, normalId.Front)
	end
	local ctor = getCtor("Faces", Faces)
	return ctor.new(table.unpack(facesList)), off + 1
end

function Codec.writeAxes(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "Axes" then
		error("expected Axes", 0)
	end
	local mask = (if v.X then 1 else 0) + (if v.Y then 2 else 0) + (if v.Z then 4 else 0)
	buf = Codec.ensure(buf, off, 1, maxBytes)
	buffer.writeu8(buf, off, mask)
	return buf, off + 1
end

function Codec.readAxes(buf: buffer, off: number): (any, number)
	local mask = buffer.readu8(buf, off)
	if mask >= 8 then
		error("invalid Axes bitmask", 0)
	end
	local enumRoot = getEnumRoot()
	local axisEnum = enumRoot.Axis
	local list = {}
	if bit32.band(mask, 1) ~= 0 then
		table.insert(list, axisEnum.X)
	end
	if bit32.band(mask, 2) ~= 0 then
		table.insert(list, axisEnum.Y)
	end
	if bit32.band(mask, 4) ~= 0 then
		table.insert(list, axisEnum.Z)
	end
	local ctor = getCtor("Axes", Axes)
	return ctor.new(table.unpack(list)), off + 1
end

function Codec.writeRegion3int16(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "Region3int16" then
		error("expected Region3int16", 0)
	end
	local mn, mx = v.Min, v.Max
	if mn == nil or mx == nil then
		error("invalid Region3int16", 0)
	end
	buf = Codec.ensure(buf, off, 12, maxBytes)
	buffer.writei16(buf, off, mn.X)
	buffer.writei16(buf, off + 2, mn.Y)
	buffer.writei16(buf, off + 4, mn.Z)
	buffer.writei16(buf, off + 6, mx.X)
	buffer.writei16(buf, off + 8, mx.Y)
	buffer.writei16(buf, off + 10, mx.Z)
	return buf, off + 12
end

function Codec.readRegion3int16(buf: buffer, off: number): (any, number)
	local v3Ctor = getCtor("Vector3int16", Vector3int16)
	local r3Ctor = getCtor("Region3int16", Region3int16)
	local mn = v3Ctor.new(buffer.readi16(buf, off), buffer.readi16(buf, off + 2), buffer.readi16(buf, off + 4))
	local mx = v3Ctor.new(buffer.readi16(buf, off + 6), buffer.readi16(buf, off + 8), buffer.readi16(buf, off + 10))
	return r3Ctor.new(mn, mx), off + 12
end

function Codec.writeEnum(buf: buffer, off: number, v: any, enumObj: any, enumName: string, maxBytes: number): (buffer, number)
	if getTypeName(v) ~= "EnumItem" then
		error("expected Enum." .. enumName, 0)
	end
	if enumObj ~= nil then
		if v.EnumType ~= enumObj then
			error("expected Enum." .. enumName, 0)
		end
	elseif tostring(v.EnumType) ~= ("Enum." .. enumName) then
		error("expected Enum." .. enumName, 0)
	end
	return Codec.writeU32Compact(buf, off, v.Value, maxBytes)
end

local enumLookupMode: { [any]: boolean | { [number]: any } } = setmetatable({}, { __mode = "k" }) :: any

local function lookupEnumValue(target: any, val: number): any
	local mode = enumLookupMode[target]
	if mode == true then
		return target:FromValue(val)
	elseif type(mode) == "table" then
		return (mode :: { [number]: any })[val]
	end
	local ok, item = pcall(function()
		return target:FromValue(val)
	end)
	if ok then
		enumLookupMode[target] = true
		return item
	end
	local map: { [number]: any } = {}
	local itemsOk, items = pcall(function()
		return target:GetEnumItems()
	end)
	if itemsOk and type(items) == "table" then
		for _, it in ipairs(items) do
			map[it.Value] = it
		end
	end
	enumLookupMode[target] = map
	return map[val]
end

function Codec.readEnum(buf: buffer, off: number, enumObj: any, enumName: string): (any, number)
	local val, nextOff = Codec.readU32Compact(buf, off)
	local target = enumObj or Codec.getEnum(enumName)
	if target == nil then
		error("unknown Enum." .. enumName, 0)
	end
	local item = lookupEnumValue(target, val)
	if item == nil then
		error("invalid Enum." .. enumName .. " value", 0)
	end
	return item, nextOff
end

return table.freeze(Codec)
