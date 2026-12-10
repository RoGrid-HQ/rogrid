--!strict
--!optimize 2

local RoGrid = require("../runtime")

local function assertVide(Vide: any)
	assert(
		type(Vide) == "table" and type(Vide.source) == "function",
		"RoGrid (@rogrid/vide): expected a Vide module table with source"
	)
end

local function applySourceUpdate(
	Vide: any,
	valSrc: any,
	readySrc: any,
	nextVal: any,
	nextReady: boolean,
	valChanged: boolean,
	readyChanged: boolean
)
	if not valChanged and not readyChanged then
		return
	end
	local function apply()
		if valChanged and readyChanged then
			-- Order defensively: mark unready before clearing value, set value before marking ready.
			if not nextReady then
				readySrc(false)
				valSrc(nextVal)
			else
				valSrc(nextVal)
				readySrc(true)
			end
		elseif valChanged then
			valSrc(nextVal)
		else
			readySrc(nextReady)
		end
	end
	if valChanged and readyChanged and type(Vide.batch) == "function" then
		(Vide.batch :: any)(apply)
	else
		apply()
	end
end

local function toSource<T>(
	Vide: any,
	proxy: RoGrid.ClientStateProxy<T>
): (() -> T?, () -> (), () -> boolean)
	assertVide(Vide)
	local lastVal: any = proxy.peek()
	local lastReady: boolean = proxy.isReady()
	local valSrc = Vide.source(lastVal)
	local readySrc = Vide.source(lastReady)

	local conn = proxy.subscribe(function(nextVal: T?, nextReady: boolean)
		local valChanged = nextVal ~= lastVal
		local readyChanged = nextReady ~= lastReady
		lastVal = nextVal
		lastReady = nextReady
		applySourceUpdate(Vide, valSrc, readySrc, nextVal, nextReady, valChanged, readyChanged)
	end)

	local disconnected = false
	local function disconnect()
		if disconnected then
			return
		end
		disconnected = true
		conn:Disconnect()
	end

	local function getValue(): T?
		return valSrc()
	end

	local function getReady(): boolean
		return readySrc()
	end

	return getValue, disconnect, getReady
end

local function toManagedSource<T>(
	Vide: any,
	proxy: RoGrid.ClientManagedStateProxy<T>
): (() -> T?, () -> (), () -> boolean)
	assertVide(Vide)
	local lastVal: any = proxy.peek()
	local lastReady: boolean = proxy.isReady()
	local valSrc = Vide.source(lastVal)
	local readySrc = Vide.source(lastReady)

	local conn = proxy.subscribe(function(nextVal: T?, nextReady: boolean)
		local valChanged = nextVal ~= lastVal
		local readyChanged = nextReady ~= lastReady
		lastVal = nextVal
		lastReady = nextReady
		applySourceUpdate(Vide, valSrc, readySrc, nextVal, nextReady, valChanged, readyChanged)
	end)

	local disconnected = false
	local function disconnect()
		if disconnected then
			return
		end
		disconnected = true
		conn:Disconnect()
	end

	local function getValue(): T?
		return valSrc()
	end

	local function getReady(): boolean
		return readySrc()
	end

	return getValue, disconnect, getReady
end

local function toMapSource<K, T>(
	Vide: any,
	map: RoGrid.ClientMapProxy<K, T>
): (() -> { [K]: T }?, () -> (), () -> boolean)
	assertVide(Vide)
	local lastVal: any = map.peekAll()
	local lastReady: boolean = map.isReady()
	local valSrc = Vide.source(lastVal)
	local readySrc = Vide.source(lastReady)

	local conn = map.subscribe(function(nextVal: { [K]: T }?, nextReady: boolean)
		local valChanged = nextVal ~= lastVal
		local readyChanged = nextReady ~= lastReady
		lastVal = nextVal
		lastReady = nextReady
		applySourceUpdate(Vide, valSrc, readySrc, nextVal, nextReady, valChanged, readyChanged)
	end)

	local disconnected = false
	local function disconnect()
		if disconnected then
			return
		end
		disconnected = true
		conn:Disconnect()
	end

	local function getValue(): { [K]: T }?
		return valSrc()
	end

	local function getReady(): boolean
		return readySrc()
	end

	return getValue, disconnect, getReady
end

local function toMapEntrySource<K, T>(
	Vide: any,
	map: RoGrid.ClientMapProxy<K, T>,
	key: K
): (() -> T?, () -> (), () -> boolean)
	assertVide(Vide)
	local lastVal: any = map.peek(key)
	local lastReady: boolean = map.isReady()
	local valSrc = Vide.source(lastVal)
	local readySrc = Vide.source(lastReady)

	local conn = map.subscribeKey(key, function(nextVal: T?, nextReady: boolean)
		local valChanged = nextVal ~= lastVal
		local readyChanged = nextReady ~= lastReady
		lastVal = nextVal
		lastReady = nextReady
		applySourceUpdate(Vide, valSrc, readySrc, nextVal, nextReady, valChanged, readyChanged)
	end)

	local disconnected = false
	local function disconnect()
		if disconnected then
			return
		end
		disconnected = true
		conn:Disconnect()
	end

	local function getValue(): T?
		return valSrc()
	end

	local function getReady(): boolean
		return readySrc()
	end

	return getValue, disconnect, getReady
end

return table.freeze({
	toSource = toSource,
	toManagedSource = toManagedSource,
	toMapSource = toMapSource,
	toMapEntrySource = toMapEntrySource,
})
