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

local function useSubscription<T>(
	React: any,
	proxy: any,
	key: any,
	hasKey: boolean,
	readValue: () -> T?,
	subscribeFn: ((T?, boolean) -> ()) -> RoGrid.StateConnection
): (T?, boolean)
	assertReact(React)
	local snap: Snapshot<T>, setSnap = React.useState(function(): Snapshot<T>
		return {
			proxy = proxy,
			key = key,
			value = readValue(),
			ready = proxy.isReady(),
		}
	end)

	local deps: { any } = if hasKey then { proxy, key } else { proxy }
	React.useEffect(function(): (() -> ())?
		local function update(nextValue: T?, nextReady: boolean)
			setSnap(function(prev: Snapshot<T>): Snapshot<T>
				if prev.proxy == proxy and prev.key == key and prev.value == nextValue and prev.ready == nextReady then
					return prev
				end
				return { proxy = proxy, key = key, value = nextValue, ready = nextReady }
			end)
		end
		if hasKey and key == nil then
			update(nil, proxy.isReady())
			return nil
		end
		local conn = subscribeFn(update)
		update(readValue(), proxy.isReady())
		return function()
			conn:Disconnect()
		end
	end, deps)

	if snap.proxy ~= proxy or snap.key ~= key then
		return readValue(), proxy.isReady()
	end
	return snap.value, snap.ready
end

local function useState<T>(React: any, proxy: RoGrid.ClientStateProxy<T>): T?
	local value = useSubscription(React, proxy, nil, false, proxy.peek, proxy.subscribe)
	return value
end

local function useManagedState<T>(React: any, proxy: RoGrid.ClientManagedStateProxy<T>): (T?, boolean)
	return useSubscription(React, proxy, nil, false, proxy.peek, proxy.subscribe)
end

local function useMap<K, T>(React: any, map: RoGrid.ClientMapProxy<K, T>): { [K]: T }?
	local value = useSubscription(React, map, nil, false, map.peekAll, map.subscribe)
	return value
end

local function useMapEntry<K, T>(React: any, map: RoGrid.ClientMapProxy<K, T>, key: K?): T?
	local value = useSubscription(React, map, key, true, function(): T?
		return if key ~= nil then map.peek(key) else nil
	end, function(onChange: (T?, boolean) -> ())
		return map.subscribeKey(key :: K, onChange)
	end)
	return value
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
