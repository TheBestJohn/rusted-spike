-- Benchmark PoB's hot paths using the spec test builds.
--   rusted-spike --headless --exec bench/bench.lua
-- Optional: PROFILE=1 samples the node-power pass with LuaJIT's profiler
-- (needs jit/p.lua on package.path, see BENCH_JIT_PATH).

local clock = os.clock
local build_dir = GetScriptPath() .. "/../spec/TestBuilds/3.13/"
local recalcs = tonumber(os.getenv("BENCH_RECALCS") or "") or 20

local function frame()
	launch:OnFrame()
end

local function load_build(name)
	local f = assert(io.open(build_dir .. name .. ".xml", "r"))
	local xml = f:read("*a")
	f:close()
	main:SetMode("BUILD", false, name, xml)
	frame() -- mode switch + load
	frame() -- first calc
	return main.modes.BUILD
end

local names = {}
local search = NewFileSearch(build_dir .. "*.xml")
while search do
	names[#names + 1] = search:GetFileName():gsub("%.xml$", "")
	if not search:NextFile() then break end
end
table.sort(names)

ConPrintf("startup to bench: %.0f ms (wall)", GetTime() - launch.startTime)
ConPrintf("%-32s %9s %9s %9s %10s", "build", "load ms", "calc ms", "frame ms", "power ms")
local totals = { load = 0, calc = 0, frame = 0, power = 0 }
for _, name in ipairs(names) do
	collectgarbage("collect")
	local t0 = clock()
	local build = load_build(name)
	local load = (clock() - t0) * 1000

	t0 = clock()
	for _ = 1, recalcs do
		build.calcsTab:BuildOutput()
	end
	local calc = (clock() - t0) * 1000 / recalcs

	t0 = clock()
	for _ = 1, 20 do
		frame()
	end
	local fr = (clock() - t0) * 1000 / 20

	local profiler
	if os.getenv("PROFILE") then
		profiler = require("jit.p")
		profiler.start(os.getenv("PROFILE_MODE") or "Fl", os.getenv("PROFILE_OUT") or "/dev/stdout")
	end
	t0 = clock()
	build.calcsTab:PowerBuilder()
	local power = (clock() - t0) * 1000
	if profiler then
		profiler.stop()
	end

	ConPrintf("%-32s %9.1f %9.2f %9.2f %10.0f", name:sub(1, 32), load, calc, fr, power)
	totals.load, totals.calc, totals.frame, totals.power = totals.load + load, totals.calc + calc, totals.frame + fr, totals.power + power
end
ConPrintf("%-32s %9.1f %9.2f %9.2f %10.0f", "TOTAL", totals.load, totals.calc, totals.frame, totals.power)
