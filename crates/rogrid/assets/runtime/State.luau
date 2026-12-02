--!strict

local State = {}

export type PatchSetOp = {
	path: { any },
	value: any,
}

export type StatePatch = {
	replace: boolean,
	value: any?,
	set: { PatchSetOp }?,
	remove: { { any } }?,
}

local function isPlainTable(value: any): boolean
	return type(value) == "table" and getmetatable(value) == nil
end

function State.isPlainTable(value: any): boolean
	return isPlainTable(value)
end

function State.isArrayTable(value: any): boolean
	if not isPlainTable(value) then
		return false
	end
	local len = #value
	if len == 0 then
		return false
	end
	local count = 0
	for k in pairs(value) do
		if type(k) ~= "number" or k < 1 or k > len or math.floor(k) ~= k then
			return false
		end
		count += 1
	end
	return count == len
end

function State.deepClone(value: any, seen: { [any]: any }?): any
	if type(value) == "buffer" then
		local len = buffer.len(value)
		local copy = buffer.create(len)
		buffer.copy(copy, 0, value, 0)
		return copy
	end
	if not isPlainTable(value) then
		return value
	end

	local visited = seen or {}
	if visited[value] ~= nil then
		error("RoGrid: circular table references are not allowed in replicated state", 2)
	end

	local copy: { [any]: any } = {}
	visited[value] = copy
	for k, v in pairs(value) do
		copy[k] = State.deepClone(v, visited)
	end
	visited[value] = nil
	return copy
end

function State.deepFreeze(value: any): any
	if not isPlainTable(value) then
		return value
	end
	for _, v in pairs(value) do
		State.deepFreeze(v)
	end
	if not table.isfrozen(value) then
		table.freeze(value)
	end
	return value
end

function State.deepEqual(a: any, b: any): boolean
	if a == b then
		return true
	end
	if type(a) ~= type(b) then
		return false
	end
	if type(a) == "number" and a ~= a and b ~= b then
		return true
	end
	if type(a) == "buffer" then
		return buffer.tostring(a) == buffer.tostring(b)
	end
	if not isPlainTable(a) or not isPlainTable(b) then
		return false
	end

	for k, av in pairs(a) do
		if not State.deepEqual(av, b[k]) then
			return false
		end
	end
	for k in pairs(b) do
		if a[k] == nil then
			return false
		end
	end
	return true
end

local function appendPath(base: { any }, key: any): { any }
	local nextPath = table.clone(base)
	table.insert(nextPath, key)
	return nextPath
end

local function diffRecordTables(
	prev: { [any]: any },
	nextVal: { [any]: any },
	path: { any },
	sets: { PatchSetOp },
	removes: { { any } }
)
	for k, nv in pairs(nextVal) do
		local pv = prev[k]
		local childPath = appendPath(path, k)
		if pv == nil then
			table.insert(sets, { path = childPath, value = State.deepClone(nv) })
		elseif not State.deepEqual(pv, nv) then
			if
				isPlainTable(pv)
				and isPlainTable(nv)
				and not State.isArrayTable(pv)
				and not State.isArrayTable(nv)
			then
				diffRecordTables(pv, nv, childPath, sets, removes)
			else
				table.insert(sets, { path = childPath, value = State.deepClone(nv) })
			end
		end
	end

	for k in pairs(prev) do
		if nextVal[k] == nil then
			table.insert(removes, appendPath(path, k))
		end
	end
end

--- Computes an explicit `{ replace, set, remove }` patch between `prev` and `nextVal`.
--- Returns `nil` if there is no difference. Arrays and non-tables are replaced atomically.
function State.computePatch(prev: any, nextVal: any): StatePatch?
	if State.deepEqual(prev, nextVal) then
		return nil
	end

	if
		not isPlainTable(prev)
		or not isPlainTable(nextVal)
		or State.isArrayTable(prev)
		or State.isArrayTable(nextVal)
	then
		return {
			replace = true,
			value = State.deepClone(nextVal),
		}
	end

	local sets: { PatchSetOp } = {}
	local removes: { { any } } = {}
	diffRecordTables(prev, nextVal, {}, sets, removes)

	if #sets == 0 and #removes == 0 then
		return nil
	end

	return {
		replace = false,
		set = if #sets > 0 then sets else nil,
		remove = if #removes > 0 then removes else nil,
	}
end

--- Applies an explicit `{ replace, set, remove }` patch to `current` and returns a new deeply frozen snapshot.
function State.applyPatch(current: any, patch: StatePatch): any
	if patch.replace then
		return State.deepFreeze(State.deepClone(patch.value))
	end

	local nextState: any = if isPlainTable(current) then State.deepClone(current) else {}

	if patch.remove ~= nil then
		for _, path in ipairs(patch.remove) do
			local depth = #path
			if depth > 0 then
				local cursor: any = nextState
				for i = 1, depth - 1 do
					if type(cursor) ~= "table" then
						cursor = nil
						break
					end
					cursor = cursor[path[i]]
				end
				if type(cursor) == "table" then
					cursor[path[depth]] = nil
				end
			end
		end
	end

	if patch.set ~= nil then
		for _, op in ipairs(patch.set) do
			local path = op.path
			local depth = #path
			if depth == 0 then
				nextState = State.deepClone(op.value)
			else
				local cursor: any = nextState
				for i = 1, depth - 1 do
					local seg = path[i]
					if type(cursor[seg]) ~= "table" then
						cursor[seg] = {}
					end
					cursor = cursor[seg]
				end
				cursor[path[depth]] = State.deepClone(op.value)
			end
		end
	end

	return State.deepFreeze(nextState)
end

--- Runs `fn(...)` synchronously inside a coroutine and throws if it yields or errors.
function State.runSyncNoYield(label: string, fn: (...any) -> any, ...: any): any
	local co = coroutine.create(fn)
	local ok, result = coroutine.resume(co, ...)
	if not ok then
		error(result, 2)
	end
	if coroutine.status(co) ~= "dead" then
		error(
			string.format(
				"RoGrid: %s must not yield; load data asynchronously and call .set() later",
				label
			),
			2
		)
	end
	return result
end

return table.freeze(State)
