--!strict

local Types = require("./Types")

export type Validator = Types.Validator
export type TupleValidator = Types.TupleValidator

local MAX_PREVIEW_LEN = 64

local customTypeof: ((value: any) -> string)? = nil

local function getTypeName(v: any): string
	if customTypeof ~= nil then
		return customTypeof(v)
	end
	return typeof(v)
end

local function isFinite(n: any): boolean
	return type(n) == "number" and n == n and n ~= math.huge and n ~= -math.huge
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

--- Internal test hook invoked only via `RoGrid._internal.setEnv` / `resetEnv`.
function Validators._setTypeof(fn: ((value: any) -> string)?)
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

local MAX_F32 = 3.4028234663852886e38

local function makeIntValidator(name: string, minVal: number, maxVal: number): Validator
	return function(v: any): (boolean, string?)
		if type(v) ~= "number" or v ~= v or v == math.huge or v == -math.huge then
			return false, "expected finite " .. name .. ", got " .. formatPreview(v)
		end
		if v < minVal or v > maxVal or v % 1 ~= 0 then
			return false, "expected " .. name .. " integer in [" .. minVal .. ", " .. maxVal .. "], got " .. formatPreview(v)
		end
		return true, nil
	end
end

Validators.u8 = makeIntValidator("u8", 0, 255)
Validators.u16 = makeIntValidator("u16", 0, 65535)
Validators.u32 = makeIntValidator("u32", 0, 4294967295)
Validators.i8 = makeIntValidator("i8", -128, 127)
Validators.i16 = makeIntValidator("i16", -32768, 32767)
Validators.i32 = makeIntValidator("i32", -2147483648, 2147483647)

function Validators.f32(v: any): (boolean, string?)
	if type(v) ~= "number" or v ~= v or v == math.huge or v == -math.huge then
		return false, "expected finite f32, got " .. formatPreview(v)
	end
	if v > MAX_F32 or v < -MAX_F32 then
		return false, "f32 value out of range: " .. formatPreview(v)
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
	local expectedPreview = formatPreview(expected)
	return function(v: any): (boolean, string?)
		if type(v) ~= expectedType or v ~= expected then
			return false, "expected literal " .. expectedPreview .. ", got " .. formatPreview(v)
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
		local okFinite, finiteOk, finiteErr = pcall(checkFiniteDatatype, typeName, v)
		if not okFinite then
			return false, typeName .. " validation failed"
		end
		if not finiteOk then
			return false, finiteErr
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
