--!strict
-- Single-source-of-truth benchmark documentation updater.
-- Runs `benchmarks/run.luau --json` and updates the marked benchmark blocks in:
--   - README.md
--   - docs/reference/benchmarks.mdx
--
-- Usage:
--   lune run benchmarks/update_docs.luau
--   lune run benchmarks/update_docs.luau --rounds 11

local fs = require("@lune/fs")
local process = require("@lune/process")
local serde = require("@lune/serde")

local MD_START_MARKER = "<!-- BENCHMARKS:START -->"
local MD_END_MARKER = "<!-- BENCHMARKS:END -->"
local MDX_START_MARKER = "{/* BENCHMARKS:START */}"
local MDX_END_MARKER = "{/* BENCHMARKS:END */}"

local rounds = 9
do
	local i = 1
	while i <= #process.args do
		local arg = process.args[i]
		if arg == "--rounds" and process.args[i + 1] ~= nil then
			local parsed = tonumber(process.args[i + 1])
			if parsed ~= nil and parsed >= 1 then
				rounds = math.floor(parsed)
			end
			i += 1
		end
		i += 1
	end
end

print(`Running benchmarks ({rounds} interleaved rounds)...`)
local res = process.exec("lune", { "run", "benchmarks/run.luau", "--json", "--rounds", tostring(rounds) })
if not res.ok then
	error(`benchmarks/run.luau failed:\n{res.stdout}\n{res.stderr}`)
end

local data = serde.decode("json", res.stdout)
if not data.blinkAvailable or not data.zapAvailable then
	error(
		"Blink and Zap must both be installed before updating published docs.\n"
			.. "Run `cd benchmarks && rokit install` and try again."
	)
end

local meta = data.meta
local results = data.results

local function fmtSavings(rawBytes: number, rgBytes: number): string
	if rgBytes == rawBytes then
		return "0% (native)"
	end
	local pct = math.floor(((rawBytes - rgBytes) / rawBytes) * 100 + 0.5)
	if pct > 0 then
		return `-{pct}%`
	end
	return `+{math.abs(pct)}%`
end

local function fmtBytesCell(val: number, best: number): string
	if val == best then
		return `**{val} B**`
	end
	return `{val} B`
end

local function fmtCpuCell(val: number, best: number, madPct: number?): string
	local base = string.format("%.2f us", val)
	local text = if madPct ~= nil then string.format("%s (+/-%.1f%%)", base, madPct) else base
	if val == best then
		return `**{text}**`
	end
	return text
end

local function envLine(): string
	return string.format(
		"*Measured %s on %s (%s/%s) with Lune %s (`--!optimize 2`), RoGrid v%s, Blink %s, and Zap %s. CPU timings are the median of %d interleaved rounds (lower is better; bold marks the lowest value per row).*",
		meta.date,
		meta.cpu,
		meta.os,
		meta.arch,
		meta.luneVersion,
		meta.rogridVersion,
		meta.blinkVersion or "n/a",
		meta.zapVersion or "n/a",
		meta.rounds
	)
end

local function renderReadmeBlock(): string
	local lines: { string } = {
		"| Scenario | `auto` mode | Raw (B) | RoGrid (B) | Blink (B) | Zap (B) | RoGrid CPU | Blink CPU | Zap CPU |",
		"| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
	}
	for _, r in ipairs(results) do
		local bestB = math.min(r.rawBytes, r.rogrid.wireBytes, r.blink.wireBytes, r.zap.wireBytes)
		local bestUs = math.min(r.rogrid.usPerOp, r.blink.usPerOp, r.zap.usPerOp)
		table.insert(
			lines,
			string.format(
				"| `%s` %s | `%s` | %s | %s | %s | %s | %s | %s | %s |",
				r.id,
				r.name,
				r.rogridAuto,
				fmtBytesCell(r.rawBytes, bestB),
				fmtBytesCell(r.rogrid.wireBytes, bestB),
				fmtBytesCell(r.blink.wireBytes, bestB),
				fmtBytesCell(r.zap.wireBytes, bestB),
				fmtCpuCell(r.rogrid.usPerOp, bestUs, nil),
				fmtCpuCell(r.blink.usPerOp, bestUs, nil),
				fmtCpuCell(r.zap.usPerOp, bestUs, nil)
			)
		)
	end
	table.insert(lines, "")
	table.insert(lines, envLine())
	return table.concat(lines, "\n")
end

local function renderDocsBlock(): string
	local lines: { string } = {
		"### On-wire size (bytes)",
		"",
		"| ID | Scenario | RoGrid `auto` | Raw RemoteEvent | RoGrid | vs Raw | Blink | Zap |",
		"| :--- | :--- | :--- | ---: | ---: | ---: | ---: | ---: |",
	}
	for _, r in ipairs(results) do
		local bestB = math.min(r.rawBytes, r.rogrid.wireBytes, r.blink.wireBytes, r.zap.wireBytes)
		table.insert(
			lines,
			string.format(
				"| `%s` | %s | `%s` | %s | %s | %s | %s | %s |",
				r.id,
				r.name,
				r.rogridAuto,
				fmtBytesCell(r.rawBytes, bestB),
				fmtBytesCell(r.rogrid.wireBytes, bestB),
				fmtSavings(r.rawBytes, r.rogrid.wireBytes),
				fmtBytesCell(r.blink.wireBytes, bestB),
				fmtBytesCell(r.zap.wireBytes, bestB)
			)
		)
	end

	table.insert(lines, "")
	table.insert(lines, "### End-to-end CPU time (client call to server handler)")
	table.insert(lines, "")
	table.insert(lines, "| ID | Scenario | RoGrid `auto` | RoGrid (median) | Blink (median) | Zap (median) |")
	table.insert(lines, "| :--- | :--- | :--- | ---: | ---: | ---: |")
	for _, r in ipairs(results) do
		local bestUs = math.min(r.rogrid.usPerOp, r.blink.usPerOp, r.zap.usPerOp)
		table.insert(
			lines,
			string.format(
				"| `%s` | %s | `%s` | %s | %s | %s |",
				r.id,
				r.name,
				r.rogridAuto,
				fmtCpuCell(r.rogrid.usPerOp, bestUs, r.rogrid.madPct),
				fmtCpuCell(r.blink.usPerOp, bestUs, r.blink.madPct),
				fmtCpuCell(r.zap.usPerOp, bestUs, r.zap.madPct)
			)
		)
	end

	table.insert(lines, "")
	table.insert(lines, envLine())
	return table.concat(lines, "\n")
end

local function updateMarkedSection(path: string, startMarker: string, endMarker: string, body: string)
	local content = fs.readFile(path)
	local eol = if string.find(content, "\r\n", 1, true) ~= nil then "\r\n" else "\n"
	local startIdx = string.find(content, startMarker, 1, true)
	local endIdx = string.find(content, endMarker, 1, true)
	if startIdx == nil or endIdx == nil or endIdx < startIdx then
		error(`Missing {startMarker} / {endMarker} markers in {path}`)
	end
	local normalizedBody = string.gsub(body, "\n", eol)
	local prefix = string.sub(content, 1, startIdx + #startMarker - 1)
	local suffix = string.sub(content, endIdx)
	local updated = prefix .. eol .. normalizedBody .. eol .. suffix
	fs.writeFile(path, updated)
	print(`Updated {path}`)
end

updateMarkedSection("README.md", MD_START_MARKER, MD_END_MARKER, renderReadmeBlock())
updateMarkedSection("docs/reference/benchmarks.mdx", MDX_START_MARKER, MDX_END_MARKER, renderDocsBlock())
print("Done. Run `cd website && pnpm build` to verify docs.")
