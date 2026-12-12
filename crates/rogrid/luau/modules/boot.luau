--!strict
--!optimize 2

-- Zero-dependency client boot lifecycle coordinator.
-- Emitted into `ReplicatedFirst/RoGrid/boot` when `src/first/main.luau` exists,
-- or `ReplicatedStorage/RoGrid/Modules/boot` when only `src/client/*` imports it.

export type Phase = "loading" | "connecting" | "hydrating" | "starting" | "ready" | "failed"
export type Failure = "error"
export type WaitReason = "error" | "timeout"

export type Connection = {
	Disconnect: (self: Connection) -> (),
}

type PhaseListener = {
	fn: (phase: Phase, failure: Failure?, detail: string?) -> (),
	active: boolean,
}

type ReadyListener = {
	fn: () -> (),
	active: boolean,
}

type Waiter = {
	thread: thread,
	resolved: boolean,
	timer: thread?,
	site: string,
}

type HoldEntry = {
	site: string,
}

local PHASE_ORDER: { [Phase]: number } = {
	loading = 1,
	connecting = 2,
	hydrating = 3,
	starting = 4,
	ready = 5,
	failed = 5,
}

local DEFAULT_WARN_TIMEOUT = 10

local hasDebugInfo = type(debug) == "table" and type((debug :: any).info) == "function"
local hasDebugTraceback = type(debug) == "table" and type((debug :: any).traceback) == "function"

local customTask: any = nil
local customWarn: ((string) -> ())? = nil
local warnTimeout: number = DEFAULT_WARN_TIMEOUT

local currentPhase: Phase = "connecting"
local currentFailure: Failure? = nil
local currentDetail: string? = nil
local bootGeneration = 0
local bootstrapFinished = false
local pendingHolds = 0
local startingThread: thread? = nil
local connectingWarnTimer: thread? = nil
local startingWarnTimer: thread? = nil
local gameLoadedConn: any = nil

local phaseListeners: { PhaseListener } = {}
local readyListeners: { ReadyListener } = {}
local waiters: { Waiter } = {}
local activeHolds: { HoldEntry } = {}
local holdThreads: { [thread]: boolean } = setmetatable({}, { __mode = "k" }) :: any

local function getTask(): any
	if customTask ~= nil then
		return customTask
	end
	return task
end

local function logWarn(msg: string)
	if customWarn ~= nil then
		customWarn(msg)
		return
	end
	if type(warn) == "function" then
		warn(msg)
	else
		print(msg)
	end
end

local function formatError(err: any): string
	if hasDebugTraceback then
		return (debug :: any).traceback(tostring(err), 2)
	end
	return tostring(err)
end

local function captureCallSite(level: number, fn: any): string
	if hasDebugInfo then
		local src, line = (debug :: any).info(level, "sl")
		if type(src) == "string" and #src > 0 and src ~= "[C]" then
			if type(line) == "number" and line > 0 then
				return string.format("%s:%d", src, line)
			end
			return src
		end
		if type(fn) == "function" then
			local fnSrc, fnLine = (debug :: any).info(fn, "sl")
			if type(fnSrc) == "string" and #fnSrc > 0 and fnSrc ~= "[C]" then
				if type(fnLine) == "number" and fnLine > 0 then
					return string.format("%s:%d", fnSrc, fnLine)
				end
				return fnSrc
			end
		end
	end
	return "<unknown>"
end

local function isTerminal(): boolean
	return currentPhase == "ready" or currentPhase == "failed"
end

local function cancelTimer(timer: thread?)
	if timer ~= nil then
		local t = getTask()
		if t ~= nil and type(t.cancel) == "function" then
			pcall(t.cancel, timer)
		end
	end
end

local function disconnectGameLoaded()
	if gameLoadedConn ~= nil then
		local conn = gameLoadedConn
		gameLoadedConn = nil
		pcall(function()
			conn:Disconnect()
		end)
	end
end

local function runObserver(label: string, fn: (...any) -> (), ...: any)
	local args = table.pack(...)
	getTask().spawn(function()
		local ok, err = xpcall(function()
			fn(table.unpack(args, 1, args.n))
		end, formatError)
		if not ok then
			logWarn(string.format("[RoGrid/boot] Error in %s listener:\n%s", label, tostring(err)))
		end
	end)
end

local function resumeWaiter(thread: thread, ok: boolean, reason: WaitReason?, detail: string?)
	if coroutine.status(thread) ~= "suspended" then
		return
	end
	pcall(getTask().spawn, thread, ok, reason, detail)
end

local function wakeAllWaiters(ok: boolean, reason: WaitReason?, detail: string?)
	if #waiters == 0 then
		return
	end
	local snapshot = table.clone(waiters)
	table.clear(waiters)
	for _, w in ipairs(snapshot) do
		if not w.resolved then
			w.resolved = true
			cancelTimer(w.timer)
			w.timer = nil
			resumeWaiter(w.thread, ok, reason, detail)
		end
	end
end

local function notifyPhaseListeners()
	if #phaseListeners == 0 then
		return
	end
	local phaseSnap = currentPhase
	local failureSnap = currentFailure
	local detailSnap = currentDetail
	local genSnap = bootGeneration
	local snapshot = table.clone(phaseListeners)
	if isTerminal() then
		table.clear(phaseListeners)
	end
	for _, entry in ipairs(snapshot) do
		if bootGeneration ~= genSnap or currentPhase ~= phaseSnap then
			break
		end
		if entry.active then
			runObserver("Boot.onPhase", entry.fn, phaseSnap, failureSnap, detailSnap)
		end
	end
end

local function notifyReadyListeners()
	if #readyListeners == 0 then
		return
	end
	local snapshot = table.clone(readyListeners)
	table.clear(readyListeners)
	for _, entry in ipairs(snapshot) do
		if entry.active then
			runObserver("Boot.onReady", entry.fn)
		end
	end
end

local function setPhaseInternal(nextPhase: Phase)
	if isTerminal() then
		return
	end
	local curOrder = PHASE_ORDER[currentPhase] or 0
	local nextOrder = PHASE_ORDER[nextPhase] or 0
	if nextOrder <= curOrder then
		return
	end
	if nextPhase ~= "loading" then
		disconnectGameLoaded()
	end
	if nextPhase ~= "connecting" then
		cancelTimer(connectingWarnTimer)
		connectingWarnTimer = nil
	end
	currentPhase = nextPhase
	notifyPhaseListeners()
end

local function startConnectingWarnTimer()
	cancelTimer(connectingWarnTimer)
	connectingWarnTimer = nil
	local genSnap = bootGeneration
	local t = getTask()
	if warnTimeout > 0 and type(t.delay) == "function" then
		connectingWarnTimer = t.delay(warnTimeout, function()
			if bootGeneration == genSnap and currentPhase == "connecting" and not isTerminal() then
				logWarn(
					string.format(
						"[RoGrid/boot] Client startup has been in 'connecting' for %gs (server may have failed to mark itself ready)",
						warnTimeout
					)
				)
			end
		end)
	end
end

local function markReady()
	if isTerminal() then
		return
	end
	disconnectGameLoaded()
	cancelTimer(connectingWarnTimer)
	connectingWarnTimer = nil
	cancelTimer(startingWarnTimer)
	startingWarnTimer = nil
	startingThread = nil
	currentPhase = "ready"
	currentFailure = nil
	currentDetail = nil
	notifyPhaseListeners()
	notifyReadyListeners()
	wakeAllWaiters(true, nil, nil)
end

local function markFailed(detail: string)
	if isTerminal() then
		return
	end
	disconnectGameLoaded()
	cancelTimer(connectingWarnTimer)
	connectingWarnTimer = nil
	cancelTimer(startingWarnTimer)
	startingWarnTimer = nil
	startingThread = nil
	currentPhase = "failed"
	currentFailure = "error"
	currentDetail = detail
	table.clear(readyListeners)
	notifyPhaseListeners()
	wakeAllWaiters(false, "error", detail)
end

local function buildPendingDetail(): string
	if #activeHolds > 0 then
		local sites = table.create(#activeHolds)
		for i, h in ipairs(activeHolds) do
			sites[i] = h.site
		end
		return string.format("timed out during '%s' waiting for Boot.hold at %s", currentPhase, table.concat(sites, ", "))
	end
	return string.format("timed out during '%s'", currentPhase)
end

local function initGamePhase()
	disconnectGameLoaded()
	if game ~= nil then
		local okLoaded, loaded = pcall(function()
			return (game :: any):IsLoaded()
		end)
		if okLoaded and loaded == false then
			currentPhase = "loading"
			local okConn, conn = pcall(function()
				return (game :: any).Loaded:Connect(function()
					setPhaseInternal("connecting")
				end)
			end)
			if okConn then
				gameLoadedConn = conn
			end
			return
		end
	end
	currentPhase = "connecting"
end

initGamePhase()

local Boot = {}

function Boot.phase(): Phase
	return currentPhase
end

function Boot.hold(fn: () -> ...any)
	assert(type(fn) == "function", "RoGrid (@rogrid/boot): Boot.hold expects a function")
	if currentPhase == "ready" then
		error("[RoGrid/boot] Boot.hold() cannot be called after boot has already reached 'ready'", 2)
	end
	if currentPhase == "failed" then
		return
	end

	local genSnap = bootGeneration
	local site = captureCallSite(3, fn)
	local holdEntry: HoldEntry = { site = site }
	table.insert(activeHolds, holdEntry)
	pendingHolds += 1

	local t = getTask()
	local finished = false
	local holdWarnTimer: thread? = nil

	t.spawn(function()
		local running = coroutine.running()
		holdThreads[running] = true
		local ok, err = xpcall(fn, formatError)
		holdThreads[running] = nil
		finished = true
		cancelTimer(holdWarnTimer)
		holdWarnTimer = nil

		if bootGeneration ~= genSnap then
			return
		end

		local idx = table.find(activeHolds, holdEntry)
		if idx ~= nil then
			table.remove(activeHolds, idx)
		end
		pendingHolds -= 1

		if not ok then
			local errText = tostring(err)
			logWarn(string.format("[RoGrid/boot] Error in Boot.hold (%s):\n%s", site, errText))
			markFailed(errText)
		elseif bootstrapFinished and pendingHolds == 0 and not isTerminal() then
			markReady()
		end
	end)

	if not finished and bootGeneration == genSnap and warnTimeout > 0 and type(t.delay) == "function" then
		holdWarnTimer = t.delay(warnTimeout, function()
			if not finished and bootGeneration == genSnap and not isTerminal() then
				logWarn(
					string.format(
						"[RoGrid/boot] Infinite yield possible in Boot.hold registered at %s (still pending after %gs)",
						site,
						warnTimeout
					)
				)
			end
		end)
	end
end

function Boot.onPhase(fn: (phase: Phase, failure: Failure?, detail: string?) -> ()): Connection
	assert(type(fn) == "function", "RoGrid (@rogrid/boot): Boot.onPhase expects a callback function")
	local entry: PhaseListener = {
		fn = fn,
		active = true,
	}
	if not isTerminal() then
		table.insert(phaseListeners, entry)
	end
	runObserver("Boot.onPhase", fn, currentPhase, currentFailure, currentDetail)

	local conn: Connection = {
		Disconnect = function(_self: Connection)
			if not entry.active then
				return
			end
			entry.active = false
			local idx = table.find(phaseListeners, entry)
			if idx ~= nil then
				table.remove(phaseListeners, idx)
			end
		end,
	}
	return conn
end

function Boot.onReady(fn: () -> ()): Connection
	assert(type(fn) == "function", "RoGrid (@rogrid/boot): Boot.onReady expects a callback function")
	local entry: ReadyListener = {
		fn = fn,
		active = true,
	}
	if currentPhase == "ready" then
		runObserver("Boot.onReady", fn)
		return {
			Disconnect = function(_self: Connection)
				entry.active = false
			end,
		}
	end
	if currentPhase == "failed" then
		entry.active = false
		return {
			Disconnect = function(_self: Connection) end,
		}
	end

	table.insert(readyListeners, entry)
	local conn: Connection = {
		Disconnect = function(_self: Connection)
			if not entry.active then
				return
			end
			entry.active = false
			local idx = table.find(readyListeners, entry)
			if idx ~= nil then
				table.remove(readyListeners, idx)
			end
		end,
	}
	return conn
end

function Boot.waitUntilReady(timeout: number?): (boolean, WaitReason?, string?)
	if timeout ~= nil then
		assert(
			type(timeout) == "number" and timeout > 0 and timeout == timeout and timeout ~= math.huge,
			"RoGrid (@rogrid/boot): Boot.waitUntilReady timeout must be a positive finite number"
		)
	end

	if currentPhase == "ready" then
		return true, nil, nil
	end
	if currentPhase == "failed" then
		return false, currentFailure, currentDetail
	end

	local running = coroutine.running()
	if running == startingThread or holdThreads[running] == true then
		error(
			"[RoGrid/boot] Boot.waitUntilReady() would deadlock inside client startup or Boot.hold(); use Boot.onReady(fn) instead",
			2
		)
	end

	local genSnap = bootGeneration
	local waiter: Waiter = {
		thread = running,
		resolved = false,
		timer = nil,
		site = captureCallSite(3, nil),
	}
	table.insert(waiters, waiter)

	if timeout ~= nil then
		local t = getTask()
		waiter.timer = t.delay(timeout, function()
			if waiter.resolved or bootGeneration ~= genSnap then
				return
			end
			waiter.resolved = true
			waiter.timer = nil
			local idx = table.find(waiters, waiter)
			if idx ~= nil then
				table.remove(waiters, idx)
			end
			resumeWaiter(waiter.thread, false, "timeout", buildPendingDetail())
		end)
	end

	return coroutine.yield()
end

local internal = table.freeze({
	setPhase = function(nextPhase: Phase)
		if nextPhase == "ready" or nextPhase == "failed" then
			return
		end
		setPhaseInternal(nextPhase)
		if nextPhase == "connecting" and currentPhase == "connecting" then
			startConnectingWarnTimer()
		end
	end,
	beginStarting = function()
		if isTerminal() then
			return
		end
		setPhaseInternal("starting")
		startingThread = coroutine.running()
		cancelTimer(startingWarnTimer)
		startingWarnTimer = nil
		local genSnap = bootGeneration
		local t = getTask()
		if warnTimeout > 0 and type(t.delay) == "function" then
			startingWarnTimer = t.delay(warnTimeout, function()
				if bootGeneration == genSnap and not bootstrapFinished and not isTerminal() then
					local extra = ""
					if #waiters > 0 then
						local sites = table.create(#waiters)
						for i, w in ipairs(waiters) do
							sites[i] = w.site
						end
						extra = "; parked Boot.waitUntilReady() at " .. table.concat(sites, ", ")
					end
					logWarn(
						string.format(
							"[RoGrid/boot] Client startup has been in 'starting' for %gs (check for top-level yields or Boot.waitUntilReady() inside src/client/%s)",
							warnTimeout,
							extra
						)
					)
				end
			end)
		end
	end,
	finishStarting = function()
		startingThread = nil
		cancelTimer(startingWarnTimer)
		startingWarnTimer = nil
		bootstrapFinished = true
		if pendingHolds == 0 and not isTerminal() then
			markReady()
		end
	end,
	fail = function(detail: any)
		markFailed(tostring(detail))
	end,
	setTask = function(taskLib: any)
		customTask = taskLib
	end,
	setWarn = function(warnFn: ((string) -> ())?)
		customWarn = warnFn
	end,
	setWarnTimeout = function(seconds: number?)
		warnTimeout = if seconds ~= nil then seconds else DEFAULT_WARN_TIMEOUT
	end,
	reset = function(initialPhase: Phase?)
		bootGeneration += 1
		disconnectGameLoaded()
		cancelTimer(connectingWarnTimer)
		connectingWarnTimer = nil
		cancelTimer(startingWarnTimer)
		startingWarnTimer = nil
		startingThread = nil
		bootstrapFinished = false
		pendingHolds = 0
		currentFailure = nil
		currentDetail = nil
		table.clear(phaseListeners)
		table.clear(readyListeners)
		for _, w in ipairs(waiters) do
			w.resolved = true
			cancelTimer(w.timer)
		end
		table.clear(waiters)
		table.clear(activeHolds)
		table.clear(holdThreads)
		if initialPhase ~= nil then
			currentPhase = initialPhase
		else
			initGamePhase()
		end
	end,
})

Boot._internal = internal

return table.freeze(Boot)
