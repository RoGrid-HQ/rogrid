--!strict
--!optimize 2

local Types = require("./Types")
local Validators = require("./Validators")
local Codec = require("./Codec")

type RuntimeEnv = Types.RuntimeEnv
type TaskLike = Types.TaskLike

local Env = {}

Env.ROOT_FOLDER_NAME = "__RoGridNet"
Env.SERVER_FOLDER_NAME = "Server"
Env.CLIENT_FOLDER_NAME = "Client"
Env.STATE_REMOTE_NAME = "__RoGridState"
Env.RELIABLE_REMOTE_NAME = "__RoGridReliable"

Env.HELLO_RATE_WINDOW = 10
Env.HELLO_RATE_MAX = 3
Env.WARN_RATE_WINDOW = 10
Env.WARN_RATE_MAX = 5
Env.HYDRATION_RETRY_INTERVAL = 4
Env.HYDRATION_WARN_TIMEOUT = 5
Env.STATE_DEFAULT_CHUNK_BYTES = 56_000
Env.STATE_MAX_BUFFER_BYTES = 16 * 1024 * 1024
Env.STATE_DECODE_BUDGET = 1_000_000
Env.STATE_OP_SNAPSHOT = 1
Env.STATE_OP_DELTA_SINGLE = 2
Env.STATE_OP_DELTA_BATCH = 3
Env.STATE_OP_SNAPSHOT_CHUNK = 4
Env.STATE_OP_DELTA_CHUNK = 5
Env.MANAGED_DELTA_DETACH = 0
Env.MANAGED_DELTA_ATTACH = 1
Env.MANAGED_DELTA_PATCH = 2
Env.EMPTY_PACKED = table.freeze({ n = 0 })

local injectedEnv: RuntimeEnv? = nil
local envGeneration = 0
local serverClosing = false
local cachedIsStudio: boolean? = nil
local rogridFacade: any = nil
local activeInspector: any = nil
local inspectorListeners: { (inspector: any) -> () } = {}
local resetListeners: { () -> () } = {}
local runtimeSources: { [string]: boolean } = {}
local hasDebugInfo = type(debug) == "table" and type((debug :: any).info) == "function"

local helloRateState: { [any]: { count: number, windowStart: number } } = setmetatable({}, { __mode = "k" }) :: any
local warnRateState: { [any]: { count: number, windowStart: number } } = setmetatable({}, { __mode = "k" }) :: any

function Env.noop() end

function Env.registerRuntimeSource(src: string?)
	if type(src) == "string" and #src > 0 then
		runtimeSources[src] = true
	end
end

if hasDebugInfo then
	Env.registerRuntimeSource((debug :: any).info(1, "s"))
end

function Env.setRoGridFacade(facade: any)
	rogridFacade = facade
end

function Env.getRoGridFacade(): any
	return rogridFacade
end

function Env.onReset(fn: () -> ())
	table.insert(resetListeners, fn)
end

function Env.onInspector(fn: (inspector: any) -> ())
	table.insert(inspectorListeners, fn)
	fn(activeInspector)
end

function Env.getInspector(): any
	return activeInspector
end

function Env.setInspector(inst: any)
	activeInspector = inst
	for i = 1, #inspectorListeners do
		inspectorListeners[i](inst)
	end
end

function Env.detachInspector()
	if activeInspector ~= nil then
		local prev = activeInspector
		Env.setInspector(nil)
		pcall(function()
			prev.detach()
		end)
	end
end

function Env.disconnect(conn: any)
	if conn ~= nil then
		pcall(function()
			conn:Disconnect()
		end)
	end
end

function Env.clearRuntimeState()
	Env.detachInspector()
	envGeneration += 1
	serverClosing = false
	cachedIsStudio = nil
	table.clear(helloRateState)
	table.clear(warnRateState)
	for i = 1, #resetListeners do
		resetListeners[i]()
	end
end

function Env.setEnv(env: RuntimeEnv)
	Env.clearRuntimeState()
	injectedEnv = env
	Validators._setTypeof(env.typeof)
	Codec._setEnv(env.typeof, env.constructors, env.Enum)
end

function Env.resetEnv()
	Env.clearRuntimeState()
	injectedEnv = nil
	Validators._setTypeof(nil)
	Codec._setEnv(nil, nil, nil)
end

function Env.getEnv(): RuntimeEnv?
	return injectedEnv
end

function Env.getEnvGeneration(): number
	return envGeneration
end

function Env.getClock(): number
	if injectedEnv ~= nil and injectedEnv.clock ~= nil then
		return injectedEnv.clock()
	end
	return os.clock()
end

function Env.getHeartbeat(): any
	if injectedEnv ~= nil and injectedEnv.Heartbeat ~= nil then
		return injectedEnv.Heartbeat
	end
	if game ~= nil then
		local ok, runService = pcall(function()
			return (game :: any):GetService("RunService")
		end)
		if ok and runService ~= nil then
			return runService.Heartbeat
		end
	end
	return nil
end

function Env.getReplicatedStorage(): any
	if injectedEnv ~= nil and injectedEnv.ReplicatedStorage ~= nil then
		return injectedEnv.ReplicatedStorage
	end
	return (game :: any):GetService("ReplicatedStorage")
end

function Env.getServerStorage(): any
	if injectedEnv ~= nil and injectedEnv.ServerStorage ~= nil then
		return injectedEnv.ServerStorage
	end
	if game ~= nil then
		local ok, svc = pcall(function()
			return (game :: any):GetService("ServerStorage")
		end)
		if ok then
			return svc
		end
	end
	return nil
end

function Env.isStudioEnv(): boolean
	if cachedIsStudio ~= nil then
		return cachedIsStudio
	end
	if injectedEnv ~= nil and injectedEnv.isStudio ~= nil then
		local res = injectedEnv.isStudio == true
		cachedIsStudio = res
		return res
	end
	if game ~= nil then
		local ok, runService = pcall(function()
			return (game :: any):GetService("RunService")
		end)
		if ok and runService ~= nil then
			local okStudio, isStudio = pcall(function()
				return runService:IsStudio()
			end)
			local res = okStudio and isStudio == true
			cachedIsStudio = res
			return res
		end
	end
	cachedIsStudio = false
	return false
end

function Env.getTypeof(value: any): string
	if injectedEnv ~= nil and injectedEnv.typeof ~= nil then
		return injectedEnv.typeof(value)
	end
	return typeof(value)
end

function Env.getPlayers(): any
	if injectedEnv ~= nil and injectedEnv.Players ~= nil then
		return injectedEnv.Players
	end
	return (game :: any):GetService("Players")
end

function Env.isClosing(): boolean
	return serverClosing
end

function Env.setClosing(value: boolean)
	serverClosing = value == true
end

function Env.bindToClose(callback: () -> ())
	assert(type(callback) == "function", "RoGrid._internal.bindToClose expects a callback function")
	if injectedEnv ~= nil and injectedEnv.bindToClose ~= nil then
		injectedEnv.bindToClose(callback)
		return
	end
	if game ~= nil and type((game :: any).BindToClose) == "function" then
		pcall(function()
			(game :: any):BindToClose(callback)
		end)
	end
end

function Env.getCollectionService(): any
	if injectedEnv ~= nil and injectedEnv.CollectionService ~= nil then
		return injectedEnv.CollectionService
	end
	return (game :: any):GetService("CollectionService")
end

function Env.checkInstanceClass(instance: any, className: string): boolean
	if instance == nil then
		return false
	end
	local ok = Validators.instance(className)(instance)
	return ok
end

function Env.createInstance(className: string): any
	if injectedEnv ~= nil and injectedEnv.InstanceNew ~= nil then
		return injectedEnv.InstanceNew(className)
	end
	return (Instance :: any).new(className)
end

function Env.getTask(): TaskLike
	if injectedEnv ~= nil and injectedEnv.task ~= nil then
		return injectedEnv.task
	end
	return (task :: any) :: TaskLike
end

function Env.getStateChunkBytes(): number
	if injectedEnv ~= nil and injectedEnv.stateChunkBytes ~= nil then
		local n = injectedEnv.stateChunkBytes
		if type(n) == "number" and n >= 16 then
			return math.floor(n)
		end
	end
	return Env.STATE_DEFAULT_CHUNK_BYTES
end

function Env.getCallerSource(): string?
	if not hasDebugInfo then
		return nil
	end
	local level = 1
	while true do
		local src = (debug :: any).info(level, "s")
		if src == nil then
			return nil
		end
		if type(src) == "string" and #src > 0 and not runtimeSources[src] and src ~= "[C]" then
			return src
		end
		level += 1
	end
end

function Env.getMutationSourceSite(): string?
	if not hasDebugInfo then
		return nil
	end
	local firstSite: string? = nil
	local firstSrc: string? = nil
	for level = 2, 16 do
		local src, line = (debug :: any).info(level, "sl")
		if src == nil then
			break
		end
		if
			type(src) == "string"
			and not runtimeSources[src]
			and src ~= "[C]"
			and not string.find(src, "Inspector", 1, true)
			and not string.find(src, "RoGridBoot", 1, true)
			and type(line) == "number"
			and line > 0
		then
			if firstSite == nil then
				firstSite = string.format("%s:%d", src, line)
				firstSrc = src
			elseif src ~= firstSrc then
				return string.format("%s:%d -> %s", src, line, firstSite)
			end
		end
	end
	return firstSite
end

function Env.logWarn(...: any)
	if injectedEnv ~= nil and injectedEnv.warn ~= nil then
		injectedEnv.warn(...)
		return
	end
	(warn :: any)(...)
end

function Env.warnPlayer(player: any, fmt: string, ...: any)
	local now = Env.getClock()
	local rl = warnRateState[player]
	if rl == nil or (now - rl.windowStart) >= Env.WARN_RATE_WINDOW then
		warnRateState[player] = { count = 1, windowStart = now }
	else
		if rl.count >= Env.WARN_RATE_MAX then
			return
		end
		rl.count += 1
	end
	if select("#", ...) == 0 then
		Env.logWarn(fmt)
	else
		Env.logWarn(string.format(fmt, ...))
	end
end

function Env.checkHelloRate(player: any): boolean
	local now = Env.getClock()
	local rl = helloRateState[player]
	if rl == nil or (now - rl.windowStart) >= Env.HELLO_RATE_WINDOW then
		helloRateState[player] = { count = 1, windowStart = now }
		return true
	end
	if rl.count >= Env.HELLO_RATE_MAX then
		Env.warnPlayer(player, "[RoGrid] Rate-limited repeated state snapshot handshake from %s", tostring(player))
		return false
	end
	rl.count += 1
	return true
end

function Env.clearPlayerRateLimits(player: any)
	helloRateState[player] = nil
	warnRateState[player] = nil
end

function Env.makeRemoteName(modulePath: string, endpointName: string): string
	return modulePath .. "::" .. endpointName
end

function Env.sliceDecodedArgs(decPack: { [number]: any, n: number }): any
	local count = decPack.n - 2
	if count <= 0 then
		return Env.EMPTY_PACKED
	end
	local out: any = table.create(count)
	for i = 1, count do
		out[i] = decPack[i + 2]
	end
	out.n = count
	return out
end

function Env.warnUnreliableSize(remoteName: string, buf: buffer?)
	if buf ~= nil and Env.isStudioEnv() then
		local len = buffer.len(buf)
		if len >= Codec.UNRELIABLE_SEND_WARN_BYTES then
			Env.logWarn(
				string.format(
					"[RoGrid] Unreliable payload for '%s' is %d bytes (near 1024-byte Roblox UnreliableRemoteEvent limit)",
					remoteName,
					len
				)
			)
		end
	end
end

function Env.fireClientPacked(remote: any, player: any, buf: buffer?, refs: { any }?, refCount: number?)
	local rc = if type(refCount) == "number" then refCount else 0
	if buf == nil then
		remote:FireClient(player)
	elseif rc == 0 or refs == nil then
		remote:FireClient(player, buf)
	else
		remote:FireClient(player, buf, table.unpack(refs, 1, rc))
	end
end

function Env.safeToString(value: any): string
	local ok, str = pcall(tostring, value)
	if ok and type(str) == "string" then
		return str
	end
	return "<unprintable error>"
end

function Env.captureTraceback(err: any): string
	local msg = Env.safeToString(err)
	if type(debug) == "table" and type((debug :: any).traceback) == "function" then
		local okTb, tb = pcall((debug :: any).traceback, msg, 2)
		if okTb and type(tb) == "string" then
			return tb
		end
	end
	return msg
end

function Env.sanitizeControlText(raw: string): string
	-- Strip ASCII controls, C1 controls (U+0080-U+009F), Unicode line/paragraph
	-- separators (U+2028-U+2029), and bidi control characters without truncating.
	local cleaned = string.gsub(raw, "[%z\1-\31\127]", " ")
	cleaned = string.gsub(cleaned, "\194[\128-\159]", " ")
	cleaned = string.gsub(cleaned, "\216\156", "")
	cleaned = string.gsub(cleaned, "\226\128[\142-\143]", "")
	cleaned = string.gsub(cleaned, "\226\128[\168-\174]", "")
	cleaned = string.gsub(cleaned, "\226\129[\166-\169]", "")
	return cleaned
end

function Env.sanitizeRejectReason(raw: any): string
	if type(raw) ~= "string" or #raw == 0 then
		return "Request rejected"
	end
	local cleaned = Env.sanitizeControlText(raw)
	cleaned = string.match(cleaned, "^%s*(.-)%s*$") or ""
	if #cleaned == 0 then
		return "Request rejected"
	end
	return cleaned
end

function Env.createRemoteResolver(
	folderName: string,
	remoteName: string,
	useWaitForChild: boolean,
	onInvalidate: (() -> ())?
): () -> any
	local cachedRemote: any = nil
	local cachedGen = -1

	return function(): any
		if cachedRemote ~= nil and cachedGen == envGeneration then
			return cachedRemote
		end
		local rs = Env.getReplicatedStorage()
		local r: any
		if useWaitForChild then
			local root = rs:WaitForChild(Env.ROOT_FOLDER_NAME)
			local folder = root:WaitForChild(folderName)
			r = folder:WaitForChild(remoteName)
		else
			local root = rs:FindFirstChild(Env.ROOT_FOLDER_NAME)
			assert(root ~= nil, "RoGrid server not initialized: __RoGridNet not found")
			local folder = root:FindFirstChild(folderName)
			assert(
				folder ~= nil,
				"RoGrid server not initialized: __RoGridNet." .. folderName .. " not found"
			)
			r = folder:FindFirstChild(remoteName)
			assert(r ~= nil, "RoGrid client remote not found: " .. remoteName)
		end
		cachedRemote = r
		cachedGen = envGeneration
		if injectedEnv == nil then
			pcall(function()
				r.Destroying:Once(function()
					if cachedRemote == r then
						cachedRemote = nil
						if onInvalidate ~= nil then
							onInvalidate()
						end
					end
				end)
			end)
		end
		return r
	end
end

local function findChildCaseInsensitive(container: any, name: string): any?
	if container == nil then
		return nil
	end
	local okExact, exact = pcall(function()
		return container:FindFirstChild(name)
	end)
	if okExact and exact ~= nil then
		return exact
	end
	local okChildren, children = pcall(function()
		return container:GetChildren()
	end)
	if okChildren and type(children) == "table" then
		local lower = string.lower(name)
		for _, child in ipairs(children) do
			if string.lower(tostring(child.Name)) == lower then
				return child
			end
		end
	end
	return nil
end

function Env.resolveServerLib(tag: string, libName: string, optsLib: any, defaultLoader: (() -> any)?): any
	if optsLib ~= nil then
		return optsLib
	end
	if defaultLoader ~= nil then
		return defaultLoader()
	end
	local serverStorage = Env.getServerStorage()
	if serverStorage ~= nil then
		local sp = findChildCaseInsensitive(serverStorage, "ServerPackages")
		local found = findChildCaseInsensitive(sp, libName) or findChildCaseInsensitive(serverStorage, libName)
		if found ~= nil then
			return (require :: any)(found)
		end
	end
	local repStorage = Env.getReplicatedStorage()
	if repStorage ~= nil then
		local pkgs = findChildCaseInsensitive(repStorage, "Packages")
		if findChildCaseInsensitive(pkgs, libName) ~= nil then
			error(
				string.format(
					"RoGrid (%s): found %s in ReplicatedStorage.Packages; move it to ServerPackages so server DataStore code is not replicated to clients, or pass { lib = ... }",
					tag,
					libName
				),
				3
			)
		end
	end
	error(
		string.format(
			"RoGrid (%s): could not find %s in ServerStorage.ServerPackages; install it via Wally/Pesde, place it in ServerPackages/, or pass { lib = require(...) }",
			tag,
			libName
		),
		3
	)
end

function Env.resolveMockOption(tag: string, storeName: string, mockOpt: any): boolean
	if mockOpt ~= nil and type(mockOpt) ~= "boolean" and mockOpt ~= "studio" then
		error(string.format("RoGrid (%s): options.mock must be a boolean or \"studio\"", tag), 3)
	end
	local inStudio = Env.isStudioEnv()
	if mockOpt == true and not inStudio then
		error(
			string.format(
				"RoGrid (%s): store '%s' has mock = true outside Studio; use mock = \"studio\" or mock = RunService:IsStudio() instead so live player data is never silently dropped",
				tag,
				storeName
			),
			3
		)
	end
	return if mockOpt == "studio" then inStudio else mockOpt == true
end

function Env.isPlayerConnected(player: any, left: boolean): boolean
	return not left and player.Parent == Env.getPlayers()
end

function Env.assertOptionalFn(tag: string, name: string, value: any)
	if value ~= nil and type(value) ~= "function" then
		error(string.format("RoGrid (%s): options.%s must be a function", tag, name), 3)
	end
end

return table.freeze(Env)
