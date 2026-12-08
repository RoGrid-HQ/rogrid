--!strict
--!optimize 2

local Types = require("./Types")

export type Validator = Types.Validator
export type TupleValidator = Types.TupleValidator

local MAX_PREVIEW_LEN = 64

local customTypeof: ((value: any) -> string)? = nil
local activeTypeof: (value: any) -> string = typeof

local function getTypeName(v: any): string
	return activeTypeof(v)
end

local function isFinite(n: any): boolean
	return type(n) == "number" and n * 0 == 0
end

--- Formats an untrusted value for diagnostic warnings: escapes control characters
--- to prevent log forging and truncates to MAX_PREVIEW_LEN characters.
local function formatPreview(v: any): string
	local ok, raw = pcall(tostring, v)
	local s = if ok and type(raw) == "string" then raw else "<unprintable>"

	local sanitized = string.gsub(s, "[%z\1-\31\127]", function(ch: string): string
		local b = string.byte(ch)
		if b == 10 then
			return "\\n"
		elseif b == 13 then
			return "\\r"
		elseif b == 9 then
			return "\\t"
		end
		return string.format("\\x%02X", b)
	end)

	if #sanitized > MAX_PREVIEW_LEN then
		return string.sub(sanitized, 1, MAX_PREVIEW_LEN) .. "..."
	end
	return sanitized
end

local function checkFiniteCFrame(cf: any): boolean
	if type(cf) == "table" and type(cf.GetComponents) ~= "function" then
		-- Minimal mock CFrame table without GetComponents
		if cf.X ~= nil and not isFinite(cf.X) then
			return false
		end
		if cf.Y ~= nil and not isFinite(cf.Y) then
			return false
		end
		if cf.Z ~= nil and not isFinite(cf.Z) then
			return false
		end
		return true
	end
	local ok, c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12 = pcall(function()
		return cf:GetComponents()
	end)
	if not ok then
		return false
	end
	return isFinite(c1)
		and isFinite(c2)
		and isFinite(c3)
		and isFinite(c4)
		and isFinite(c5)
		and isFinite(c6)
		and isFinite(c7)
		and isFinite(c8)
		and isFinite(c9)
		and isFinite(c10)
		and isFinite(c11)
		and isFinite(c12)
end

local function checkFiniteDatatype(typeName: string, v: any): (boolean, string?)
	if typeName == "Vector2" then
		if not (isFinite(v.X) and isFinite(v.Y)) then
			return false, "Vector2 contains non-finite component"
		end
	elseif typeName == "Vector3" then
		if not (isFinite(v.X) and isFinite(v.Y) and isFinite(v.Z)) then
			return false, "Vector3 contains non-finite component"
		end
	elseif typeName == "CFrame" then
		if not checkFiniteCFrame(v) then
			return false, "CFrame contains non-finite component"
		end
	elseif typeName == "UDim" then
		if not (isFinite(v.Scale) and isFinite(v.Offset)) then
			return false, "UDim contains non-finite component"
		end
	elseif typeName == "UDim2" then
		local x = v.X
		local y = v.Y
		if
			x == nil
			or y == nil
			or not (isFinite(x.Scale) and isFinite(x.Offset) and isFinite(y.Scale) and isFinite(y.Offset))
		then
			return false, "UDim2 contains non-finite component"
		end
	elseif typeName == "Color3" then
		if not (isFinite(v.R) and isFinite(v.G) and isFinite(v.B)) then
			return false, "Color3 contains non-finite component"
		end
	elseif typeName == "NumberRange" then
		if not (isFinite(v.Min) and isFinite(v.Max)) then
			return false, "NumberRange contains non-finite component"
		end
	elseif typeName == "Ray" then
		local o = v.Origin
		local d = v.Direction
		if
			o == nil
			or d == nil
			or not (
				isFinite(o.X)
				and isFinite(o.Y)
				and isFinite(o.Z)
				and isFinite(d.X)
				and isFinite(d.Y)
				and isFinite(d.Z)
			)
		then
			return false, "Ray contains non-finite component"
		end
	elseif typeName == "Rect" then
		local mn = v.Min
		local mx = v.Max
		if
			mn == nil
			or mx == nil
			or not (isFinite(mn.X) and isFinite(mn.Y) and isFinite(mx.X) and isFinite(mx.Y))
		then
			return false, "Rect contains non-finite component"
		end
	elseif typeName == "Region3" then
		local cf = v.CFrame
		local sz = v.Size
		if
			cf == nil
			or sz == nil
			or not checkFiniteCFrame(cf)
			or not (isFinite(sz.X) and isFinite(sz.Y) and isFinite(sz.Z))
		then
			return false, "Region3 contains non-finite component"
		end
	elseif typeName == "NumberSequence" then
		local kps = v.Keypoints
		if type(kps) == "table" then
			for _, kp in ipairs(kps) do
				if not (isFinite(kp.Time) and isFinite(kp.Value) and isFinite(kp.Envelope)) then
					return false, "NumberSequence contains non-finite keypoint"
				end
			end
		end
	elseif typeName == "ColorSequence" then
		local kps = v.Keypoints
		if type(kps) == "table" then
			for _, kp in ipairs(kps) do
				local col = kp.Value
				if
					col == nil
					or not (isFinite(kp.Time) and isFinite(col.R) and isFinite(col.G) and isFinite(col.B))
				then
					return false, "ColorSequence contains non-finite keypoint"
				end
			end
		end
	elseif typeName == "NumberSequenceKeypoint" then
		if not (isFinite(v.Time) and isFinite(v.Value) and isFinite(v.Envelope)) then
			return false, "NumberSequenceKeypoint contains non-finite component"
		end
	elseif typeName == "ColorSequenceKeypoint" then
		local col = v.Value
		if col == nil or not (isFinite(v.Time) and isFinite(col.R) and isFinite(col.G) and isFinite(col.B)) then
			return false, "ColorSequenceKeypoint contains non-finite component"
		end
	elseif typeName == "PhysicalProperties" then
		if
			not (
				isFinite(v.Density)
				and isFinite(v.Friction)
				and isFinite(v.Elasticity)
				and isFinite(v.FrictionWeight)
				and isFinite(v.ElasticityWeight)
			)
		then
			return false, "PhysicalProperties contains non-finite component"
		end
	elseif typeName == "Path2DControlPoint" then
		local pos = v.Position
		local lt = v.LeftTangent
		local rt = v.RightTangent
		if
			pos == nil
			or lt == nil
			or rt == nil
			or not (
				isFinite(pos.X.Scale)
				and isFinite(pos.X.Offset)
				and isFinite(pos.Y.Scale)
				and isFinite(pos.Y.Offset)
				and isFinite(lt.X.Scale)
				and isFinite(lt.X.Offset)
				and isFinite(lt.Y.Scale)
				and isFinite(lt.Y.Offset)
				and isFinite(rt.X.Scale)
				and isFinite(rt.X.Offset)
				and isFinite(rt.Y.Scale)
				and isFinite(rt.Y.Offset)
			)
		then
			return false, "Path2DControlPoint contains non-finite component"
		end
	elseif typeName == "FloatCurveKey" then
		if
			not (
				isFinite(v.Time)
				and isFinite(v.Value)
				and isFinite(v.LeftTangent)
				and isFinite(v.RightTangent)
			)
		then
			return false, "FloatCurveKey contains non-finite component"
		end
	elseif typeName == "RotationCurveKey" then
		if
			v.Value == nil
			or not (isFinite(v.Time) and checkFiniteCFrame(v.Value) and isFinite(v.LeftTangent) and isFinite(v.RightTangent))
		then
			return false, "RotationCurveKey contains non-finite component"
		end
	elseif typeName == "ValueCurveKey" then
		if not isFinite(v.Time) then
			return false, "ValueCurveKey contains non-finite time"
		end
		if type(v.Value) == "number" and not isFinite(v.Value) then
			return false, "ValueCurveKey contains non-finite value"
		end
	end
	return true, nil
end

local Validators = {}

local safeValidators: { [any]: boolean } = setmetatable({}, { __mode = "k" }) :: any

local function markSafe<T>(fn: T): T
	safeValidators[fn] = true
	return fn
end

--- Returns true if `fn` is a built-in validator guaranteed never to throw on untrusted input.
function Validators._isSafe(fn: any): boolean
	return safeValidators[fn] == true
end

--- Internal test hook invoked only via `RoGrid._internal.setEnv` / `resetEnv`.
function Validators._setTypeof(fn: ((value: any) -> string)?)
	customTypeof = fn
	activeTypeof = fn or typeof
end

function Validators.boolean(v: any): (boolean, string?)
	if type(v) ~= "boolean" then
		return false, "expected boolean, got " .. type(v)
	end
	return true, nil
end
markSafe(Validators.boolean)

function Validators.number(v: any): (boolean, string?)
	if type(v) == "number" and v * 0 == 0 then
		return true, nil
	end
	if type(v) ~= "number" then
		return false, "expected number, got " .. type(v)
	end
	if v ~= v then
		return false, "expected finite number, got NaN"
	end
	return false, "expected finite number, got infinity"
end
markSafe(Validators.number)

local MAX_F32 = 3.4028234663852886e38

local function makeUnsignedValidator(name: string, mask: number, maxVal: number): Validator
	return markSafe(function(v: any): (boolean, string?)
		if type(v) == "number" and bit32.band(v, mask) == v then
			return true, nil
		end
		if type(v) ~= "number" or v ~= v or v == math.huge or v == -math.huge then
			return false, "expected finite " .. name .. ", got " .. formatPreview(v)
		end
		return false, "expected " .. name .. " integer in [0, " .. maxVal .. "], got " .. formatPreview(v)
	end)
end

local function makeSignedValidator(name: string, offset: number, mask: number, minVal: number, maxVal: number): Validator
	return markSafe(function(v: any): (boolean, string?)
		if type(v) == "number" then
			local shifted = v + offset
			if bit32.band(shifted, mask) == shifted then
				return true, nil
			end
		end
		if type(v) ~= "number" or v ~= v or v == math.huge or v == -math.huge then
			return false, "expected finite " .. name .. ", got " .. formatPreview(v)
		end
		return false, "expected " .. name .. " integer in [" .. minVal .. ", " .. maxVal .. "], got " .. formatPreview(v)
	end)
end

Validators.u8 = makeUnsignedValidator("u8", 255, 255)
Validators.u16 = makeUnsignedValidator("u16", 65535, 65535)
Validators.u32 = makeUnsignedValidator("u32", 4294967295, 4294967295)
Validators.i8 = makeSignedValidator("i8", 128, 255, -128, 127)
Validators.i16 = makeSignedValidator("i16", 32768, 65535, -32768, 32767)
Validators.i32 = makeSignedValidator("i32", 2147483648, 4294967295, -2147483648, 2147483647)

function Validators.f32(v: any): (boolean, string?)
	if type(v) == "number" and v <= MAX_F32 and v >= -MAX_F32 then
		return true, nil
	end
	if type(v) ~= "number" or v ~= v or v == math.huge or v == -math.huge then
		return false, "expected finite f32, got " .. formatPreview(v)
	end
	return false, "f32 value out of range: " .. formatPreview(v)
end
markSafe(Validators.f32)

function Validators.string(v: any): (boolean, string?)
	if type(v) ~= "string" then
		return false, "expected string, got " .. type(v)
	end
	return true, nil
end
markSafe(Validators.string)

function Validators.utf8String(v: any): (boolean, string?)
	if type(v) ~= "string" then
		return false, "expected string, got " .. type(v)
	end
	if utf8.len(v) == nil then
		return false, "string contains invalid UTF-8"
	end
	return true, nil
end
markSafe(Validators.utf8String)

function Validators.buffer(v: any): (boolean, string?)
	if type(v) ~= "buffer" then
		return false, "expected buffer, got " .. type(v)
	end
	return true, nil
end
markSafe(Validators.buffer)

function Validators.nilType(v: any): (boolean, string?)
	if v ~= nil then
		return false, "expected nil, got " .. type(v)
	end
	return true, nil
end
markSafe(Validators.nilType)

function Validators.literal(expected: string | number | boolean): Validator
	local expectedType = type(expected)
	local expectedPreview = formatPreview(expected)
	return markSafe(function(v: any): (boolean, string?)
		if type(v) ~= expectedType or v ~= expected then
			return false, "expected literal " .. expectedPreview .. ", got " .. formatPreview(v)
		end
		return true, nil
	end)
end

local vec3Validator: Validator = markSafe(function(v: any): (boolean, string?)
	local actual = activeTypeof(v)
	if actual ~= "Vector3" then
		return false, "expected Vector3, got " .. actual
	end
	if customTypeof == nil or type(v) ~= "table" then
		if (v.X + v.Y + v.Z) * 0 ~= 0 then
			return false, "Vector3 contains non-finite component"
		end
		return true, nil
	end
	local okFinite, finiteOk, finiteErr = pcall(checkFiniteDatatype, "Vector3", v)
	if not okFinite then
		return false, "Vector3 validation failed"
	end
	if not finiteOk then
		return false, finiteErr
	end
	return true, nil
end)

local vec2Validator: Validator = markSafe(function(v: any): (boolean, string?)
	local actual = activeTypeof(v)
	if actual ~= "Vector2" then
		return false, "expected Vector2, got " .. actual
	end
	if customTypeof == nil or type(v) ~= "table" then
		if (v.X + v.Y) * 0 ~= 0 then
			return false, "Vector2 contains non-finite component"
		end
		return true, nil
	end
	local okFinite, finiteOk, finiteErr = pcall(checkFiniteDatatype, "Vector2", v)
	if not okFinite then
		return false, "Vector2 validation failed"
	end
	if not finiteOk then
		return false, finiteErr
	end
	return true, nil
end)

local color3Validator: Validator = markSafe(function(v: any): (boolean, string?)
	local actual = activeTypeof(v)
	if actual ~= "Color3" then
		return false, "expected Color3, got " .. actual
	end
	if customTypeof == nil or type(v) ~= "table" then
		if (v.R + v.G + v.B) * 0 ~= 0 then
			return false, "Color3 contains non-finite component"
		end
		return true, nil
	end
	local okFinite, finiteOk, finiteErr = pcall(checkFiniteDatatype, "Color3", v)
	if not okFinite then
		return false, "Color3 validation failed"
	end
	if not finiteOk then
		return false, finiteErr
	end
	return true, nil
end)

local cframeValidator: Validator = markSafe(function(v: any): (boolean, string?)
	local actual = activeTypeof(v)
	if actual ~= "CFrame" then
		return false, "expected CFrame, got " .. actual
	end
	if not checkFiniteCFrame(v) then
		return false, "CFrame contains non-finite component"
	end
	return true, nil
end)

local cachedDatatypeValidators: { [string]: Validator } = {
	Vector3 = vec3Validator,
	Vector2 = vec2Validator,
	Color3 = color3Validator,
	CFrame = cframeValidator,
}

function Validators.datatype(typeName: string): Validator
	local specialized = cachedDatatypeValidators[typeName]
	if specialized ~= nil then
		return specialized
	end
	local fn = markSafe(function(v: any): (boolean, string?)
		local actual = activeTypeof(v)
		if actual ~= typeName then
			return false, "expected " .. typeName .. ", got " .. actual
		end
		local okFinite, finiteOk, finiteErr = pcall(checkFiniteDatatype, typeName, v)
		if not okFinite then
			return false, typeName .. " validation failed"
		end
		if not finiteOk then
			return false, finiteErr
		end
		return true, nil
	end)
	cachedDatatypeValidators[typeName] = fn
	return fn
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
			return false, "expected Enum." .. enumName .. ", got " .. formatPreview(v)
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
				"expected Enum." .. enumName .. "." .. itemName .. ", got " .. formatPreview(actualName)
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
				return false, "expected dense array, invalid key: " .. formatPreview(k)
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
				return false, "map[" .. formatPreview(k) .. "]: " .. (errVal or "invalid")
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
				return false, "unexpected field: " .. formatPreview(k)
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

local PLAIN_MAX_DEPTH = 32
local activePlainDepth = 0
local activePlainSeen: { [any]: boolean } = {}

local function enterPlainTable(v: any, expectedKind: string): (boolean, string?)
	if type(v) ~= "table" then
		return false, "expected " .. expectedKind .. " table, got " .. type(v)
	end
	if getmetatable(v) ~= nil then
		return false, "expected plain " .. expectedKind .. " table without metatable"
	end
	if activePlainSeen[v] then
		return false, "circular table reference is not allowed"
	end
	if activePlainDepth >= PLAIN_MAX_DEPTH then
		return false, "table nesting depth exceeds DataStore safety limit (" .. tostring(PLAIN_MAX_DEPTH) .. ")"
	end
	activePlainDepth += 1
	activePlainSeen[v] = true
	return true, nil
end

local function leavePlainTable(v: any)
	activePlainSeen[v] = nil
	if activePlainDepth > 0 then
		activePlainDepth -= 1
	end
end

local function callChildValidator(validator: Validator, value: any): (boolean, string?)
	local callOk, validOk, validErr = pcall(validator, value)
	if not callOk then
		return false, "validator threw: " .. tostring(validOk)
	end
	return validOk == true, validErr
end

function Validators.plainArray(elemValidator: Validator): Validator
	return function(v: any): (boolean, string?)
		local okEnter, errEnter = enterPlainTable(v, "array")
		if not okEnter then
			return false, errEnter
		end
		local count = 0
		for k in pairs(v) do
			if type(k) ~= "number" or k ~= k or k < 1 or k % 1 ~= 0 or k == math.huge then
				leavePlainTable(v)
				return false, "expected dense array, invalid key: " .. formatPreview(k)
			end
			count += 1
		end
		for i = 1, count do
			local elem = (v :: { [any]: any })[i]
			if elem == nil then
				leavePlainTable(v)
				return false, "expected dense array, hole at index " .. tostring(i)
			end
			local ok, err = callChildValidator(elemValidator, elem)
			if not ok then
				leavePlainTable(v)
				return false, "array[" .. tostring(i) .. "]: " .. (err or "invalid")
			end
		end
		leavePlainTable(v)
		return true, nil
	end
end

function Validators.plainMap(keyValidator: Validator, valValidator: Validator): Validator
	return function(v: any): (boolean, string?)
		local okEnter, errEnter = enterPlainTable(v, "map")
		if not okEnter then
			return false, errEnter
		end
		for k, val in pairs(v) do
			local okKey, errKey = callChildValidator(keyValidator, k)
			if not okKey then
				leavePlainTable(v)
				return false, "map key: " .. (errKey or "invalid")
			end
			local okVal, errVal = callChildValidator(valValidator, val)
			if not okVal then
				leavePlainTable(v)
				return false, "map[" .. formatPreview(k) .. "]: " .. (errVal or "invalid")
			end
		end
		leavePlainTable(v)
		return true, nil
	end
end

function Validators.plainRecord(fields: { [string]: Validator }): Validator
	return function(v: any): (boolean, string?)
		local okEnter, errEnter = enterPlainTable(v, "record")
		if not okEnter then
			return false, errEnter
		end
		for k in pairs(v) do
			if type(k) ~= "string" or fields[k] == nil then
				leavePlainTable(v)
				return false, "unexpected field: " .. formatPreview(k)
			end
		end
		for fieldName, fieldValidator in pairs(fields) do
			local ok, err = callChildValidator(fieldValidator, (v :: { [string]: any })[fieldName])
			if not ok then
				leavePlainTable(v)
				return false, "field '" .. fieldName .. "': " .. (err or "invalid")
			end
		end
		leavePlainTable(v)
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
	local allSafe = true
	for i = 1, expectedCount do
		if not safeValidators[validators[i]] then
			allSafe = false
			break
		end
	end

	local fn: TupleValidator
	if expectedCount == 0 then
		fn = function(...: any): (boolean, string?)
			local argCount = select("#", ...)
			if argCount > 0 then
				for i = 1, argCount do
					if select(i, ...) ~= nil then
						return false, "unexpected extra argument at position " .. tostring(i)
					end
				end
			end
			return true, nil
		end
	elseif expectedCount == 1 then
		local v1 = validators[1]
		if v1 == Validators.boolean then
			fn = function(a1: any, ...: any): (boolean, string?)
				local extra = select("#", ...)
				if extra > 0 then
					for i = 1, extra do
						if select(i, ...) ~= nil then
							return false, "unexpected extra argument at position " .. tostring(i + 1)
						end
					end
				end
				if type(a1) ~= "boolean" then
					return false, "argument #1: expected boolean, got " .. type(a1)
				end
				return true, nil
			end
		elseif v1 == vec3Validator then
			fn = function(a1: any, ...: any): (boolean, string?)
				local extra = select("#", ...)
				if extra > 0 then
					for i = 1, extra do
						if select(i, ...) ~= nil then
							return false, "unexpected extra argument at position " .. tostring(i + 1)
						end
					end
				end
				local actual = activeTypeof(a1)
				if actual ~= "Vector3" then
					return false, "argument #1: expected Vector3, got " .. actual
				end
				if customTypeof == nil or type(a1) ~= "table" then
					if (a1.X + a1.Y + a1.Z) * 0 ~= 0 then
						return false, "argument #1: Vector3 contains non-finite component"
					end
					return true, nil
				end
				local okFinite, finiteOk, finiteErr = pcall(checkFiniteDatatype, "Vector3", a1)
				if not okFinite then
					return false, "argument #1: Vector3 validation failed"
				end
				if not finiteOk then
					return false, "argument #1: " .. (finiteErr or "invalid")
				end
				return true, nil
			end
		elseif v1 == Validators.string then
			fn = function(a1: any, ...: any): (boolean, string?)
				local extra = select("#", ...)
				if extra > 0 then
					for i = 1, extra do
						if select(i, ...) ~= nil then
							return false, "unexpected extra argument at position " .. tostring(i + 1)
						end
					end
				end
				if type(a1) ~= "string" then
					return false, "argument #1: expected string, got " .. type(a1)
				end
				return true, nil
			end
		elseif v1 == Validators.number then
			fn = function(a1: any, ...: any): (boolean, string?)
				local extra = select("#", ...)
				if extra > 0 then
					for i = 1, extra do
						if select(i, ...) ~= nil then
							return false, "unexpected extra argument at position " .. tostring(i + 1)
						end
					end
				end
				if type(a1) == "number" and a1 * 0 == 0 then
					return true, nil
				end
				local _, err = Validators.number(a1)
				return false, "argument #1: " .. (err or "invalid")
			end
		else
			fn = function(a1: any, ...: any): (boolean, string?)
				local extra = select("#", ...)
				if extra > 0 then
					for i = 1, extra do
						if select(i, ...) ~= nil then
							return false, "unexpected extra argument at position " .. tostring(i + 1)
						end
					end
				end
				local ok, err = v1(a1)
				if not ok then
					return false, "argument #1: " .. (err or "invalid")
				end
				return true, nil
			end
		end
	elseif expectedCount == 2 then
		local v1, v2 = validators[1], validators[2]
		fn = function(a1: any, a2: any, ...: any): (boolean, string?)
			local extra = select("#", ...)
			if extra > 0 then
				for i = 1, extra do
					if select(i, ...) ~= nil then
						return false, "unexpected extra argument at position " .. tostring(i + 2)
					end
				end
			end
			local ok1, err1 = v1(a1)
			if not ok1 then
				return false, "argument #1: " .. (err1 or "invalid")
			end
			local ok2, err2 = v2(a2)
			if not ok2 then
				return false, "argument #2: " .. (err2 or "invalid")
			end
			return true, nil
		end
	else
		fn = function(...: any): (boolean, string?)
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

	if allSafe then
		markSafe(fn)
	end
	return fn
end

return table.freeze(Validators)
