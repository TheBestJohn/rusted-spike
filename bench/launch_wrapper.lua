#@ SimpleGraphic
-- Benchmark launcher, the same for stock Path of Building and Rusted Spike.
-- Stock PoB's runtime always runs src/Launch.lua (it ignores a script argument
-- and hands it to PoB as a build link), so in a throwaway checkout used only for
-- benchmarking:
--   rename src/Launch.lua to src/Launch_pob.lua and copy this file to src/Launch.lua.
-- Then both runtimes start through it: it runs PoB's real launch script, then
-- bench/compare.lua when BENCH_SCRIPT names it. Without BENCH_SCRIPT, PoB runs
-- as normal. Never do this in a real PoB folder.

-- Rusted Spike's worker threads boot PoB through HeadlessWrapper.lua, which also
-- runs Launch.lua; HeadlessWrapper defines __callbackTable__ first. The benchmark
-- only runs in the real application.
local headless = __callbackTable__ ~= nil

local function trace(msg)
	local path = not headless and os.getenv("BENCH_TRACE")
	local f = path and io.open(path, "a")
	if f then
		f:write(os.date("%H:%M:%S") .. " launch_wrapper: " .. msg .. "\n")
		f:close()
	end
end

trace("loading Launch_pob.lua")
-- Comment out the "#@ SimpleGraphic" first line (not every loadfile skips it);
-- line numbers stay the same.
local f = assert(io.open("Launch_pob.lua", "rb"))
local code = f:read("*a")
f:close()
if code:sub(1, 1) == "#" then
	code = "--" .. code
end
assert(loadstring(code, "@Launch_pob.lua"))(...)
trace("Launch_pob.lua loaded; launch is " .. type(launch))
local script = os.getenv("BENCH_SCRIPT")
if script and script ~= "" and not headless then
	dofile(script)
end
