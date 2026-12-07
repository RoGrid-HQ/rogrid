--!strict
--!native
--!optimize 2

-- RoGrid binary buffer codec runtime helper.
-- Provides exception-safe scratch buffer management, compact length/u32 prefixes,
-- lossless Roblox datatype codecs (including Cayley-Gibbs + smallest-three CFrame),
-- and injectable constructors for Lune tests.

local MAX_RELIABLE_BYTES = 65536
local MAX_BATCH_MESSAGES = 256
local MAX_UNRELIABLE_BYTES = 1024
local MAX_REFS = 2048
local UNRELIABLE_SEND_WARN_BYTES = 850
local SCRATCH_INITIAL_BYTES = 256

local customTypeof: ((value: any) -> string)? = nil
local customConstructors: { [string]: any }? = nil
local customEnum: any = nil

local activeTypeof: (value: any) -> string = typeof
local activeVector3: any = Vector3
local activeCFrame: any = CFrame
local activeVector3New: any = if Vector3 ~= nil then (Vector3 :: any).new else nil
local activeCFrameNew: any = if CFrame ~= nil then (CFrame :: any).new else nil
local envListeners: { ((typeofFn: (any) -> string, vec3NewFn: any, cfNewFn: any) -> ()) } = {}

local bufEnsureLen = buffer.len
local bufCreate = buffer.create
local bufCopy = buffer.copy
local bufWriteU8 = buffer.writeu8
local bufReadU8 = buffer.readu8
local bufWriteU16 = buffer.writeu16
local bufReadU16 = buffer.readu16
local bufWriteU32 = buffer.writeu32
local bufReadU32 = buffer.readu32
local bufWriteF32 = buffer.writef32
local bufReadF32 = buffer.readf32
local bufWriteStr = buffer.writestring
local bufReadStr = buffer.readstring
local mathAbs = math.abs
local mathSqrt = math.sqrt
local mathMax = math.max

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

-- Reusable scratch buffer for dynamic-size encodes (take-and-return pattern: exception & re-entrancy safe).
local scratchBuf: buffer? = buffer.create(SCRATCH_INITIAL_BYTES)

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
	local aa, ab, ac = mathAbs(a), mathAbs(b), mathAbs(c)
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
Codec.MAX_BATCH_MESSAGES = MAX_BATCH_MESSAGES
Codec.MAX_UNRELIABLE_BYTES = MAX_UNRELIABLE_BYTES
Codec.MAX_REFS = MAX_REFS
Codec.UNRELIABLE_SEND_WARN_BYTES = UNRELIABLE_SEND_WARN_BYTES

function Codec._onEnvChange(cb: (typeofFn: (any) -> string, vec3NewFn: any, cfNewFn: any) -> ())
	table.insert(envListeners, cb)
	cb(activeTypeof, activeVector3New, activeCFrameNew)
end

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
	activeVector3New = if activeVector3 ~= nil then activeVector3.new else nil
	activeCFrameNew = if activeCFrame ~= nil then activeCFrame.new else nil
	for i = 1, #envListeners do
		envListeners[i](activeTypeof, activeVector3New, activeCFrameNew)
	end
end

function Codec.typeof(v: any): string
	return activeTypeof(v)
end

function Codec.newVector3(x: number, y: number, z: number): any
	return activeVector3New(x, y, z)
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

function Codec.acquireScratch(): (buffer, number)
	local b = scratchBuf
	if b ~= nil then
		scratchBuf = nil
		return b, bufEnsureLen(b)
	end
	return bufCreate(SCRATCH_INITIAL_BYTES), SCRATCH_INITIAL_BYTES
end

function Codec.releaseScratch(buf: buffer)
	local cur = scratchBuf
	if cur == nil or bufEnsureLen(buf) >= bufEnsureLen(cur) then
		scratchBuf = buf
	end
end

function Codec.grow(buf: buffer, off: number, needed: number, maxBytes: number): (buffer, number)
	local target = off + needed
	if target > maxBytes then
		return buf, 0
	end
	local cap = bufEnsureLen(buf)
	if target <= cap then
		return buf, cap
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
	return grown, nextCap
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
	local workBuf = scratchBuf
	if workBuf ~= nil then
		scratchBuf = nil
	else
		workBuf = bufCreate(math.min(SCRATCH_INITIAL_BYTES, maxBytes))
	end

	local refs: { any }? = if hasRefs then {} else nil
	local ok, resBuf, resOff, refCount = pcall(writerFn, workBuf, 0, refs, ...)

	if not ok then
		Codec.releaseScratch(workBuf)
		return false, tostring(resBuf), nil, 0
	end

	local finalBuf = resBuf :: buffer
	local len = resOff :: number
	if len > maxBytes then
		Codec.releaseScratch(finalBuf)
		return false, "packet exceeds maximum wire size", nil, 0
	end

	local out = bufCreate(len)
	if len > 0 then
		bufCopy(out, 0, finalBuf, 0, len)
	end
	Codec.releaseScratch(finalBuf)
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

function Codec.readLenAt(buf: buffer, off: number, len: number): (boolean, number, number)
	if off >= len then
		return false, 0, off
	end
	local first = bufReadU8(buf, off)
	if first < 254 then
		return true, first, off + 1
	elseif first == 254 then
		if off + 3 > len then
			return false, 0, off
		end
		return true, bufReadU16(buf, off + 1), off + 3
	else
		if off + 5 > len then
			return false, 0, off
		end
		return true, bufReadU32(buf, off + 1), off + 5
	end
end

function Codec.readU32CompactAt(buf: buffer, off: number, len: number): (boolean, number, number)
	if off >= len then
		return false, 0, off
	end
	local first = bufReadU8(buf, off)
	if first < 254 then
		return true, first, off + 1
	elseif first == 254 then
		if off + 3 > len then
			return false, 0, off
		end
		return true, bufReadU16(buf, off + 1), off + 3
	else
		if off + 5 > len then
			return false, 0, off
		end
		return true, bufReadU32(buf, off + 1), off + 5
	end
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
--   S->C OK  (id 1..125):  [0x80 + id: u8][returnPayload...] (1-byte folded header!)
--   S->C OK  (id >= 126):  [0xFE + u16 | 0xFF + u32][1: u8][returnPayload...]
--   S->C ERR (id 1..125):  [id: u8][0: u8][errLen][errString]
--   S->C ERR (id >= 126):  [0xFE + u16 | 0xFF + u32][0: u8][errLen][errString]
function Codec.encodeRequestEnvelope(
	requestId: number,
	argsBuf: buffer?,
	maxBytes: number
): buffer
	local payloadLen = if argsBuf ~= nil then bufEnsureLen(argsBuf) else 0
	local idLen = if requestId < 254 then 1 elseif requestId < 65536 then 3 else 5
	if idLen + payloadLen > maxBytes then
		error("request exceeds maximum wire size", 0)
	end
	local out = bufCreate(idLen + payloadLen)
	if requestId < 254 then
		bufWriteU8(out, 0, requestId)
	elseif requestId < 65536 then
		bufWriteU8(out, 0, 254)
		bufWriteU16(out, 1, requestId)
	else
		bufWriteU8(out, 0, 255)
		bufWriteU32(out, 1, requestId)
	end
	if argsBuf ~= nil and payloadLen > 0 then
		bufCopy(out, idLen, argsBuf, 0, payloadLen)
	end
	return out
end

function Codec.readRequestHeader(rawBuf: any, maxBytes: number): (boolean, number, number)
	if type(rawBuf) ~= "buffer" then
		return false, 0, 0
	end
	local totalLen = bufEnsureLen(rawBuf)
	if totalLen == 0 or totalLen > maxBytes then
		return false, 0, 0
	end
	local first = bufReadU8(rawBuf, 0)
	if first < 254 then
		if first < 1 then
			return false, 0, 0
		end
		return true, first, 1
	elseif first == 254 then
		if totalLen < 3 then
			return false, 0, 0
		end
		local reqId = bufReadU16(rawBuf, 1)
		if reqId < 1 then
			return false, 0, 0
		end
		return true, reqId, 3
	end
	if totalLen < 5 then
		return false, 0, 0
	end
	local reqId = bufReadU32(rawBuf, 1)
	if reqId < 1 then
		return false, 0, 0
	end
	return true, reqId, 5
end

function Codec.encodeReplyOk(requestId: number, retBuf: buffer?, maxBytes: number?): buffer
	local limit = maxBytes or MAX_RELIABLE_BYTES
	local payloadLen = if retBuf ~= nil then bufEnsureLen(retBuf) else 0
	if requestId >= 1 and requestId <= 125 then
		if 1 + payloadLen > limit then
			error("reply exceeds maximum wire size", 0)
		end
		local out = bufCreate(1 + payloadLen)
		bufWriteU8(out, 0, 128 + requestId)
		if retBuf ~= nil and payloadLen > 0 then
			bufCopy(out, 1, retBuf, 0, payloadLen)
		end
		return out
	end
	local idLen = if requestId < 65536 then 3 else 5
	if idLen + 1 + payloadLen > limit then
		error("reply exceeds maximum wire size", 0)
	end
	local out = bufCreate(idLen + 1 + payloadLen)
	if requestId < 65536 then
		bufWriteU8(out, 0, 254)
		bufWriteU16(out, 1, requestId)
	else
		bufWriteU8(out, 0, 255)
		bufWriteU32(out, 1, requestId)
	end
	bufWriteU8(out, idLen, 1)
	if retBuf ~= nil and payloadLen > 0 then
		bufCopy(out, idLen + 1, retBuf, 0, payloadLen)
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
	local idLen = if requestId >= 1 and requestId <= 125 then 1 elseif requestId < 65536 then 3 else 5
	local lenPrefixSize = if reasonLen < 254 then 1 else 3
	local out = bufCreate(idLen + 1 + lenPrefixSize + reasonLen)
	if idLen == 1 then
		bufWriteU8(out, 0, requestId)
	elseif idLen == 3 then
		bufWriteU8(out, 0, 254)
		bufWriteU16(out, 1, requestId)
	else
		bufWriteU8(out, 0, 255)
		bufWriteU32(out, 1, requestId)
	end
	bufWriteU8(out, idLen, 0)
	local nextOff = idLen + 1
	if reasonLen < 254 then
		bufWriteU8(out, nextOff, reasonLen)
		nextOff += 1
	else
		bufWriteU8(out, nextOff, 254)
		bufWriteU16(out, nextOff + 1, reasonLen)
		nextOff += 3
	end
	if reasonLen > 0 then
		bufWriteStr(out, nextOff, reason, reasonLen)
	end
	return out
end

function Codec.writeReplyOkHeader(buf: buffer, off: number, requestId: number, maxBytes: number): (buffer, number)
	if requestId >= 1 and requestId <= 125 then
		buf = Codec.ensure(buf, off, 1, maxBytes)
		bufWriteU8(buf, off, 128 + requestId)
		return buf, off + 1
	elseif requestId < 65536 then
		buf = Codec.ensure(buf, off, 4, maxBytes)
		bufWriteU8(buf, off, 254)
		bufWriteU16(buf, off + 1, requestId)
		bufWriteU8(buf, off + 3, 1)
		return buf, off + 4
	else
		buf = Codec.ensure(buf, off, 6, maxBytes)
		bufWriteU8(buf, off, 255)
		bufWriteU32(buf, off + 1, requestId)
		bufWriteU8(buf, off + 5, 1)
		return buf, off + 6
	end
end

function Codec.writeReplyErrAt(
	buf: buffer,
	off: number,
	requestId: number,
	reason: string,
	maxBytes: number
): (buffer, number)
	local reasonLen = #reason
	if reasonLen > 512 then
		reason = string.sub(reason, 1, 512)
		reasonLen = 512
	end
	local idLen = if requestId >= 1 and requestId <= 125 then 1 elseif requestId < 65536 then 3 else 5
	local lenHeader = if reasonLen < 254 then 1 else 3
	local total = idLen + 1 + lenHeader + reasonLen
	buf = Codec.ensure(buf, off, total, maxBytes)
	local cur = off
	if idLen == 1 then
		bufWriteU8(buf, cur, requestId)
		cur += 1
	elseif idLen == 3 then
		bufWriteU8(buf, cur, 254)
		bufWriteU16(buf, cur + 1, requestId)
		cur += 3
	else
		bufWriteU8(buf, cur, 255)
		bufWriteU32(buf, cur + 1, requestId)
		cur += 5
	end
	bufWriteU8(buf, cur, 0)
	cur += 1
	if reasonLen < 254 then
		bufWriteU8(buf, cur, reasonLen)
		cur += 1
	else
		bufWriteU8(buf, cur, 254)
		bufWriteU16(buf, cur + 1, reasonLen)
		cur += 3
	end
	if reasonLen > 0 then
		bufWriteStr(buf, cur, reason, reasonLen)
		cur += reasonLen
	end
	return buf, cur
end

function Codec.readReplyHeaderAt(
	rawBuf: buffer,
	startOff: number,
	totalLen: number
): (boolean, number, boolean, number, string?)
	if startOff >= totalLen then
		return false, 0, false, startOff, nil
	end
	local first = bufReadU8(rawBuf, startOff)
	if first >= 129 and first <= 253 then
		return true, first - 128, true, startOff + 1, nil
	end
	local reqId: number
	local off: number
	if first >= 1 and first <= 125 then
		reqId = first
		off = startOff + 1
	elseif first == 254 then
		if startOff + 4 > totalLen then
			return false, 0, false, startOff, nil
		end
		reqId = bufReadU16(rawBuf, startOff + 1)
		if reqId < 1 then
			return false, 0, false, startOff, nil
		end
		off = startOff + 3
	elseif first == 255 then
		if startOff + 6 > totalLen then
			return false, 0, false, startOff, nil
		end
		reqId = bufReadU32(rawBuf, startOff + 1)
		if reqId < 1 then
			return false, 0, false, startOff, nil
		end
		off = startOff + 5
	else
		return false, 0, false, startOff, nil
	end
	if off >= totalLen then
		return false, 0, false, startOff, nil
	end
	local statusByte = bufReadU8(rawBuf, off)
	if statusByte == 1 then
		return true, reqId, true, off + 1, nil
	elseif statusByte == 0 then
		local lenOff = off + 1
		if lenOff >= totalLen then
			return false, 0, false, startOff, nil
		end
		local b0 = bufReadU8(rawBuf, lenOff)
		local errLen: number
		local strOff: number
		if b0 < 254 then
			errLen = b0
			strOff = lenOff + 1
		elseif b0 == 254 then
			if lenOff + 3 > totalLen then
				return false, 0, false, startOff, nil
			end
			errLen = bufReadU16(rawBuf, lenOff + 1)
			strOff = lenOff + 3
		else
			return false, 0, false, startOff, nil
		end
		if errLen > 512 or strOff + errLen > totalLen then
			return false, 0, false, startOff, nil
		end
		local reason = if errLen > 0 then bufReadStr(rawBuf, strOff, errLen) else "Internal server error"
		return true, reqId, false, strOff + errLen, reason
	end
	return false, 0, false, startOff, nil
end

function Codec.readReplyHeader(rawBuf: any, maxBytes: number?): (boolean, number, boolean, number, string?)
	local limit = maxBytes or MAX_RELIABLE_BYTES
	if type(rawBuf) ~= "buffer" then
		return false, 0, false, 0, nil
	end
	local totalLen = bufEnsureLen(rawBuf)
	if totalLen < 1 or totalLen > limit then
		return false, 0, false, 0, nil
	end
	local first = bufReadU8(rawBuf, 0)
	-- Fast path: 1-byte folded OK reply header for requestId 1..125 (0x81..0xFD)
	if first >= 129 and first <= 253 then
		return true, first - 128, true, 1, nil
	end
	local reqId: number
	local off: number
	if first >= 1 and first <= 125 then
		reqId = first
		off = 1
	elseif first == 254 then
		if totalLen < 4 then
			return false, 0, false, 0, nil
		end
		reqId = bufReadU16(rawBuf, 1)
		if reqId < 1 then
			return false, 0, false, 0, nil
		end
		off = 3
	elseif first == 255 then
		if totalLen < 6 then
			return false, 0, false, 0, nil
		end
		reqId = bufReadU32(rawBuf, 1)
		if reqId < 1 then
			return false, 0, false, 0, nil
		end
		off = 5
	else
		return false, 0, false, 0, nil
	end
	if off >= totalLen then
		return false, 0, false, 0, nil
	end
	local statusByte = bufReadU8(rawBuf, off)
	if statusByte == 1 then
		return true, reqId, true, off + 1, nil
	elseif statusByte == 0 then
		local lenOff = off + 1
		if lenOff >= totalLen then
			return true, reqId, false, totalLen, "Internal server error"
		end
		local b0 = bufReadU8(rawBuf, lenOff)
		local errLen: number
		local strOff: number
		if b0 < 254 then
			errLen = b0
			strOff = lenOff + 1
		elseif b0 == 254 then
			if lenOff + 3 > totalLen then
				return true, reqId, false, totalLen, "Internal server error"
			end
			errLen = bufReadU16(rawBuf, lenOff + 1)
			strOff = lenOff + 3
		else
			if lenOff + 5 > totalLen then
				return true, reqId, false, totalLen, "Internal server error"
			end
			errLen = bufReadU32(rawBuf, lenOff + 1)
			strOff = lenOff + 5
		end
		if strOff + errLen ~= totalLen then
			return true, reqId, false, totalLen, "Internal server error"
		end
		local msg = if errLen > 0 then bufReadStr(rawBuf, strOff, errLen) else ""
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
	if (x + y + z) * 0 ~= 0 then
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
	if (x + y + z) * 0 ~= 0 then
		error("non-finite Vector3", 0)
	end
	return activeVector3New(x, y, z), off + 12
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

-- Lossless zero-trig CFrame codec:
--   0 = identity rotation (13 B)
--   1 = 24 axis-aligned right-handed rotations (14 B)
--   2 = orthonormal Cayley-Gibbs-Rodrigues g=(qx/qw, qy/qw, qz/qw) for 1+trace > 1e-3 (25 B)
--   3 = full 12 x f32 matrix for skewed/non-orthonormal CFrames (49 B)
--   4/5/6 = orthonormal Shepperd smallest-three quaternion (omitting x/y/z) near 180 deg (25 B)
function Codec.writeCFrame(buf: buffer, off: number, v: any, maxBytes: number): (buffer, number)
	if activeTypeof(v) ~= "CFrame" then
		error("expected CFrame", 0)
	end
	local px, py, pz, r00, r01, r02, r10, r11, r12, r20, r21, r22 = v:GetComponents()
	if (px + py + pz + r00 + r01 + r02 + r10 + r11 + r12 + r20 + r21 + r22) * 0 ~= 0 then
		error("CFrame contains non-finite component", 0)
	end

	-- Fast pre-filter: all axis-aligned rotations (including identity) have |r00| ~= 1 or |r00| ~= 0
	local a00 = mathAbs(r00)
	if a00 > 0.99999 or a00 < 1e-5 then
		-- Mode 0: identity rotation
		if
			r00 > 0.99999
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
	end

	-- Cross-product orthonormality check: |c0|=1, |c1|=1, c0.c1=0, c2 = c0 x c1 (guarantees det = +1)
	local len0 = r00 * r00 + r10 * r10 + r20 * r20
	local len1 = r01 * r01 + r11 * r11 + r21 * r21
	local dot01 = r00 * r01 + r10 * r11 + r20 * r21
	local cx = r10 * r21 - r20 * r11
	local cy = r20 * r01 - r00 * r21
	local cz = r00 * r11 - r10 * r01
	if
		mathAbs(len0 - 1) < 1e-3
		and mathAbs(len1 - 1) < 1e-3
		and mathAbs(dot01) < 1e-3
		and mathAbs(r02 - cx) < 1e-3
		and mathAbs(r12 - cy) < 1e-3
		and mathAbs(r22 - cz) < 1e-3
	then
		local t = 1 + r00 + r11 + r22
		if t > 1e-3 then
			-- Mode 2: Cayley-Gibbs-Rodrigues (zero trig, zero sqrt!)
			local inv = 1 / t
			buf = Codec.ensure(buf, off, 25, maxBytes)
			bufWriteU8(buf, off, 2)
			bufWriteF32(buf, off + 1, px)
			bufWriteF32(buf, off + 5, py)
			bufWriteF32(buf, off + 9, pz)
			bufWriteF32(buf, off + 13, (r21 - r12) * inv)
			bufWriteF32(buf, off + 17, (r02 - r20) * inv)
			bufWriteF32(buf, off + 21, (r10 - r01) * inv)
			return buf, off + 25
		end
		-- Modes 4/5/6: Shepperd smallest-three quaternion for oblique rotations near 180 degrees (still 25 B!)
		buf = Codec.ensure(buf, off, 25, maxBytes)
		bufWriteF32(buf, off + 1, px)
		bufWriteF32(buf, off + 5, py)
		bufWriteF32(buf, off + 9, pz)
		if r00 >= r11 and r00 >= r22 then
			local qx = 0.5 * mathSqrt(mathMax(0, 1 + r00 - r11 - r22))
			local s = 0.25 / qx
			bufWriteU8(buf, off, 4)
			bufWriteF32(buf, off + 13, (r21 - r12) * s)
			bufWriteF32(buf, off + 17, (r01 + r10) * s)
			bufWriteF32(buf, off + 21, (r02 + r20) * s)
		elseif r11 >= r22 then
			local qy = 0.5 * mathSqrt(mathMax(0, 1 + r11 - r00 - r22))
			local s = 0.25 / qy
			bufWriteU8(buf, off, 5)
			bufWriteF32(buf, off + 13, (r02 - r20) * s)
			bufWriteF32(buf, off + 17, (r01 + r10) * s)
			bufWriteF32(buf, off + 21, (r12 + r21) * s)
		else
			local qz = 0.5 * mathSqrt(mathMax(0, 1 + r22 - r00 - r11))
			local s = 0.25 / qz
			bufWriteU8(buf, off, 6)
			bufWriteF32(buf, off + 13, (r10 - r01) * s)
			bufWriteF32(buf, off + 17, (r02 + r20) * s)
			bufWriteF32(buf, off + 21, (r12 + r21) * s)
		end
		return buf, off + 25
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
	if (px + py + pz) * 0 ~= 0 then
		error("non-finite CFrame position", 0)
	end
	if mode == 2 then
		local gx = bufReadF32(buf, off + 13)
		local gy = bufReadF32(buf, off + 17)
		local gz = bufReadF32(buf, off + 21)
		if (gx + gy + gz) * 0 ~= 0 then
			error("non-finite CFrame rotation", 0)
		end
		local inv = 1 / mathSqrt(1 + gx * gx + gy * gy + gz * gz)
		return activeCFrameNew(px, py, pz, gx * inv, gy * inv, gz * inv, inv), off + 25
	elseif mode == 0 then
		return activeCFrameNew(px, py, pz), off + 13
	elseif mode == 1 then
		local rotIdx = bufReadU8(buf, off + 13)
		local m = AXIS_ROTATIONS[rotIdx + 1]
		if m == nil then
			error("invalid CFrame rotation index", 0)
		end
		return activeCFrameNew(px, py, pz, m[1], m[2], m[3], m[4], m[5], m[6], m[7], m[8], m[9]), off + 14
	elseif mode == 4 or mode == 5 or mode == 6 then
		local a = bufReadF32(buf, off + 13)
		local b = bufReadF32(buf, off + 17)
		local c = bufReadF32(buf, off + 21)
		local sumSq = a * a + b * b + c * c
		if (a + b + c) * 0 ~= 0 or sumSq > 1.001 then
			error("invalid CFrame quaternion", 0)
		end
		local d = mathSqrt(mathMax(0, 1 - sumSq))
		if mode == 4 then
			return activeCFrameNew(px, py, pz, d, b, c, a), off + 25
		elseif mode == 5 then
			return activeCFrameNew(px, py, pz, b, d, c, a), off + 25
		else
			return activeCFrameNew(px, py, pz, b, c, d, a), off + 25
		end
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
		if (r00 + r01 + r02 + r10 + r11 + r12 + r20 + r21 + r22) * 0 ~= 0 then
			error("non-finite CFrame matrix", 0)
		end
		return activeCFrameNew(px, py, pz, r00, r01, r02, r10, r11, r12, r20, r21, r22), off + 49
	end
	error("invalid CFrame mode", 0)
end

-- Uniform-mode lossless CFrame array codec:
--   count == 0 -> [0]
--   count > 0  -> [count: compactLen][arrayMode: u8][payload...]
--     arrayMode 0 = all identity (count * 12 B)
--     arrayMode 1 = all axis-aligned (count * 13 B)
--     arrayMode 2 = all Cayley-Gibbs orthonormal (count * 24 B)
--     arrayMode 255 = mixed per-element Codec.writeCFrame fallback
local function tryWriteCFrameMode2Fast(buf: buffer, off: number, arr: { any }, count: number): (boolean, number, string?)
	local cur = off
	for i = 1, count do
		local v = arr[i]
		if activeTypeof(v) ~= "CFrame" then
			return false, cur, "expected CFrame"
		end
		local px, py, pz, r00, r01, r02, r10, r11, r12, r20, r21, r22 = v:GetComponents()
		if (px + py + pz + r00 + r01 + r02 + r10 + r11 + r12 + r20 + r21 + r22) * 0 ~= 0 then
			return false, cur, "CFrame contains non-finite component"
		end
		local a00 = mathAbs(r00)
		if a00 > 0.99999 or a00 < 1e-5 then
			-- Could be identity/axis-aligned: check if it matches Mode 0 or Mode 1 (switch to mixed/uniform 0/1)
			if
				r00 > 0.99999
				and mathAbs(r11 - 1) < 1e-5
				and mathAbs(r22 - 1) < 1e-5
				and mathAbs(r01) < 1e-5
				and mathAbs(r02) < 1e-5
				and mathAbs(r10) < 1e-5
				and mathAbs(r12) < 1e-5
				and mathAbs(r20) < 1e-5
				and mathAbs(r21) < 1e-5
			then
				return false, cur, nil
			end
			local xAxis = snapUnitAxis(r00, r10, r20)
			if xAxis ~= nil then
				local yAxis = snapUnitAxis(r01, r11, r21)
				if yAxis ~= nil then
					local rotIdx = AXIS_ROT_LOOKUP[xAxis * 6 + yAxis]
					if rotIdx ~= nil then
						local m = AXIS_ROTATIONS[rotIdx + 1]
						if mathAbs(r02 - m[3]) < 1e-5 and mathAbs(r12 - m[6]) < 1e-5 and mathAbs(r22 - m[9]) < 1e-5 then
							return false, cur, nil
						end
					end
				end
			end
		end
		local len0 = r00 * r00 + r10 * r10 + r20 * r20
		local len1 = r01 * r01 + r11 * r11 + r21 * r21
		local dot01 = r00 * r01 + r10 * r11 + r20 * r21
		local cx = r10 * r21 - r20 * r11
		local cy = r20 * r01 - r00 * r21
		local cz = r00 * r11 - r10 * r01
		local t = 1 + r00 + r11 + r22
		if
			t > 1e-3
			and mathAbs(len0 - 1) < 1e-3
			and mathAbs(len1 - 1) < 1e-3
			and mathAbs(dot01) < 1e-3
			and mathAbs(r02 - cx) < 1e-3
			and mathAbs(r12 - cy) < 1e-3
			and mathAbs(r22 - cz) < 1e-3
		then
			local inv = 1 / t
			bufWriteF32(buf, cur, px)
			bufWriteF32(buf, cur + 4, py)
			bufWriteF32(buf, cur + 8, pz)
			bufWriteF32(buf, cur + 12, (r21 - r12) * inv)
			bufWriteF32(buf, cur + 16, (r02 - r20) * inv)
			bufWriteF32(buf, cur + 20, (r10 - r01) * inv)
			cur += 24
		else
			return false, cur, nil
		end
	end
	return true, cur, nil
end

local function writeCFrameArrayFallback(buf: buffer, hdrOff: number, arr: { any }, count: number, maxBytes: number): (buffer, number)
	-- Check uniform Mode 0 (identity) first
	local allIdentity = true
	for i = 1, count do
		local v = arr[i]
		if activeTypeof(v) ~= "CFrame" then
			error("expected CFrame", 0)
		end
		local px, py, pz, r00, r01, r02, r10, r11, r12, r20, r21, r22 = v:GetComponents()
		if (px + py + pz + r00 + r01 + r02 + r10 + r11 + r12 + r20 + r21 + r22) * 0 ~= 0 then
			error("CFrame contains non-finite component", 0)
		end
		if
			not (
				r00 > 0.99999
				and mathAbs(r11 - 1) < 1e-5
				and mathAbs(r22 - 1) < 1e-5
				and mathAbs(r01) < 1e-5
				and mathAbs(r02) < 1e-5
				and mathAbs(r10) < 1e-5
				and mathAbs(r12) < 1e-5
				and mathAbs(r20) < 1e-5
				and mathAbs(r21) < 1e-5
			)
		then
			allIdentity = false
			break
		end
	end
	if allIdentity then
		buf = Codec.ensure(buf, hdrOff, 1 + count * 12, maxBytes)
		bufWriteU8(buf, hdrOff, 0)
		local off = hdrOff + 1
		for i = 1, count do
			local px, py, pz = arr[i]:GetComponents()
			bufWriteF32(buf, off, px)
			bufWriteF32(buf, off + 4, py)
			bufWriteF32(buf, off + 8, pz)
			off += 12
		end
		return buf, off
	end

	-- Mixed mode (255): per-element lossless Codec.writeCFrame
	buf = Codec.ensure(buf, hdrOff, 1, maxBytes)
	bufWriteU8(buf, hdrOff, 255)
	local off = hdrOff + 1
	for i = 1, count do
		buf, off = Codec.writeCFrame(buf, off, arr[i], maxBytes)
	end
	return buf, off
end

function Codec.writeCFrameArray(buf: buffer, off: number, arr: any, maxBytes: number): (buffer, number)
	if type(arr) ~= "table" then
		error("expected array table", 0)
	end
	local count = #arr
	local seen = 0
	for _ in arr do
		seen += 1
	end
	if seen ~= count then
		error("expected contiguous array", 0)
	end
	buf, off = Codec.writeLen(buf, off, count, maxBytes)
	if count == 0 then
		return buf, off
	end
	local hdrOff = off
	if hdrOff + 1 + count * 24 <= maxBytes then
		buf = Codec.ensure(buf, hdrOff, 1 + count * 24, maxBytes)
		bufWriteU8(buf, hdrOff, 2)
		local okFast, endOff, hardErr = tryWriteCFrameMode2Fast(buf, hdrOff + 1, arr, count)
		if okFast then
			return buf, endOff
		end
		if hardErr ~= nil then
			error(hardErr, 0)
		end
	end
	return writeCFrameArrayFallback(buf, hdrOff, arr, count, maxBytes)
end

function Codec.readCFrameArray(buf: buffer, off: number, len: number): ({ any }, number)
	if off >= len then
		error("truncated CFrame array", 0)
	end
	local b0 = bufReadU8(buf, off)
	local count: number
	if b0 < 254 then
		count = b0
		off += 1
	elseif b0 == 254 then
		if off + 3 > len then
			error("truncated CFrame array length", 0)
		end
		count = bufReadU16(buf, off + 1)
		off += 3
	else
		if off + 5 > len then
			error("truncated CFrame array length", 0)
		end
		count = bufReadU32(buf, off + 1)
		off += 5
	end
	if count == 0 then
		return {}, off
	end
	if off >= len then
		error("truncated CFrame array mode", 0)
	end
	local arrMode = bufReadU8(buf, off)
	off += 1
	if arrMode == 2 then
		if count * 24 > len - off then
			error("array exceeds remaining bytes", 0)
		end
		local arr = table.create(count)
		local cfNew = activeCFrameNew
		for i = 1, count do
			local px = bufReadF32(buf, off)
			local py = bufReadF32(buf, off + 4)
			local pz = bufReadF32(buf, off + 8)
			local gx = bufReadF32(buf, off + 12)
			local gy = bufReadF32(buf, off + 16)
			local gz = bufReadF32(buf, off + 20)
			if (px + py + pz + gx + gy + gz) * 0 ~= 0 then
				error("non-finite CFrame", 0)
			end
			local inv = 1 / mathSqrt(1 + gx * gx + gy * gy + gz * gz)
			arr[i] = cfNew(px, py, pz, gx * inv, gy * inv, gz * inv, inv)
			off += 24
		end
		return arr, off
	elseif arrMode == 0 then
		if count * 12 > len - off then
			error("array exceeds remaining bytes", 0)
		end
		local arr = table.create(count)
		local cfNew = activeCFrameNew
		for i = 1, count do
			local px = bufReadF32(buf, off)
			local py = bufReadF32(buf, off + 4)
			local pz = bufReadF32(buf, off + 8)
			if (px + py + pz) * 0 ~= 0 then
				error("non-finite CFrame position", 0)
			end
			arr[i] = cfNew(px, py, pz)
			off += 12
		end
		return arr, off
	elseif arrMode == 255 then
		if count * 13 > len - off then
			error("array exceeds remaining bytes", 0)
		end
		local arr = table.create(count)
		for i = 1, count do
			local cf, noff = Codec.readCFrame(buf, off)
			arr[i] = cf
			off = noff
		end
		return arr, off
	end
	error("invalid CFrame array mode", 0)
end

--- Zero-pcall, zero-scratch-copy packet encoder for top-level single `Array<CFrame>` endpoints.
function Codec.encodeCFrameArrayPacket(arr: any, maxBytes: number): (boolean, any, { any }?, number)
	if type(arr) ~= "table" then
		return false, "expected array table", nil, 0
	end
	local count = #arr
	local seen = 0
	for _ in arr do
		seen += 1
	end
	if seen ~= count then
		return false, "expected contiguous array", nil, 0
	end
	if count == 0 then
		local out = bufCreate(1)
		bufWriteU8(out, 0, 0)
		return true, out, nil, 0
	end
	local hdrLen = if count < 254 then 1 elseif count < 65536 then 3 else 5
	local mode2Bytes = hdrLen + 1 + count * 24
	if mode2Bytes <= maxBytes then
		local out = bufCreate(mode2Bytes)
		if count < 254 then
			bufWriteU8(out, 0, count)
		elseif count < 65536 then
			bufWriteU8(out, 0, 254)
			bufWriteU16(out, 1, count)
		else
			bufWriteU8(out, 0, 255)
			bufWriteU32(out, 1, count)
		end
		bufWriteU8(out, hdrLen, 2)
		local okFast, _, hardErr = tryWriteCFrameMode2Fast(out, hdrLen + 1, arr, count)
		if okFast then
			return true, out, nil, 0
		end
		if hardErr ~= nil then
			return false, hardErr, nil, 0
		end
	end
	return Codec.encodeDynamic(maxBytes, false, function(buf, off)
		buf, off = Codec.writeLen(buf, off, count, maxBytes)
		return writeCFrameArrayFallback(buf, off, arr, count, maxBytes)
	end)
end

--- Zero-pcall exact-bounds packet decoder for top-level single `Array<CFrame>` endpoints.
function Codec.decodeCFrameArrayPacket(rawBuf: any, startOff: number, maxBytes: number): (boolean, any, any?)
	if type(rawBuf) ~= "buffer" then
		return false, "expected buffer payload", nil
	end
	local len = bufEnsureLen(rawBuf)
	if len > maxBytes or startOff >= len then
		return false, "invalid payload length", nil
	end
	local off = startOff
	local b0 = bufReadU8(rawBuf, off)
	local count: number
	if b0 < 254 then
		count = b0
		off += 1
	elseif b0 == 254 then
		if off + 3 > len then
			return false, "truncated array length", nil
		end
		count = bufReadU16(rawBuf, off + 1)
		off += 3
	else
		if off + 5 > len then
			return false, "truncated array length", nil
		end
		count = bufReadU32(rawBuf, off + 1)
		off += 5
	end
	if count == 0 then
		if off ~= len then
			return false, "trailing bytes in payload", nil
		end
		return true, nil, {}
	end
	if off >= len then
		return false, "truncated CFrame array mode", nil
	end
	local arrMode = bufReadU8(rawBuf, off)
	off += 1
	if arrMode == 2 then
		if (len - off) ~= count * 24 then
			return false, "invalid CFrame array length", nil
		end
		local arr = table.create(count)
		local cfNew = activeCFrameNew
		for i = 1, count do
			local px = bufReadF32(rawBuf, off)
			local py = bufReadF32(rawBuf, off + 4)
			local pz = bufReadF32(rawBuf, off + 8)
			local gx = bufReadF32(rawBuf, off + 12)
			local gy = bufReadF32(rawBuf, off + 16)
			local gz = bufReadF32(rawBuf, off + 20)
			if (px + py + pz + gx + gy + gz) * 0 ~= 0 then
				return false, "non-finite CFrame", nil
			end
			local inv = 1 / mathSqrt(1 + gx * gx + gy * gy + gz * gz)
			arr[i] = cfNew(px, py, pz, gx * inv, gy * inv, gz * inv, inv)
			off += 24
		end
		return true, nil, arr
	elseif arrMode == 0 then
		if (len - off) ~= count * 12 then
			return false, "invalid CFrame array length", nil
		end
		local arr = table.create(count)
		local cfNew = activeCFrameNew
		for i = 1, count do
			local px = bufReadF32(rawBuf, off)
			local py = bufReadF32(rawBuf, off + 4)
			local pz = bufReadF32(rawBuf, off + 8)
			if (px + py + pz) * 0 ~= 0 then
				return false, "non-finite CFrame position", nil
			end
			arr[i] = cfNew(px, py, pz)
			off += 12
		end
		return true, nil, arr
	elseif arrMode == 255 then
		local ok, arrOrErr = pcall(function()
			if count * 13 > len - off then
				error("array exceeds remaining bytes", 0)
			end
			local arr = table.create(count)
			local cur = off
			for i = 1, count do
				local cf, noff = Codec.readCFrame(rawBuf, cur)
				arr[i] = cf
				cur = noff
			end
			if cur ~= len then
				error("trailing bytes in payload", 0)
			end
			return arr
		end)
		if not ok then
			return false, tostring(arrOrErr), nil
		end
		return true, nil, arrOrErr
	end
	return false, "invalid CFrame array mode", nil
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

function Codec.deepFreeze(value: any): any
	if type(value) ~= "table" or getmetatable(value) ~= nil then
		return value
	end
	if table.isfrozen(value) then
		return value
	end
	for _, v in value do
		if type(v) == "table" and getmetatable(v) == nil and not table.isfrozen(v) then
			Codec.deepFreeze(v)
		end
	end
	table.freeze(value)
	return value
end

function Codec.buffersEqual(a: any, b: any): boolean
	if a == b then
		return true
	end
	if type(a) ~= "buffer" or type(b) ~= "buffer" then
		return false
	end
	if bufEnsureLen(a) ~= bufEnsureLen(b) then
		return false
	end
	return buffer.tostring(a) == buffer.tostring(b)
end

function Codec.deepEqual(a: any, b: any): boolean
	if a == b then
		return true
	end
	local ta = type(a)
	if ta ~= type(b) then
		return false
	end
	if ta == "number" and a ~= a and b ~= b then
		return true
	end
	if ta == "buffer" then
		if bufEnsureLen(a) ~= bufEnsureLen(b) then
			return false
		end
		return buffer.tostring(a) == buffer.tostring(b)
	end
	if ta ~= "table" or getmetatable(a) ~= nil or getmetatable(b) ~= nil then
		return false
	end
	for k, av in a do
		if not Codec.deepEqual(av, b[k]) then
			return false
		end
	end
	for k in b do
		if a[k] == nil then
			return false
		end
	end
	return true
end

return table.freeze(Codec)
