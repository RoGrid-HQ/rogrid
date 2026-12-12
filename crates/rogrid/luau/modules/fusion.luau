--!strict
--!optimize 2

local RoGrid = require("../runtime")

local function assertScope(scope: any)
	assert(type(scope) == "table", "RoGrid (@rogrid/fusion): expected a Fusion scope table as the first argument")
	assert(not table.isfrozen(scope), "RoGrid (@rogrid/fusion): scope table is frozen and cannot register cleanup")
end

local function makeCleanup(conn: RoGrid.StateConnection): () -> ()
	local cleaned = false
	return function()
		if cleaned then
			return
		end
		cleaned = true
		conn:Disconnect()
	end
end

local function bindWith<T>(
	fnName: string,
	scope: any,
	onChange: (value: T?, ready: boolean) -> (),
	subscribeFn: () -> RoGrid.StateConnection,
	readInitial: () -> (T?, boolean)
): () -> ()
	assertScope(scope)
	assert(
		type(onChange) == "function",
		string.format("RoGrid (@rogrid/fusion): %s expects an onChange callback function", fnName)
	)
	local conn = subscribeFn()
	local cleanup = makeCleanup(conn)
	local okInsert, errInsert = pcall(table.insert :: any, scope, cleanup)
	if not okInsert then
		cleanup()
		error(errInsert, 2)
	end
	onChange(readInitial())
	return cleanup
end

local function bindState<T>(
	scope: any,
	proxy: RoGrid.ClientStateProxy<T>,
	onChange: (value: T?, ready: boolean) -> ()
): () -> ()
	return bindWith("bindState", scope, onChange, function()
		return proxy.subscribe(onChange)
	end, function()
		return proxy.peek(), proxy.isReady()
	end)
end

local function bindManagedState<T>(
	scope: any,
	proxy: RoGrid.ClientManagedStateProxy<T>,
	onChange: (value: T?, ready: boolean) -> ()
): () -> ()
	return bindWith("bindManagedState", scope, onChange, function()
		return proxy.subscribe(onChange)
	end, function()
		return proxy.peek(), proxy.isReady()
	end)
end

local function bindMap<K, T>(
	scope: any,
	map: RoGrid.ClientMapProxy<K, T>,
	onChange: (all: { [K]: T }?, ready: boolean) -> ()
): () -> ()
	return bindWith("bindMap", scope, onChange, function()
		return map.subscribe(onChange)
	end, function()
		return map.peekAll(), map.isReady()
	end)
end

local function bindMapEntry<K, T>(
	scope: any,
	map: RoGrid.ClientMapProxy<K, T>,
	key: K,
	onChange: (value: T?, ready: boolean) -> ()
): () -> ()
	return bindWith("bindMapEntry", scope, onChange, function()
		return map.subscribeKey(key, onChange)
	end, function()
		return map.peek(key), map.isReady()
	end)
end

return table.freeze({
	bindState = bindState,
	bindManagedState = bindManagedState,
	bindMap = bindMap,
	bindMapEntry = bindMapEntry,
})
