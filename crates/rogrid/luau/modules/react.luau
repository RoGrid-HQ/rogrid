--!strict
--!optimize 2

local RoGrid = require("../runtime")

type Snapshot<T> = {
	proxy: any,
	key: any,
	value: T?,
	ready: boolean,
}

export type ReactHooks = {
	useState: <T>(proxy: RoGrid.ClientStateProxy<T>) -> T?,
	useManagedState: <T>(proxy: RoGrid.ClientManagedStateProxy<T>) -> (T?, boolean),
	useMap: <K, T>(map: RoGrid.ClientMapProxy<K, T>) -> { [K]: T }?,
	useMapEntry: <K, T>(map: RoGrid.ClientMapProxy<K, T>, key: K?) -> T?,
}

local function assertReact(React: any)
	assert(
		type(React) == "table" and type(React.useState) == "function" and type(React.useEffect) == "function",
		"RoGrid (@rogrid/react): expected a React module table with useState and useEffect"
	)
end

local function useState<T>(React: any, proxy: RoGrid.ClientStateProxy<T>): T?
	assertReact(React)
	local snap: Snapshot<T>, setSnap = React.useState(function(): Snapshot<T>
		return {
			proxy = proxy,
			key = nil,
			value = proxy.peek(),
			ready = proxy.isReady(),
		}
	end)

	React.useEffect(function()
		local conn = proxy.subscribe(function(nextValue: T?, nextReady: boolean)
			setSnap(function(prev: Snapshot<T>): Snapshot<T>
				if prev.proxy == proxy and prev.value == nextValue and prev.ready == nextReady then
					return prev
				end
				return { proxy = proxy, key = nil, value = nextValue, ready = nextReady }
			end)
		end)
		local latestVal = proxy.peek()
		local latestReady = proxy.isReady()
		setSnap(function(prev: Snapshot<T>): Snapshot<T>
			if prev.proxy == proxy and prev.value == latestVal and prev.ready == latestReady then
				return prev
			end
			return { proxy = proxy, key = nil, value = latestVal, ready = latestReady }
		end)
		return function()
			conn:Disconnect()
		end
	end, { proxy })

	if snap.proxy ~= proxy then
		return proxy.peek()
	end
	return snap.value
end

local function useManagedState<T>(React: any, proxy: RoGrid.ClientManagedStateProxy<T>): (T?, boolean)
	assertReact(React)
	local snap: Snapshot<T>, setSnap = React.useState(function(): Snapshot<T>
		return {
			proxy = proxy,
			key = nil,
			value = proxy.peek(),
			ready = proxy.isReady(),
		}
	end)

	React.useEffect(function()
		local conn = proxy.subscribe(function(nextValue: T?, nextReady: boolean)
			setSnap(function(prev: Snapshot<T>): Snapshot<T>
				if prev.proxy == proxy and prev.value == nextValue and prev.ready == nextReady then
					return prev
				end
				return { proxy = proxy, key = nil, value = nextValue, ready = nextReady }
			end)
		end)
		local latestVal = proxy.peek()
		local latestReady = proxy.isReady()
		setSnap(function(prev: Snapshot<T>): Snapshot<T>
			if prev.proxy == proxy and prev.value == latestVal and prev.ready == latestReady then
				return prev
			end
			return { proxy = proxy, key = nil, value = latestVal, ready = latestReady }
		end)
		return function()
			conn:Disconnect()
		end
	end, { proxy })

	if snap.proxy ~= proxy then
		return proxy.peek(), proxy.isReady()
	end
	return snap.value, snap.ready
end

local function useMap<K, T>(React: any, map: RoGrid.ClientMapProxy<K, T>): { [K]: T }?
	assertReact(React)
	local snap: Snapshot<{ [K]: T }>, setSnap = React.useState(function(): Snapshot<{ [K]: T }>
		return {
			proxy = map,
			key = nil,
			value = map.peekAll(),
			ready = map.isReady(),
		}
	end)

	React.useEffect(function()
		local conn = map.subscribe(function(nextAll: { [K]: T }?, nextReady: boolean)
			setSnap(function(prev: Snapshot<{ [K]: T }>): Snapshot<{ [K]: T }>
				if prev.proxy == map and prev.value == nextAll and prev.ready == nextReady then
					return prev
				end
				return { proxy = map, key = nil, value = nextAll, ready = nextReady }
			end)
		end)
		local latestAll = map.peekAll()
		local latestReady = map.isReady()
		setSnap(function(prev: Snapshot<{ [K]: T }>): Snapshot<{ [K]: T }>
			if prev.proxy == map and prev.value == latestAll and prev.ready == latestReady then
				return prev
			end
			return { proxy = map, key = nil, value = latestAll, ready = latestReady }
		end)
		return function()
			conn:Disconnect()
		end
	end, { map })

	if snap.proxy ~= map then
		return map.peekAll()
	end
	return snap.value
end

local function useMapEntry<K, T>(React: any, map: RoGrid.ClientMapProxy<K, T>, key: K?): T?
	assertReact(React)
	local snap: Snapshot<T>, setSnap = React.useState(function(): Snapshot<T>
		return {
			proxy = map,
			key = key,
			value = if key ~= nil then map.peek(key) else nil,
			ready = map.isReady(),
		}
	end)

	React.useEffect(function(): (() -> ())?
		if key == nil then
			local latestReady = map.isReady()
			setSnap(function(prev: Snapshot<T>): Snapshot<T>
				if prev.proxy == map and prev.key == nil and prev.value == nil and prev.ready == latestReady then
					return prev
				end
				return { proxy = map, key = nil, value = nil, ready = latestReady }
			end)
			return nil
		end
		local activeKey = key
		local conn = map.subscribeKey(activeKey, function(nextValue: T?, nextReady: boolean)
			setSnap(function(prev: Snapshot<T>): Snapshot<T>
				if
					prev.proxy == map
					and prev.key == activeKey
					and prev.value == nextValue
					and prev.ready == nextReady
				then
					return prev
				end
				return { proxy = map, key = activeKey, value = nextValue, ready = nextReady }
			end)
		end)
		local latestVal = map.peek(activeKey)
		local latestReady = map.isReady()
		setSnap(function(prev: Snapshot<T>): Snapshot<T>
			if
				prev.proxy == map
				and prev.key == activeKey
				and prev.value == latestVal
				and prev.ready == latestReady
			then
				return prev
			end
			return { proxy = map, key = activeKey, value = latestVal, ready = latestReady }
		end)
		return function()
			conn:Disconnect()
		end
	end, { map :: any, key :: any })

	if snap.proxy ~= map or snap.key ~= key then
		return if key ~= nil then map.peek(key) else nil
	end
	return snap.value
end

local function create(React: any): ReactHooks
	assertReact(React)
	local hooks: ReactHooks = {
		useState = function<T>(proxy: RoGrid.ClientStateProxy<T>): T?
			return useState(React, proxy)
		end,
		useManagedState = function<T>(proxy: RoGrid.ClientManagedStateProxy<T>): (T?, boolean)
			return useManagedState(React, proxy)
		end,
		useMap = function<K, T>(map: RoGrid.ClientMapProxy<K, T>): { [K]: T }?
			return useMap(React, map)
		end,
		useMapEntry = function<K, T>(map: RoGrid.ClientMapProxy<K, T>, key: K?): T?
			return useMapEntry(React, map, key)
		end,
	}
	return (table.freeze(hooks) :: any) :: ReactHooks
end

return table.freeze({
	useState = useState,
	useManagedState = useManagedState,
	useMap = useMap,
	useMapEntry = useMapEntry,
	create = create,
})
