--!strict

local Types = require("./Types")

export type Validator = Types.Validator
export type TupleValidator = Types.TupleValidator

local customTypeof: ((value: any) -> string)? = nil

local function getTypeName(v: any): string
	if customTypeof ~= nil then
		return customTypeof(v)
	end
	return typeof(v)
end

local Validators = {}

function Validators.setTypeof(fn: ((value: any) -> string)?)
	customTypeof = fn
end

function Validators.boolean(v: any): (boolean, string?)
	if type(v) ~= "boolean" then
		return false, "expected boolean, got " .. type(v)
	end
	return true, nil
end

function Validators.number(v: any): (boolean, string?)
	if type(v) ~= "number" then
		return false, "expected number, got " .. type(v)
	end
	if v ~= v then
		return false, "expected finite number, got NaN"
	end
	if v == math.huge or v == -math.huge then
		return false, "expected finite number, got infinity"
	end
	return true, nil
end

function Validators.string(v: any): (boolean, string?)
	if type(v) ~= "string" then
		return false, "expected string, got " .. type(v)
	end
	return true, nil
end

function Validators.buffer(v: any): (boolean, string?)
	if type(v) ~= "buffer" then
		return false, "expected buffer, got " .. type(v)
	end
	return true, nil
end

function Validators.nilType(v: any): (boolean, string?)
	if v ~= nil then
		return false, "expected nil, got " .. type(v)
	end
	return true, nil
end

function Validators.literal(expected: string | number | boolean): Validator
	local expectedType = type(expected)
	return function(v: any): (boolean, string?)
		if type(v) ~= expectedType or v ~= expected then
			return false, "expected literal " .. tostring(expected) .. ", got " .. tostring(v)
		end
		return true, nil
	end
end

function Validators.datatype(typeName: string): Validator
	return function(v: any): (boolean, string?)
		local actual = getTypeName(v)
		if actual ~= typeName then
			return false, "expected " .. typeName .. ", got " .. actual
		end
		return true, nil
	end
end

function Validators.instance(className: string): Validator
	return function(v: any): (boolean, string?)
		local actualType = getTypeName(v)
		local isMockInstance = customTypeof ~= nil
			and type(v) == "table"
			and type((v :: any).IsA) == "function"
		if actualType ~= "Instance" and not isMockInstance then
			return false, "expected Instance<" .. className .. ">, got " .. actualType
		end
		local ok, isA = pcall(function()
			return (v :: any):IsA(className)
		end)
		if not ok or isA ~= true then
			return false, "expected Instance<" .. className .. ">"
		end
		return true, nil
	end
end

local function matchesEnumType(v: any, enumType: any, enumName: string): boolean
	if enumType == nil then
		return false
	end

	if type(enumType) == "string" then
		return enumType == enumName or enumType == "Enum." .. enumName
	end

	-- Exact Roblox Enum[enumName] comparison when running inside Roblox
	local okGlobal, robloxEnum = pcall(function()
		return (Enum :: any)[enumName]
	end)
	if okGlobal and robloxEnum ~= nil and enumType == robloxEnum then
		return true
	end

	if type(enumType) == "table" then
		local tableName = (enumType :: any).Name
		if tableName == enumName then
			return true
		end
	end

	local enumTypeStr = tostring(enumType)
	if enumTypeStr == enumName or enumTypeStr == "Enum." .. enumName then
		return true
	end

	local okItemName, itemName = pcall(function()
		return (v :: any).Name
	end)
	if okItemName and type(itemName) == "string" then
		if tostring(v) == "Enum." .. enumName .. "." .. itemName then
			return true
		end
	end

	return false
end

function Validators.enum(enumName: string): Validator
	return function(v: any): (boolean, string?)
		local actualType = getTypeName(v)
		local isMockEnumItem = customTypeof ~= nil
			and type(v) == "table"
			and (v :: any).EnumType ~= nil
			and type((v :: any).Name) == "string"
		if actualType ~= "EnumItem" and not isMockEnumItem then
			return false, "expected Enum." .. enumName .. ", got " .. actualType
		end

		local okEnumType, enumType = pcall(function()
			return (v :: any).EnumType
		end)
		if not okEnumType or not matchesEnumType(v, enumType, enumName) then
			return false, "expected Enum." .. enumName .. ", got " .. tostring(v)
		end

		return true, nil
	end
end

function Validators.enumItem(enumName: string, itemName: string): Validator
	local enumValidator = Validators.enum(enumName)
	return function(v: any): (boolean, string?)
		local ok, err = enumValidator(v)
		if not ok then
			return false, err
		end
		local okName, actualName = pcall(function()
			return (v :: any).Name
		end)
		if not okName or actualName ~= itemName then
			return false,
				"expected Enum." .. enumName .. "." .. itemName .. ", got " .. tostring(actualName)
		end
		return true, nil
	end
end

function Validators.optional(inner: Validator): Validator
	return function(v: any): (boolean, string?)
		if v == nil then
			return true, nil
		end
		return inner(v)
	end
end

function Validators.array(elemValidator: Validator): Validator
	return function(v: any): (boolean, string?)
		if type(v) ~= "table" then
			return false, "expected array table, got " .. type(v)
		end
		local count = 0
		for k in pairs(v) do
			if type(k) ~= "number" or k ~= k or k < 1 or k % 1 ~= 0 or k == math.huge then
				return false, "expected dense array, invalid key: " .. tostring(k)
			end
			count += 1
		end
		for i = 1, count do
			local elem = (v :: { [any]: any })[i]
			if elem == nil then
				return false, "expected dense array, hole at index " .. tostring(i)
			end
			local ok, err = elemValidator(elem)
			if not ok then
				return false, "array[" .. tostring(i) .. "]: " .. (err or "invalid")
			end
		end
		return true, nil
	end
end

function Validators.map(keyValidator: Validator, valValidator: Validator): Validator
	return function(v: any): (boolean, string?)
		if type(v) ~= "table" then
			return false, "expected map table, got " .. type(v)
		end
		for k, val in pairs(v) do
			local okKey, errKey = keyValidator(k)
			if not okKey then
				return false, "map key: " .. (errKey or "invalid")
			end
			local okVal, errVal = valValidator(val)
			if not okVal then
				return false, "map[" .. tostring(k) .. "]: " .. (errVal or "invalid")
			end
		end
		return true, nil
	end
end

function Validators.record(fields: { [string]: Validator }): Validator
	return function(v: any): (boolean, string?)
		if type(v) ~= "table" then
			return false, "expected record table, got " .. type(v)
		end
		for k in pairs(v) do
			if type(k) ~= "string" or fields[k] == nil then
				return false, "unexpected field: " .. tostring(k)
			end
		end
		for fieldName, fieldValidator in pairs(fields) do
			local ok, err = fieldValidator((v :: { [string]: any })[fieldName])
			if not ok then
				return false, "field '" .. fieldName .. "': " .. (err or "invalid")
			end
		end
		return true, nil
	end
end

function Validators.union(variants: { Validator }): Validator
	return function(v: any): (boolean, string?)
		for _, variant in ipairs(variants) do
			local ok = variant(v)
			if ok then
				return true, nil
			end
		end
		return false, "value did not match any union variant"
	end
end

function Validators.tuple(validators: { Validator }): TupleValidator
	local expectedCount = #validators
	return function(...: any): (boolean, string?)
		local argCount = select("#", ...)
		if argCount > expectedCount then
			for i = expectedCount + 1, argCount do
				if select(i, ...) ~= nil then
					return false, "unexpected extra argument at position " .. tostring(i)
				end
			end
		end
		for i = 1, expectedCount do
			local val = if i <= argCount then (select(i, ...)) else nil
			local ok, err = validators[i](val)
			if not ok then
				return false, "argument #" .. tostring(i) .. ": " .. (err or "invalid")
			end
		end
		return true, nil
	end
end

return table.freeze(Validators)
