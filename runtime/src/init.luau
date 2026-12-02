--!strict

local Types = require("@self/Types")
local Validators = require("@self/Validators")

export type Validator = Types.Validator
export type TupleValidator = Types.TupleValidator
export type EndpointKind = Types.EndpointKind
export type EventKind = Types.EventKind
export type RequestOptions = Types.RequestOptions
export type EventMarker<T = (...any) -> ()> = Types.EventMarker<T>
export type UnreliableMarker<T = (...any) -> ()> = Types.UnreliableMarker<T>
export type RequestMarker<T = (...any) -> any> = Types.RequestMarker<T>
export type EndpointMarker = Types.EndpointMarker
export type ServerEndpointSchema = Types.ServerEndpointSchema
export type ClientEndpointSchema = Types.ClientEndpointSchema
export type RuntimeSchema = Types.RuntimeSchema
export type ServerEventProxy = Types.ServerEventProxy
export type ServerRequestProxy = Types.ServerRequestProxy
export type ClientEventProxy = Types.ClientEventProxy
export type RuntimeEnv = Types.RuntimeEnv

local ROOT_FOLDER_NAME = "__RoGridNet"
local SERVER_FOLDER_NAME = "Server"
local CLIENT_FOLDER_NAME = "Client"
local DEFAULT_MAX_IN_FLIGHT = 16
local DEFAULT_REQUEST_TIMEOUT = 10

type PendingResolver = (ok: boolean, payload: any) -> ()

type RequestRemoteState = {
	pending: { [number]: PendingResolver },
	connection: any,
}

local injectedEnv: RuntimeEnv? = nil
local inFlight: { [any]: number } = {}
local playerRemovingConnection: any = nil
local requestRemoteStates: { [any]: RequestRemoteState } = {}
local tagConnections: { any } = {}
local activeTagClasses: { [string]: string }? = nil
local nextRequestId = 0

local function clearRuntimeState()
	table.clear(inFlight)
	if playerRemovingConnection ~= nil then
		pcall(function()
			playerRemovingConnection:Disconnect()
		end)
		playerRemovingConnection = nil
	end
	for _, state in pairs(requestRemoteStates) do
		if state.connection ~= nil then
			pcall(function()
				state.connection:Disconnect()
			end)
		end
	end
	table.clear(requestRemoteStates)
	for _, conn in ipairs(tagConnections) do
		pcall(function()
			conn:Disconnect()
		end)
	end
	table.clear(tagConnections)
	activeTagClasses = nil
	nextRequestId = 0
end

local function getReplicatedStorage(): any
	if injectedEnv ~= nil and injectedEnv.ReplicatedStorage ~= nil then
		return injectedEnv.ReplicatedStorage
	end
	return (game :: any):GetService("ReplicatedStorage")
end

local function getPlayers(): any
	if injectedEnv ~= nil and injectedEnv.Players ~= nil then
		return injectedEnv.Players
	end
	return (game :: any):GetService("Players")
end

local function getCollectionService(): any
	if injectedEnv ~= nil and injectedEnv.CollectionService ~= nil then
		return injectedEnv.CollectionService
	end
	return (game :: any):GetService("CollectionService")
end

local function checkInstanceClass(instance: any, className: string): boolean
	if instance == nil then
		return false
	end
	local validator = Validators.instance(className)
	local ok = validator(instance)
	return ok
end

local function createInstance(className: string): any
	if injectedEnv ~= nil and injectedEnv.InstanceNew ~= nil then
		return injectedEnv.InstanceNew(className)
	end
	return (Instance :: any).new(className)
end

local function getTask(): Types.TaskLike
	if injectedEnv ~= nil and injectedEnv.task ~= nil then
		return injectedEnv.task
	end
	return (task :: any) :: Types.TaskLike
end

local function logWarn(...: any)
	if injectedEnv ~= nil and injectedEnv.warn ~= nil then
		injectedEnv.warn(...)
		return
	end
	(warn :: any)(...)
end

local function decrementInFlight(player: any)
	local current = inFlight[player]
	if current == nil or current <= 1 then
		inFlight[player] = nil
	else
		inFlight[player] = current - 1
	end
end

local function makeRemoteName(modulePath: string, endpointName: string): string
	return modulePath .. "::" .. endpointName
end

local function getOrCreateRequestState(remote: any): RequestRemoteState
	local existing = requestRemoteStates[remote]
	if existing ~= nil then
		return existing
	end

	local pending: { [number]: PendingResolver } = {}
	local connection = remote.OnClientEvent:Connect(function(requestId: any, ok: any, payload: any)
		if type(requestId) ~= "number" then
			return
		end
		local resolver = pending[requestId]
		if resolver ~= nil then
			resolver(ok == true, payload)
		end
	end)

	local state: RequestRemoteState = {
		pending = pending,
		connection = connection,
	}
	requestRemoteStates[remote] = state
	return state
end

local ENDPOINT_METATABLE = table.freeze({
	__call = function(self: any, ...: any)
		return self.handler(...)
	end,
})

local RoGrid = {}
RoGrid.Validators = Validators

function RoGrid.event<T>(handler: T): EventMarker<T>
	assert(type(handler) == "function", "RoGrid.event expects a handler function")
	return (table.freeze(setmetatable({
		__rogrid_endpoint = true,
		kind = "event" :: "event",
		handler = handler,
	}, ENDPOINT_METATABLE)) :: any) :: EventMarker<T>
end

function RoGrid.unreliable<T>(handler: T): UnreliableMarker<T>
	assert(type(handler) == "function", "RoGrid.unreliable expects a handler function")
	return (table.freeze(setmetatable({
		__rogrid_endpoint = true,
		kind = "unreliable" :: "unreliable",
		handler = handler,
	}, ENDPOINT_METATABLE)) :: any) :: UnreliableMarker<T>
end

function RoGrid.request<T>(handler: T, options: RequestOptions?): RequestMarker<T>
	assert(type(handler) == "function", "RoGrid.request expects a handler function")
	local frozenOptions: RequestOptions? = if options ~= nil
		then table.freeze(table.clone(options))
		else nil
	return (table.freeze(setmetatable({
		__rogrid_endpoint = true,
		kind = "request" :: "request",
		handler = handler,
		options = frozenOptions,
	}, ENDPOINT_METATABLE)) :: any) :: RequestMarker<T>
end

type TagMountEntry = {
	state: "mounting" | "mounted" | "removed",
	cleanup: (() -> ())?,
}

function RoGrid.tag(
	tagName: string,
	handler: (instance: any) -> (() -> ())?,
	expectedClassName: string?
)
	assert(type(tagName) == "string" and #tagName > 0, "RoGrid.tag expects a non-empty string tag name")
	assert(type(handler) == "function", "RoGrid.tag expects a handler function")

	local resolvedClassName: string? = expectedClassName
	if resolvedClassName == nil and activeTagClasses ~= nil then
		resolvedClassName = activeTagClasses[tagName]
	end

	local collectionService = getCollectionService()
	local mounted: { [any]: TagMountEntry } = {}

	local function mountInstance(instance: any)
		if mounted[instance] ~= nil then
			return
		end

		if resolvedClassName ~= nil and not checkInstanceClass(instance, resolvedClassName) then
			local actualClass = if type(instance) == "table" or typeof(instance) == "Instance"
				then tostring((instance :: any).ClassName or typeof(instance))
				else typeof(instance)
			logWarn(
				string.format(
					"[RoGrid] Tag '%s' expected Instance of class '%s', got '%s' — skipping",
					tagName,
					resolvedClassName,
					actualClass
				)
			)
			return
		end

		local entry: TagMountEntry = {
			state = "mounting",
			cleanup = nil,
		}
		mounted[instance] = entry

		getTask().spawn(function()
			local ok, result = pcall(handler, instance)
			if not ok then
				logWarn(
					string.format("[RoGrid] Error in tag handler '%s': %s", tagName, tostring(result))
				)
				if mounted[instance] == entry then
					mounted[instance] = nil
				end
				return
			end

			if entry.state == "removed" then
				if type(result) == "function" then
					local cleanOk, cleanErr = pcall(result)
					if not cleanOk then
						logWarn(
							string.format(
								"[RoGrid] Error in tag cleanup '%s': %s",
								tagName,
								tostring(cleanErr)
							)
						)
					end
				end
				return
			end

			entry.state = "mounted"
			if type(result) == "function" then
				entry.cleanup = result
			end
		end)
	end

	local function unmountInstance(instance: any)
		local entry = mounted[instance]
		if entry == nil then
			return
		end
		mounted[instance] = nil

		if entry.state == "mounting" then
			entry.state = "removed"
			return
		end

		entry.state = "removed"
		if entry.cleanup ~= nil then
			local cleanOk, cleanErr = pcall(entry.cleanup)
			if not cleanOk then
				logWarn(
					string.format(
						"[RoGrid] Error in tag cleanup '%s': %s",
						tagName,
						tostring(cleanErr)
					)
				)
			end
		end
	end

	local addedConn = collectionService:GetInstanceAddedSignal(tagName):Connect(mountInstance)
	local removedConn = collectionService:GetInstanceRemovedSignal(tagName):Connect(unmountInstance)
	table.insert(tagConnections, addedConn)
	table.insert(tagConnections, removedConn)

	for _, instance in ipairs(collectionService:GetTagged(tagName)) do
		mountInstance(instance)
	end
end

local internal = {}

function internal.setEnv(env: RuntimeEnv)
	clearRuntimeState()
	injectedEnv = env
	Validators.setTypeof(env.typeof)
end

function internal.resetEnv()
	clearRuntimeState()
	injectedEnv = nil
	Validators.setTypeof(nil)
end

function internal.initServer(schema: RuntimeSchema)
	assert(type(schema) == "table", "RoGrid.initServer expects a schema table")
	assert(type(schema.revision) == "string", "RoGrid schema must include a string revision")

	clearRuntimeState()
	activeTagClasses = schema.serverTags

	local replicatedStorage = getReplicatedStorage()
	local existing = replicatedStorage:FindFirstChild(ROOT_FOLDER_NAME)
	if existing ~= nil then
		existing:Destroy()
	end

	local root = createInstance("Folder")
	root.Name = ROOT_FOLDER_NAME
	root:SetAttribute("Revision", schema.revision)
	root:SetAttribute("Ready", false)

	local serverFolder = createInstance("Folder")
	serverFolder.Name = SERVER_FOLDER_NAME
	serverFolder.Parent = root

	local clientFolder = createInstance("Folder")
	clientFolder.Name = CLIENT_FOLDER_NAME
	clientFolder.Parent = root

	if schema.server ~= nil then
		for modulePath, endpoints in pairs(schema.server) do
			for endpointName, epSchema in pairs(endpoints) do
				local className = if epSchema.kind == "unreliable"
					then "UnreliableRemoteEvent"
					else "RemoteEvent"
				local remote = createInstance(className)
				remote.Name = makeRemoteName(modulePath, endpointName)
				remote.Parent = serverFolder
			end
		end
	end

	if schema.client ~= nil then
		for modulePath, endpoints in pairs(schema.client) do
			for endpointName, epSchema in pairs(endpoints) do
				local className = if epSchema.kind == "unreliable"
					then "UnreliableRemoteEvent"
					else "RemoteEvent"
				local remote = createInstance(className)
				remote.Name = makeRemoteName(modulePath, endpointName)
				remote.Parent = clientFolder
			end
		end
	end

	root.Parent = replicatedStorage

	local players = getPlayers()
	playerRemovingConnection = players.PlayerRemoving:Connect(function(player: any)
		inFlight[player] = nil
	end)
end

function internal.registerServerModule(
	modulePath: string,
	moduleTable: { [string]: any },
	schema: RuntimeSchema
)
	local moduleEndpoints = if schema.server ~= nil then schema.server[modulePath] else nil
	if moduleEndpoints == nil then
		logWarn(string.format("[RoGrid] No server endpoints in schema for module '%s'", modulePath))
		return
	end

	local replicatedStorage = getReplicatedStorage()
	local root = replicatedStorage:FindFirstChild(ROOT_FOLDER_NAME)
	assert(root ~= nil, "RoGrid server not initialized; call initServer first")
	local serverFolder = root:FindFirstChild(SERVER_FOLDER_NAME)
	assert(serverFolder ~= nil, "RoGrid server folder missing")

	local t = getTask()

	for endpointName, epSchema in pairs(moduleEndpoints) do
		local marker = moduleTable[endpointName]
		assert(
			type(marker) == "table"
				and marker.__rogrid_endpoint == true
				and type(marker.handler) == "function",
			string.format(
				"RoGrid server endpoint '%s::%s' is missing or not a valid RoGrid endpoint marker",
				modulePath,
				endpointName
			)
		)
		assert(
			marker.kind == epSchema.kind,
			string.format(
				"RoGrid server endpoint '%s::%s' kind mismatch: schema expects '%s', got '%s'",
				modulePath,
				endpointName,
				tostring(epSchema.kind),
				tostring(marker.kind)
			)
		)

		local remoteName = makeRemoteName(modulePath, endpointName)
		local remote = serverFolder:FindFirstChild(remoteName)
		assert(remote ~= nil, "RoGrid server remote not found: " .. remoteName)

		local handler: (...any) -> any = marker.handler
		local validateArgs = epSchema.validateArgs

		if epSchema.kind == "event" or epSchema.kind == "unreliable" then
			remote.OnServerEvent:Connect(function(player: any, ...: any)
				if validateArgs ~= nil then
					local argsOk, argsErr = validateArgs(...)
					if not argsOk then
						logWarn(
							string.format(
								"[RoGrid] Dropped invalid %s '%s' from %s: %s",
								epSchema.kind,
								remoteName,
								tostring(player),
								tostring(argsErr)
							)
						)
						return
					end
				end

				local ok, err = pcall(handler, player, ...)
				if not ok then
					logWarn(
						string.format(
							"[RoGrid] Error in %s handler '%s': %s",
							epSchema.kind,
							remoteName,
							tostring(err)
						)
					)
				end
			end)
		elseif epSchema.kind == "request" then
			local markerOptions: RequestOptions? = marker.options
			local maxInFlight = epSchema.maxInFlight
				or (if markerOptions ~= nil then markerOptions.maxInFlight else nil)
				or schema.maxInFlightDefault
				or DEFAULT_MAX_IN_FLIGHT
			local validateReturn = epSchema.validateReturn

			remote.OnServerEvent:Connect(function(player: any, ...: any)
				local argCount = select("#", ...)
				if argCount < 1 then
					logWarn(
						string.format(
							"[RoGrid] Dropped request '%s' from %s: missing requestId",
							remoteName,
							tostring(player)
						)
					)
					return
				end

				local requestId = (select(1, ...))
				if
					type(requestId) ~= "number"
					or requestId ~= requestId
					or requestId == math.huge
					or requestId == -math.huge
					or requestId < 1
					or requestId % 1 ~= 0
				then
					logWarn(
						string.format(
							"[RoGrid] Dropped request '%s' from %s: invalid requestId",
							remoteName,
							tostring(player)
						)
					)
					return
				end

				local currentInFlight = inFlight[player] or 0
				if currentInFlight >= maxInFlight then
					remote:FireClient(player, requestId, false, "Too many concurrent requests")
					return
				end

				inFlight[player] = currentInFlight + 1

				if validateArgs ~= nil then
					local argsOk, argsErr = validateArgs(select(2, ...))
					if not argsOk then
						decrementInFlight(player)
						logWarn(
							string.format(
								"[RoGrid] Rejected invalid request args for '%s' from %s: %s",
								remoteName,
								tostring(player),
								tostring(argsErr)
							)
						)
						remote:FireClient(player, requestId, false, "Invalid request arguments")
						return
					end
				end

				local packedArgs = table.pack(select(2, ...))
				t.spawn(function()
					local ok, result =
						pcall(handler, player, table.unpack(packedArgs, 1, packedArgs.n))
					decrementInFlight(player)

					if not ok then
						logWarn(
							string.format(
								"[RoGrid] Error in request handler '%s': %s",
								remoteName,
								tostring(result)
							)
						)
						remote:FireClient(player, requestId, false, "Internal server error")
						return
					end

					if validateReturn ~= nil then
						local retOk, retErr = validateReturn(result)
						if not retOk then
							logWarn(
								string.format(
									"[RoGrid] Invalid return value from request handler '%s': %s",
									remoteName,
									tostring(retErr)
								)
							)
							remote:FireClient(player, requestId, false, "Internal server error")
							return
						end
					end

					remote:FireClient(player, requestId, true, result)
				end)
			end)
		else
			error("Unsupported RoGrid server endpoint kind: " .. tostring(epSchema.kind), 2)
		end
	end
end

function internal.markServerReady()
	local replicatedStorage = getReplicatedStorage()
	local root = replicatedStorage:FindFirstChild(ROOT_FOLDER_NAME)
	assert(root ~= nil, "RoGrid server not initialized; call initServer first")
	root:SetAttribute("Ready", true)
end

function internal.initClient(schema: RuntimeSchema)
	assert(type(schema) == "table", "RoGrid.initClient expects a schema table")
	assert(type(schema.revision) == "string", "RoGrid schema must include a string revision")

	local replicatedStorage = getReplicatedStorage()
	local root = replicatedStorage:WaitForChild(ROOT_FOLDER_NAME)

	if root:GetAttribute("Ready") ~= true then
		local running = coroutine.running()
		local readySignal = root:GetAttributeChangedSignal("Ready")
		local conn: any = nil
		conn = readySignal:Connect(function()
			if root:GetAttribute("Ready") == true then
				if conn ~= nil then
					conn:Disconnect()
					conn = nil
				end
				if coroutine.status(running) == "suspended" then
					getTask().spawn(running)
				end
			end
		end)
		if root:GetAttribute("Ready") ~= true then
			coroutine.yield()
		elseif conn ~= nil then
			conn:Disconnect()
		end
	end

	local serverRevision = root:GetAttribute("Revision")
	if serverRevision ~= schema.revision then
		error(
			string.format(
				"RoGrid schema revision mismatch: server has '%s', client expected '%s'",
				tostring(serverRevision),
				tostring(schema.revision)
			),
			2
		)
	end
	activeTagClasses = schema.clientTags
end

function internal.registerClientModule(
	modulePath: string,
	moduleTable: { [string]: any },
	schema: RuntimeSchema
)
	local moduleEndpoints = if schema.client ~= nil then schema.client[modulePath] else nil
	if moduleEndpoints == nil then
		logWarn(string.format("[RoGrid] No client endpoints in schema for module '%s'", modulePath))
		return
	end

	local replicatedStorage = getReplicatedStorage()
	local root = replicatedStorage:WaitForChild(ROOT_FOLDER_NAME)
	local clientFolder = root:WaitForChild(CLIENT_FOLDER_NAME)

	for endpointName, epSchema in pairs(moduleEndpoints) do
		local marker = moduleTable[endpointName]
		assert(
			type(marker) == "table"
				and marker.__rogrid_endpoint == true
				and type(marker.handler) == "function",
			string.format(
				"RoGrid client endpoint '%s::%s' is missing or not a valid RoGrid endpoint marker",
				modulePath,
				endpointName
			)
		)
		assert(
			marker.kind == epSchema.kind,
			string.format(
				"RoGrid client endpoint '%s::%s' kind mismatch: schema expects '%s', got '%s'",
				modulePath,
				endpointName,
				tostring(epSchema.kind),
				tostring(marker.kind)
			)
		)

		local remoteName = makeRemoteName(modulePath, endpointName)
		local remote = clientFolder:WaitForChild(remoteName)
		local handler: (...any) -> () = marker.handler
		local validateArgs = epSchema.validateArgs

		remote.OnClientEvent:Connect(function(...: any)
			if validateArgs ~= nil then
				local argsOk, argsErr = validateArgs(...)
				if not argsOk then
					logWarn(
						string.format(
							"[RoGrid] Dropped invalid client %s '%s': %s",
							epSchema.kind,
							remoteName,
							tostring(argsErr)
						)
					)
					return
				end
			end

			local ok, err = pcall(handler, ...)
			if not ok then
				logWarn(
					string.format(
						"[RoGrid] Error in client %s handler '%s': %s",
						epSchema.kind,
						remoteName,
						tostring(err)
					)
				)
			end
		end)
	end
end

function internal.createServerEventProxy(
	modulePath: string,
	endpointName: string,
	kind: EventKind
): ServerEventProxy
	assert(
		kind == "event" or kind == "unreliable",
		"createServerEventProxy kind must be 'event' or 'unreliable'"
	)
	local remoteName = makeRemoteName(modulePath, endpointName)
	local cachedRemote: any = nil

	local function resolveRemote(): any
		if cachedRemote ~= nil and cachedRemote.Parent ~= nil then
			return cachedRemote
		end
		local root = getReplicatedStorage():WaitForChild(ROOT_FOLDER_NAME)
		local serverFolder = root:WaitForChild(SERVER_FOLDER_NAME)
		cachedRemote = serverFolder:WaitForChild(remoteName)
		return cachedRemote
	end

	return table.freeze({
		fire = function(...: any)
			resolveRemote():FireServer(...)
		end,
	})
end

function internal.createServerRequestProxy(
	modulePath: string,
	endpointName: string,
	timeout: number?
): ServerRequestProxy
	local remoteName = makeRemoteName(modulePath, endpointName)
	local effectiveTimeout = timeout or DEFAULT_REQUEST_TIMEOUT
	local cachedRemote: any = nil

	local function resolveRemote(): any
		if cachedRemote ~= nil and cachedRemote.Parent ~= nil then
			return cachedRemote
		end
		local root = getReplicatedStorage():WaitForChild(ROOT_FOLDER_NAME)
		local serverFolder = root:WaitForChild(SERVER_FOLDER_NAME)
		cachedRemote = serverFolder:WaitForChild(remoteName)
		return cachedRemote
	end

	return table.freeze({
		invoke = function(...: any): any
			local remote = resolveRemote()
			local state = getOrCreateRequestState(remote)
			local t = getTask()

			nextRequestId += 1
			local requestId = nextRequestId
			local running = coroutine.running()

			local settled = false
			local doneOk = false
			local donePayload: any = nil
			local timeoutThread: thread? = nil

			state.pending[requestId] = function(ok: boolean, payload: any)
				if settled then
					return
				end
				settled = true
				state.pending[requestId] = nil

				if timeoutThread ~= nil then
					local threadToCancel = timeoutThread
					timeoutThread = nil
					pcall(t.cancel, threadToCancel)
				end

				if coroutine.status(running) == "suspended" then
					t.spawn(running, ok, payload)
				else
					doneOk = ok
					donePayload = payload
				end
			end

			timeoutThread = t.delay(effectiveTimeout, function()
				timeoutThread = nil
				local resolver = state.pending[requestId]
				if resolver ~= nil then
					resolver(false, "RoGrid request timed out")
				end
			end)

			remote:FireServer(requestId, ...)

			local ok: boolean
			local payload: any
			if settled then
				ok = doneOk
				payload = donePayload
			else
				ok, payload = coroutine.yield()
			end

			if not ok then
				error(payload, 2)
			end
			return payload
		end,
	})
end

function internal.createClientEventProxy(
	modulePath: string,
	endpointName: string,
	kind: EventKind
): ClientEventProxy
	assert(
		kind == "event" or kind == "unreliable",
		"createClientEventProxy kind must be 'event' or 'unreliable'"
	)
	local remoteName = makeRemoteName(modulePath, endpointName)

	local function resolveRemote(): any
		local root = getReplicatedStorage():FindFirstChild(ROOT_FOLDER_NAME)
		assert(root ~= nil, "RoGrid server not initialized: __RoGridNet not found")
		local clientFolder = root:FindFirstChild(CLIENT_FOLDER_NAME)
		assert(clientFolder ~= nil, "RoGrid server not initialized: __RoGridNet.Client not found")
		local remote = clientFolder:FindFirstChild(remoteName)
		assert(remote ~= nil, "RoGrid client remote not found: " .. remoteName)
		return remote
	end

	return table.freeze({
		fire = function(player: any, ...: any)
			resolveRemote():FireClient(player, ...)
		end,
		fireAll = function(...: any)
			resolveRemote():FireAllClients(...)
		end,
		fireExcept = function(excludedPlayer: any, ...: any)
			local remote = resolveRemote()
			local players = getPlayers():GetPlayers()
			for _, player in ipairs(players) do
				if player ~= excludedPlayer then
					remote:FireClient(player, ...)
				end
			end
		end,
		fireList = function(players: { any }, ...: any)
			local remote = resolveRemote()
			for _, player in ipairs(players) do
				remote:FireClient(player, ...)
			end
		end,
	})
end

RoGrid._internal = table.freeze(internal)

return table.freeze(RoGrid)
