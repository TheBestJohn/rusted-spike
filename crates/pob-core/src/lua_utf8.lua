-- The subset of the lua-utf8 C module that PoB uses, in plain Lua.
-- Positions in and out are byte offsets, as in lua-utf8, except sub/find/len,
-- which count characters. Patterns are matched bytewise: PoB only passes
-- ASCII character classes.

local utf8 = {}
local byte, char, find, gsub, match, sub = string.byte, string.char, string.find, string.gsub, string.match, string.sub

-- Lua 5.1 patterns cannot hold "\0"; %z matches it.
utf8.charpattern = "[%z\1-\127\194-\244][\128-\191]*"

local function isCont(b)
	return b and b >= 0x80 and b < 0xC0
end

-- Byte offset of the start of character number `i` (1-based; negative counts from the end).
local function charToByte(s, i)
	local len = #s
	if i >= 0 then
		if i == 0 then
			return 0
		end
		local pos, n = 1, 1
		while n < i do
			if pos > len then
				return len + 1 + (i - n)
			end
			pos = pos + 1
			while isCont(byte(s, pos)) do
				pos = pos + 1
			end
			n = n + 1
		end
		return pos
	end
	local pos = len + 1
	for _ = 1, -i do
		pos = pos - 1
		while pos > 1 and isCont(byte(s, pos)) do
			pos = pos - 1
		end
		if pos < 1 then
			return 0
		end
	end
	return pos
end

-- Number of the character containing byte `b`.
local function charIndexAt(s, b)
	local n = 0
	for p = 1, math.min(b, #s) do
		if not isCont(byte(s, p)) then
			n = n + 1
		end
	end
	return n
end

local function decode(s, pos)
	local c = byte(s, pos)
	if not c then
		return nil
	end
	if c < 0x80 then
		return c
	end
	local n, cp = 0, 0
	if c >= 0xF0 then
		n, cp = 3, c - 0xF0
	elseif c >= 0xE0 then
		n, cp = 2, c - 0xE0
	elseif c >= 0xC0 then
		n, cp = 1, c - 0xC0
	else
		return c
	end
	for k = 1, n do
		local cc = byte(s, pos + k)
		if not isCont(cc) then
			return c
		end
		cp = cp * 64 + (cc - 0x80)
	end
	return cp
end

function utf8.char(...)
	local out = {}
	for i = 1, select("#", ...) do
		local c = select(i, ...)
		if c < 0x80 then
			out[i] = char(c)
		elseif c < 0x800 then
			out[i] = char(0xC0 + math.floor(c / 64), 0x80 + c % 64)
		elseif c < 0x10000 then
			out[i] = char(0xE0 + math.floor(c / 4096), 0x80 + math.floor(c / 64) % 64, 0x80 + c % 64)
		else
			out[i] = char(0xF0 + math.floor(c / 262144), 0x80 + math.floor(c / 4096) % 64, 0x80 + math.floor(c / 64) % 64, 0x80 + c % 64)
		end
	end
	return table.concat(out)
end

function utf8.len(s)
	local n = 0
	for p = 1, #s do
		if not isCont(byte(s, p)) then
			n = n + 1
		end
	end
	return n
end

function utf8.sub(s, i, j)
	j = j or -1
	local bi = i < 0 and charToByte(s, i) or math.max(charToByte(s, i), 1)
	local bj
	if j < 0 then
		local start = charToByte(s, j)
		if start == 0 then
			return ""
		end
		bj = start
	else
		bj = charToByte(s, j)
		if bj == 0 then
			return ""
		end
	end
	-- extend bj to the end of its character
	local e = bj
	while isCont(byte(s, e + 1)) do
		e = e + 1
	end
	if bi < 1 then
		bi = 1
	end
	return sub(s, bi, e)
end

function utf8.reverse(s)
	local chars = {}
	for c in s:gmatch(utf8.charpattern) do
		table.insert(chars, 1, c)
	end
	return table.concat(chars)
end

-- utf8.next(s, pos, offset): byte position (and code point) of the character
-- `offset` characters away from the one starting at byte `pos`.
function utf8.next(s, pos, offset)
	offset = offset or 1
	pos = pos or 0
	if offset > 0 then
		for _ = 1, offset do
			if pos < 1 then
				pos = 1
			else
				pos = pos + 1
				while isCont(byte(s, pos)) do
					pos = pos + 1
				end
			end
			if pos > #s then
				return nil
			end
		end
	elseif offset < 0 then
		for _ = 1, -offset do
			pos = pos - 1
			while pos > 1 and isCont(byte(s, pos)) do
				pos = pos - 1
			end
			if pos < 1 then
				return nil
			end
		end
	end
	return pos, decode(s, pos)
end

function utf8.find(s, pattern, init, plain)
	init = init or 1
	local binit = init < 0 and charToByte(s, init) or charToByte(s, init)
	if binit < 1 then
		binit = 1
	end
	local r = { find(s, pattern, binit, plain) }
	if not r[1] then
		return nil
	end
	local bs, be = r[1], r[2]
	r[1] = charIndexAt(s, bs)
	r[2] = be >= bs and charIndexAt(s, be) or r[1] - 1
	return unpack(r)
end

utf8.match = match
utf8.gsub = gsub
utf8.gmatch = string.gmatch
utf8.byte = byte
utf8.codepoint = function(s, i, j)
	i = i or 1
	j = j or i
	local out = {}
	local pos = charToByte(s, i)
	for _ = i, j do
		if pos > #s then
			break
		end
		out[#out + 1] = decode(s, pos)
		pos = utf8.next(s, pos) or #s + 1
	end
	return unpack(out)
end

return utf8
