--!strict
--!optimize 2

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
	for k in value do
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

	if seen ~= nil and seen[value] ~= nil then
		error("RoGrid: circular table references are not allowed in replicated state", 2)
	end

	local copy: { [any]: any } = {}
	local visited = seen
	if visited ~= nil then
		visited[value] = copy
	end
	for k, v in value do
		local tv = type(v)
		if tv == "table" and isPlainTable(v) then
			if visited == nil then
				visited = { [value] = copy }
			end
			copy[k] = State.deepClone(v, visited)
		elseif tv == "buffer" then
			local len = buffer.len(v)
			local bufCopy = buffer.create(len)
			buffer.copy(bufCopy, 0, v, 0)
			copy[k] = bufCopy
		else
			copy[k] = v
		end
	end
	if visited ~= nil then
		visited[value] = nil
	end
	return copy
end

function State.deepFreeze(value: any): any
	if not isPlainTable(value) then
		return value
	end
	for _, v in value do
		State.deepFreeze(v)
	end
	if not table.isfrozen(value) then
		table.freeze(value)
	end
	return value
end

function State.buffersEqual(a: any, b: any): boolean
	if a == b then
		return true
	end
	if type(a) ~= "buffer" or type(b) ~= "buffer" then
		return false
	end
	local len = buffer.len(a)
	if len ~= buffer.len(b) then
		return false
	end
	local i = 0
	local limit = len - 3
	while i < limit do
		if buffer.readu32(a, i) ~= buffer.readu32(b, i) then
			return false
		end
		i += 4
	end
	while i < len do
		if buffer.readu8(a, i) ~= buffer.readu8(b, i) then
			return false
		end
		i += 1
	end
	return true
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
		return State.buffersEqual(a, b)
	end
	if not isPlainTable(a) or not isPlainTable(b) then
		return false
	end

	for k, av in a do
		if not State.deepEqual(av, b[k]) then
			return false
		end
	end
	for k in b do
		if a[k] == nil then
			return false
		end
	end
	return true
end

local function snapshotPath(pathBuf: { any }, depth: number, leafKey: any): { any }
	local out: { any } = table.create(depth + 1)
	for i = 1, depth do
		out[i] = pathBuf[i]
	end
	out[depth + 1] = leafKey
	return out
end

local function diffRecordTables(
	prev: { [any]: any },
	nextVal: { [any]: any },
	pathBuf: { any },
	depth: number,
	sets: { PatchSetOp },
	removes: { { any } }
)
	for k, nv in nextVal do
		local pv = prev[k]
		if pv == nv then
			continue
		end
		if pv == nil then
			table.insert(sets, { path = snapshotPath(pathBuf, depth, k), value = State.deepClone(nv) })
		elseif
			isPlainTable(pv)
			and isPlainTable(nv)
			and not State.isArrayTable(pv)
			and not State.isArrayTable(nv)
		then
			pathBuf[depth + 1] = k
			diffRecordTables(pv, nv, pathBuf, depth + 1, sets, removes)
			pathBuf[depth + 1] = nil
		elseif not State.deepEqual(pv, nv) then
			table.insert(sets, { path = snapshotPath(pathBuf, depth, k), value = State.deepClone(nv) })
		end
	end

	for k in prev do
		if nextVal[k] == nil then
			table.insert(removes, snapshotPath(pathBuf, depth, k))
		end
	end
end

--- Computes an explicit `{ replace, set, remove }` patch between `prev` and `nextVal`.
--- Returns `nil` if there is no difference. Arrays and non-tables are replaced atomically.
function State.computePatch(prev: any, nextVal: any): StatePatch?
	if prev == nextVal then
		return nil
	end

	if
		not isPlainTable(prev)
		or not isPlainTable(nextVal)
		or State.isArrayTable(prev)
		or State.isArrayTable(nextVal)
	then
		if State.deepEqual(prev, nextVal) then
			return nil
		end
		return {
			replace = true,
			value = State.deepClone(nextVal),
		}
	end

	local sets: { PatchSetOp } = {}
	local removes: { { any } } = {}
	local pathBuf: { any } = {}
	diffRecordTables(prev, nextVal, pathBuf, 0, sets, removes)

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
--- Uses structural sharing along modified paths so untouched frozen subtrees are reused in O(1).
function State.applyPatch(current: any, patch: StatePatch): any
	if patch.replace then
		return State.deepFreeze(State.deepClone(patch.value))
	end

	local currentWasFrozen = not isPlainTable(current) or table.isfrozen(current)
	local nextState: any = if isPlainTable(current) then table.clone(current) else {}
	local cloned: { [any]: boolean } = { [nextState] = true }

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
					local seg = path[i]
					local child = cursor[seg]
					if type(child) ~= "table" then
						cursor = nil
						break
					end
					if not cloned[child] then
						if isPlainTable(child) then
							child = table.clone(child)
							cloned[child] = true
							cursor[seg] = child
						else
							cursor = nil
							break
						end
					end
					cursor = child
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
				table.clear(cloned)
				if isPlainTable(nextState) then
					cloned[nextState] = true
				end
				currentWasFrozen = false
			else
				local cursor: any = nextState
				for i = 1, depth - 1 do
					local seg = path[i]
					local child = cursor[seg]
					if not isPlainTable(child) then
						child = {}
						cloned[child] = true
						cursor[seg] = child
					elseif not cloned[child] then
						child = table.clone(child)
						cloned[child] = true
						cursor[seg] = child
					end
					cursor = child
				end
				cursor[path[depth]] = State.deepFreeze(State.deepClone(op.value))
			end
		end
	end

	if not currentWasFrozen then
		return State.deepFreeze(nextState)
	end
	for tbl in cloned do
		if not table.isfrozen(tbl) then
			table.freeze(tbl)
		end
	end
	return nextState
end

--- Type-directed reconciliation for `RoGrid.savedState`:
--- Only fills missing (`== nil`) required Record fields from `defaults` using compiler-emitted `shape`.
--- Never merges Map entries, Array elements, Optional fields, or Union variants, and never strips unknown keys.
function State.reconcileRecord(target: any, defaults: any, shape: any)
	if type(target) ~= "table" or type(defaults) ~= "table" or type(shape) ~= "table" then
		return
	end
	if getmetatable(target) ~= nil then
		return
	end
	for key, spec in pairs(shape) do
		local cur = target[key]
		local def = defaults[key]
		if cur == nil then
			if def ~= nil then
				target[key] = State.deepClone(def)
			end
		elseif
			type(spec) == "table"
			and type(cur) == "table"
			and getmetatable(cur) == nil
			and type(def) == "table"
		then
			State.reconcileRecord(cur, def, spec)
		end
	end
end

--- Runs `fn(...)` synchronously inside a coroutine and throws if it yields or errors.
--- Immediately cancels and closes any yielded coroutine so it cannot resume later on the scheduler.
function State.runSyncNoYield(label: string, fn: (...any) -> any, ...: any): any
	local co = coroutine.create(fn)
	local ok, result = coroutine.resume(co, ...)
	if not ok then
		pcall(coroutine.close, co)
		error(result, 2)
	end
	if coroutine.status(co) ~= "dead" then
		if task ~= nil and type(task.cancel) == "function" then
			pcall(task.cancel, co)
		end
		pcall(coroutine.close, co)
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
