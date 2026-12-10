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

local function bindState<T>(
	scope: any,
	proxy: RoGrid.ClientStateProxy<T>,
	onChange: (value: T?, ready: boolean) -> ()
): () -> ()
	assertScope(scope)
	assert(type(onChange) == "function", "RoGrid (@rogrid/fusion): bindState expects an onChange callback function")
	local conn = proxy.subscribe(onChange)
	local cleanup = makeCleanup(conn)
	local okInsert, errInsert = pcall(table.insert :: any, scope, cleanup)
	if not okInsert then
		cleanup()
		error(errInsert, 2)
	end
	onChange(proxy.peek(), proxy.isReady())
	return cleanup
end

local function bindManagedState<T>(
	scope: any,
	proxy: RoGrid.ClientManagedStateProxy<T>,
	onChange: (value: T?, ready: boolean) -> ()
): () -> ()
	assertScope(scope)
	assert(
		type(onChange) == "function",
		"RoGrid (@rogrid/fusion): bindManagedState expects an onChange callback function"
	)
	local conn = proxy.subscribe(onChange)
	local cleanup = makeCleanup(conn)
	local okInsert, errInsert = pcall(table.insert :: any, scope, cleanup)
	if not okInsert then
		cleanup()
		error(errInsert, 2)
	end
	onChange(proxy.peek(), proxy.isReady())
	return cleanup
end

local function bindMap<K, T>(
	scope: any,
	map: RoGrid.ClientMapProxy<K, T>,
	onChange: (all: { [K]: T }?, ready: boolean) -> ()
): () -> ()
	assertScope(scope)
	assert(type(onChange) == "function", "RoGrid (@rogrid/fusion): bindMap expects an onChange callback function")
	local conn = map.subscribe(onChange)
	local cleanup = makeCleanup(conn)
	local okInsert, errInsert = pcall(table.insert :: any, scope, cleanup)
	if not okInsert then
		cleanup()
		error(errInsert, 2)
	end
	onChange(map.peekAll(), map.isReady())
	return cleanup
end

local function bindMapEntry<K, T>(
	scope: any,
	map: RoGrid.ClientMapProxy<K, T>,
	key: K,
	onChange: (value: T?, ready: boolean) -> ()
): () -> ()
	assertScope(scope)
	assert(
		type(onChange) == "function",
		"RoGrid (@rogrid/fusion): bindMapEntry expects an onChange callback function"
	)
	local conn = map.subscribeKey(key, onChange)
	local cleanup = makeCleanup(conn)
	local okInsert, errInsert = pcall(table.insert :: any, scope, cleanup)
	if not okInsert then
		cleanup()
		error(errInsert, 2)
	end
	onChange(map.peek(key), map.isReady())
	return cleanup
end

return table.freeze({
	bindState = bindState,
	bindManagedState = bindManagedState,
	bindMap = bindMap,
	bindMapEntry = bindMapEntry,
})
