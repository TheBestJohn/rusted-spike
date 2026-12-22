-- The same benchmark on stock Path of Building (SimpleGraphic) and on Rusted
-- Spike, timed by wall clock (GetTime, milliseconds), so the two can be graphed
-- side by side. Both runtimes start it through bench/launch_wrapper.lua, which
-- replaces src/Launch.lua in a throwaway PoB checkout (see that file):
--
--   stock:         "<PoB>\runtime\Path{space}of{space}Building.exe"
--   Rusted Spike:  rusted-spike --root <PoB>
--   with BENCH_SCRIPT set to this file's full path.
--
-- Environment:
--   BENCH_OUT      CSV file to append to (default bench.csv): runtime,run,build,metric,ms
--   BENCH_RUNTIME  label for the runtime column (default: rusted-spike or stock)
--   BENCH_RUN      label for the run column (default 1)
--   BENCH_RECALCS  full recalculations to average per build (default 10)
--   BENCH_FRAMES   real frames to time on the tree per build (default 120)
--   BENCH_STARTUP  when set, exit at the first frame (time startup from outside)
--   BENCH_TRACE    file to log the script's progress to (for debugging a run)
--
-- Per build (spec/TestBuilds/3.13): open it, recalculate it, run node power
-- (PoB's PowerBuilder, as the tree heatmap does), then show the tree for real
-- frames and time PoB's OnFrame (the Lua work of each frame: UI, tree drawing).

local runtime = os.getenv("BENCH_RUNTIME") or (__pobTicks and "rusted-spike" or "stock")
local runLabel = os.getenv("BENCH_RUN") or "1"
local recalcs = tonumber(os.getenv("BENCH_RECALCS") or "") or 10
local frames = tonumber(os.getenv("BENCH_FRAMES") or "") or 120
local warmup = 10
local buildDir = GetScriptPath() .. "/../spec/TestBuilds/3.13/"

local traceFile = os.getenv("BENCH_TRACE")
local function trace(msg)
	if traceFile then
		local f = io.open(traceFile, "a")
		if f then
			f:write(string.format("%s %s\n", os.date("%H:%M:%S"), msg))
			f:close()
		end
	end
end
trace("compare.lua loaded, runtime " .. runtime)

local out = assert(io.open(os.getenv("BENCH_OUT") or "bench.csv", "a"))
local function record(build, metric, ms)
	out:write(string.format("%s,%s,%s,%s,%.3f\n", runtime, runLabel, build, metric, ms))
	out:flush()
	ConPrintf("bench %s %s %s: %.1f ms", runtime, build, metric, ms)
end

local names = {}
local search = NewFileSearch(buildDir .. "*.xml")
while search do
	names[#names + 1] = search:GetFileName():gsub("%.xml$", "")
	if not search:NextFile() then
		break
	end
end
table.sort(names)

local origOnFrame = launch.OnFrame
local function hostTicks()
	-- Rusted Spike's runtime hooks (parallel node power) install between frames;
	-- this script drives some frames itself, so it runs them too.
	for _, tick in ipairs(__pobTicks or {}) do
		tick()
	end
end

local index, phase, build = 0, "start", nil
local frameTimes, lastFrameEnd, intervals = {}, nil, {}

local function stats(list)
	local sorted = {}
	local sum = 0
	for i, v in ipairs(list) do
		sorted[i] = v
		sum = sum + v
	end
	table.sort(sorted)
	local function pct(p)
		return sorted[math.max(1, math.ceil(#sorted * p))]
	end
	return sum / #sorted, pct(0.5), pct(0.95)
end

local function nextBuild()
	index = index + 1
	if index > #names then
		phase = "done"
		return
	end
	local name = names[index]
	trace("build " .. name)
	local f = assert(io.open(buildDir .. name .. ".xml", "r"))
	local xml = f:read("*a")
	f:close()
	collectgarbage("collect")

	local t0 = GetTime()
	main:SetMode("BUILD", false, name, xml)
	origOnFrame(launch) -- mode switch and load
	origOnFrame(launch) -- first calculation
	hostTicks()
	build = main.modes.BUILD
	record(name, "open", GetTime() - t0)

	t0 = GetTime()
	for _ = 1, recalcs do
		build.calcsTab:BuildOutput()
	end
	record(name, "recalc", (GetTime() - t0) / recalcs)

	t0 = GetTime()
	build.calcsTab:PowerBuilder()
	record(name, "node_power", GetTime() - t0)

	build.viewMode = "TREE"
	frameTimes, intervals, lastFrameEnd = {}, {}, nil
	phase = "frames"
end

local tracedFirst
function launch:OnFrame(...)
	if not tracedFirst then
		tracedFirst = true
		trace("first OnFrame, main " .. tostring(main ~= nil) .. ", prompt " .. tostring(self.promptMsg))
	end
	if phase == "start" then
		origOnFrame(self, ...)
		if not main then
			return
		end
		if os.getenv("BENCH_STARTUP") then
			trace("startup run: exiting")
			out:close()
			Exit()
			return
		end
		-- Rusted Spike: how many node-power workers it chose (0: computed on the main state).
		if __pobTicks then
			record("(all)", "power_workers", __pobWorkerCount or 0)
		end
		phase = "next"
		return
	end
	if phase == "frames" then
		local t0 = GetTime()
		origOnFrame(self, ...)
		local t1 = GetTime()
		frameTimes[#frameTimes + 1] = t1 - t0
		if lastFrameEnd then
			intervals[#intervals + 1] = t1 - lastFrameEnd
		end
		lastFrameEnd = t1
		if #frameTimes >= frames + warmup then
			for _ = 1, warmup do
				table.remove(frameTimes, 1)
				table.remove(intervals, 1)
			end
			local avg, p50, p95 = stats(frameTimes)
			local name = names[index]
			record(name, "frame_avg", avg)
			record(name, "frame_p50", p50)
			record(name, "frame_p95", p95)
			record(name, "frame_interval_avg", (stats(intervals)))
			phase = "next"
		end
		return
	end
	if phase == "next" then
		origOnFrame(self, ...)
		nextBuild()
		return
	end
	if phase == "done" then
		trace("done: exiting")
		out:close()
		phase = "exited"
		Exit()
		return
	end
	return origOnFrame(self, ...)
end
