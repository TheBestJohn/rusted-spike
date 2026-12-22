-- Run node power on each spec test build and dump every node's power values.
--   POWER_OUT=single.txt POB_POWER_WORKERS=0 rusted-spike --headless --exec bench/power_check.lua
--   POWER_OUT=parallel.txt rusted-spike --headless --exec bench/power_check.lua
-- then compare the two dumps (bench/compare_power.py).
local dir = GetScriptPath() .. "/../spec/TestBuilds/3.13/"
local names = {}
local search = NewFileSearch(dir .. "*.xml")
while search do
	names[#names + 1] = search:GetFileName():gsub("%.xml$", "")
	if not search:NextFile() then break end
end
table.sort(names)
local only = os.getenv("POWER_ONLY")
if only then
	names = { only }
end
local out = assert(io.open(os.getenv("POWER_OUT"), "w"))
for _, name in ipairs(names) do
	local f = assert(io.open(dir .. name .. ".xml"))
	local xml = f:read("*a")
	f:close()
	-- POWER_LATEST_TREE=1 moves the build onto the newest tree, which has masteries.
	if os.getenv("POWER_LATEST_TREE") then
		xml = xml:gsub('treeVersion="[^"]*"', 'treeVersion="' .. latestTreeVersion .. '"')
	end
	main:SetMode("BUILD", false, name, xml)
	launch:OnFrame()
	launch:OnFrame()
	-- The runner's hooks install between frames; this script drives frames itself.
	for _, tick in ipairs(__pobTicks or {}) do
		tick()
	end
	local build = main.modes.BUILD
	local t0 = GetTime()
	build.calcsTab:PowerBuilder()
	ConPrintf("POWER %-28s %6d ms", name, GetTime() - t0)
	local ids = {}
	for id in pairs(build.spec.nodes) do ids[#ids + 1] = id end
	table.sort(ids)
	for _, id in ipairs(ids) do
		local p = build.spec.nodes[id].power
		if p and next(p) then
			out:write(string.format("%s\t%s\t%.17g\t%.17g\t%.17g\t%.17g\n", name, tostring(id),
				p.offence or 0, p.defence or 0, p.singleStat or 0, p.pathPower or 0))
			local effects = {}
			for effectId in pairs(p.masteryEffects or {}) do effects[#effects + 1] = effectId end
			table.sort(effects)
			for _, effectId in ipairs(effects) do
				local e = p.masteryEffects[effectId]
				out:write(string.format("%s\t%s/%s\t%.17g\t%.17g\t%.17g\t%.17g\n", name, tostring(id), tostring(effectId),
					e.offence or 0, e.defence or 0, e.singleStat or 0, e.pathPower or 0))
			end
		end
	end
	local clusters = {}
	for clusterName in pairs(build.spec.tree.clusterNodeMap or {}) do clusters[#clusters + 1] = clusterName end
	table.sort(clusters)
	for _, clusterName in ipairs(clusters) do
		local p = build.spec.tree.clusterNodeMap[clusterName].power
		if p and next(p) then
			out:write(string.format("%s\tcluster:%s\t%.17g\t%.17g\t%.17g\t%.17g\n", name, clusterName,
				p.offence or 0, p.defence or 0, p.singleStat or 0, p.pathPower or 0))
		end
	end
end
out:close()
