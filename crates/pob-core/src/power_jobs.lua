-- One node-power calculation, shared by worker threads (power_worker.lua) and
-- forked processes (power.lua). A job names a tree node, a mastery effect or a
-- cluster notable, and whether to add or remove it.
local M = {}

-- Power reads scalars from the output and from subtables such as output.Minion.
-- Send those only: the full output links into shared calculation tables, and
-- copying that graph per node costs gigabytes.
local function scalars(t)
	local s = {}
	for k, v in pairs(t) do
		local tv = type(v)
		if tv == "number" or tv == "string" or tv == "boolean" then
			s[k] = v
		end
	end
	return s
end
function M.trim(output)
	local s = scalars(output)
	for k, v in pairs(output) do
		if type(v) == "table" then
			s[k] = scalars(v)
		end
	end
	return s
end

-- PoB's PowerBuilder builds these the same way for each mastery effect.
local function masteryEffectNode(spec, node, effect)
	local effectNode = { id = node.id, type = node.type, name = node.name, sd = {} }
	for i, sd in ipairs(effect.sd or {}) do
		effectNode.sd[i] = sd
	end
	spec.tree:ProcessStats(effectNode)
	return effectNode
end

function M.node(spec, job)
	if job.cluster then
		return spec.tree.clusterNodeMap[job.cluster]
	elseif job.effect then
		local node = spec.nodes[job.id]
		local effect = spec.tree.masteryEffects[job.effect]
		return node and effect and masteryEffectNode(spec, node, effect)
	end
	local node = spec.nodes[job.id]
	if node and job.modKey and node.modKey ~= job.modKey then
		error("node " .. tostring(job.id) .. " differs")
	end
	return node
end

-- Returns the trimmed output and the key the main state looks it up by.
function M.run(spec, calcFunc, job)
	local node = M.node(spec, job)
	if not node then
		error("no node for job " .. tostring(job.cluster or job.effect or job.id))
	elseif node.modKey == "" then
		-- PoB skips nodes without mods (some mastery effects); nothing to send.
		return {}
	end
	local output = calcFunc({ [job.kind] = { [node] = true } }, job.fullDPS)
	return M.trim(output), job.kind .. "\0" .. node.modKey .. "\0" .. tostring(job.fullDPS ~= false)
end

return M
