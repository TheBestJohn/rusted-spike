-- Node-power worker: a headless PoB in its own Lua state (see workers.rs).
-- Boots through upstream's HeadlessWrapper.lua so it follows PoB's own
-- headless setup as that changes.

local quiet = not os.getenv("POB_WORKER_LOG")
if quiet then
	print = function() end
end
-- HeadlessWrapper waits on stdin if startup fails; never block a worker.
io.read = function() return nil end

-- PoB's entry files start with a "#@" line, which this LuaJIT's loadfile does
-- not skip (SimpleGraphic's loader does). Skip it the way stock Lua does.
local rawLoadfile = loadfile
function loadfile(name)
	local f = io.open(name, "rb")
	if not f then
		return rawLoadfile(name)
	end
	local text = f:read("*a")
	f:close()
	if text:sub(1, 1) == "#" then
		text = "--" .. text
	end
	return loadstring(text, "@" .. name)
end
-- HeadlessWrapper runs _SimpleGraphic.def.lua, which defines every host
-- function as a stub (GetTime returns 0, Inflate returns ""). Keep the real
-- ones this state already has.
local host = {}
for k, v in pairs(_G) do
	if type(v) == "function" and k ~= "dofile" then
		host[k] = v
	end
end
function dofile(name)
	local func = assert(loadfile(name))
	if name:match("_SimpleGraphic%.def%.lua$") then
		local ret = { func() }
		for k, v in pairs(host) do
			_G[k] = v
		end
		return unpack(ret)
	end
	return func()
end

-- The standalone luajit binary provides `arg`; Main.lua reads it.
arg = arg or {}

dofile("HeadlessWrapper.lua")
if __mainObject__.promptMsg then
	error("PoB failed to start in worker: " .. tostring(__mainObject__.promptMsg))
end
if quiet then
	ConPrintf = function() end
end
-- Launch.lua sets a pause of 400, so a heap grows to 4x its live size between
-- collections. A worker drops a whole build each time node power asks for a new
-- one; at 200 its collector keeps up without the full collections it used to
-- run around each load (those cost 0.5-3 s per request, more than the load).
collectgarbage("setpause", 200)

local buildMode, calcFunc, calcBase

-- Numbers at the top level of an output table, for comparing with the main state.
local function summarize(output)
	local s = {}
	for k, v in pairs(output) do
		if type(k) == "string" and type(v) == "number" then
			s[k] = v
		end
	end
	return s
end

function __pobApplySetup(setup)
	-- Let the previous build go; the collector reclaims it while this one loads.
	buildMode, calcFunc, calcBase = nil, nil, nil
	local t1 = GetTime()
	main:SetMode("BUILD", false, setup.name or "", setup.xml)
	-- One frame switches mode and loads; keep going until the build has calculated.
	local frames = 0
	for _ = 1, 10 do
		frames = frames + 1
		runCallback("OnFrame")
		buildMode = main.modes.BUILD
		if buildMode and buildMode.calcsTab and buildMode.calcsTab.miscCalculator and not buildMode.buildFlag then
			break
		end
	end
	assert(buildMode and buildMode.calcsTab and buildMode.calcsTab.miscCalculator, "build did not load")
	buildMode.viewMode = setup.viewMode
	calcFunc, calcBase = buildMode.calcsTab:GetMiscCalculator()
	if os.getenv("POB_POWER_LOG") then
		io.stderr:write(string.format("worker setup: load %d ms in %d frames, heap %d MB\n",
			GetTime() - t1, frames, collectgarbage("count") / 1024))
	end
	return summarize(calcBase)
end

local jobs = __pobPowerJobs

-- Returns the trimmed output and the key the main state will look it up by.
function __pobRunJob(job)
	return jobs.run(buildMode.spec, calcFunc, job)
end
