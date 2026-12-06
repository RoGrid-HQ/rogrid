--!strict
-- RoGrid Studio-Only Dev Inspector Runtime
-- Emitted ONLY in `EmitMode::Dev` under `ServerScriptService/RoGridInspector.luau`
-- and attached ONLY when `RunService:IsStudio()` is true. Never replicated to clients.

local INSPECTOR_BINDABLE_NAME = "__RoGridInspector"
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
local UNRELIABLE_SIZE_WARN_BYTES = 800

type InspectorEnv = {
	clock: () -> number,
	typeof: (value: any) -> string,
	ServerStorage: any,
	InstanceNew: (className: string) -> any,
	isStudio: () -> boolean,
	peekStates: () -> ({ [string]: any }, { [string]: { { player: any, value: any } } }),
	getHydratedPlayers: () -> { { name: string, userId: number, hydratedAt: number } },
}

local function toHex(str: string, maxBytes: number): string
	local len = math.min(#str, maxBytes)
	local parts = table.create(len)
	for i = 1, len do
		parts[i] = string.format("%02x", string.byte(str, i))
	end
	return table.concat(parts)
end

local function truncateUtf8(str: string, maxBytes: number): (string, boolean)
	if #str <= maxBytes then
		return str, false
	end
	-- Walk back from maxBytes to a valid UTF-8 leading byte boundary
	local cut = maxBytes
	while cut > 0 do
		local b = string.byte(str, cut)
		-- UTF-8 continuation bytes are 10xxxxxx (0x80..0xBF)
		if b < 0x80 or b >= 0xC0 then
			-- Check if the character starting at `cut` fits within maxBytes
			local sub = string.sub(str, 1, cut - 1)
			if utf8.len(sub) ~= nil then
				return sub, true
			end
			break
		end
		cut -= 1
	end
	-- Fallback: scan character boundaries forward via utf8.graphemes / utf8.codes
	local lastGood = 0
	for pos in utf8.codes(str) do
		if pos > maxBytes + 1 then
			break
		end
		lastGood = pos - 1
	end
	if lastGood > 0 and lastGood <= maxBytes then
		local candidate = string.sub(str, 1, lastGood)
		if utf8.len(candidate) ~= nil then
			return candidate, true
		end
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
	local text, truncated = truncateUtf8(str, MAX_STRING_BYTES)
	if truncated then
		return { t = "string", v = text, len = len, truncated = true }, len
	end
	return text, len
end

local function makeEncoder(typeofFn: (value: any) -> string)
	local function encode(val: any, depth: number, seen: { [any]: boolean }): (any, number)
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

		-- Table handling
		if seen[val] then
			return { t = "cycle" }, 4
		end
		if depth >= MAX_DEPTH then
			return { t = "truncated", reason = "depth" }, 4
		end

		seen[val] = true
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
				local ev, eb = encode(val[i], depth + 1, seen)
				arr[i] = ev
				totalBytes += eb
			end
			seen[val] = nil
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
			local ev, eb = encode(v, depth + 1, seen)
			obj[keyStr] = ev
			totalBytes += #keyStr + eb + 2
		end
		seen[val] = nil
		if truncated then
			obj["__truncated"] = true
		end
		return obj, totalBytes
	end

	return function(val: any): (any, number)
		return encode(val, 0, {})
	end
end

local function computeDiffs(
	encode: (any) -> (any, number),
	oldVal: any,
	newVal: any,
	prefix: string,
	out: { any },
	depth: number
)
	if #out >= MAX_DIFFS_PER_MUTATION then
		return
	end
	if oldVal == newVal then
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

	local visited: { [any]: boolean } = {}
	for k, nv in pairs(newVal) do
		visited[k] = true
		local ov = oldVal[k]
		if ov ~= nv then
			local seg = if type(k) == "string" then k else string.format("[%s]", tostring(k))
			local nextPath = if prefix == "" then seg else (prefix .. "." .. seg)
			computeDiffs(encode, ov, nv, nextPath, out, depth + 1)
			if #out >= MAX_DIFFS_PER_MUTATION then
				return
			end
		end
	end
	for k, ov in pairs(oldVal) do
		if not visited[k] then
			local seg = if type(k) == "string" then k else string.format("[%s]", tostring(k))
			local nextPath = if prefix == "" then seg else (prefix .. "." .. seg)
			computeDiffs(encode, ov, nil, nextPath, out, depth + 1)
			if #out >= MAX_DIFFS_PER_MUTATION then
				return
			end
		end
	end
end

local function extractPlayerInfo(player: any): { name: string, userId: number }?
	if player == nil then
		return nil
	end
	local name = "Player"
	local userId = 0
	if type(player) == "table" or type(player) == "userdata" then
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
	else
		name = tostring(player)
	end
	return { name = name, userId = userId }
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
	local encode = makeEncoder(env.typeof)
	local projectName = if meta ~= nil and type(meta.projectName) == "string"
		then meta.projectName
		else "RoGrid"
	local buildId = if meta ~= nil and type(meta.buildId) == "number" then meta.buildId else 1
	local revision = if meta ~= nil and type(meta.revision) == "string" then meta.revision else ""
	local checkLabelsMeta = if meta ~= nil and type(meta.checkLabels) == "table"
		then meta.checkLabels
		else nil

	local sessionId = string.format(
		"s-%x-%04x",
		math.floor(clock() * 1000) % 0xFFFFFF,
		math.random(0, 0xFFFF)
	)

	local nextSeq = 0
	local droppedCount = 0
	local generalRing: { any } = {}
	local failureRing: { any } = {}
	local mutationRing: { any } = {}

	-- Track frozen state snapshot refs sent to the plugin so unchanged stores aren't re-encoded.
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

	-- Active handler context per coroutine so synchronous state mutations know which endpoint caused them
	local handlerContextByThread: { [thread]: string } = setmetatable({}, { __mode = "k" }) :: any

	local function pushGeneral(record: any)
		nextSeq += 1
		record.seq = nextSeq
		if #generalRing >= MAX_GENERAL_EVENTS then
			table.remove(generalRing, 1)
			droppedCount += 1
		end
		table.insert(generalRing, record)
	end

	local function pushFailure(record: any)
		if #failureRing >= MAX_FAILURE_EVENTS then
			table.remove(failureRing, 1)
		end
		table.insert(failureRing, record)
	end

	local function flushExpiredBuckets(now: number, forceAll: boolean)
		for bucketKey, bucket in pairs(rateBuckets) do
			if forceAll or (now - bucket.windowStart) >= RATE_WINDOW_SECONDS then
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
					pushGeneral(aggRecord)
					if aggRecord.outcome ~= "ok" then
						pushFailure(aggRecord)
					end
				end
				rateBuckets[bucketKey] = nil
			end
		end
	end

	local function emitEventRecord(record: any)
		local now = clock()
		flushExpiredBuckets(now, false)

		local bucketKey = tostring(record.endpoint) .. "|" .. tostring(record.outcome)
		local bucket = rateBuckets[bucketKey]
		if bucket == nil or (now - bucket.windowStart) >= RATE_WINDOW_SECONDS then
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
		end

		if bucket.discreteSent < RATE_DISCRETE_LIMIT then
			bucket.discreteSent += 1
			pushGeneral(record)
			if record.outcome ~= "ok" then
				pushFailure(record)
			end
		else
			bucket.aggCount += 1
			local dur = if type(record.durationMs) == "number" then record.durationMs else 0
			bucket.sumMs += dur
			if dur > bucket.maxMs then
				bucket.maxMs = dur
			end
			local bytes = if type(record.approxBytes) == "number" then record.approxBytes else 0
			if bytes > bucket.maxBytes then
				bucket.maxBytes = bytes
			end
			if record.sizeWarn == true then
				bucket.sizeWarn = true
			end
			if bucket.sample == nil then
				bucket.sample = record
			end
		end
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

	local function buildStateDeltaPayload(forceAll: boolean): { [string]: any }?
		local gStates, pStates = env.peekStates()
		local changedGlobal: { [string]: any } = {}
		local changedPlayer: { [string]: { [string]: any } } = {}
		local anyChanged = forceAll

		for key, snap in pairs(gStates) do
			if forceAll or lastSentGlobalRefs[key] ~= snap then
				lastSentGlobalRefs[key] = snap
				local encoded = encode(snap)
				changedGlobal[key] = encoded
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
					}
					anyChanged = true
				end
			end
			-- Clear removed players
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

		if not anyChanged then
			return nil
		end
		return {
			full = forceAll,
			global = changedGlobal,
			player = changedPlayer,
			hydrated = env.getHydratedPlayers(),
		}
	end

	local function drain(afterSeq: number?): { [string]: any }
		local now = clock()
		flushExpiredBuckets(now, true)
		local cursor = if type(afterSeq) == "number" then afterSeq else 0

		local outEvents: { any } = {}
		for _, ev in ipairs(generalRing) do
			if ev.seq > cursor then
				table.insert(outEvents, ev)
			end
		end

		local outMutations: { any } = {}
		for _, mut in ipairs(mutationRing) do
			if mut.seq > cursor then
				table.insert(outMutations, mut)
			end
		end

		local statePayload = buildStateDeltaPayload(cursor == 0)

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
				}
			end
			return nil
		end
		bf.Parent = env.ServerStorage
		bindable = bf
	end

	local instance = {}

	instance.sessionId = sessionId
	instance.resolveCheckLabels = resolveCheckLabels
	instance.drain = drain

	function instance.enterHandler(endpointKey: string)
		handlerContextByThread[coroutine.running()] = endpointKey
	end

	function instance.leaveHandler()
		handlerContextByThread[coroutine.running()] = nil
	end

	function instance.beginTrace(
		direction: "c2s" | "s2c",
		modulePath: string,
		endpointName: string,
		kind: "event" | "unreliable" | "request",
		player: any,
		packedArgs: any
	): { [string]: any }
		local argsPreview, approxBytes = encodeArgsList(packedArgs)
		local sizeWarn = kind == "unreliable" and approxBytes >= UNRELIABLE_SIZE_WARN_BYTES
		return {
			startedAt = clock(),
			closed = false,
			direction = direction,
			module = modulePath,
			name = endpointName,
			endpoint = modulePath .. "::" .. endpointName,
			kind = kind,
			player = extractPlayerInfo(player),
			args = argsPreview,
			approxBytes = approxBytes,
			sizeWarn = sizeWarn,
			checks = nil,
			validationErr = nil,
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
		local safeDetail: string? = nil
		if type(detail) == "string" then
			local formatted = formatSafeString(detail)
			safeDetail = if type(formatted) == "string" then formatted else "[binary]"
		end

		local replyPreview: any = nil
		if hasReply == true then
			replyPreview = encode(replyValue)
		end

		emitEventRecord({
			t = now,
			direction = trace.direction,
			module = trace.module,
			name = trace.name,
			endpoint = trace.endpoint,
			kind = trace.kind,
			player = trace.player,
			outcome = outcome,
			detail = safeDetail,
			durationMs = durationMs,
			approxBytes = trace.approxBytes,
			sizeWarn = trace.sizeWarn,
			args = trace.args,
			reply = replyPreview,
			checks = trace.checks,
		})
	end

	function instance.recordS2C(
		modulePath: string,
		endpointName: string,
		kind: "event" | "unreliable",
		targetLabel: string,
		player: any,
		packedArgs: any
	)
		local argsPreview, approxBytes = encodeArgsList(packedArgs)
		local sizeWarn = kind == "unreliable" and approxBytes >= UNRELIABLE_SIZE_WARN_BYTES
		local pInfo = if player ~= nil
			then extractPlayerInfo(player)
			else { name = targetLabel, userId = 0 }
		emitEventRecord({
			t = clock(),
			direction = "s2c",
			module = modulePath,
			name = endpointName,
			endpoint = modulePath .. "::" .. endpointName,
			kind = kind,
			player = pInfo,
			outcome = "ok",
			detail = targetLabel,
			durationMs = 0,
			approxBytes = approxBytes,
			sizeWarn = sizeWarn,
			args = argsPreview,
		})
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
		nextSeq += 1
		local via = handlerContextByThread[coroutine.running()]
		local safeSource: string? = nil
		if type(sourceSite) == "string" and sourceSite ~= "" then
			local formatted = formatSafeString(sourceSite)
			safeSource = if type(formatted) == "string" then formatted else nil
		end
		local record = {
			seq = nextSeq,
			t = clock(),
			scope = scope,
			key = key,
			player = extractPlayerInfo(player),
			diffs = diffs,
			source = safeSource,
			via = via,
		}
		if #mutationRing >= MAX_MUTATIONS then
			table.remove(mutationRing, 1)
		end
		table.insert(mutationRing, record)
	end

	function instance.detach()
		if bindable ~= nil then
			pcall(function()
				bindable:Destroy()
			end)
			bindable = nil
		end
		table.clear(generalRing)
		table.clear(failureRing)
		table.clear(mutationRing)
		table.clear(rateBuckets)
		table.clear(lastSentGlobalRefs)
		table.clear(lastSentPlayerRefs)
	end

	return instance
end

return Inspector
