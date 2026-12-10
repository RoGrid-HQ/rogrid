--!strict
-- Single-source-of-truth benchmark documentation updater.
-- Runs `benchmarks/run.luau --json` and updates the marked benchmark blocks in:
--   - README.md
--   - website/src/content/docs/reference/benchmarks.mdx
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

local function xmlEscape(s: string): string
	local out = string.gsub(s, "&", "&amp;")
	out = string.gsub(out, "<", "&lt;")
	out = string.gsub(out, ">", "&gt;")
	out = string.gsub(out, '"', "&quot;")
	return out
end

type ChartTheme = {
	canvas: string,
	card: string,
	border: string,
	fg: string,
	muted: string,
	track: string,
	primary: string,
	barOther: string,
	barRaw: string,
	success: string,
	pillBg: string,
	pillFg: string,
}

local THEMES: { [string]: ChartTheme } = {
	dark = {
		canvas = "#0d1117",
		card = "#161b22",
		border = "#30363d",
		fg = "#f0f6fc",
		muted = "#8b949e",
		track = "#21262d",
		primary = "#3b82f6",
		barOther = "#6e7681",
		barRaw = "#484f58",
		success = "#3fb950",
		pillBg = "#21262d",
		pillFg = "#c9d1d9",
	},
	light = {
		canvas = "#ffffff",
		card = "#f6f8fa",
		border = "#d0d7de",
		fg = "#1f2328",
		muted = "#57606a",
		track = "#eaeef2",
		primary = "#2563eb",
		barOther = "#8c959f",
		barRaw = "#afb8c1",
		success = "#1a7f37",
		pillBg = "#eaeef2",
		pillFg = "#24292f",
	},
}

local function renderChartSvg(themeName: string): string
	local t = THEMES[themeName]
	local width = 820
	local padX = 12
	local cardW = width - padX * 2
	local cardH = 148
	local cardGap = 10
	local topY = 36
	local footerH = 28
	local totalH = topY + (#results * cardH) + (math.max(0, #results - 1) * cardGap) + footerH + 8

	local out: { string } = {
		string.format(
			'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 %d %d" width="%d" height="%d" role="img" aria-label="RoGrid vs Blink vs Zap Benchmarks">',
			width,
			totalH,
			width,
			totalH
		),
		"<style>",
		"  .sans { font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Helvetica, Arial, sans-serif; }",
		"  .mono { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; }",
		"</style>",
		string.format('<rect width="%d" height="%d" rx="10" fill="%s"/>', width, totalH, t.canvas),
		string.format(
			'<text x="%d" y="23" class="sans" font-size="13" font-weight="700" fill="%s">Lower is better</text>',
			padX + 2,
			t.fg
		),
		string.format(
			'<text x="%d" y="23" class="sans" font-size="12" fill="%s">RoGrid v%s vs Blink %s vs Zap %s (median of %d interleaved rounds)</text>',
			padX + 104,
			t.muted,
			xmlEscape(meta.rogridVersion),
			xmlEscape(meta.blinkVersion or "n/a"),
			xmlEscape(meta.zapVersion or "n/a"),
			meta.rounds
		),
		string.format('<circle cx="%d" cy="19" r="3.5" fill="%s"/>', width - padX - 90, t.success),
		string.format(
			'<text x="%d" y="23" class="sans" font-size="12" fill="%s">Best in metric</text>',
			width - padX - 81,
			t.muted
		),
	}

	local function pushBars(
		items: { { lib: string, val: number, isRG: boolean?, isRaw: boolean? } },
		startX: number,
		trackW: number,
		valRightX: number,
		startY: number,
		unit: string,
		decimals: number
	)
		local maxV = 0
		local minV = math.huge
		for _, it in ipairs(items) do
			if it.val > maxV then
				maxV = it.val
			end
			if it.val < minV then
				minV = it.val
			end
		end
		if maxV <= 0 then
			maxV = 1
		end
		local labelRightX = startX + 46
		local trackX = startX + 54

		for idx, it in ipairs(items) do
			local rowY = startY + (idx - 1) * 21
			local isBest = (it.val == minV)
			local barW = math.max(5, (it.val / maxV) * trackW)
			local labelFill = if it.isRG then t.fg else t.muted
			local labelWeight = if it.isRG then "700" else "500"
			local fillCol = if it.isRG then t.primary elseif it.isRaw then t.barRaw else t.barOther
			local valFill = if isBest then t.success elseif it.isRG then t.fg else t.muted
			local valWeight = if isBest then "700" elseif it.isRG then "600" else "500"
			local valText = if decimals > 0
				then string.format("%.2f %s", it.val, unit)
				else string.format("%d %s", it.val, unit)

			table.insert(
				out,
				string.format(
					'<text x="%d" y="%d" text-anchor="end" class="sans" font-size="11.5" font-weight="%s" fill="%s">%s</text>',
					labelRightX,
					rowY + 10,
					labelWeight,
					labelFill,
					xmlEscape(it.lib)
				)
			)
			table.insert(
				out,
				string.format(
					'<rect x="%d" y="%d" width="%d" height="12" rx="3" fill="%s"/>',
					trackX,
					rowY,
					trackW,
					t.track
				)
			)
			table.insert(
				out,
				string.format(
					'<rect x="%d" y="%d" width="%.1f" height="12" rx="3" fill="%s"/>',
					trackX,
					rowY,
					barW,
					fillCol
				)
			)
			if isBest then
				local dotX = valRightX - (#valText * 7.2) - 8
				table.insert(
					out,
					string.format('<circle cx="%.1f" cy="%d" r="3" fill="%s"/>', dotX, rowY + 6, t.success)
				)
			end
			table.insert(
				out,
				string.format(
					'<text x="%d" y="%d" text-anchor="end" class="mono" font-size="11.5" font-weight="%s" fill="%s">%s</text>',
					valRightX,
					rowY + 10,
					valWeight,
					valFill,
					xmlEscape(valText)
				)
			)
		end
	end

	for i, r in ipairs(results) do
		local y = topY + (i - 1) * (cardH + cardGap)
		table.insert(
			out,
			string.format(
				'<rect x="%d" y="%d" width="%d" height="%d" rx="8" fill="%s" stroke="%s" stroke-width="1"/>',
				padX,
				y,
				cardW,
				cardH,
				t.card,
				t.border
			)
		)
		-- Scenario header
		table.insert(
			out,
			string.format(
				'<text x="%d" y="%d" class="mono" font-size="11" font-weight="700" fill="%s">%s</text>',
				padX + 14,
				y + 23,
				t.muted,
				xmlEscape(r.id)
			)
		)
		table.insert(
			out,
			string.format(
				'<text x="%d" y="%d" class="sans" font-size="13" font-weight="700" fill="%s">%s</text>',
				padX + 36,
				y + 23,
				t.fg,
				xmlEscape(r.name)
			)
		)
		-- Mode pill
		local modeText = "auto: " .. r.rogridAuto
		local pillW = #modeText * 6.8 + 16
		local pillX = padX + cardW - 14 - pillW
		table.insert(
			out,
			string.format(
				'<rect x="%.1f" y="%d" width="%.1f" height="20" rx="10" fill="%s"/>',
				pillX,
				y + 9,
				pillW,
				t.pillBg
			)
		)
		table.insert(
			out,
			string.format(
				'<text x="%.1f" y="%d" text-anchor="middle" class="mono" font-size="10.5" fill="%s">%s</text>',
				pillX + pillW / 2,
				y + 22,
				t.pillFg,
				xmlEscape(modeText)
			)
		)
		-- Header divider + panel divider
		table.insert(
			out,
			string.format(
				'<line x1="%d" y1="%d" x2="%d" y2="%d" stroke="%s" stroke-width="1"/>',
				padX + 14,
				y + 35,
				padX + cardW - 14,
				y + 35,
				t.border
			)
		)
		local midX = width / 2
		table.insert(
			out,
			string.format(
				'<line x1="%d" y1="%d" x2="%d" y2="%d" stroke="%s" stroke-width="1"/>',
				midX,
				y + 44,
				midX,
				y + cardH - 12,
				t.border
			)
		)
		-- Panel labels
		table.insert(
			out,
			string.format(
				'<text x="%d" y="%d" class="sans" font-size="10" font-weight="700" letter-spacing="0.5" fill="%s">ON-WIRE SIZE (BYTES)</text>',
				padX + 14,
				y + 52,
				t.muted
			)
		)
		table.insert(
			out,
			string.format(
				'<text x="%d" y="%d" class="sans" font-size="10" font-weight="700" letter-spacing="0.5" fill="%s">END-TO-END CPU (US/OP)</text>',
				midX + 16,
				y + 52,
				t.muted
			)
		)

		pushBars({
			{ lib = "RoGrid", val = r.rogrid.wireBytes, isRG = true },
			{ lib = "Blink", val = r.blink.wireBytes },
			{ lib = "Zap", val = r.zap.wireBytes },
			{ lib = "Raw", val = r.rawBytes, isRaw = true },
		}, padX + 14, 240, midX - 16, y + 60, "B", 0)

		pushBars({
			{ lib = "RoGrid", val = r.rogrid.usPerOp, isRG = true },
			{ lib = "Blink", val = r.blink.usPerOp },
			{ lib = "Zap", val = r.zap.usPerOp },
		}, midX + 16, 224, padX + cardW - 14, y + 60, "us", 2)
	end

	local footY = totalH - 12
	table.insert(
		out,
		string.format(
			'<text x="%d" y="%d" class="sans" font-size="11" fill="%s">Measured %s on %s (%s/%s) | Lune %s (--!optimize 2) | RoGrid v%s | Blink %s | Zap %s</text>',
			padX + 2,
			footY,
			t.muted,
			xmlEscape(meta.date),
			xmlEscape(meta.cpu),
			xmlEscape(meta.os),
			xmlEscape(meta.arch),
			xmlEscape(meta.luneVersion),
			xmlEscape(meta.rogridVersion),
			xmlEscape(meta.blinkVersion or "n/a"),
			xmlEscape(meta.zapVersion or "n/a")
		)
	)
	table.insert(out, "</svg>")
	return table.concat(out, "\n") .. "\n"
end

fs.writeFile("website/src/content/docs/reference/benchmarks-dark.svg", renderChartSvg("dark"))
print("Updated website/src/content/docs/reference/benchmarks-dark.svg")
fs.writeFile("website/src/content/docs/reference/benchmarks-light.svg", renderChartSvg("light"))
print("Updated website/src/content/docs/reference/benchmarks-light.svg")

updateMarkedSection("README.md", MD_START_MARKER, MD_END_MARKER, renderReadmeBlock())
updateMarkedSection("website/src/content/docs/reference/benchmarks.mdx", MDX_START_MARKER, MDX_END_MARKER, renderDocsBlock())
print("Done. Run `cd website && pnpm build` to verify docs.")
