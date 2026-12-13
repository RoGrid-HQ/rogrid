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

local function callGetComponents(cf: any)
	return cf:GetComponents()
end

local function getField(obj: any, field: string): any
	return obj[field]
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
	local ok, c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11, c12 = pcall(callGetComponents, cf)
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

local function checkFiniteUDim(u: any): boolean
	return u ~= nil and isFinite(u.Scale) and isFinite(u.Offset)
end

local function checkFiniteVec2(v: any): boolean
	return v ~= nil and isFinite(v.X) and isFinite(v.Y)
end

local function checkFiniteVec3(v: any): boolean
	return v ~= nil and isFinite(v.X) and isFinite(v.Y) and isFinite(v.Z)
end

local function checkFiniteColor3(c: any): boolean
	return c ~= nil and isFinite(c.R) and isFinite(c.G) and isFinite(c.B)
end

local FINITE_DATATYPE_CHECKS: { [string]: (v: any) -> string? } = {
	Vector2 = function(v: any)
		return if isFinite(v.X) and isFinite(v.Y) then nil else "Vector2 contains non-finite component"
	end,
	Vector3 = function(v: any)
		return if checkFiniteVec3(v) then nil else "Vector3 contains non-finite component"
	end,
	CFrame = function(v: any)
		return if checkFiniteCFrame(v) then nil else "CFrame contains non-finite component"
	end,
	UDim = function(v: any)
		return if isFinite(v.Scale) and isFinite(v.Offset) then nil else "UDim contains non-finite component"
	end,
	UDim2 = function(v: any)
		return if checkFiniteUDim(v.X) and checkFiniteUDim(v.Y) then nil else "UDim2 contains non-finite component"
	end,
	Color3 = function(v: any)
		return if checkFiniteColor3(v) then nil else "Color3 contains non-finite component"
	end,
	NumberRange = function(v: any)
		return if isFinite(v.Min) and isFinite(v.Max) then nil else "NumberRange contains non-finite component"
	end,
	Ray = function(v: any)
		return if checkFiniteVec3(v.Origin) and checkFiniteVec3(v.Direction)
			then nil
			else "Ray contains non-finite component"
	end,
	Rect = function(v: any)
		return if checkFiniteVec2(v.Min) and checkFiniteVec2(v.Max) then nil else "Rect contains non-finite component"
	end,
	Region3 = function(v: any)
		return if v.CFrame ~= nil and checkFiniteCFrame(v.CFrame) and checkFiniteVec3(v.Size)
			then nil
			else "Region3 contains non-finite component"
	end,
	NumberSequence = function(v: any)
		local kps = v.Keypoints
		if type(kps) == "table" then
			for _, kp in ipairs(kps) do
				if not (isFinite(kp.Time) and isFinite(kp.Value) and isFinite(kp.Envelope)) then
					return "NumberSequence contains non-finite keypoint"
				end
			end
		end
		return nil
	end,
	ColorSequence = function(v: any)
		local kps = v.Keypoints
		if type(kps) == "table" then
			for _, kp in ipairs(kps) do
				if not (isFinite(kp.Time) and checkFiniteColor3(kp.Value)) then
					return "ColorSequence contains non-finite keypoint"
				end
			end
		end
		return nil
	end,
	NumberSequenceKeypoint = function(v: any)
		return if isFinite(v.Time) and isFinite(v.Value) and isFinite(v.Envelope)
			then nil
			else "NumberSequenceKeypoint contains non-finite component"
	end,
	ColorSequenceKeypoint = function(v: any)
		return if isFinite(v.Time) and checkFiniteColor3(v.Value)
			then nil
			else "ColorSequenceKeypoint contains non-finite component"
	end,
	PhysicalProperties = function(v: any)
		return if isFinite(v.Density)
				and isFinite(v.Friction)
				and isFinite(v.Elasticity)
				and isFinite(v.FrictionWeight)
				and isFinite(v.ElasticityWeight)
			then nil
			else "PhysicalProperties contains non-finite component"
	end,
	Path2DControlPoint = function(v: any)
		local pos, lt, rt = v.Position, v.LeftTangent, v.RightTangent
		return if pos ~= nil
				and lt ~= nil
				and rt ~= nil
				and checkFiniteUDim(pos.X)
				and checkFiniteUDim(pos.Y)
				and checkFiniteUDim(lt.X)
				and checkFiniteUDim(lt.Y)
				and checkFiniteUDim(rt.X)
				and checkFiniteUDim(rt.Y)
			then nil
			else "Path2DControlPoint contains non-finite component"
	end,
	FloatCurveKey = function(v: any)
		return if isFinite(v.Time) and isFinite(v.Value) and isFinite(v.LeftTangent) and isFinite(v.RightTangent)
			then nil
			else "FloatCurveKey contains non-finite component"
	end,
	RotationCurveKey = function(v: any)
		return if v.Value ~= nil
				and isFinite(v.Time)
				and checkFiniteCFrame(v.Value)
				and isFinite(v.LeftTangent)
				and isFinite(v.RightTangent)
			then nil
			else "RotationCurveKey contains non-finite component"
	end,
	ValueCurveKey = function(v: any)
		if not isFinite(v.Time) then
			return "ValueCurveKey contains non-finite time"
		end
		if type(v.Value) == "number" and not isFinite(v.Value) then
			return "ValueCurveKey contains non-finite value"
		end
		return nil
	end,
}

local Validators = {}

--- Internal test hook invoked only via `RoGrid._internal.setEnv` / `resetEnv`.
function Validators._setTypeof(fn: ((value: any) -> string)?)
	customTypeof = if fn ~= typeof then fn else nil
	activeTypeof = fn or typeof
end

function Validators.boolean(v: any): (boolean, string?)
	if v == true or v == false then
		return true, nil
	end
	return false, "expected boolean, got " .. type(v)
end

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

local MAX_F32 = 3.4028234663852886e38

local function makeUnsignedValidator(name: string, mask: number, maxVal: number): Validator
	return function(v: any): (boolean, string?)
		if type(v) == "number" and bit32.band(v, mask) == v then
			return true, nil
		end
		if type(v) ~= "number" or v ~= v or v == math.huge or v == -math.huge then
			return false, "expected finite " .. name .. ", got " .. formatPreview(v)
		end
		return false, "expected " .. name .. " integer in [0, " .. maxVal .. "], got " .. formatPreview(v)
	end
end

local function makeSignedValidator(name: string, offset: number, mask: number, minVal: number, maxVal: number): Validator
	return function(v: any): (boolean, string?)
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
	end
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

function Validators.string(v: any): (boolean, string?)
	if type(v) ~= "string" then
		return false, "expected string, got " .. type(v)
	end
	return true, nil
end

function Validators.utf8String(v: any): (boolean, string?)
	if type(v) ~= "string" then
		return false, "expected string, got " .. type(v)
	end
	if utf8.len(v) == nil then
		return false, "string contains invalid UTF-8"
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
	local expectedPreview = formatPreview(expected)
	return function(v: any): (boolean, string?)
		if type(v) ~= expectedType or v ~= expected then
			return false, "expected literal " .. expectedPreview .. ", got " .. formatPreview(v)
		end
		return true, nil
	end
end

local cachedDatatypeValidators: { [string]: Validator } = {}

function Validators.datatype(typeName: string): Validator
	local cached = cachedDatatypeValidators[typeName]
	if cached ~= nil then
		return cached
	end
	local finiteCheck = FINITE_DATATYPE_CHECKS[typeName]
	local fn: Validator
	if finiteCheck == nil then
		fn = function(v: any): (boolean, string?)
			local actual = activeTypeof(v)
			if actual ~= typeName then
				return false, "expected " .. typeName .. ", got " .. actual
			end
			return true, nil
		end
	else
		fn = function(v: any): (boolean, string?)
			local actual = activeTypeof(v)
			if actual ~= typeName then
				return false, "expected " .. typeName .. ", got " .. actual
			end
			if customTypeof == nil then
				local finiteErr = finiteCheck(v)
				if finiteErr ~= nil then
					return false, finiteErr
				end
				return true, nil
			end
			local okFinite, finiteErr = pcall(finiteCheck, v)
			if not okFinite then
				return false, typeName .. " validation failed"
			end
			if finiteErr ~= nil then
				return false, finiteErr
			end
			return true, nil
		end
	end
	cachedDatatypeValidators[typeName] = fn
	return fn
end

local cachedInstanceValidators: { [string]: Validator } = {}

local function callIsA(v: any, className: string): any
	return (v :: any):IsA(className)
end

function Validators.instance(className: string): Validator
	local cached = cachedInstanceValidators[className]
	if cached ~= nil then
		return cached
	end
	local fn = function(v: any): (boolean, string?)
		local actualType = getTypeName(v)
		local isMockInstance = customTypeof ~= nil
			and type(v) == "table"
			and type((v :: any).IsA) == "function"
		if actualType ~= "Instance" and not isMockInstance then
			return false, "expected Instance<" .. className .. ">, got " .. actualType
		end
		local ok, isA = pcall(callIsA, v, className)
		if not ok or isA ~= true then
			return false, "expected Instance<" .. className .. ">"
		end
		return true, nil
	end
	cachedInstanceValidators[className] = fn
	return fn
end

local cachedEnumValidators: { [string]: Validator } = {}

local function matchesEnumType(v: any, enumType: any, enumName: string, robloxEnum: any): boolean
	if enumType == nil then
		return false
	end

	if type(enumType) == "string" then
		return enumType == enumName or enumType == "Enum." .. enumName
	end

	if robloxEnum ~= nil and enumType == robloxEnum then
		return true
	end

	if type(enumType) == "table" then
		if (enumType :: any).Name == enumName then
			return true
		end
	end

	local enumTypeStr = tostring(enumType)
	if enumTypeStr == enumName or enumTypeStr == "Enum." .. enumName then
		return true
	end

	local okItemName, itemName = pcall(getField, v, "Name")
	if okItemName and type(itemName) == "string" then
		if tostring(v) == "Enum." .. enumName .. "." .. itemName then
			return true
		end
	end

	return false
end

function Validators.enum(enumName: string): Validator
	local cached = cachedEnumValidators[enumName]
	if cached ~= nil then
		return cached
	end
	local okGlobal, robloxEnum = pcall(getField, Enum, enumName)
	local resolvedEnum = if okGlobal then robloxEnum else nil
	local fn = function(v: any): (boolean, string?)
		local actualType = getTypeName(v)
		local isMockEnumItem = customTypeof ~= nil
			and type(v) == "table"
			and (v :: any).EnumType ~= nil
			and type((v :: any).Name) == "string"
		if actualType ~= "EnumItem" and not isMockEnumItem then
			return false, "expected Enum." .. enumName .. ", got " .. actualType
		end

		local okEnumType, enumType = pcall(getField, v, "EnumType")
		if not okEnumType or not matchesEnumType(v, enumType, enumName, resolvedEnum) then
			return false, "expected Enum." .. enumName .. ", got " .. formatPreview(v)
		end

		return true, nil
	end
	cachedEnumValidators[enumName] = fn
	return fn
end

function Validators.enumItem(enumName: string, itemName: string): Validator
	local enumValidator = Validators.enum(enumName)
	return function(v: any): (boolean, string?)
		local ok, err = enumValidator(v)
		if not ok then
			return false, err
		end
		local okName, actualName = pcall(getField, v, "Name")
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

local function makeArray(elemValidator: Validator, plain: boolean): Validator
	return function(v: any): (boolean, string?)
		if plain then
			local okEnter, errEnter = enterPlainTable(v, "array")
			if not okEnter then
				return false, errEnter
			end
		elseif type(v) ~= "table" then
			return false, "expected array table, got " .. type(v)
		end
		local count = 0
		for k in pairs(v) do
			if type(k) ~= "number" or k ~= k or k < 1 or k % 1 ~= 0 or k == math.huge then
				if plain then
					leavePlainTable(v)
				end
				return false, "expected dense array, invalid key: " .. formatPreview(k)
			end
			count += 1
		end
		for i = 1, count do
			local elem = (v :: { [any]: any })[i]
			if elem == nil then
				if plain then
					leavePlainTable(v)
				end
				return false, "expected dense array, hole at index " .. tostring(i)
			end
			local ok, err = if plain then callChildValidator(elemValidator, elem) else elemValidator(elem)
			if not ok then
				if plain then
					leavePlainTable(v)
				end
				return false, "array[" .. tostring(i) .. "]: " .. (err or "invalid")
			end
		end
		if plain then
			leavePlainTable(v)
		end
		return true, nil
	end
end

local function makeMap(keyValidator: Validator, valValidator: Validator, plain: boolean): Validator
	return function(v: any): (boolean, string?)
		if plain then
			local okEnter, errEnter = enterPlainTable(v, "map")
			if not okEnter then
				return false, errEnter
			end
		elseif type(v) ~= "table" then
			return false, "expected map table, got " .. type(v)
		end
		for k, val in pairs(v) do
			local okKey, errKey = if plain then callChildValidator(keyValidator, k) else keyValidator(k)
			if not okKey then
				if plain then
					leavePlainTable(v)
				end
				return false, "map key: " .. (errKey or "invalid")
			end
			local okVal, errVal = if plain then callChildValidator(valValidator, val) else valValidator(val)
			if not okVal then
				if plain then
					leavePlainTable(v)
				end
				return false, "map[" .. formatPreview(k) .. "]: " .. (errVal or "invalid")
			end
		end
		if plain then
			leavePlainTable(v)
		end
		return true, nil
	end
end

local function makeRecord(fields: { [string]: Validator }, plain: boolean): Validator
	return function(v: any): (boolean, string?)
		if plain then
			local okEnter, errEnter = enterPlainTable(v, "record")
			if not okEnter then
				return false, errEnter
			end
		elseif type(v) ~= "table" then
			return false, "expected record table, got " .. type(v)
		end
		for k in pairs(v) do
			if type(k) ~= "string" or fields[k] == nil then
				if plain then
					leavePlainTable(v)
				end
				return false, "unexpected field: " .. formatPreview(k)
			end
		end
		for fieldName, fieldValidator in pairs(fields) do
			local fieldVal = (v :: { [string]: any })[fieldName]
			local ok, err = if plain then callChildValidator(fieldValidator, fieldVal) else fieldValidator(fieldVal)
			if not ok then
				if plain then
					leavePlainTable(v)
				end
				return false, "field '" .. fieldName .. "': " .. (err or "invalid")
			end
		end
		if plain then
			leavePlainTable(v)
		end
		return true, nil
	end
end

function Validators.array(elemValidator: Validator): Validator
	return makeArray(elemValidator, false)
end

function Validators.map(keyValidator: Validator, valValidator: Validator): Validator
	return makeMap(keyValidator, valValidator, false)
end

function Validators.record(fields: { [string]: Validator }): Validator
	return makeRecord(fields, false)
end

function Validators.plainArray(elemValidator: Validator): Validator
	return makeArray(elemValidator, true)
end

function Validators.plainMap(keyValidator: Validator, valValidator: Validator): Validator
	return makeMap(keyValidator, valValidator, true)
end

function Validators.plainRecord(fields: { [string]: Validator }): Validator
	return makeRecord(fields, true)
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
