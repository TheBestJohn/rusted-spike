-- Parallel node power (runner-only; PoB's files are untouched).
--
-- PoB's CalcsTab:PowerBuilder runs one calculation per tree node through the
-- calculator from CalcsTab:GetMiscCalculator(), caching results by node modKey.
-- This wraps both at runtime:
--   * PowerBuilder first sends the build and the single-node add/remove
--     calculations to worker states (workers.rs), yielding to the UI while
--     they run, then runs PoB's original PowerBuilder unchanged.
--   * GetMiscCalculator returns a calculator that answers those requests from
--     the precomputed results and computes anything else as usual.
-- The calculations run either in forked copies of this process (forkpool.rs,
-- where fork() exists: nothing to load, memory shared copy-on-write) or in
-- worker threads that each load the build into their own PoB (workers.rs).
-- Results are tied to the exact base output table they were computed for, so
-- any recalculation makes them unused; workers whose baseline disagrees with
-- the main state make the whole set unused. If PoB changes in a way this does
-- not recognise, it does nothing and PoB's own code runs as before.

local pool = __pobWorkers
local forker = __pobFork
local workerCount = __pobWorkerCount
local powerJobs = __pobPowerJobs
__pobWorkers, __pobFork, __pobWorkerCount, __pobPowerJobs = nil, nil, nil, nil
if not (pool or forker) then
	return
end

local log = os.getenv("POB_POWER_LOG") and function(...) ConPrintf(...) end or function() end

-- Per CalcsTab instance: { base, gen, results, pending, valid, done, summary }
local prefetch = setmetatable({}, { __mode = "k" })
local byGen = setmetatable({}, { __mode = "v" })

local function requestKey(override, useFullDPS)
	if type(override) ~= "table" then
		return
	end
	local kind, set
	for k, v in pairs(override) do
		if (k == "addNodes" or k == "removeNodes") and not kind and type(v) == "table" then
			kind, set = k, v
		else
			return
		end
	end
	if not set then
		return
	end
	local node = next(set)
	if type(node) ~= "table" or next(set, node) ~= nil or type(node.modKey) ~= "string" or node.modKey == "" then
		return
	end
	return kind .. "\0" .. node.modKey .. "\0" .. tostring(useFullDPS ~= false)
end

local function sameSummary(a, b)
	if type(b) ~= "table" then
		return false
	end
	for k, v in pairs(a) do
		local w = b[k]
		if type(w) ~= "number" then
			return false, k
		end
		if v ~= w and math.abs(v - w) > 1e-6 * math.max(1, math.abs(v)) and not (v ~= v and w ~= w) then
			return false, k
		end
	end
	return true
end

local function summarize(output)
	local s = {}
	for k, v in pairs(output) do
		if type(k) == "string" and type(v) == "number" then
			s[k] = v
		end
	end
	return s
end

local function pump(waitMs)
	for _, r in ipairs((forker or pool):poll(waitMs)) do
		local p = r.gen and byGen[r.gen]
		if r.type == "failed" then
			ConPrintf("Node power worker %d failed: %s", r.worker, r.err)
		elseif p then
			if r.type == "setup" then
				log("Node power: worker %s loaded the build at %d ms", tostring(r.worker), GetTime() - p.started)
				local ok, field = sameSummary(p.summary, r.data)
				if not ok then
					p.valid = false
					ConPrintf("Node power workers disagree with the main build (%s); calculating on one thread", tostring(field))
				end
			elseif r.type == "result" then
				p.results[r.key] = r.data
				p.pending = p.pending - 1
			elseif r.type == "error" then
				log("Node power worker error: %s", r.err)
				p.pending = p.pending - 1
			elseif r.type == "done" then
				p.alive = p.alive - 1
				log("Node power: process %d finished at %d ms (%s), %d MB not shared", r.child, GetTime() - p.started,
					r.ok and "ok" or "failed", (r.dirtyKB or 0) / 1024)
			end
		end
	end
end

local function install(CalcsTab)
	local origPowerBuilder = CalcsTab.PowerBuilder
	local origGetMiscCalculator = CalcsTab.GetMiscCalculator
	if type(origPowerBuilder) ~= "function" or type(origGetMiscCalculator) ~= "function" then
		return false
	end

	function CalcsTab:GetMiscCalculator()
		local calcFunc, calcBase = origGetMiscCalculator(self)
		local p = prefetch[self]
		if not (p and p.done and p.valid and p.base == calcBase) then
			return calcFunc, calcBase
		end
		local results = p.results
		return function(override, useFullDPS)
			local key = requestKey(override, useFullDPS)
			local hit = key and results[key]
			if hit then
				p.hits = p.hits + 1
				return hit
			end
			p.misses = p.misses + 1
			return calcFunc(override, useFullDPS)
		end, calcBase
	end

	-- In a forked child: work through jobs until none are left, then exit.
	-- Garbage collection stays off: a collection writes to every live object,
	-- which would copy the parent's memory page by page.
	local function runChild(self, jobs)
		collectgarbage("stop")
		pcall(function()
			local calcFunc = origGetMiscCalculator(self)
			local spec = self.build.spec
			while true do
				local i = forker:next()
				if not i then
					break
				end
				local j = jobs[i]
				local ok, out, key = pcall(powerJobs.run, spec, calcFunc, j.job)
				if ok then
					forker:send(key or j.key, out)
				else
					forker:fail(j.key, tostring(out))
				end
			end
		end)
		forker:exit()
	end

	local function workersAlive(p)
		if forker then
			return p.alive > 0
		end
		local _, _, alive = pool:status()
		return alive > 0
	end

	local function spec_node(self, id)
		local spec = self.build and self.build.spec
		return spec and spec.nodes[id]
	end

	local function start(self)
		local _, calcBase = origGetMiscCalculator(self)
		if type(calcBase) ~= "table" then
			return
		end
		local p = prefetch[self]
		if p and p.base == calcBase then
			return p
		end
		local build = self.build
		local spec = build and build.spec
		if not (spec and spec.nodes) then
			return
		end
		-- Worker threads load the build from its saved form.
		local xml
		if not forker then
			local ok
			ok, xml = pcall(build.SaveDB, build, "power")
			if not ok or type(xml) ~= "string" then
				return
			end
		end
		local granted = self.mainEnv and self.mainEnv.grantedPassives or {}
		local useFullDPS = self.powerStat and self.powerStat.stat == "FullDPS"
		local jobs, seen = {}, {}
		for id, node in pairs(spec.nodes) do
			if type(node.modKey) == "string" and node.modKey ~= "" and node.type ~= "Mastery" and not granted[id] then
				local kind = node.alloc and "removeNodes" or "addNodes"
				local key = kind .. "\0" .. node.modKey .. "\0" .. tostring(useFullDPS ~= false)
				if not seen[key] then
					seen[key] = true
					jobs[#jobs + 1] = { key = key, job = { kind = kind, id = id, modKey = node.modKey, fullDPS = useFullDPS } }
				end
			end
		end
		-- Mastery effects, as PoB's PowerBuilder evaluates them. The worker
		-- builds each effect node and returns the key, so only the effect is sent.
		local selections = spec.masterySelections or {}
		local assignedTo = {}
		for nodeId, effectId in pairs(selections) do
			assignedTo[effectId] = nodeId
		end
		local masteryEffects = spec.tree and spec.tree.masteryEffects or {}
		for id, node in pairs(spec.nodes) do
			if node.type == "Mastery" and node.allMasteryOptions and node.modKey ~= "" and not granted[id] then
				for _, masteryEffect in ipairs(node.masteryEffects or {}) do
					local effectId = masteryEffect.effect
					local owner = assignedTo[effectId]
					if masteryEffects[effectId] and (not owner or owner == id) and not seen["effect\0" .. tostring(effectId)] then
						seen["effect\0" .. tostring(effectId)] = true
						jobs[#jobs + 1] = { key = "effect\0" .. tostring(effectId), job = { kind = "addNodes", id = id, effect = effectId, fullDPS = useFullDPS } }
					end
				end
			end
		end
		-- Cluster jewel notables, for the power report.
		for clusterName, node in pairs(spec.tree and spec.tree.clusterNodeMap or {}) do
			if not node.alloc and type(node.modKey) == "string" and node.modKey ~= "" and not granted[node.id] then
				local key = "addNodes\0" .. node.modKey .. "\0" .. tostring(useFullDPS ~= false)
				if not seen[key] then
					seen[key] = true
					jobs[#jobs + 1] = { key = key, job = { kind = "addNodes", cluster = clusterName, fullDPS = useFullDPS } }
				end
			end
		end
		if #jobs == 0 then
			return
		end
		if pool then
			local _, failed = pool:start(workerCount)
			if failed >= workerCount then
				return
			end
		end
		p = { base = calcBase, results = {}, pending = #jobs, total = #jobs, valid = true, done = false, hits = 0, misses = 0, summary = summarize(calcBase) }
		-- Two node results get recalculated here and compared once the workers finish.
		local nodeJobs = {}
		for _, j in ipairs(jobs) do
			if not j.job.effect and not j.job.cluster then
				nodeJobs[#nodeJobs + 1] = j
			end
		end
		p.checks = {}
		for _ = 1, math.min(2, #nodeJobs) do
			p.checks[#p.checks + 1] = table.remove(nodeJobs, math.random(#nodeJobs))
		end
		p.started = GetTime()
		if forker then
			local index, gen, started = forker:fork(workerCount, #jobs)
			if index > 0 then
				runChild(self, jobs) -- does not return
			end
			if started == 0 then
				return
			end
			p.gen, p.alive = gen, started
		else
			p.gen = pool:begin({ xml = xml, name = build.buildName, viewMode = build.viewMode }, jobs)
		end
		prefetch[self] = p
		byGen[p.gen] = p
		log("Node power: %d calculations on %d workers", #jobs, workerCount)
		return p
	end

	function CalcsTab:PowerBuilder(...)
		local p = start(self)
		if p then
			local co = coroutine.running()
			while p.valid and p.pending > 0 do
				if not workersAlive(p) then
					pump(0)
					break
				end
				if co then
					pump(0)
					if self.build.powerBuilderProgressCallback then
						self.build.powerBuilderProgressCallback(math.floor((p.total - p.pending) / p.total * 100))
					end
					coroutine.yield()
				else
					pump(50)
				end
			end
			pump(0)
			if p.valid and p.pending == 0 then
				local calcFunc = origGetMiscCalculator(self)
				for _, check in ipairs(p.checks) do
					local node = spec_node(self, check.job.id)
					local mine = node and calcFunc({ [check.job.kind] = { [node] = true } }, check.job.fullDPS)
					local ok, field = sameSummary(mine and summarize(mine) or {}, p.results[check.key])
					if not (mine and ok) then
						p.valid = false
						ConPrintf("Node power workers disagree on node %s (%s); calculating on one thread", tostring(check.job.id), tostring(field))
						break
					end
				end
			end
			p.done = true
			log("Node power: workers finished in %d ms (%s)", GetTime() - p.started, p.valid and "used" or "not used")
			if not p.valid then
				(forker or pool):cancel()
			end
		end
		if not p then
			return origPowerBuilder(self, ...)
		end
		local t = GetTime()
		origPowerBuilder(self, ...)
		log("Node power: PoB's pass took %d ms, %d cached, %d calculated", GetTime() - t, p.hits, p.misses)
	end
	return true
end

-- CalcsTab loads with the first build; install the hook once it exists.
local installed = false
__pobTicks[#__pobTicks + 1] = function()
	if installed then
		return
	end
	local classes = type(common) == "table" and common.classes
	local CalcsTab = classes and classes.CalcsTab
	if CalcsTab then
		installed = true
		if install(CalcsTab) then
			-- A build is open: boot worker threads now, in the background, so they
			-- are ready by the time node power is wanted.
			if pool then
				pool:start(workerCount)
			end
		else
			ConPrintf("Parallel node power: CalcsTab changed shape; using PoB's single-threaded node power")
		end
	end
end
