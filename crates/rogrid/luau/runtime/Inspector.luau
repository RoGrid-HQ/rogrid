--!strict
-- RoGrid Studio-Only Dev Inspector Runtime
-- Emitted ONLY in `EmitMode::Dev` under `ServerScriptService/RoGridInspector.luau`
-- and attached ONLY when `RunService:IsStudio()` is true. Never replicated to clients.

local INSPECTOR_BINDABLE_NAME = "__RoGridInspector"
local CLIENT_LOGS_REMOTE_NAME = "__RoGridDevClientLogs"
local MAX_CLIENT_LOGS = 200
local MAX_CLIENT_LOG_BATCH = 50
local MAX_CLIENT_LOG_BYTES = 8192
local MAX_DEPTH = 6
local MAX_TABLE_KEYS = 100
local MAX_STRING_BYTES = 1024
local MAX_BUFFER_PREVIEW_BYTES = 64
local MAX_GENERAL_EVENTS = 1000
local MAX_FAILURE_EVENTS = 256
local MAX_MUTATIONS = 256
local MAX_DIFFS_PER_MUTATION = 16
local RATE_WINDOW_SECONDS = 0.25
local RATE_DISCRETE_LIMIT = 4
local UNRELIABLE_SIZE_WARN_BYTES = 850

type InspectorEnv = {
	clock: () -> number,
	typeof: (value: any) -> string,
	ServerStorage: any,
	InstanceNew: (className: string) -> any,
	isStudio: () -> boolean,
	peekStates: () -> ({ [string]: any }, { [string]: { { player: any, value: any } } }),
	getHydratedPlayers: () -> { { name: string, userId: number, hydratedAt: number } },
	getMutationSourceSite: (() -> string?)?,
	globalStates: { [string]: any }?,
	playerStates: { [string]: any }?,
	getPlayers: (() -> any)?,
	getTask: (() -> any)?,
	flushStates: (() -> ())?,
}

type RingBuffer = {
	items: { any },
	cap: number,
	head: number,
	count: number,
}

local function makeRing(cap: number): RingBuffer
	return {
		items = table.create(cap),
		cap = cap,
		head = 1,
		count = 0,
	}
end

local function ringPush(r: RingBuffer, item: any): boolean
	local evicted = r.count >= r.cap
	r.items[r.head] = item
	r.head = if r.head >= r.cap then 1 else r.head + 1
	if not evicted then
		r.count += 1
	end
	return evicted
end

local function ringOldestSeq(r: RingBuffer): number
	if r.count == 0 then
		return math.huge
	end
	local oldestIdx = if r.count < r.cap then 1 else r.head
	return r.items[oldestIdx].seq
end

local function ringCollectAfter(r: RingBuffer, cursor: number, maxSeqExclusive: number?, out: { any })
	local count = r.count
	if count == 0 then
		return
	end
	local cap = r.cap
	local items = r.items
	local newestIdx = if r.head == 1 then cap else r.head - 1
	if items[newestIdx].seq <= cursor then
		return
	end
	local startIdx = if count < cap then 1 else r.head
	for i = 0, count - 1 do
		local idx = startIdx + i
		if idx > cap then
			idx -= cap
		end
		local item = items[idx]
		local seq = item.seq
		if seq > cursor then
			if maxSeqExclusive ~= nil and seq >= maxSeqExclusive then
				break
			end
			table.insert(out, item)
		end
	end
end

local function ringClear(r: RingBuffer)
	table.clear(r.items)
	r.head = 1
	r.count = 0
end

local function toHex(str: string, maxBytes: number): string
	local len = math.min(#str, maxBytes)
	local parts = table.create(len)
	for i = 1, len do
		parts[i] = string.format("%02x", string.byte(str, i))
	end
	return table.concat(parts)
end

-- O(1) UTF-8 boundary truncation for strings already verified valid via `utf8.len(str) ~= nil`.
local function truncateValidUtf8(str: string, maxBytes: number): (string, boolean)
	if #str <= maxBytes then
		return str, false
	end
	local nextByte = string.byte(str, maxBytes + 1)
	if nextByte < 0x80 or nextByte >= 0xC0 then
		return string.sub(str, 1, maxBytes), true
	end
	local cut = maxBytes
	while cut > 0 do
		local b = string.byte(str, cut)
		if b < 0x80 or b >= 0xC0 then
			return string.sub(str, 1, cut - 1), true
		end
		cut -= 1
	end
	return "", true
end

local function formatSafeString(str: string): (any, number)
	local len = #str
	if utf8.len(str) == nil then
		return {
			t = "bytes",
			len = len,
			hex = toHex(str, MAX_BUFFER_PREVIEW_BYTES),
			truncated = len > MAX_BUFFER_PREVIEW_BYTES,
		}, len
	end
	local text, truncated = truncateValidUtf8(str, MAX_STRING_BYTES)
	if truncated then
		return { t = "string", v = text, len = len, truncated = true }, len
	end
	return text, len
end

local function makeEncoder(typeofFn: (value: any) -> string)
	local function encode(val: any, depth: number, seen: { [any]: boolean }?): (any, number)
		if val == nil then
			return { t = "nil" }, 1
		end
		local luauType = type(val)
		if luauType == "boolean" then
			return val, 2
		end
		if luauType == "number" then
			if val ~= val then
				return { t = "number", v = "nan" }, 8
			elseif val == math.huge then
				return { t = "number", v = "inf" }, 8
			elseif val == -math.huge then
				return { t = "number", v = "-inf" }, 8
			end
			return val, 8
		end
		if luauType == "string" then
			return formatSafeString(val)
		end
		if luauType == "function" or luauType == "thread" then
			return { t = luauType }, 8
		end

		local rbxType = typeofFn(val)
		if rbxType == "buffer" then
			local okLen, bufLen = pcall(function()
				return (buffer :: any).len(val)
			end)
			local blen = if okLen and type(bufLen) == "number" then bufLen else 0
			local previewLen = math.min(blen, MAX_BUFFER_PREVIEW_BYTES)
			local okHex, hexStr = pcall(function()
				if previewLen == 0 then
					return ""
				end
				return toHex((buffer :: any).readstring(val, 0, previewLen), previewLen)
			end)
			return {
				t = "buffer",
				len = blen,
				hex = if okHex then hexStr else "",
				truncated = blen > MAX_BUFFER_PREVIEW_BYTES,
			}, blen + 4
		end

		if rbxType == "Instance" then
			local okCls, cls = pcall(function()
				return val.ClassName
			end)
			local okPath, fullPath = pcall(function()
				return val:GetFullName()
			end)
			local clsStr = if okCls and type(cls) == "string" then cls else "Instance"
			local pathStr = if okPath and type(fullPath) == "string" then fullPath else "<destroyed>"
			local safePath = formatSafeString(pathStr)
			return {
				t = "Instance",
				class = clsStr,
				path = if type(safePath) == "string" then safePath else pathStr,
			}, 16
		end

		if rbxType == "EnumItem" then
			return { t = "EnumItem", v = tostring(val) }, 8
		end

		if luauType ~= "table" then
			local okStr, s = pcall(tostring, val)
			local rendered = if okStr and type(s) == "string" then s else rbxType
			local safeStr = formatSafeString(rendered)
			return {
				t = rbxType,
				v = if type(safeStr) == "string" then safeStr else rbxType,
			}, 24
		end

		-- Table handling (lazy `seen` allocation only when a table is actually encountered)
		local seenMap = seen
		if seenMap == nil then
			seenMap = {}
		elseif seenMap[val] then
			return { t = "cycle" }, 4
		end
		if depth >= MAX_DEPTH then
			return { t = "truncated", reason = "depth" }, 4
		end

		seenMap[val] = true
		local count = 0
		local isArray = true
		local maxIdx = 0
		for k in pairs(val) do
			count += 1
			if type(k) ~= "number" or k < 1 or k % 1 ~= 0 then
				isArray = false
			elseif k > maxIdx then
				maxIdx = k
			end
		end
		if isArray and count > 0 and maxIdx ~= count then
			isArray = false
		end

		local totalBytes = 4
		if isArray and count > 0 then
			local limit = math.min(count, MAX_TABLE_KEYS)
			local arr = table.create(limit)
			for i = 1, limit do
				local ev, eb = encode(val[i], depth + 1, seenMap)
				arr[i] = ev
				totalBytes += eb
			end
			seenMap[val] = nil
			if count > MAX_TABLE_KEYS then
				return { t = "array", items = arr, len = count, truncated = true }, totalBytes
			end
			return arr, totalBytes
		end

		local obj: { [string]: any } = {}
		local written = 0
		local truncated = false
		for k, v in pairs(val) do
			if written >= MAX_TABLE_KEYS then
				truncated = true
				break
			end
			written += 1
			local keyStr: string
			if type(k) == "string" then
				local ks = formatSafeString(k)
				keyStr = if type(ks) == "string" then ks else string.format("[bytes:%d]", #k)
			else
				keyStr = string.format("[%s]", tostring(k))
			end
			local ev, eb = encode(v, depth + 1, seenMap)
			obj[keyStr] = ev
			totalBytes += #keyStr + eb + 2
		end
		seenMap[val] = nil
		if truncated then
			obj["__truncated"] = true
		end
		return obj, totalBytes
	end

	-- Zero-allocation byte estimator used for burst-aggregated `unreliable` payloads.
	local function estimateValueBytes(val: any, depth: number): number
		if val == nil then
			return 1
		end
		local luauType = type(val)
		if luauType == "boolean" then
			return 2
		end
		if luauType == "number" then
			return 8
		end
		if luauType == "string" then
			return #val
		end
		if luauType ~= "table" then
			local rbxType = typeofFn(val)
			if rbxType == "buffer" then
				local okLen, blen = pcall((buffer :: any).len, val)
				return (if okLen and type(blen) == "number" then blen else 0) + 4
			end
			return if rbxType == "Instance" then 16 else 24
		end
		if depth >= MAX_DEPTH then
			return 4
		end
		local total = 4
		local seenCount = 0
		for k, v in pairs(val) do
			seenCount += 1
			if seenCount > MAX_TABLE_KEYS then
				break
			end
			local kBytes = if type(k) == "string" then #k + 2 else 4
			total += kBytes + estimateValueBytes(v, depth + 1)
		end
		return total
	end

	return function(val: any): (any, number)
		return encode(val, 0, nil)
	end, estimateValueBytes
end

local function computeDiffs(
	encode: (any) -> (any, number),
	oldVal: any,
	newVal: any,
	prefix: string,
	out: { any },
	depth: number
)
	if #out >= MAX_DIFFS_PER_MUTATION or oldVal == newVal then
		return
	end
	if type(oldVal) ~= "table" or type(newVal) ~= "table" or depth >= 4 then
		local oEnc = encode(oldVal)
		local nEnc = encode(newVal)
		table.insert(out, {
			path = if prefix == "" then "(root)" else prefix,
			old = oEnc,
			new = nEnc,
		})
		return
	end

	for k, nv in pairs(newVal) do
		local ov = oldVal[k]
		if ov ~= nv then
			local nextPath: string
			if type(k) == "string" then
				nextPath = if prefix == "" then k else (prefix .. "." .. k)
			else
				local seg = string.format("[%s]", tostring(k))
				nextPath = if prefix == "" then seg else (prefix .. seg)
			end
			computeDiffs(encode, ov, nv, nextPath, out, depth + 1)
			if #out >= MAX_DIFFS_PER_MUTATION then
				return
			end
		end
	end
	for k, ov in pairs(oldVal) do
		if newVal[k] == nil then
			local nextPath: string
			if type(k) == "string" then
				nextPath = if prefix == "" then k else (prefix .. "." .. k)
			else
				local seg = string.format("[%s]", tostring(k))
				nextPath = if prefix == "" then seg else (prefix .. seg)
			end
			computeDiffs(encode, ov, nil, nextPath, out, depth + 1)
			if #out >= MAX_DIFFS_PER_MUTATION then
				return
			end
		end
	end
end

-- Weak-key cache avoids 2 `pcall` closures + table allocation per event for active players.
local playerInfoCache: { [any]: { name: string, userId: number } } =
	setmetatable({}, { __mode = "k" }) :: any

local function extractPlayerInfo(player: any): { name: string, userId: number }?
	if player == nil then
		return nil
	end
	local t = type(player)
	if t == "table" or t == "userdata" then
		local cached = playerInfoCache[player]
		if cached ~= nil then
			return cached
		end
		local name = "Player"
		local userId = 0
		local okN, n = pcall(function()
			return player.Name
		end)
		if okN and type(n) == "string" then
			local safeN = formatSafeString(n)
			name = if type(safeN) == "string" then safeN else "Player"
		end
		local okId, id = pcall(function()
			return player.UserId
		end)
		if okId and type(id) == "number" then
			userId = id
		end
		local info = { name = name, userId = userId }
		playerInfoCache[player] = info
		return info
	end
	return { name = tostring(player), userId = 0 }
end

local function formatDebugFallback(fn: any, idx: number): string
	if type(fn) ~= "function" then
		return string.format("#%d", idx)
	end
	local okName, name = pcall(debug.info, fn, "n")
	if okName and type(name) == "string" and name ~= "" then
		return name
	end
	local okSl, src, line = pcall(debug.info, fn, "sl")
	if okSl and type(src) == "string" and src ~= "" and type(line) == "number" and line > 0 then
		local shortSrc = src:match("([^%.\\/]+)$") or src
		return string.format("%s:%d", shortSrc, line)
	end
	return string.format("#%d", idx)
end

local Inspector = {}

function Inspector.create(meta: { [string]: any }?, env: InspectorEnv)
	if not env.isStudio() then
		return nil
	end

	local clock = env.clock
	local encode, estimateValueBytes = makeEncoder(env.typeof)
	local projectName = if meta ~= nil and type(meta.projectName) == "string"
		then meta.projectName
		else "RoGrid"
	local buildId = if meta ~= nil and type(meta.buildId) == "number" then meta.buildId else 1
	local revision = if meta ~= nil and type(meta.revision) == "string" then meta.revision else ""
	local checkLabelsMeta = if meta ~= nil and type(meta.checkLabels) == "table"
		then meta.checkLabels
		else nil
	local commandKey: string? = if meta ~= nil and type(meta.commandKey) == "string" and meta.commandKey ~= ""
		then meta.commandKey
		else nil
	local pollKey: string? = if meta ~= nil and type(meta.pollKey) == "string" and meta.pollKey ~= ""
		then meta.pollKey
		else nil

	local sessionId = string.format(
		"s-%x-%04x",
		math.floor(clock() * 1000) % 0xFFFFFF,
		math.random(0, 0xFFFF)
	)

	local nextSeq = 0
	local droppedCount = 0
	local generalRing = makeRing(MAX_GENERAL_EVENTS)
	local failureRing = makeRing(MAX_FAILURE_EVENTS)
	local mutationRing = makeRing(MAX_MUTATIONS)
	local clientLogRing = makeRing(MAX_CLIENT_LOGS)
	local clientLogRemote: any = nil
	local clientLogConn: any = nil

	-- Track state dirty version so unchanged `drain()` calls skip `peekStates()` entirely.
	local stateVersion = 1
	local lastDrainedStateVersion = 0
	local lastSentGlobalRefs: { [string]: any } = {}
	local lastSentPlayerRefs: { [string]: { [string]: any } } = {}

	-- Rate-based aggregation windows keyed by "endpoint|outcome"
	type AggBucket = {
		windowStart: number,
		discreteSent: number,
		aggCount: number,
		sumMs: number,
		maxMs: number,
		maxBytes: number,
		sizeWarn: boolean,
		sample: any,
	}
	local rateBuckets: { [string]: AggBucket } = {}
	local activeBucketCount = 0
	local earliestWindowEnd = math.huge

	-- Active handler context per coroutine so synchronous state mutations know which endpoint caused them
	local handlerContextByThread: { [thread]: string } = setmetatable({}, { __mode = "k" }) :: any
	local registeredEndpoints: { [string]: any } = {}
	local instance: any = {}

	local function pushEventRecord(record: any)
		nextSeq += 1
		record.seq = nextSeq
		if ringPush(generalRing, record) then
			droppedCount += 1
		end
		if record.outcome ~= "ok" or record.sizeWarn == true then
			ringPush(failureRing, record)
		end
	end

	local function flushSingleBucket(bucketKey: string, bucket: AggBucket, now: number)
		if bucket.aggCount > 0 and bucket.sample ~= nil then
			local aggRecord: { [string]: any } = {}
			for k, v in pairs(bucket.sample) do
				aggRecord[k] = v
			end
			aggRecord.aggregated = true
			aggRecord.count = bucket.aggCount
			aggRecord.windowMs = math.max(1, math.floor((now - bucket.windowStart) * 1000 + 0.5))
			aggRecord.maxMs = bucket.maxMs
			aggRecord.sumMs = bucket.sumMs
			aggRecord.approxBytes = bucket.maxBytes
			aggRecord.sizeWarn = bucket.sizeWarn
			aggRecord.t = now
			pushEventRecord(aggRecord)
		end
		rateBuckets[bucketKey] = nil
		activeBucketCount -= 1
	end

	local function flushExpiredBuckets(now: number, forceAll: boolean)
		if activeBucketCount == 0 then
			return
		end
		if not forceAll and now < earliestWindowEnd then
			return
		end
		local nextEarliest = math.huge
		for bucketKey, bucket in pairs(rateBuckets) do
			local wEnd = bucket.windowStart + RATE_WINDOW_SECONDS
			if forceAll or now >= wEnd then
				flushSingleBucket(bucketKey, bucket, now)
			elseif wEnd < nextEarliest then
				nextEarliest = wEnd
			end
		end
		earliestWindowEnd = nextEarliest
	end

	local function getOrCreateBucket(bucketKey: string, now: number): AggBucket
		local bucket = rateBuckets[bucketKey]
		if bucket ~= nil and (now - bucket.windowStart) >= RATE_WINDOW_SECONDS then
			flushSingleBucket(bucketKey, bucket, now)
			bucket = nil
		end
		if bucket == nil then
			bucket = {
				windowStart = now,
				discreteSent = 0,
				aggCount = 0,
				sumMs = 0,
				maxMs = 0,
				maxBytes = 0,
				sizeWarn = false,
				sample = nil,
			}
			rateBuckets[bucketKey] = bucket
			activeBucketCount += 1
			local wEnd = now + RATE_WINDOW_SECONDS
			if wEnd < earliestWindowEnd then
				earliestWindowEnd = wEnd
			end
		end
		return bucket
	end

	local function commitBucketRecord(
		bucket: AggBucket,
		record: any,
		durationMs: number,
		approxBytes: number,
		sizeWarn: boolean
	)
		if bucket.discreteSent < RATE_DISCRETE_LIMIT then
			bucket.discreteSent += 1
			pushEventRecord(record)
			return
		end
		bucket.aggCount += 1
		bucket.sumMs += durationMs
		if durationMs > bucket.maxMs then
			bucket.maxMs = durationMs
		end
		if approxBytes > bucket.maxBytes then
			bucket.maxBytes = approxBytes
		end
		if sizeWarn then
			bucket.sizeWarn = true
		end
		bucket.sample = record
	end

	local function resolveCheckLabels(
		modulePath: string,
		endpointName: string,
		moduleCheckCount: number,
		checks: { any }
	): { string }
		local modMeta = if checkLabelsMeta ~= nil then checkLabelsMeta[modulePath] else nil
		local modLabels = if modMeta ~= nil then modMeta.module else nil
		local epLabels = if modMeta ~= nil and modMeta.endpoints ~= nil
			then modMeta.endpoints[endpointName]
			else nil

		local labels = table.create(#checks)
		for i = 1, #checks do
			local label: string? = nil
			if i <= moduleCheckCount then
				if modLabels ~= nil and type(modLabels[i]) == "string" then
					label = modLabels[i]
				end
			else
				local epIdx = i - moduleCheckCount
				if epLabels ~= nil and type(epLabels[epIdx]) == "string" then
					label = epLabels[epIdx]
				end
			end
			labels[i] = label or formatDebugFallback(checks[i], i)
		end
		return labels
	end

	local function encodeArgsList(packedArgs: any): ({ any }, number)
		local n = if type(packedArgs) == "table" and type(packedArgs.n) == "number"
			then packedArgs.n
			else 0
		if n == 0 then
			return {}, 0
		end
		local list = table.create(n)
		local totalBytes = 0
		for i = 1, n do
			local ev, eb = encode(packedArgs[i])
			list[i] = ev
			totalBytes += eb
		end
		return list, totalBytes
	end

	local function estimateArgsBytes(packedArgs: any): number
		local n = if type(packedArgs) == "table" and type(packedArgs.n) == "number"
			then packedArgs.n
			else 0
		local total = 0
		for i = 1, n do
			total += estimateValueBytes(packedArgs[i], 0)
		end
		return total
	end

	local function buildStateDeltaPayload(forceAll: boolean): { [string]: any }?
		local gStates, pStates = env.peekStates()
		local changedGlobal: { [string]: any } = {}
		local changedPlayer: { [string]: { [string]: any } } = {}
		local anyChanged = forceAll

		for key, snap in pairs(gStates) do
			if forceAll or lastSentGlobalRefs[key] ~= snap then
				lastSentGlobalRefs[key] = snap
				changedGlobal[key] = encode(snap)
				anyChanged = true
			end
		end

		for key, entries in pairs(pStates) do
			local prevMap = lastSentPlayerRefs[key]
			if prevMap == nil then
				prevMap = {}
				lastSentPlayerRefs[key] = prevMap
			end
			local activeNames: { [string]: boolean } = {}
			for _, item in ipairs(entries) do
				local pInfo = extractPlayerInfo(item.player)
				local pKey = if pInfo ~= nil then pInfo.name else "Player"
				activeNames[pKey] = true
				if forceAll or prevMap[pKey] ~= item.value then
					prevMap[pKey] = item.value
					local storeMap = changedPlayer[key]
					if storeMap == nil then
						storeMap = {}
						changedPlayer[key] = storeMap
					end
					storeMap[pKey] = {
						player = pInfo,
						value = encode(item.value),
						status = item.status,
					}
					anyChanged = true
				end
			end
			for pKey in pairs(prevMap) do
				if not activeNames[pKey] then
					prevMap[pKey] = nil
					local storeMap = changedPlayer[key]
					if storeMap == nil then
						storeMap = {}
						changedPlayer[key] = storeMap
					end
					storeMap[pKey] = { removed = true }
					anyChanged = true
				end
			end
		end

		local privateMapsOut: { [string]: any } = {}
		if env.playerStates ~= nil then
			for key, ps in pairs(env.playerStates) do
				if
					type(ps) == "table"
					and type(ps.setViewers) == "function"
					and type(ps.all) == "function"
					and type(ps._peekViewers) == "function"
				then
					local okAll, allRows = pcall(ps.all)
					if okAll and type(allRows) == "table" then
						local rowsOut: { [string]: any } = {}
						local rowCount = 0
						for extKey, rowVal in pairs(allRows) do
							rowCount += 1
							if rowCount > 200 then
								break
							end
							local pInfo = if env.typeof(extKey) == "Instance"
								or (type(extKey) == "table" and (extKey :: any).__mockType == "Player")
								then extractPlayerInfo(extKey)
								else nil
							local wk = if pInfo ~= nil then tostring(pInfo.userId) else tostring(extKey)
							local viewersList: { any } = {}
							local okV, rawViewers = pcall(ps._peekViewers, extKey)
							if okV and type(rawViewers) == "table" then
								for _, vp in ipairs(rawViewers) do
									local vInfo = extractPlayerInfo(vp)
									if vInfo ~= nil then
										table.insert(viewersList, vInfo)
									end
								end
							end
							rowsOut[wk] = {
								key = if pInfo ~= nil then pInfo else extKey,
								viewers = viewersList,
								value = encode(rowVal),
							}
						end
						privateMapsOut[key] = rowsOut
						anyChanged = true
					end
				end
			end
		end

		local livePlayersList: { any } = {}
		if env.getPlayers ~= nil then
			local okP, playersSvc = pcall(env.getPlayers)
			if okP and playersSvc ~= nil then
				local okList, list = pcall(function()
					return playersSvc:GetPlayers()
				end)
				if okList and type(list) == "table" then
					for _, p in ipairs(list) do
						local pInfo = extractPlayerInfo(p)
						if pInfo ~= nil then
							table.insert(livePlayersList, pInfo)
						end
					end
				end
			end
		end

		if not anyChanged then
			return nil
		end
		return {
			full = forceAll,
			global = changedGlobal,
			player = changedPlayer,
			privateMaps = privateMapsOut,
			hydrated = env.getHydratedPlayers(),
			players = livePlayersList,
		}
	end

	local function constantTimeEq(a: string, b: string): boolean
		if #a ~= #b then
			return false
		end
		local diff = 0
		for i = 1, #a do
			diff = bit32.bor(diff, bit32.bxor(string.byte(a, i), string.byte(b, i)))
		end
		return diff == 0
	end

	local function resolveLivePlayer(selector: any): (any, string?)
		if env.getPlayers == nil then
			return nil, "Players service is unavailable"
		end
		local okSvc, playersSvc = pcall(env.getPlayers)
		if not okSvc or playersSvc == nil then
			return nil, "Players service is unavailable"
		end
		local okList, list = pcall(function()
			return playersSvc:GetPlayers()
		end)
		if not okList or type(list) ~= "table" or #list == 0 then
			return nil, "no live players in session (Run mode has no players; use Play Solo)"
		end
		if type(selector) == "number" then
			for _, p in ipairs(list) do
				local info = extractPlayerInfo(p)
				if info ~= nil and info.userId == selector then
					return p, nil
				end
			end
			return nil, string.format("player with UserId %d not found in session", selector)
		end
		if type(selector) == "string" then
			local lowerSel = string.lower(selector)
			local ciMatch: any = nil
			for _, p in ipairs(list) do
				local info = extractPlayerInfo(p)
				if info ~= nil then
					if info.name == selector or tostring(info.userId) == selector then
						return p, nil
					end
					if ciMatch == nil and string.lower(info.name) == lowerSel then
						ciMatch = p
					end
				end
			end
			if ciMatch ~= nil then
				return ciMatch, nil
			end
			return nil, string.format("player '%s' not found in active session", selector)
		end
		return nil, "invalid player selector"
	end

	local function decodeTaggedValue(node: any): (boolean, any, string?)
		if type(node) ~= "table" or type(node.k) ~= "string" then
			return false, nil, "malformed tagged value"
		end
		local k = node.k
		if k == "nil" then
			return true, nil, nil
		elseif k == "bool" then
			if type(node.v) ~= "boolean" then
				return false, nil, "expected boolean"
			end
			return true, node.v, nil
		elseif k == "num" then
			if type(node.v) ~= "number" or node.v ~= node.v or node.v == math.huge or node.v == -math.huge then
				return false, nil, "expected finite number"
			end
			return true, node.v, nil
		elseif k == "str" then
			if type(node.v) ~= "string" then
				return false, nil, "expected string"
			end
			return true, node.v, nil
		elseif k == "raw" then
			return true, node.v, nil
		elseif k == "player" then
			local p, pErr = resolveLivePlayer(node.v)
			if p == nil then
				return false, nil, pErr
			end
			return true, p, nil
		elseif k == "arr" then
			if type(node.v) ~= "table" then
				return false, nil, "expected array"
			end
			local out = table.create(#node.v)
			for i = 1, #node.v do
				local okItem, valItem, errItem = decodeTaggedValue(node.v[i])
				if not okItem then
					return false, nil, errItem
				end
				out[i] = valItem
			end
			return true, out, nil
		elseif k == "map" then
			if type(node.v) ~= "table" then
				return false, nil, "expected map pairs"
			end
			local out: { [any]: any } = {}
			for _, pair in ipairs(node.v) do
				if type(pair) ~= "table" then
					return false, nil, "malformed map pair"
				end
				local okK, valK, errK = decodeTaggedValue(pair[1])
				if not okK then
					return false, nil, errK
				end
				local okV, valV, errV = decodeTaggedValue(pair[2])
				if not okV then
					return false, nil, errV
				end
				out[valK] = valV
			end
			return true, out, nil
		elseif k == "rec" then
			if type(node.v) ~= "table" then
				return false, nil, "expected record object"
			end
			local out: { [string]: any } = {}
			for fieldName, fieldNode in pairs(node.v) do
				local okV, valV, errV = decodeTaggedValue(fieldNode)
				if not okV then
					return false, nil, errV
				end
				out[fieldName] = valV
			end
			return true, out, nil
		elseif k == "enum" then
			local okEnum, enumVal = pcall(function()
				return ((Enum :: any)[node.e])[node.v]
			end)
			if not okEnum or enumVal == nil or env.typeof(enumVal) ~= "EnumItem" then
				return false, nil, string.format("unknown Enum.%s.%s", tostring(node.e), tostring(node.v))
			end
			return true, enumVal, nil
		elseif k == "dt" then
			local tName = node.t
			local nums = node.v
			if type(nums) ~= "table" then
				return false, nil, "expected numeric components for datatype"
			end
			local okDt, dtVal = pcall(function()
				if tName == "Vector3" then
					return Vector3.new(nums[1], nums[2], nums[3])
				elseif tName == "Vector2" then
					return Vector2.new(nums[1], nums[2])
				elseif tName == "Color3" then
					return Color3.new(nums[1], nums[2], nums[3])
				elseif tName == "UDim" then
					return UDim.new(nums[1], nums[2])
				elseif tName == "UDim2" then
					return UDim2.new(nums[1], nums[2], nums[3], nums[4])
				elseif tName == "CFrame" then
					if #nums == 12 then
						return CFrame.new(
							nums[1], nums[2], nums[3],
							nums[4], nums[5], nums[6],
							nums[7], nums[8], nums[9],
							nums[10], nums[11], nums[12]
						)
					end
					return CFrame.new(nums[1], nums[2], nums[3])
				end
				error("unsupported datatype: " .. tostring(tName))
			end)
			if not okDt then
				return false, nil, tostring(dtVal)
			end
			return true, dtVal, nil
		end
		return false, nil, "unknown tagged value kind: " .. tostring(k)
	end

	local function applyPatchOps(draft: any, ops: { any })
		for _, op in ipairs(ops) do
			local pathNodes = op.path
			if type(pathNodes) ~= "table" or #pathNodes == 0 then
				error("empty patch op path")
			end
			local cur: any = draft
			for i = 1, #pathNodes - 1 do
				local okSeg, segKey, segErr = decodeTaggedValue(pathNodes[i])
				if not okSeg then
					error(segErr or "invalid path segment")
				end
				if type(cur) ~= "table" then
					error("cannot index non-table along patch path")
				end
				if cur[segKey] == nil then
					cur[segKey] = {}
				end
				cur = cur[segKey]
			end
			if type(cur) ~= "table" then
				error("patch target parent is not a table")
			end
			local okLast, lastKey, lastErr = decodeTaggedValue(pathNodes[#pathNodes])
			if not okLast then
				error(lastErr or "invalid patch target key")
			end
			if op.op == "unset" then
				cur[lastKey] = nil
			elseif op.op == "set" then
				local okVal, val, valErr = decodeTaggedValue(op.value)
				if not okVal then
					error(valErr or "invalid patch value")
				end
				cur[lastKey] = val
			else
				error("unknown patch op: " .. tostring(op.op))
			end
		end
	end

	local function runCommandInner(cmd: { [string]: any }): { [string]: any }
		local kind = cmd.kind
		if kind == "setState" then
			local storeKey = cmd.store
			local stateKind = cmd.stateKind
			local action = cmd.action or "patch"
			local handle: any = nil
			if stateKind == "state" or stateKind == "publicMap" then
				handle = if env.globalStates ~= nil then env.globalStates[storeKey] else nil
			else
				handle = if env.playerStates ~= nil then env.playerStates[storeKey] else nil
			end
			if handle == nil then
				return { ok = false, error = "state store not registered at runtime: " .. tostring(storeKey) }
			end
			if
				stateKind == "savedState"
				or stateKind == "mirrorState"
				or handle.kind == "savedState"
				or handle.kind == "mirrorState"
			then
				return {
					ok = false,
					error = "cannot edit DataStore-backed " .. tostring(handle.kind or stateKind) .. " from Inspector: " .. tostring(storeKey),
				}
			end

			local targetArg: any = nil
			if stateKind == "playerState" then
				local okP, pVal, pErr = decodeTaggedValue(cmd.player)
				if not okP then
					return { ok = false, error = pErr or "failed to resolve player" }
				end
				targetArg = pVal
				local okHas = pcall(handle.get, targetArg)
				if not okHas then
					return { ok = false, error = "player has no active state entry (may have left)" }
				end
			elseif stateKind == "publicMap" or stateKind == "privateMap" then
				local okK, kVal, kErr = decodeTaggedValue(cmd.key)
				if not okK then
					return { ok = false, error = kErr or "failed to resolve map key" }
				end
				targetArg = kVal
				if action == "patch" or action == "remove" or (action == "replace" and cmd.keyKind == "Player") then
					local okGet, existing = pcall(handle.get, targetArg)
					if not okGet or existing == nil then
						return { ok = false, error = "row does not exist for key: " .. tostring(targetArg) }
					end
				end
			end

			local decodedAddValue: any = nil
			local hasDecodedAddValue = false
			if (stateKind == "publicMap" or stateKind == "privateMap") and action == "add" and cmd.value ~= nil then
				local okV, val, vErr = decodeTaggedValue(cmd.value)
				if not okV then
					return { ok = false, error = vErr or "invalid row value" }
				end
				decodedAddValue = val
				hasDecodedAddValue = true
			end

			local thread = coroutine.running()
			local prevCtx = handlerContextByThread[thread]
			handlerContextByThread[thread] = "Inspector"
			local okExec, execErr = pcall(function()
				if stateKind == "state" then
					if action == "replace" then
						local okV, val, vErr = decodeTaggedValue(cmd.value)
						if not okV then
							error(vErr or "invalid value")
						end
						handle.set(val)
					else
						handle.update(function(draft: any)
							applyPatchOps(draft, cmd.ops)
						end)
					end
				elseif stateKind == "playerState" then
					if action == "replace" then
						local okV, val, vErr = decodeTaggedValue(cmd.value)
						if not okV then
							error(vErr or "invalid value")
						end
						handle.set(targetArg, val)
					else
						handle.update(targetArg, function(draft: any)
							applyPatchOps(draft, cmd.ops)
						end)
					end
				else
					if action == "add" then
						local existedBefore = false
						local okPre, preVal = pcall(handle.get, targetArg)
						if okPre and preVal ~= nil then
							existedBefore = true
						end
						handle.add(targetArg)
						if hasDecodedAddValue then
							local okSet, setErr = pcall(handle.set, targetArg, decodedAddValue)
							if not okSet then
								if not existedBefore then
									pcall(handle.remove, targetArg)
								end
								error(setErr)
							end
						end
					elseif action == "remove" then
						handle.remove(targetArg)
					elseif action == "replace" then
						local okV, val, vErr = decodeTaggedValue(cmd.value)
						if not okV then
							error(vErr or "invalid row value")
						end
						handle.set(targetArg, val)
					else
						handle.update(targetArg, function(draft: any)
							applyPatchOps(draft, cmd.ops)
						end)
					end
				end
			end)
			handlerContextByThread[thread] = prevCtx

			if not okExec then
				return { ok = false, error = tostring(execErr) }
			end
			if env.flushStates ~= nil then
				pcall(env.flushStates)
			end
			stateVersion += 1
			local newSnap: any = nil
			if stateKind == "state" then
				local okGet, snap = pcall(handle.get)
				if okGet then
					newSnap = encode(snap)
				end
			elseif action ~= "remove" then
				local okGet, snap = pcall(handle.get, targetArg)
				if okGet then
					newSnap = encode(snap)
				end
			end
			return {
				ok = true,
				result = {
					store = storeKey,
					action = action,
					value = newSnap,
				},
			}
		elseif kind == "setViewers" then
			local storeKey = cmd.store
			local handle = if env.playerStates ~= nil then env.playerStates[storeKey] else nil
			if handle == nil or type(handle.setViewers) ~= "function" then
				return { ok = false, error = "privateMap store not registered: " .. tostring(storeKey) }
			end
			local okK, kVal, kErr = decodeTaggedValue(cmd.key)
			if not okK then
				return { ok = false, error = kErr or "failed to resolve map key" }
			end
			local okRow, existingRow = pcall(handle.get, kVal)
			if not okRow or existingRow == nil then
				return { ok = false, error = "row does not exist for key: " .. tostring(kVal) }
			end
			local viewerPlayers: { any } = {}
			if type(cmd.viewers) == "table" then
				for _, vNode in ipairs(cmd.viewers) do
					local okP, pVal, pErr = decodeTaggedValue(vNode)
					if not okP then
						return { ok = false, error = pErr or "failed to resolve viewer player" }
					end
					table.insert(viewerPlayers, pVal)
				end
			end
			local thread = coroutine.running()
			local prevCtx = handlerContextByThread[thread]
			handlerContextByThread[thread] = "Inspector"
			local okExec, execErr = pcall(handle.setViewers, kVal, viewerPlayers)
			handlerContextByThread[thread] = prevCtx
			if not okExec then
				return { ok = false, error = tostring(execErr) }
			end
			if env.flushStates ~= nil then
				pcall(env.flushStates)
			end
			stateVersion += 1
			local viewerInfos: { any } = {}
			for _, vp in ipairs(viewerPlayers) do
				local info = extractPlayerInfo(vp)
				if info ~= nil then
					table.insert(viewerInfos, info)
				end
			end
			return {
				ok = true,
				result = {
					store = storeKey,
					viewers = viewerInfos,
				},
			}
		elseif kind == "callEndpoint" then
			local epKey = cmd.endpoint
			local spec = registeredEndpoints[epKey]
			if type(spec) ~= "table" then
				return { ok = false, error = "endpoint not registered on server: " .. tostring(epKey) }
			end
			local okP, playerVal, pErr = decodeTaggedValue(cmd.player)
			if not okP then
				return { ok = false, error = pErr or "failed to resolve player" }
			end
			local argNodes = if type(cmd.args) == "table" then cmd.args else {}
			local argCount = if type(cmd.argCount) == "number" then cmd.argCount else #argNodes
			local decodedArgs = table.create(argCount)
			for i = 1, argCount do
				local node = argNodes[i]
				if node ~= nil then
					local okA, valA, errA = decodeTaggedValue(node)
					if not okA then
						return { ok = false, error = string.format("arg #%d: %s", i, tostring(errA)) }
					end
					decodedArgs[i] = valA
				else
					decodedArgs[i] = nil
				end
			end

			local epSchema = spec.epSchema
			local packed = table.create(argCount)
			for i = 1, argCount do
				packed[i] = decodedArgs[i]
			end
			(packed :: any).n = argCount
			local trace = instance.beginTrace(
				"c2s",
				spec.modulePath,
				spec.endpointName,
				epSchema.kind,
				playerVal,
				packed,
				spec.remoteName,
				nil
			)

			-- Validate args: standard `validateArgs`, or buffer wire `encodeArgs` -> `decodeArgs` round-trip
			local validateArgs = epSchema.validateArgs
			if validateArgs ~= nil then
				local callOk, argsOk, argsErr = pcall(validateArgs, table.unpack(decodedArgs, 1, argCount))
				if not callOk then
					argsOk = false
					argsErr = "validator error"
				end
				if not argsOk then
					local errText = tostring(argsErr)
					instance.finishTrace(trace, "invalid", errText, nil, false)
					return {
						ok = true,
						result = { endpoint = epKey, outcome = "invalid", detail = errText },
					}
				end
			elseif epSchema.wire == "buffer" and epSchema.encodeArgs ~= nil then
				local callOk, encOk, bufOrErr, refs, rc =
					pcall(epSchema.encodeArgs, table.unpack(decodedArgs, 1, argCount))
				if not callOk or not encOk then
					local errText = tostring(if callOk then bufOrErr else encOk)
					instance.finishTrace(trace, "invalid", errText, nil, false)
					return {
						ok = true,
						result = { endpoint = epKey, outcome = "invalid", detail = errText },
					}
				end
				if epSchema.decodeArgs ~= nil and bufOrErr ~= nil then
					local decPack: { any }
					if epSchema.kind == "request" then
						if type(refs) == "table" and (rc or 0) > 0 then
							decPack = table.pack(epSchema.decodeArgs(bufOrErr, 0, table.unpack(refs, 1, rc)))
						else
							decPack = table.pack(epSchema.decodeArgs(bufOrErr, 0))
						end
					else
						if type(refs) == "table" and (rc or 0) > 0 then
							decPack = table.pack(epSchema.decodeArgs(bufOrErr, table.unpack(refs, 1, rc)))
						else
							decPack = table.pack(epSchema.decodeArgs(bufOrErr))
						end
					end
					if not decPack[1] then
						local errText = tostring(decPack[2])
						instance.finishTrace(trace, "invalid", errText, nil, false)
						return {
							ok = true,
							result = { endpoint = epKey, outcome = "invalid", detail = errText },
						}
					end
					local newCount = math.max(0, (decPack :: any).n - 2)
					decodedArgs = table.create(newCount)
					for i = 1, newCount do
						decodedArgs[i] = decPack[i + 2]
					end
					argCount = newCount
				end
			end

			if spec.combinedChecks ~= nil and spec.runChecksAsync ~= nil then
				local status, detail = spec.runChecksAsync(
					spec.combinedChecks,
					epSchema.kind,
					spec.remoteName,
					spec.endpointInfo,
					playerVal,
					trace,
					spec.checkLabels,
					table.unpack(decodedArgs, 1, argCount)
				)
				if status ~= "pass" then
					local mappedOutcome: "rejected" | "error" | "left" = if status == "reject"
						then "rejected"
						elseif status == "left" then "left"
						else "error"
					instance.finishTrace(trace, mappedOutcome, detail, nil, false)
					return {
						ok = true,
						result = { endpoint = epKey, outcome = mappedOutcome, detail = detail },
					}
				end
			end

			instance.enterHandler(spec.remoteName)
			local okRun, res = pcall(spec.handler, playerVal, table.unpack(decodedArgs, 1, argCount))
			instance.leaveHandler()
			if not okRun then
				local errStr = tostring(res)
				instance.finishTrace(trace, "error", errStr, nil, false)
				return {
					ok = true,
					result = { endpoint = epKey, outcome = "error", detail = errStr },
				}
			end

			if epSchema.kind == "request" then
				if epSchema.validateReturn ~= nil then
					local rOk, rErr = epSchema.validateReturn(res)
					if not rOk then
						local errStr = "invalid return value: " .. tostring(rErr)
						instance.finishTrace(trace, "error", errStr, nil, false)
						return {
							ok = true,
							result = { endpoint = epKey, outcome = "error", detail = errStr },
						}
					end
				elseif epSchema.wire == "buffer" and epSchema.encodeReturn ~= nil then
					local callOk, encOk, encErr = pcall(epSchema.encodeReturn, res)
					if not callOk or not encOk then
						local errStr = "invalid return value: " .. tostring(if callOk then encErr else encOk)
						instance.finishTrace(trace, "error", errStr, nil, false)
						return {
							ok = true,
							result = { endpoint = epKey, outcome = "error", detail = errStr },
						}
					end
				end
			end

			if (epSchema.kind == "request" or epSchema.kind == "event") and env.flushStates ~= nil then
				pcall(env.flushStates)
			end
			local isReq = epSchema.kind == "request"
			instance.finishTrace(trace, "ok", nil, if isReq then res else nil, isReq)
			local encodedReply = if isReq and res ~= nil then encode(res) else nil
			return {
				ok = true,
				result = {
					endpoint = epKey,
					outcome = "ok",
					reply = encodedReply,
				},
			}
		end
		return { ok = false, error = "unknown command kind: " .. tostring(kind) }
	end

	local function executeCommand(rawArg: any): any
		local asJsonString = type(rawArg) == "string"
		local cmd: any = rawArg
		if asJsonString then
			local okDec, decoded = pcall(function()
				return (game :: any):GetService("HttpService"):JSONDecode(rawArg)
			end)
			if not okDec or type(decoded) ~= "table" then
				local errResp = { ok = false, error = "invalid command JSON" }
				local okEnc, encStr = pcall(function()
					return (game :: any):GetService("HttpService"):JSONEncode(errResp)
				end)
				return if okEnc then encStr else errResp
			end
			cmd = decoded
		end

		local response: { [string]: any }
		if
			commandKey == nil
			or type(cmd) ~= "table"
			or type(cmd.commandKey) ~= "string"
			or not constantTimeEq(cmd.commandKey, commandKey)
		then
			response = { ok = false, error = "invalid or missing commandKey" }
		elseif type(cmd.sessionId) == "string" and cmd.sessionId ~= "" and cmd.sessionId ~= sessionId then
			response = { ok = false, error = "command sessionId mismatch" }
		elseif type(cmd.buildId) == "number" and cmd.buildId > 0 and cmd.buildId ~= buildId then
			response = { ok = false, error = "command buildId mismatch" }
		else
			local tSvc = if env.getTask ~= nil then env.getTask() else task
			local done = false
			local resBox: { [string]: any }? = nil
			local caller = coroutine.running()
			tSvc.spawn(function()
				local okRun, out = pcall(runCommandInner, cmd)
				if not done then
					done = true
					resBox = if okRun
						then out
						else { ok = false, error = tostring(out) }
					if coroutine.status(caller) == "suspended" then
						tSvc.spawn(caller)
					end
				end
			end)
			if not done then
				tSvc.delay(4.5, function()
					if not done then
						done = true
						resBox = { ok = false, error = "command execution timed out after 4.5s" }
						if coroutine.status(caller) == "suspended" then
							tSvc.spawn(caller)
						end
					end
				end)
				coroutine.yield()
			end
			response = resBox or { ok = false, error = "command returned no response" }
		end

		if asJsonString then
			local okEnc, encStr = pcall(function()
				return (game :: any):GetService("HttpService"):JSONEncode(response)
			end)
			if okEnc then
				return encStr
			end
			return "{\"ok\":false,\"error\":\"failed to encode command response\"}"
		end
		return response
	end

	local function drain(afterSeq: number?): { [string]: any }
		local now = clock()
		flushExpiredBuckets(now, true)
		local cursor = if type(afterSeq) == "number" then afterSeq else 0

		local outEvents: { any } = {}
		-- Preserve failures evicted from generalRing during massive bursts within a single drain window.
		local oldestGen = ringOldestSeq(generalRing)
		if oldestGen > cursor + 1 then
			ringCollectAfter(failureRing, cursor, oldestGen, outEvents)
		end
		ringCollectAfter(generalRing, cursor, nil, outEvents)

		local outMutations: { any } = {}
		ringCollectAfter(mutationRing, cursor, nil, outMutations)

		local outClientLogs: { any } = {}
		ringCollectAfter(clientLogRing, cursor, nil, outClientLogs)

		local statePayload: { [string]: any }? = nil
		if cursor == 0 or stateVersion ~= lastDrainedStateVersion then
			statePayload = buildStateDeltaPayload(cursor == 0)
			lastDrainedStateVersion = stateVersion
		end

		return {
			sessionId = sessionId,
			projectName = projectName,
			buildId = buildId,
			revision = revision,
			t = now,
			latestSeq = nextSeq,
			dropped = droppedCount,
			events = outEvents,
			mutations = outMutations,
			clientLogs = outClientLogs,
			states = statePayload,
		}
	end

	-- Create ServerStorage.__RoGridInspector BindableFunction (server-only, never replicated)
	local bindable: any = nil
	if env.ServerStorage ~= nil then
		local existing = env.ServerStorage:FindFirstChild(INSPECTOR_BINDABLE_NAME)
		if existing ~= nil then
			pcall(function()
				existing:Destroy()
			end)
		end
		local bf = env.InstanceNew("BindableFunction")
		bf.Name = INSPECTOR_BINDABLE_NAME
		bf.OnInvoke = function(cmd: any, arg: any): any
			if cmd == "drain" then
				return drain(if type(arg) == "number" then arg else 0)
			elseif cmd == "ping" then
				return {
					ok = true,
					sessionId = sessionId,
					projectName = projectName,
					buildId = buildId,
					revision = revision,
					pollKey = pollKey,
				}
			elseif cmd == "exec" then
				return executeCommand(arg)
			end
			return nil
		end
		bf.Parent = env.ServerStorage
		bindable = bf
	end

	instance.sessionId = sessionId
	instance.clock = clock
	instance.resolveCheckLabels = resolveCheckLabels
	instance.drain = drain

	function instance.attachNetRoot(netRoot: any)
		if netRoot == nil or not env.isStudio() then
			return
		end
		if clientLogRemote ~= nil and clientLogRemote.Parent == netRoot then
			return
		end
		if clientLogConn ~= nil then
			pcall(function()
				clientLogConn:Disconnect()
			end)
			clientLogConn = nil
		end
		if clientLogRemote ~= nil then
			pcall(function()
				clientLogRemote:Destroy()
			end)
			clientLogRemote = nil
		end
		local existingRemote = netRoot:FindFirstChild(CLIENT_LOGS_REMOTE_NAME)
		if existingRemote ~= nil then
			pcall(function()
				existingRemote:Destroy()
			end)
		end
		local okNew, rem = pcall(env.InstanceNew, "RemoteEvent")
		if not okNew or rem == nil then
			return
		end
		rem.Name = CLIENT_LOGS_REMOTE_NAME
		rem.Parent = netRoot
		clientLogRemote = rem
		clientLogConn = rem.OnServerEvent:Connect(function(player: any, batch: any)
			if type(batch) ~= "table" then
				return
			end
			local playerName: string? = nil
			if player ~= nil then
				local okName, nameVal = pcall(function()
					return player.Name
				end)
				if okName and type(nameVal) == "string" and nameVal ~= "" and utf8.len(nameVal) ~= nil then
					playerName = (truncateValidUtf8(nameVal, 64))
				end
			end
			local limit = math.min(#batch, MAX_CLIENT_LOG_BATCH)
			for i = 1, limit do
				local entry = batch[i]
				if type(entry) == "table" and type(entry.message) == "string" then
					local rawLevel = entry.level
					local level = if rawLevel == "error"
							or rawLevel == "warning"
							or rawLevel == "info"
							or rawLevel == "output"
						then rawLevel
						else "output"
					local msg = entry.message
					if utf8.len(msg) == nil then
						msg = "[non-utf8 client log: " .. toHex(msg, MAX_BUFFER_PREVIEW_BYTES) .. "]"
					elseif #msg > MAX_CLIENT_LOG_BYTES then
						msg = (truncateValidUtf8(msg, MAX_CLIENT_LOG_BYTES))
					end
					nextSeq += 1
					ringPush(clientLogRing, {
						seq = nextSeq,
						level = level,
						message = msg,
						player = playerName,
					})
				end
			end
		end)
	end

	function instance.registerServerEndpoint(spec: any)
		if type(spec) == "table" and type(spec.remoteName) == "string" then
			registeredEndpoints[spec.remoteName] = spec
		end
	end

	function instance.markStateDirty()
		stateVersion += 1
	end

	function instance.enterHandler(endpointKey: string)
		handlerContextByThread[coroutine.running()] = endpointKey
	end

	function instance.leaveHandler()
		handlerContextByThread[coroutine.running()] = nil
	end

	function instance.isBurstAggregating(remoteName: string, outcome: string): boolean
		local bucket = rateBuckets[remoteName .. "|" .. outcome]
		if bucket == nil or bucket.discreteSent < RATE_DISCRETE_LIMIT or bucket.sample == nil then
			return false
		end
		return (clock() - bucket.windowStart) < RATE_WINDOW_SECONDS
	end

	function instance.recordBurstOk(
		remoteName: string,
		kind: "event" | "unreliable" | "request",
		startedAt: number?,
		exactBytes: number?,
		...: any
	): boolean
		local bucket = rateBuckets[remoteName .. "|ok"]
		if bucket == nil or bucket.discreteSent < RATE_DISCRETE_LIMIT or bucket.sample == nil then
			return false
		end
		local now = clock()
		if (now - bucket.windowStart) >= RATE_WINDOW_SECONDS then
			return false
		end
		bucket.aggCount += 1
		if startedAt ~= nil then
			local dur = math.max(0, (now - startedAt) * 1000)
			bucket.sumMs += dur
			if dur > bucket.maxMs then
				bucket.maxMs = dur
			end
		end
		if kind == "unreliable" then
			local approxBytes = 0
			if exactBytes ~= nil then
				approxBytes = exactBytes
			else
				local n = select("#", ...)
				for i = 1, n do
					approxBytes += estimateValueBytes((select(i, ...)), 0)
				end
			end
			if approxBytes > bucket.maxBytes then
				bucket.maxBytes = approxBytes
			end
			if approxBytes >= UNRELIABLE_SIZE_WARN_BYTES then
				bucket.sizeWarn = true
			end
		end
		return true
	end

	function instance.beginTrace(
		direction: "c2s" | "s2c",
		modulePath: string,
		endpointName: string,
		kind: "event" | "unreliable" | "request",
		player: any,
		packedArgs: any,
		remoteName: string?,
		exactBytes: number?
	): { [string]: any }
		return {
			startedAt = clock(),
			closed = false,
			direction = direction,
			module = modulePath,
			name = endpointName,
			endpoint = remoteName or (modulePath .. "::" .. endpointName),
			kind = kind,
			rawPlayer = player,
			packedArgs = packedArgs,
			exactBytes = exactBytes,
			checks = nil,
		}
	end

	function instance.recordCheckStep(
		trace: { [string]: any },
		index: number,
		label: string,
		outcome: "pass" | "reject" | "error" | "non-bool" | "yield" | "left",
		durationMs: number,
		detail: string?
	)
		local list = trace.checks
		if list == nil then
			list = {}
			trace.checks = list
		end
		local safeDetail: string? = nil
		if type(detail) == "string" then
			local formatted = formatSafeString(detail)
			safeDetail = if type(formatted) == "string" then formatted else "[binary]"
		end
		table.insert(list, {
			index = index,
			label = label,
			outcome = outcome,
			durationMs = durationMs,
			detail = safeDetail,
		})
	end

	function instance.finishTrace(
		trace: { [string]: any },
		outcome: "ok" | "rejected" | "invalid" | "error" | "left",
		detail: string?,
		replyValue: any?,
		hasReply: boolean?
	)
		if trace.closed then
			return
		end
		trace.closed = true

		local now = clock()
		local durationMs = math.max(0, (now - trace.startedAt) * 1000)
		flushExpiredBuckets(now, false)

		local bucket = getOrCreateBucket(trace.endpoint .. "|" .. outcome, now)
		if bucket.discreteSent >= RATE_DISCRETE_LIMIT and bucket.sample ~= nil then
			-- Fast burst aggregation path: skip arg/player/reply encoding & record allocation!
			bucket.aggCount += 1
			bucket.sumMs += durationMs
			if durationMs > bucket.maxMs then
				bucket.maxMs = durationMs
			end
			if trace.kind == "unreliable" then
				local approxBytes = if trace.exactBytes ~= nil
					then trace.exactBytes
					else estimateArgsBytes(trace.packedArgs)
				if approxBytes > bucket.maxBytes then
					bucket.maxBytes = approxBytes
				end
				if approxBytes >= UNRELIABLE_SIZE_WARN_BYTES then
					bucket.sizeWarn = true
				end
			end
			return
		end

		local argsPreview, estimatedBytes = encodeArgsList(trace.packedArgs)
		local approxBytes = if trace.exactBytes ~= nil then trace.exactBytes else estimatedBytes
		local sizeWarn = trace.kind == "unreliable" and approxBytes >= UNRELIABLE_SIZE_WARN_BYTES
		local safeDetail: string? = nil
		if type(detail) == "string" then
			local formatted = formatSafeString(detail)
			safeDetail = if type(formatted) == "string" then formatted else "[binary]"
		end
		local replyPreview: any = nil
		if hasReply == true then
			replyPreview = encode(replyValue)
		end

		local record = {
			t = now,
			direction = trace.direction,
			module = trace.module,
			name = trace.name,
			endpoint = trace.endpoint,
			kind = trace.kind,
			player = extractPlayerInfo(trace.rawPlayer),
			outcome = outcome,
			detail = safeDetail,
			durationMs = durationMs,
			approxBytes = approxBytes,
			sizeWarn = sizeWarn,
			args = argsPreview,
			reply = replyPreview,
			checks = trace.checks,
		}

		commitBucketRecord(bucket, record, durationMs, approxBytes, sizeWarn)
	end

	function instance.recordS2C(
		modulePath: string,
		endpointName: string,
		kind: "event" | "unreliable",
		targetLabel: string,
		player: any,
		packedArgs: any,
		remoteName: string?,
		exactBytes: number?
	)
		local now = clock()
		flushExpiredBuckets(now, false)

		local endpoint = remoteName or (modulePath .. "::" .. endpointName)
		local bucket = getOrCreateBucket(endpoint .. "|ok", now)
		if bucket.discreteSent >= RATE_DISCRETE_LIMIT and bucket.sample ~= nil then
			bucket.aggCount += 1
			if kind == "unreliable" then
				local approxBytes = if exactBytes ~= nil
					then exactBytes
					else estimateArgsBytes(packedArgs)
				if approxBytes > bucket.maxBytes then
					bucket.maxBytes = approxBytes
				end
				if approxBytes >= UNRELIABLE_SIZE_WARN_BYTES then
					bucket.sizeWarn = true
				end
			end
			return
		end

		local argsPreview, estimatedBytes = encodeArgsList(packedArgs)
		local approxBytes = if exactBytes ~= nil then exactBytes else estimatedBytes
		local sizeWarn = kind == "unreliable" and approxBytes >= UNRELIABLE_SIZE_WARN_BYTES
		local pInfo = if player ~= nil
			then extractPlayerInfo(player)
			else { name = targetLabel, userId = 0 }
		local record = {
			t = now,
			direction = "s2c",
			module = modulePath,
			name = endpointName,
			endpoint = endpoint,
			kind = kind,
			player = pInfo,
			outcome = "ok",
			detail = targetLabel,
			durationMs = 0,
			approxBytes = approxBytes,
			sizeWarn = sizeWarn,
			args = argsPreview,
		}
		commitBucketRecord(bucket, record, 0, approxBytes, sizeWarn)
	end

	function instance.recordStateMutation(
		scope: "global" | "player",
		key: string,
		player: any,
		oldSnap: any,
		newSnap: any,
		sourceSite: string?
	)
		local diffs: { any } = {}
		computeDiffs(encode, oldSnap, newSnap, "", diffs, 0)
		if #diffs == 0 then
			return
		end
		stateVersion += 1
		nextSeq += 1
		local via = handlerContextByThread[coroutine.running()]
		local rawSite = sourceSite
		if rawSite == nil and env.getMutationSourceSite ~= nil then
			rawSite = env.getMutationSourceSite()
		end
		local safeSource: string? = nil
		if type(rawSite) == "string" and rawSite ~= "" then
			local formatted = formatSafeString(rawSite)
			safeSource = if type(formatted) == "string" then formatted else nil
		end
		ringPush(mutationRing, {
			seq = nextSeq,
			t = clock(),
			scope = scope,
			key = key,
			player = extractPlayerInfo(player),
			diffs = diffs,
			source = safeSource,
			via = via,
		})
	end

	function instance.detach()
		if clientLogConn ~= nil then
			pcall(function()
				clientLogConn:Disconnect()
			end)
			clientLogConn = nil
		end
		if clientLogRemote ~= nil then
			pcall(function()
				clientLogRemote:Destroy()
			end)
			clientLogRemote = nil
		end
		if bindable ~= nil then
			pcall(function()
				bindable:Destroy()
			end)
			bindable = nil
		end
		ringClear(generalRing)
		ringClear(failureRing)
		ringClear(mutationRing)
		ringClear(clientLogRing)
		table.clear(rateBuckets)
		activeBucketCount = 0
		earliestWindowEnd = math.huge
		table.clear(lastSentGlobalRefs)
		table.clear(lastSentPlayerRefs)
	end

	return instance
end

return Inspector
