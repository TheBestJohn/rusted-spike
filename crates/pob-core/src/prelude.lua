-- Host functions that are simplest to express in Lua. Loaded into the main
-- state and every subscript state after the Rust-side functions are registered.

local hostPrint = __hostPrint
__hostPrint = nil

local function pack(...)
	return { n = select("#", ...), ... }
end

local function resolve(name)
	if not name:match("%.lua") then
		name = name .. ".lua"
	end
	if not name:match("^/") then
		local scriptPath = GetScriptPath()
		if scriptPath and scriptPath ~= "" then
			name = scriptPath .. "/" .. name
		end
	end
	return name
end

function print(...)
	local parts = {}
	for i = 1, select("#", ...) do
		parts[i] = tostring((select(i, ...)))
	end
	hostPrint(table.concat(parts, " "))
end

function ConPrintf(fmt, ...)
	hostPrint(string.format(fmt, ...))
end

function ConPrintTable(tbl, noRecurse)
	local seen = {}
	local function dump(t, indent)
		seen[t] = true
		for k, v in pairs(t) do
			if type(v) == "table" and not noRecurse and not seen[v] then
				hostPrint(indent .. tostring(k) .. " = {")
				dump(v, indent .. "  ")
				hostPrint(indent .. "}")
			else
				hostPrint(indent .. tostring(k) .. " = " .. tostring(v))
			end
		end
	end
	dump(tbl, "")
end

function ConExecute(cmd) end
function ConClear() end

function PCall(func, ...)
	local ret = pack(xpcall(func, debug.traceback, ...))
	if ret[1] then
		return nil, unpack(ret, 2, ret.n)
	end
	return ret[2]
end

function LoadModule(name, ...)
	local func, err = loadfile(resolve(name))
	if not func then
		error("LoadModule() error loading '" .. name .. "': " .. err, 2)
	end
	return func(...)
end

function PLoadModule(name, ...)
	local func, err = loadfile(resolve(name))
	if not func then
		error("PLoadModule() error loading '" .. name .. "': " .. err, 2)
	end
	return PCall(func, ...)
end
