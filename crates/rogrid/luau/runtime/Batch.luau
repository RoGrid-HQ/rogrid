--!strict
--!optimize 2

local Types = require("./Types")
local Codec = require("./Codec")
local Env = require("./Env")
local Lifecycle = require("./Lifecycle")
local StateWire = require("./StateWire")

Env.registerRuntimeSource(if type(debug) == "table" and type((debug :: any).info) == "function" then (debug :: any).info(1, "s") else nil)

type ServerEndpointSchema = Types.ServerEndpointSchema

local BATCH_TAG_STATE = 0
local BATCH_TAG_EXT_SINGLE = 127
local BATCH_TAG_EXT_RLE = 255
local BATCH_RLE_MAX_PAYLOAD = 64
local BATCH_SCRATCH_INIT = 256
local BATCH_SCRATCH_SHRINK_THRESHOLD = 16384
local BATCH_MAX_REFS_PER_PACKET = 64
local BATCH_SERVER_MAX_MSGS = 4096
local BATCH_ZERO_SIZE_BUDGET = 4096

export type BatchStream = {
	buf: buffer,
	cap: number,
	off: number,
	refs: { any }?,
	rc: number,
	msgCount: number,
	lastEpId: number,
	lastHeaderOff: number,
	lastPayloadOff: number,
	lastRunCount: number,
	target: any,
	flush: (s: BatchStream) -> (),
}

export type RequestRemoteState = {
	pendingThreads: { [number]: thread },
	pendingTimeouts: { [number]: thread },
	syncDone: { [number]: boolean },
	syncOk: { [number]: boolean },
	syncPayload: { [number]: any },
	nextId: number,
	spillId: number,
	connection: any,
}

local Batch = {}

Batch.TAG_STATE = BATCH_TAG_STATE
Batch.SERVER_MAX_MSGS = BATCH_SERVER_MAX_MSGS
Batch.ZERO_SIZE_BUDGET = BATCH_ZERO_SIZE_BUDGET

local serverReliableRemote: any = nil
local clientReliableRemote: any = nil
local serverReliableBatchMode = false
local clientReliableBatchMode = false
local serverMaxPacketBytes = Codec.MAX_RELIABLE_BYTES
local serverMaxBatchMessages = Codec.MAX_BATCH_MESSAGES
local clientMaxPacketBytes = Codec.MAX_RELIABLE_BYTES
local clientMaxBatchMessages = Codec.MAX_BATCH_MESSAGES
local serverBatchById: { [number]: any } = {}
local clientBatchById: { [number]: any } = {}
local clientRequestStatesByReplyId: { [number]: RequestRemoteState } = {}
local requestRemoteStates: { [any]: RequestRemoteState } = {}
local serverPlayerBatches: { [any]: BatchStream } = {}
local serverDirtyPlayers: { any } = {}
local serverDirtyPlayerSet: { [any]: boolean } = {}
local serverHeartbeatConnection: any = nil
local clientHeartbeatConnection: any = nil

local activeInspector: any = nil
local isAnyStateDirty = StateWire.isAnyDirty

Env.onInspector(function(inst: any)
	activeInspector = inst
end)

Batch.serverBatchById = serverBatchById
Batch.clientBatchById = clientBatchById

local function resetBatchStream(s: BatchStream)
	if s.cap > BATCH_SCRATCH_SHRINK_THRESHOLD then
		s.buf = buffer.create(BATCH_SCRATCH_INIT)
		s.cap = BATCH_SCRATCH_INIT
	end
	s.off = 0
	if s.refs ~= nil then
		table.clear(s.refs)
	end
	s.rc = 0
	s.msgCount = 0
	s.lastEpId = 0
	s.lastHeaderOff = 0
	s.lastPayloadOff = 0
	s.lastRunCount = 0
end

local function createBatchStream(target: any, flushFn: (s: BatchStream) -> ()): BatchStream
	return {
		buf = buffer.create(BATCH_SCRATCH_INIT),
		cap = BATCH_SCRATCH_INIT,
		off = 0,
		refs = nil,
		rc = 0,
		msgCount = 0,
		lastEpId = 0,
		lastHeaderOff = 0,
		lastPayloadOff = 0,
		lastRunCount = 0,
		target = target,
		flush = flushFn,
	}
end

local function takeBatchStreamBuffer(s: BatchStream): (buffer?, { any }?, number)
	if s.off <= 0 then
		resetBatchStream(s)
		return nil, nil, 0
	end
	local used = s.off
	local trimmed = buffer.create(used)
	buffer.copy(trimmed, 0, s.buf, 0, used)
	local rc = s.rc
	local sendRefs: { any }? = if rc > 0 then s.refs else nil
	if sendRefs ~= nil then
		s.refs = nil
	end
	resetBatchStream(s)
	return trimmed, sendRefs, rc
end

local function resolveClientReliableRemote(): any
	if clientReliableRemote ~= nil then
		return clientReliableRemote
	end
	local root = Env.getReplicatedStorage():WaitForChild(Env.ROOT_FOLDER_NAME)
	local r = root:WaitForChild(Env.RELIABLE_REMOTE_NAME)
	clientReliableRemote = r
	return r
end

local function flushClientStream(s: BatchStream)
	if s.off <= 0 then
		return
	end
	local remote = clientReliableRemote or resolveClientReliableRemote()
	local trimmed, sendRefs, rc = takeBatchStreamBuffer(s)
	if trimmed ~= nil then
		if rc == 0 or sendRefs == nil then
			remote:FireServer(trimmed)
		else
			remote:FireServer(trimmed, table.unpack(sendRefs, 1, rc))
		end
	end
end

local function flushServerGlobalStream(s: BatchStream)
	if s.off <= 0 then
		return
	end
	local remote = serverReliableRemote
	if remote == nil then
		resetBatchStream(s)
		return
	end
	local trimmed, sendRefs, rc = takeBatchStreamBuffer(s)
	if trimmed ~= nil then
		if rc == 0 or sendRefs == nil then
			remote:FireAllClients(trimmed)
		else
			remote:FireAllClients(trimmed, table.unpack(sendRefs, 1, rc))
		end
	end
end

local function flushServerPlayerStream(s: BatchStream)
	if s.off <= 0 then
		return
	end
	local remote = serverReliableRemote
	if remote == nil then
		resetBatchStream(s)
		return
	end
	local player = s.target
	local trimmed, sendRefs, rc = takeBatchStreamBuffer(s)
	if trimmed ~= nil and Lifecycle.playerLifecycle[player] ~= "leaving" then
		if rc == 0 or sendRefs == nil then
			remote:FireClient(player, trimmed)
		else
			remote:FireClient(player, trimmed, table.unpack(sendRefs, 1, rc))
		end
	end
end

local serverGlobalBatch: BatchStream = createBatchStream(nil, flushServerGlobalStream)
local clientBatch: BatchStream = createBatchStream(nil, flushClientStream)

Env.onReset(function()
	Env.disconnect(serverHeartbeatConnection)
	serverHeartbeatConnection = nil
	Env.disconnect(clientHeartbeatConnection)
	clientHeartbeatConnection = nil
	for _, state in pairs(requestRemoteStates) do
		Env.disconnect(state.connection)
	end
	table.clear(requestRemoteStates)
	table.clear(clientRequestStatesByReplyId)
	serverReliableRemote = nil
	clientReliableRemote = nil
	serverReliableBatchMode = false
	clientReliableBatchMode = false
	serverMaxPacketBytes = Codec.MAX_RELIABLE_BYTES
	serverMaxBatchMessages = Codec.MAX_BATCH_MESSAGES
	clientMaxPacketBytes = Codec.MAX_RELIABLE_BYTES
	clientMaxBatchMessages = Codec.MAX_BATCH_MESSAGES
	table.clear(serverBatchById)
	table.clear(clientBatchById)
	resetBatchStream(serverGlobalBatch)
	table.clear(serverPlayerBatches)
	table.clear(serverDirtyPlayers)
	table.clear(serverDirtyPlayerSet)
	resetBatchStream(clientBatch)
end)

function Batch.configureServer(
	enabled: boolean,
	maxPacketBytes: number?,
	maxBatchMessages: number?,
	reliableRemote: any
)
	serverReliableBatchMode = enabled
	serverMaxPacketBytes = maxPacketBytes or Codec.MAX_RELIABLE_BYTES
	serverMaxBatchMessages = maxBatchMessages or Codec.MAX_BATCH_MESSAGES
	serverReliableRemote = reliableRemote
end

function Batch.configureClient(
	enabled: boolean,
	maxPacketBytes: number?,
	maxBatchMessages: number?,
	reliableRemote: any
)
	clientReliableBatchMode = enabled
	clientMaxPacketBytes = maxPacketBytes or Codec.MAX_RELIABLE_BYTES
	clientMaxBatchMessages = maxBatchMessages or Codec.MAX_BATCH_MESSAGES
	clientReliableRemote = reliableRemote
end

function Batch.isServerBatchMode(): boolean
	return serverReliableBatchMode
end

function Batch.isClientBatchMode(): boolean
	return clientReliableBatchMode
end

function Batch.getServerMaxPacketBytes(): number
	return serverMaxPacketBytes
end

function Batch.getServerMaxBatchMessages(): number
	return serverMaxBatchMessages
end

function Batch.dropPlayer(player: any)
	serverPlayerBatches[player] = nil
	serverDirtyPlayerSet[player] = nil
end

local function reserve(s: BatchStream, extra: number, maxBytes: number): boolean
	if s.off + extra > maxBytes then
		return false
	end
	if s.off + extra > s.cap then
		local nb, ncap = Codec.grow(s.buf, s.off, extra, maxBytes)
		if ncap == 0 then
			return false
		end
		s.buf = nb
		s.cap = ncap
	end
	return true
end

local function reserveBuf(buf: buffer, off: number, cap: number, extra: number, maxBytes: number): (buffer?, number)
	local need = off + extra
	if need <= cap then
		return buf, cap
	end
	if need > maxBytes then
		return nil, 0
	end
	local nb, ncap = Codec.grow(buf, off, extra, maxBytes)
	if ncap == 0 then
		return nil, 0
	end
	return nb, ncap
end

local function extraArgsError(expected: number, ...: any): string?
	for i = expected + 1, select("#", ...) do
		if select(i, ...) ~= nil then
			return if expected == 0 then "expected 0 arguments" else "too many arguments"
		end
	end
	return nil
end

local function rejectExtraArgs(remoteName: string, expected: number, ...: any)
	local extraErr = extraArgsError(expected, ...)
	if extraErr ~= nil then
		error(string.format("RoGrid: failed to encode '%s': %s", remoteName, extraErr), 3)
	end
end

local function writeBatchTagSingle(s: BatchStream, epId: number, maxBytes: number): (boolean, number, number)
	local off = s.off
	if epId <= 126 then
		if not reserve(s, 1, maxBytes) then
			return false, off, off
		end
		buffer.writeu8(s.buf, off, epId)
		s.off = off + 1
		return true, off, off + 1
	end
	local idLen = if epId < 254 then 1 elseif epId < 65536 then 3 else 5
	if not reserve(s, 1 + idLen, maxBytes) then
		return false, off, off
	end
	buffer.writeu8(s.buf, off, BATCH_TAG_EXT_SINGLE)
	local nb, noff = Codec.writeLen(s.buf, off + 1, epId, maxBytes)
	s.buf = nb
	s.cap = buffer.len(nb)
	s.off = noff
	return true, off, noff
end

--- Reads a single or RLE batch tag starting from `tag` (already read from `off - 1`).
function Batch.readTag(
	rawBuf: buffer,
	tag: number,
	off: number,
	len: number
): (boolean, number, number, number, string?)
	if tag >= 1 and tag <= 126 then
		return true, tag, 1, off, nil
	elseif tag == BATCH_TAG_EXT_SINGLE then
		local okId, epId, nextOff = Codec.readLenAt(rawBuf, off, len)
		if not okId or epId < 1 then
			return false, 0, 0, off, "malformed extended batch id"
		end
		return true, epId, 1, nextOff, nil
	elseif tag >= 129 and tag <= 254 then
		if off >= len then
			return false, 0, 0, off, "truncated RLE reliable batch"
		end
		local runCount = buffer.readu8(rawBuf, off)
		if runCount < 2 then
			return false, 0, 0, off, "invalid RLE count"
		end
		return true, tag - 128, runCount, off + 1, nil
	elseif tag == BATCH_TAG_EXT_RLE then
		local okId, epId, nextOff = Codec.readLenAt(rawBuf, off, len)
		if not okId or epId < 1 or nextOff >= len then
			return false, 0, 0, off, "malformed extended RLE batch"
		end
		local runCount = buffer.readu8(rawBuf, nextOff)
		if runCount < 2 then
			return false, 0, 0, off, "invalid extended RLE count"
		end
		return true, epId, runCount, nextOff + 1, nil
	end
	return false, 0, 0, off, "unknown reliable batch tag"
end

local function clearRefsAbove(refs: { any }?, savedRc: number)
	if refs ~= nil then
		for i = savedRc + 1, #refs do
			refs[i] = nil
		end
	end
end

local function appendEncodedToBatch(
	s: BatchStream,
	epId: number,
	hasRefs: boolean,
	writeFn: any,
	maxBytes: number,
	maxMsgs: number,
	...: any
): (boolean, string?, number)
	if s.off > 0 and (s.msgCount >= maxMsgs or (hasRefs and s.rc >= BATCH_MAX_REFS_PER_PACKET)) then
		s.flush(s)
	end

	for attempt = 1, 2 do
		local savedOff = s.off
		local savedRc = s.rc
		local savedLastEpId = s.lastEpId
		local savedLastHeaderOff = s.lastHeaderOff
		local savedLastPayloadOff = s.lastPayloadOff
		local savedLastRunCount = s.lastRunCount
		local upgradedRle = false
		local rleShiftedLen = 0
		local savedTagByte = 0
		local extendingRle = false

		local headerOk = true
		if savedOff > 0 and savedLastEpId == epId and savedLastRunCount >= 2 and savedLastRunCount < 255 then
			extendingRle = true
		elseif
			savedOff > 0
			and savedLastEpId == epId
			and savedLastRunCount == 1
			and (savedOff - savedLastPayloadOff) <= BATCH_RLE_MAX_PAYLOAD
		then
			if not reserve(s, 1, maxBytes) then
				headerOk = false
			else
				rleShiftedLen = savedOff - savedLastPayloadOff
				savedTagByte = buffer.readu8(s.buf, savedLastHeaderOff)
				if rleShiftedLen > 0 then
					buffer.copy(s.buf, savedLastPayloadOff + 1, s.buf, savedLastPayloadOff, rleShiftedLen)
				end
				buffer.writeu8(s.buf, savedLastHeaderOff, if epId <= 126 then epId + 128 else BATCH_TAG_EXT_RLE)
				buffer.writeu8(s.buf, savedLastPayloadOff, 2)
				s.off = savedOff + 1
				s.lastRunCount = 2
				upgradedRle = true
			end
		else
			local tagOk, hdrOff, payloadOff = writeBatchTagSingle(s, epId, maxBytes)
			if not tagOk then
				headerOk = false
			else
				s.lastEpId = epId
				s.lastHeaderOff = hdrOff
				s.lastPayloadOff = payloadOff
				s.lastRunCount = 1
			end
		end

		if not headerOk then
			if attempt == 1 and savedOff > 0 then
				s.off = savedOff
				s.lastEpId = savedLastEpId
				s.lastHeaderOff = savedLastHeaderOff
				s.lastPayloadOff = savedLastPayloadOff
				s.lastRunCount = savedLastRunCount
				s.flush(s)
				continue
			end
			return false, "payload exceeds max packet size", 0
		end

		if hasRefs and s.refs == nil then
			s.refs = {}
		end
		local buf = s.buf
		local effCap = if s.cap <= maxBytes then s.cap else maxBytes
		local payloadStart = s.off
		local ok, bOrErr, newOff, newRc = writeFn(buf, payloadStart, effCap, s.refs, savedRc, maxBytes, ...)
		if ok and newRc <= BATCH_MAX_REFS_PER_PACKET then
			if bOrErr ~= buf then
				buf = bOrErr :: buffer
				s.buf = buf
				s.cap = buffer.len(buf)
			end
			s.off = newOff
			s.rc = newRc
			s.msgCount += 1
			if extendingRle then
				local nextRun = savedLastRunCount + 1
				s.lastRunCount = nextRun
				buffer.writeu8(buf, savedLastPayloadOff, nextRun)
			end
			return true, nil, newOff - payloadStart
		end

		-- Roll back any buffer/ref/RLE mutations cleanly
		clearRefsAbove(s.refs, savedRc)
		if upgradedRle then
			if rleShiftedLen > 0 then
				buffer.copy(s.buf, savedLastPayloadOff, s.buf, savedLastPayloadOff + 1, rleShiftedLen)
			end
			buffer.writeu8(s.buf, savedLastHeaderOff, savedTagByte)
		end
		s.off = savedOff
		s.rc = savedRc
		s.lastEpId = savedLastEpId
		s.lastHeaderOff = savedLastHeaderOff
		s.lastPayloadOff = savedLastPayloadOff
		s.lastRunCount = savedLastRunCount

		if attempt == 1 and savedOff > 0 then
			s.flush(s)
			continue
		end
		return false, if ok then "too many Instance references" else tostring(bOrErr), 0
	end
	return false, "failed to encode batched message", 0
end

local function writePreEncodedSlice(
	buf: buffer,
	off: number,
	cap: number,
	refs: { any }?,
	rc: number,
	maxB: number,
	sliceBuf: buffer,
	sliceLen: number,
	sliceRefs: { any }?,
	sliceRc: number
): (boolean, any, number, number)
	if rc + sliceRc > BATCH_MAX_REFS_PER_PACKET then
		return false, "too many Instance references", off, rc
	end
	local nb = reserveBuf(buf, off, cap, sliceLen, maxB)
	if nb == nil then
		return false, "payload exceeds max packet size", off, rc
	end
	if sliceLen > 0 then
		buffer.copy(nb, off, sliceBuf, 0, sliceLen)
	end
	if sliceRc > 0 and sliceRefs ~= nil and refs ~= nil then
		for i = 1, sliceRc do
			rc += 1
			refs[rc] = sliceRefs[i]
		end
	end
	return true, nb, off + sliceLen, rc
end

local function appendEmbeddedStateToBatch(
	s: BatchStream,
	stateBuf: buffer,
	stateLen: number,
	maxBytes: number
): boolean
	if stateLen <= 0 then
		return true
	end
	local lenHeader = if stateLen < 254 then 1 elseif stateLen < 65536 then 3 else 5
	local needed = 1 + lenHeader + stateLen
	if needed > maxBytes then
		return false
	end
	if s.off > 0 and s.off + needed > maxBytes then
		s.flush(s)
	end
	if not reserve(s, needed, maxBytes) then
		return false
	end
	local off = s.off
	buffer.writeu8(s.buf, off, BATCH_TAG_STATE)
	local nb, noff = Codec.writeLen(s.buf, off + 1, stateLen, maxBytes)
	s.buf = nb
	s.cap = buffer.len(nb)
	buffer.copy(s.buf, noff, stateBuf, 0, stateLen)
	s.off = noff + stateLen
	s.msgCount += 1
	s.lastEpId = 0
	s.lastRunCount = 0
	return true
end

local function getOrCreatePlayerBatch(player: any): BatchStream
	local s = serverPlayerBatches[player]
	if s == nil then
		s = createBatchStream(player, flushServerPlayerStream)
		serverPlayerBatches[player] = s
	end
	if not serverDirtyPlayerSet[player] then
		serverDirtyPlayerSet[player] = true
		table.insert(serverDirtyPlayers, player)
	end
	return s
end

local function writeBatchedReplyOkPayload(
	buf: buffer,
	off: number,
	cap: number,
	refs: { any }?,
	rc: number,
	maxB: number,
	reqId: number,
	writeRet: any,
	result: any
): (boolean, any, number, number)
	local afterHdr: number
	if reqId >= 1 and reqId <= 125 then
		local nb, ncap = reserveBuf(buf, off, cap, 1, maxB)
		if nb == nil then
			return false, "reply exceeds max packet size", off, rc
		end
		buf, cap = nb, ncap
		buffer.writeu8(buf, off, 128 + reqId)
		afterHdr = off + 1
	elseif reqId < 65536 then
		local nb, ncap = reserveBuf(buf, off, cap, 4, maxB)
		if nb == nil then
			return false, "reply exceeds max packet size", off, rc
		end
		buf, cap = nb, ncap
		buffer.writeu8(buf, off, 254)
		buffer.writeu16(buf, off + 1, reqId)
		buffer.writeu8(buf, off + 3, 1)
		afterHdr = off + 4
	else
		local nb, ncap = reserveBuf(buf, off, cap, 6, maxB)
		if nb == nil then
			return false, "reply exceeds max packet size", off, rc
		end
		buf, cap = nb, ncap
		buffer.writeu8(buf, off, 255)
		buffer.writeu32(buf, off + 1, reqId)
		buffer.writeu8(buf, off + 5, 1)
		afterHdr = off + 6
	end
	if writeRet ~= nil then
		local okR, b2, noff, nrc = writeRet(buf, afterHdr, cap, refs, rc, maxB, result)
		if not okR then
			return false, b2, off, rc
		end
		return true, b2, noff, nrc
	end
	return true, buf, afterHdr, rc
end

local function writeBatchedReplyErrPayload(
	buf: buffer,
	off: number,
	_cap: number,
	_refs: { any }?,
	rc: number,
	maxB: number,
	reqId: number,
	reason: string
): (boolean, any, number, number)
	local okW, bOrErr, noff = pcall(Codec.writeReplyErrAt, buf, off, reqId, reason, maxB)
	if not okW then
		return false, tostring(bOrErr), off, rc
	end
	return true, bOrErr, noff, rc
end

local function writeBatchedReqPayload(
	buf: buffer,
	off: number,
	cap: number,
	refs: { any }?,
	rc: number,
	maxB: number,
	reqId: number,
	writeFn: any,
	...: any
): (boolean, any, number, number)
	local afterId: number
	if reqId < 254 then
		local nb, ncap = reserveBuf(buf, off, cap, 1, maxB)
		if nb == nil then
			return false, "request exceeds max packet size", off, rc
		end
		buf, cap = nb, ncap
		buffer.writeu8(buf, off, reqId)
		afterId = off + 1
	elseif reqId < 65536 then
		local nb, ncap = reserveBuf(buf, off, cap, 3, maxB)
		if nb == nil then
			return false, "request exceeds max packet size", off, rc
		end
		buf, cap = nb, ncap
		buffer.writeu8(buf, off, 254)
		buffer.writeu16(buf, off + 1, reqId)
		afterId = off + 3
	else
		local nb, ncap = reserveBuf(buf, off, cap, 5, maxB)
		if nb == nil then
			return false, "request exceeds max packet size", off, rc
		end
		buf, cap = nb, ncap
		buffer.writeu8(buf, off, 255)
		buffer.writeu32(buf, off + 1, reqId)
		afterId = off + 5
	end
	return writeFn(buf, afterId, cap, refs, rc, maxB, ...)
end

local function flushServerDirtyPlayers()
	local count = #serverDirtyPlayers
	if count == 0 then
		return
	end
	if count == 1 then
		local p = serverDirtyPlayers[1]
		serverDirtyPlayers[1] = nil
		serverDirtyPlayerSet[p] = nil
		local s = serverPlayerBatches[p]
		if s ~= nil then
			flushServerPlayerStream(s)
		end
		return
	end
	local list = table.clone(serverDirtyPlayers)
	table.clear(serverDirtyPlayers)
	table.clear(serverDirtyPlayerSet)
	for i = 1, count do
		local s = serverPlayerBatches[list[i]]
		if s ~= nil then
			flushServerPlayerStream(s)
		end
	end
end

local function flushServerReliableBatches()
	-- Global batch ALWAYS flushes before per-player batches to preserve causal FIFO order.
	if serverGlobalBatch.off > 0 then
		flushServerGlobalStream(serverGlobalBatch)
	end
	if #serverDirtyPlayers > 0 then
		flushServerDirtyPlayers()
	end
end

local function flushServerAll()
	flushServerReliableBatches()
	if isAnyStateDirty() then
		StateWire.flushStates()
	end
end

local function flushClientBatch()
	if clientBatch.off > 0 then
		flushClientStream(clientBatch)
	end
end

Batch.flushServerReliableBatches = flushServerReliableBatches
Batch.flushServerAll = flushServerAll
Batch.flushClientBatch = flushClientBatch

--- Synchronously flushes any queued reliable events, request replies, and dirty replicated state.
--- Useful immediately before `player:Kick()` or inside `game:BindToClose()`.
function Batch.flush()
	flushServerAll()
	flushClientBatch()
end

function Batch.flushServerIfNoHeartbeat()
	if serverHeartbeatConnection == nil then
		flushServerAll()
	end
end

function Batch.flushClientIfNoHeartbeat()
	if clientHeartbeatConnection == nil then
		flushClientBatch()
	end
end

--- Embeds dirty global binary state delta directly into `serverGlobalBatch` (tag 0x00) when possible
--- (0 refs and fits within a single packet), or falls back to `flushStates()` strictly beforehand.
function Batch.syncStateBeforeGlobalReliable()
	if not isAnyStateDirty() then
		return
	end
	if
		StateWire.isPlayerDirty()
		or not StateWire.isBinaryStateMode()
		or not serverReliableBatchMode
		or StateWire.getServerStateRemote() == nil
	then
		StateWire.flushStates()
		return
	end
	local encOk, encErr, singleBuf, chunks, refs, rc = StateWire.encodeGlobalBinaryDelta()
	if not encOk then
		Env.logWarn("[RoGrid] Failed to encode global state delta: " .. tostring(encErr))
		return
	end
	if singleBuf ~= nil and chunks == nil and rc == 0 then
		if appendEmbeddedStateToBatch(serverGlobalBatch, singleBuf, buffer.len(singleBuf), serverMaxPacketBytes) then
			return
		end
	end
	StateWire.sendGlobalBinaryDelta(singleBuf, chunks, refs, rc)
end

local function syncStateBeforePlayerReliable()
	if isAnyStateDirty() then
		if StateWire.isPlayerDirty() then
			StateWire.flushStates()
		else
			Batch.syncStateBeforeGlobalReliable()
		end
	end
end

function Batch.createClientEventFire(
	epId: number,
	hasRefs: boolean,
	writeFn: any,
	remoteName: string,
	paramCount: number?
): (...any) -> ()
	return function(...: any)
		if paramCount ~= nil and select("#", ...) > paramCount then
			rejectExtraArgs(remoteName, paramCount, ...)
		end
		local ok, err = appendEncodedToBatch(
			clientBatch,
			epId,
			hasRefs,
			writeFn,
			clientMaxPacketBytes,
			clientMaxBatchMessages,
			...
		)
		if not ok then
			error(string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)), 2)
		end
		if clientHeartbeatConnection == nil then
			flushClientStream(clientBatch)
		end
	end
end

function Batch.queueClientRequest(
	epId: number,
	hasRefs: boolean,
	maxReqBytes: number?,
	requestId: number,
	writeFn: any,
	paramCount: number?,
	...: any
): (boolean, string?, number)
	if paramCount ~= nil and select("#", ...) > paramCount then
		local extraErr = extraArgsError(paramCount, ...)
		if extraErr ~= nil then
			return false, extraErr, 0
		end
	end
	local limit = if maxReqBytes ~= nil
		then math.min(maxReqBytes, clientMaxPacketBytes)
		else clientMaxPacketBytes
	return appendEncodedToBatch(
		clientBatch,
		epId,
		hasRefs,
		writeBatchedReqPayload,
		limit,
		clientMaxBatchMessages,
		requestId,
		writeFn,
		...
	)
end

function Batch.createServerPlayerFire(
	epId: number,
	hasRefs: boolean,
	writeFn: any,
	remoteName: string,
	onInspector: (player: any, writtenBytes: number, ...any) -> (),
	paramCount: number?
): (player: any, ...any) -> ()
	return function(player: any, ...: any)
		if paramCount ~= nil and select("#", ...) > paramCount then
			rejectExtraArgs(remoteName, paramCount, ...)
		end
		syncStateBeforePlayerReliable()
		local s = getOrCreatePlayerBatch(player)
		local ok, err, writtenBytes = appendEncodedToBatch(
			s,
			epId,
			hasRefs,
			writeFn,
			serverMaxPacketBytes,
			BATCH_SERVER_MAX_MSGS,
			...
		)
		if not ok then
			error(string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)), 2)
		end
		if activeInspector ~= nil then
			onInspector(player, writtenBytes, ...)
		end
		if serverHeartbeatConnection == nil then
			flushServerAll()
		end
	end
end

function Batch.createServerGlobalFire(
	epId: number,
	hasRefs: boolean,
	writeFn: any,
	remoteName: string,
	onInspector: (writtenBytes: number, ...any) -> (),
	paramCount: number?
): (...any) -> ()
	return function(...: any)
		if paramCount ~= nil and select("#", ...) > paramCount then
			rejectExtraArgs(remoteName, paramCount, ...)
		end
		-- Causal FIFO fence: if per-player writes are already queued, flush them before a new global broadcast.
		if #serverDirtyPlayers > 0 then
			flushServerReliableBatches()
		end
		if isAnyStateDirty() then
			Batch.syncStateBeforeGlobalReliable()
		end
		local ok, err, writtenBytes = appendEncodedToBatch(
			serverGlobalBatch,
			epId,
			hasRefs,
			writeFn,
			serverMaxPacketBytes,
			BATCH_SERVER_MAX_MSGS,
			...
		)
		if not ok then
			error(string.format("RoGrid: failed to encode '%s': %s", remoteName, tostring(err)), 2)
		end
		if activeInspector ~= nil then
			onInspector(writtenBytes, ...)
		end
		if serverHeartbeatConnection == nil then
			flushServerAll()
		end
	end
end

function Batch.queuePlayersPreEncoded(
	players: { any },
	excludedPlayer: any,
	epId: number,
	hasRefs: boolean,
	writeFn: any,
	paramCount: number?,
	...: any
): (boolean, string?, number, number)
	if paramCount ~= nil and select("#", ...) > paramCount then
		local extraErr = extraArgsError(paramCount, ...)
		if extraErr ~= nil then
			return false, extraErr, 0, 0
		end
	end
	syncStateBeforePlayerReliable()
	local scratch, scratchCap = Codec.acquireScratch()
	local refs: { any }? = if hasRefs then {} else nil
	local effCap = if scratchCap <= serverMaxPacketBytes then scratchCap else serverMaxPacketBytes
	local okEnc, bOrErr, sliceLen, sliceRc =
		writeFn(scratch, 0, effCap, refs, 0, serverMaxPacketBytes, ...)
	if not okEnc then
		Codec.releaseScratch(scratch)
		return false, tostring(bOrErr), 0, 0
	end
	local encodedBuf = bOrErr :: buffer
	local tagLen = if epId <= 126 then 1 elseif epId < 254 then 2 elseif epId < 65536 then 4 else 6
	if sliceRc > BATCH_MAX_REFS_PER_PACKET then
		Codec.releaseScratch(encodedBuf)
		return false, "too many Instance references", 0, 0
	end
	if tagLen + sliceLen > serverMaxPacketBytes then
		Codec.releaseScratch(encodedBuf)
		return false, "payload exceeds max packet size", 0, 0
	end
	local sentCount = 0
	for i = 1, #players do
		local player = players[i]
		if excludedPlayer == nil or player ~= excludedPlayer then
			local s = getOrCreatePlayerBatch(player)
			local okApp, errApp = appendEncodedToBatch(
				s,
				epId,
				sliceRc > 0,
				writePreEncodedSlice,
				serverMaxPacketBytes,
				BATCH_SERVER_MAX_MSGS,
				encodedBuf,
				sliceLen,
				refs,
				sliceRc
			)
			if not okApp then
				Codec.releaseScratch(encodedBuf)
				return false, errApp or "failed to queue payload", 0, sentCount
			end
			sentCount += 1
		end
	end
	Codec.releaseScratch(encodedBuf)
	return true, nil, sliceLen, sentCount
end

function Batch.queueReplyOk(
	player: any,
	replyId: number,
	returnHasRefs: boolean,
	writeReturn: any,
	requestId: number,
	result: any
): (boolean, string?)
	if Lifecycle.playerLifecycle[player] == "leaving" then
		return true, nil
	end
	syncStateBeforePlayerReliable()
	local s = getOrCreatePlayerBatch(player)
	local okApp, errApp = appendEncodedToBatch(
		s,
		replyId,
		returnHasRefs,
		writeBatchedReplyOkPayload,
		serverMaxPacketBytes,
		BATCH_SERVER_MAX_MSGS,
		requestId,
		writeReturn,
		result
	)
	return okApp, errApp
end

function Batch.queueReplyErr(player: any, replyId: number, requestId: number, reason: string)
	if Lifecycle.playerLifecycle[player] == "leaving" then
		return
	end
	local s = getOrCreatePlayerBatch(player)
	appendEncodedToBatch(
		s,
		replyId,
		false,
		writeBatchedReplyErrPayload,
		serverMaxPacketBytes,
		BATCH_SERVER_MAX_MSGS,
		requestId,
		reason
	)
end

function Batch.connectServerHeartbeat()
	Env.disconnect(serverHeartbeatConnection)
	serverHeartbeatConnection = nil
	local hb = Env.getHeartbeat()
	if hb ~= nil then
		serverHeartbeatConnection = hb:Connect(flushServerAll)
	end
end

function Batch.connectClientHeartbeat()
	Env.disconnect(clientHeartbeatConnection)
	clientHeartbeatConnection = nil
	local hb = Env.getHeartbeat()
	if hb ~= nil then
		clientHeartbeatConnection = hb:Connect(flushClientBatch)
	end
end

-- Request correlation state

function Batch.allocRequestId(state: RequestRemoteState): number
	local pending = state.pendingThreads
	local id = state.nextId
	if id > 125 then
		id = 1
	end
	if pending[id] == nil then
		state.nextId = id + 1
		return id
	end
	for offset = 1, 124 do
		local cand = ((id - 1 + offset) % 125) + 1
		if pending[cand] == nil then
			state.nextId = cand + 1
			return cand
		end
	end
	local sp = state.spillId
	while pending[sp] ~= nil do
		sp += 1
	end
	state.spillId = sp + 1
	return sp
end

function Batch.resolvePendingRequest(
	state: RequestRemoteState,
	requestId: number,
	ok: boolean,
	payload: any
)
	local th = state.pendingThreads[requestId]
	if th == nil then
		return
	end
	state.pendingThreads[requestId] = nil

	local timeoutThread = state.pendingTimeouts[requestId]
	if timeoutThread ~= nil then
		state.pendingTimeouts[requestId] = nil
		pcall(Env.getTask().cancel, timeoutThread)
	end

	if coroutine.status(th) == "suspended" then
		Env.getTask().spawn(th, ok, payload)
	else
		state.syncDone[requestId] = true
		state.syncOk[requestId] = ok
		state.syncPayload[requestId] = payload
	end
end

local function newRequestRemoteState(): RequestRemoteState
	return {
		pendingThreads = {},
		pendingTimeouts = {},
		syncDone = {},
		syncOk = {},
		syncPayload = {},
		nextId = 1,
		spillId = 126,
		connection = nil,
	}
end

function Batch.getOrCreateBatchedRequestState(replyBatchId: number): RequestRemoteState
	local existing = clientRequestStatesByReplyId[replyBatchId]
	if existing ~= nil then
		return existing
	end
	local state = newRequestRemoteState()
	clientRequestStatesByReplyId[replyBatchId] = state
	return state
end

function Batch.getOrCreateRequestState(remote: any, epSchema: ServerEndpointSchema?): RequestRemoteState
	local existing = requestRemoteStates[remote]
	if existing ~= nil then
		return existing
	end

	local state = newRequestRemoteState()

	if epSchema ~= nil and epSchema.wire == "buffer" then
		local decodeReturn = epSchema.decodeReturn
		local maxReplyBytes = epSchema.maxBytes or Codec.MAX_RELIABLE_BYTES
		local readReplyHeader = Codec.readReplyHeader
		state.connection = remote.OnClientEvent:Connect(function(rawBuf: any, ...: any)
			local valid, requestId, statusOk, payloadOff, errMsg =
				readReplyHeader(rawBuf, maxReplyBytes)
			if not valid or state.pendingThreads[requestId] == nil then
				return
			end
			if not statusOk then
				Batch.resolvePendingRequest(state, requestId, false, errMsg or "Request failed")
				return
			end
			if decodeReturn == nil then
				Batch.resolvePendingRequest(state, requestId, true, nil)
				return
			end
			local decOk, decErr, val = decodeReturn(rawBuf, payloadOff, ...)
			if not decOk then
				Env.logWarn(string.format("[RoGrid] Failed to decode request reply: %s", tostring(decErr)))
				Batch.resolvePendingRequest(state, requestId, false, "RoGrid: invalid response")
				return
			end
			Batch.resolvePendingRequest(state, requestId, true, val)
		end)
	else
		state.connection = remote.OnClientEvent:Connect(function(requestId: any, ok: any, payload: any)
			if type(requestId) == "number" and state.pendingThreads[requestId] ~= nil then
				Batch.resolvePendingRequest(state, requestId, ok == true, payload)
			end
		end)
	end

	requestRemoteStates[remote] = state
	return state
end

return table.freeze(Batch)
