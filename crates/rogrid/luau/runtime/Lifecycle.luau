--!strict
--!optimize 2

local Env = require("./Env")

Env.registerRuntimeSource(if type(debug) == "table" and type((debug :: any).info) == "function" then (debug :: any).info(1, "s") else nil)

type TagMountEntry = {
	state: "mounting" | "mounted" | "removed",
	cleanups: { any }?,
}

local Lifecycle = {}

local tagConnections: { any } = {}
local playerHandlers: { (player: any) -> any } = {}
local playerDispatchedByHandler: { [(player: any) -> any]: { [any]: boolean } } = {}
local playerCleanups: { [any]: { any } } = {}
local playerCleanupSets: { [any]: { [any]: boolean } } = {}
local hookPlayerAddedConn: any = nil
local hookPlayerRemovingConn: any = nil
local serverOwnsPlayerListeners = false
local serverInitPendingReady = false
local activeTagClasses: { [string]: string }? = nil

local playerLifecycle: { [any]: "active" | "leaving" } = {}
local departedPlayers: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any

Lifecycle.playerLifecycle = playerLifecycle
Lifecycle.departedPlayers = departedPlayers

Env.onReset(function()
	for _, conn in ipairs(tagConnections) do
		Env.disconnect(conn)
	end
	table.clear(tagConnections)
	Env.disconnect(hookPlayerAddedConn)
	hookPlayerAddedConn = nil
	Env.disconnect(hookPlayerRemovingConn)
	hookPlayerRemovingConn = nil
	serverOwnsPlayerListeners = false
	table.clear(playerHandlers)
	table.clear(playerDispatchedByHandler)
	table.clear(playerCleanups)
	table.clear(playerCleanupSets)
	serverInitPendingReady = false
	activeTagClasses = nil
	table.clear(playerLifecycle)
	table.clear(departedPlayers)
end)

function Lifecycle.setActiveTagClasses(classes: { [string]: string }?)
	activeTagClasses = classes
end

function Lifecycle.setServerInitPendingReady(pending: boolean)
	serverInitPendingReady = pending
end

function Lifecycle.isServerInitPendingReady(): boolean
	return serverInitPendingReady
end

function Lifecycle.setServerOwnsPlayerListeners(owns: boolean)
	serverOwnsPlayerListeners = owns
end

local function getField(obj: any, field: string): any
	return obj[field]
end

function Lifecycle.isCleanable(resource: any): boolean
	local t = type(resource)
	if t == "function" or t == "thread" then
		return true
	end
	local rbxType = Env.getTypeof(resource)
	if rbxType == "RBXScriptConnection" or rbxType == "Instance" then
		return true
	end
	if t == "table" then
		local okDisc, disc = pcall(getField, resource, "Disconnect")
		if okDisc and type(disc) == "function" then
			return true
		end
		local okDest, dest = pcall(getField, resource, "Destroy")
		if okDest and type(dest) == "function" then
			return true
		end
	end
	return false
end

local function isResourceDeadForCompaction(resource: any): boolean
	local t = type(resource)
	if t == "thread" then
		return coroutine.status(resource) == "dead"
	end
	if Env.getTypeof(resource) == "RBXScriptConnection" then
		local ok, connected = pcall(getField, resource, "Connected")
		return ok and connected == false
	end
	return false
end

local function compactPlayerCleanups(list: { any }, seen: { [any]: boolean })
	local writeIdx = 0
	for readIdx = 1, #list do
		local item = list[readIdx]
		if item ~= nil and seen[item] and not isResourceDeadForCompaction(item) then
			writeIdx += 1
			list[writeIdx] = item
		elseif item ~= nil then
			seen[item] = nil
		end
	end
	for i = writeIdx + 1, #list do
		list[i] = nil
	end
end

local function runCleanable(resource: any, contextLabel: string)
	local ok, err = pcall(function()
		local t = type(resource)
		if t == "function" then
			resource()
		elseif t == "thread" then
			local status = coroutine.status(resource)
			local taskApi = Env.getTask()
			if taskApi.cancel ~= nil then
				if status == "suspended" then
					taskApi.cancel(resource)
				elseif status == "running" or status == "normal" then
					local deferFn = taskApi.defer or taskApi.spawn
					deferFn(function()
						if coroutine.status(resource) == "suspended" then
							pcall(taskApi.cancel, resource)
						end
					end)
				end
			end
		elseif Env.getTypeof(resource) == "RBXScriptConnection" then
			if resource.Connected ~= false then
				resource:Disconnect()
			end
		elseif Env.getTypeof(resource) == "Instance" then
			resource:Destroy()
		elseif t == "table" then
			local okDisc, disc = pcall(getField, resource, "Disconnect")
			if okDisc and type(disc) == "function" then
				disc(resource)
				return
			end
			local okDest, dest = pcall(getField, resource, "Destroy")
			if okDest and type(dest) == "function" then
				dest(resource)
				return
			end
			if not okDisc then
				error(disc, 0)
			elseif not okDest then
				error(dest, 0)
			end
		end
	end)
	if not ok then
		local okStr, errStr = pcall(tostring, err)
		Env.logWarn(
			string.format(
				"[RoGrid] Error in %s: %s",
				contextLabel,
				if okStr then errStr else "<error>"
			)
		)
	end
end

local function runCleanableIsolated(resource: any, contextLabel: string)
	local t = type(resource)
	if t == "function" or t == "table" then
		Env.getTask().spawn(runCleanable, resource, contextLabel)
	else
		runCleanable(resource, contextLabel)
	end
end

function Lifecycle.tag(
	tagName: string,
	handler: (instance: any) -> any,
	expectedClassName: string?
)
	assert(type(tagName) == "string" and #tagName > 0, "RoGrid.tag expects a non-empty string tag name")
	assert(type(handler) == "function", "RoGrid.tag expects a handler function")

	local resolvedClassName: string? = expectedClassName
	if resolvedClassName == nil and activeTagClasses ~= nil then
		resolvedClassName = activeTagClasses[tagName]
	end

	local collectionService = Env.getCollectionService()
	local mounted: { [any]: TagMountEntry } = {}

	local function mountInstance(instance: any)
		if mounted[instance] ~= nil then
			return
		end

		if resolvedClassName ~= nil and not Env.checkInstanceClass(instance, resolvedClassName) then
			local actualClass = if type(instance) == "table" or typeof(instance) == "Instance"
				then tostring((instance :: any).ClassName or typeof(instance))
				else typeof(instance)
			Env.logWarn(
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
			cleanups = nil,
		}
		mounted[instance] = entry

		Env.getTask().spawn(function()
			local packed = table.pack(pcall(handler, instance))
			local ok = packed[1]
			if not ok then
				Env.logWarn(
					string.format("[RoGrid] Error in tag handler '%s': %s", tagName, tostring(packed[2]))
				)
				if mounted[instance] == entry then
					mounted[instance] = nil
				end
				return
			end

			local cleanups: { any }? = nil
			for i = 2, packed.n do
				local result = packed[i]
				if result ~= nil then
					if Lifecycle.isCleanable(result) then
						if cleanups == nil then
							cleanups = { result }
						else
							table.insert(cleanups, result)
						end
					else
						Env.logWarn(
							string.format(
								"[RoGrid] Tag '%s' handler returned a non-cleanable value of type '%s' — ignoring",
								tagName,
								typeof(result)
							)
						)
					end
				end
			end

			if entry.state == "removed" then
				if cleanups ~= nil then
					local label = string.format("tag cleanup '%s'", tagName)
					for i = #cleanups, 1, -1 do
						runCleanableIsolated(cleanups[i], label)
					end
				end
				return
			end

			entry.state = "mounted"
			entry.cleanups = cleanups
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
		if entry.cleanups ~= nil then
			local label = string.format("tag cleanup '%s'", tagName)
			for i = #entry.cleanups, 1, -1 do
				runCleanableIsolated(entry.cleanups[i], label)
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

function Lifecycle.isPlayerDeparted(player: any): boolean
	return departedPlayers[player] == true or playerLifecycle[player] == "leaving"
end

function Lifecycle.isPlayerCurrentlyInGame(player: any): boolean
	if departedPlayers[player] == true or playerLifecycle[player] == "leaving" then
		return false
	end
	if playerLifecycle[player] == "active" then
		return true
	end
	local ok, playersList = pcall(function()
		return Env.getPlayers():GetPlayers()
	end)
	if ok and type(playersList) == "table" then
		for _, p in ipairs(playersList) do
			if p == player then
				playerLifecycle[player] = "active"
				return true
			end
		end
	end
	return false
end

function Lifecycle.flushPlayerCleanups(player: any)
	local list = playerCleanups[player]
	playerCleanups[player] = nil
	playerCleanupSets[player] = nil
	for _, dispatched in pairs(playerDispatchedByHandler) do
		dispatched[player] = nil
	end
	if list ~= nil then
		local label = string.format("onLeave cleanup for '%s'", tostring(player))
		for i = #list, 1, -1 do
			runCleanableIsolated(list[i], label)
		end
	end
end

local function dispatchPlayerToHandler(handler: (player: any) -> any, player: any)
	if playerLifecycle[player] == "leaving" then
		return
	end
	local dispatched = playerDispatchedByHandler[handler]
	if dispatched == nil then
		dispatched = {}
		playerDispatchedByHandler[handler] = dispatched
	end
	if dispatched[player] then
		return
	end
	dispatched[player] = true

	Env.getTask().spawn(function()
		local packed = table.pack(pcall(handler, player))
		local ok = packed[1]
		if not ok then
			Env.logWarn(
				string.format(
					"[RoGrid] Error in onPlayer handler for '%s': %s",
					tostring(player),
					tostring(packed[2])
				)
			)
			return
		end
		local cleanups: { any }? = nil
		for i = 2, packed.n do
			local result = packed[i]
			if result ~= nil then
				if Lifecycle.isCleanable(result) then
					if cleanups == nil then
						cleanups = { result }
					else
						table.insert(cleanups, result)
					end
				else
					Env.logWarn(
						string.format(
							"[RoGrid] onPlayer handler returned a non-cleanable value of type '%s' — ignoring",
							typeof(result)
						)
					)
				end
			end
		end
		if cleanups ~= nil then
			if Lifecycle.isPlayerCurrentlyInGame(player) then
				for i = 1, #cleanups do
					Lifecycle.onLeave(player, cleanups[i])
				end
			else
				for i = #cleanups, 1, -1 do
					Lifecycle.onLeave(player, cleanups[i])
				end
			end
		end
	end)
end

function Lifecycle.dispatchAllPlayerHandlers(player: any)
	for i = 1, #playerHandlers do
		dispatchPlayerToHandler(playerHandlers[i], player)
	end
end

local function ensureStandalonePlayerListeners()
	if serverOwnsPlayerListeners or hookPlayerRemovingConn ~= nil then
		return
	end
	local okPlayers, players = pcall(Env.getPlayers)
	if not okPlayers or players == nil then
		return
	end
	if players.PlayerAdded ~= nil then
		hookPlayerAddedConn = players.PlayerAdded:Connect(function(player: any)
			if playerLifecycle[player] == nil then
				playerLifecycle[player] = "active"
			end
			Lifecycle.dispatchAllPlayerHandlers(player)
		end)
	end
	if players.PlayerRemoving ~= nil then
		hookPlayerRemovingConn = players.PlayerRemoving:Connect(function(player: any)
			departedPlayers[player] = true
			playerLifecycle[player] = "leaving"
			local t = Env.getTask()
			local deferFn = t.defer or t.spawn
			deferFn(function()
				if playerLifecycle[player] == "leaving" then
					playerLifecycle[player] = nil
				end
			end)
			Lifecycle.flushPlayerCleanups(player)
		end)
	end
end

function Lifecycle.dispatchAllExistingPlayers()
	local ok, playersList = pcall(function()
		return Env.getPlayers():GetPlayers()
	end)
	if ok and type(playersList) == "table" then
		for _, player in ipairs(playersList) do
			if playerLifecycle[player] ~= "leaving" then
				if playerLifecycle[player] == nil then
					playerLifecycle[player] = "active"
				end
				Lifecycle.dispatchAllPlayerHandlers(player)
			end
		end
	end
end

function Lifecycle.onPlayer(handler: (player: any) -> any)
	assert(type(handler) == "function", "RoGrid.onPlayer expects a handler function")
	ensureStandalonePlayerListeners()
	table.insert(playerHandlers, handler)
	playerDispatchedByHandler[handler] = {}

	-- During server boot (before markServerReady), defer existing-player dispatch until all
	-- server modules have registered their endpoints and state so handlers see consistent state.
	if serverInitPendingReady then
		return
	end

	local ok, playersList = pcall(function()
		return Env.getPlayers():GetPlayers()
	end)
	if ok and type(playersList) == "table" then
		for _, player in ipairs(playersList) do
			if playerLifecycle[player] ~= "leaving" then
				if playerLifecycle[player] == nil then
					playerLifecycle[player] = "active"
				end
				dispatchPlayerToHandler(handler, player)
			end
		end
	end
end

function Lifecycle.onLeave(player: any, resource: any): () -> ()
	if player == Env.getRoGridFacade() then
		error(
			"RoGrid.onLeave must be called with a dot (RoGrid.onLeave(player, resource)), not a colon",
			2
		)
	end
	assert(
		player ~= nil and Env.checkInstanceClass(player, "Player"),
		"RoGrid.onLeave expects a Player instance as its first argument"
	)
	assert(
		Lifecycle.isCleanable(resource),
		"RoGrid.onLeave expects a function, RBXScriptConnection, StateConnection, Instance, Destroyable object, or thread"
	)
	ensureStandalonePlayerListeners()
	if not Lifecycle.isPlayerCurrentlyInGame(player) then
		runCleanableIsolated(resource, string.format("onLeave cleanup for '%s'", tostring(player)))
		return Env.noop
	end
	local seen = playerCleanupSets[player]
	if seen == nil then
		seen = {}
		playerCleanupSets[player] = seen
	end
	local list = playerCleanups[player]
	if list == nil then
		list = {}
		playerCleanups[player] = list
	end
	if not seen[resource] then
		if #list >= 64 and (#list % 64 == 0) then
			compactPlayerCleanups(list, seen)
		end
		seen[resource] = true
		table.insert(list, resource)
	end
	return function()
		local curSeen = playerCleanupSets[player]
		if curSeen == nil or not curSeen[resource] then
			return
		end
		curSeen[resource] = nil
		local curList = playerCleanups[player]
		if curList ~= nil then
			for i = #curList, 1, -1 do
				if curList[i] == resource then
					table.remove(curList, i)
					break
				end
			end
		end
	end
end

return table.freeze(Lifecycle)
