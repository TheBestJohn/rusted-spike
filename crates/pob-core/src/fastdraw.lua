-- Fast drawing path for LuaJIT: the hottest host calls go through FFI function
-- pointers, which the JIT compiles inline, instead of the classic C API (about
-- 250 ns per call, and a call that stops the surrounding loop being compiled).
-- Image handles become tables that carry their texture id so DrawImage needs
-- no extra host call to find it. Without LuaJIT's ffi this file does nothing.

local fns = __pobFFI
__pobFFI = nil
local ok, ffi = pcall(require, "ffi")
if not ok or not fns then
	return
end

local drawImage = ffi.cast("void(*)(uint32_t, uint32_t, float, float, float, float, float, float, float, float)", fns.drawImage)
local drawQuad = ffi.cast(
	"void(*)(uint32_t, uint32_t, float, float, float, float, float, float, float, float, float, float, float, float, float, float, float, float)",
	fns.drawQuad
)
local setColor = ffi.cast("void(*)(float, float, float, float)", fns.setColor)
local setLayer = ffi.cast("void(*)(int32_t, int32_t, int32_t)", fns.setLayer)

local rawNewImageHandle = NewImageHandle
local rawSetDrawColor = SetDrawColor
local type, setmetatable = type, setmetatable

local handle = {}
handle.__index = handle

function handle:Load(...)
	local ud = self.ud
	ud:Load(...)
	self.id = ud:GetId() or false
end

function handle:Unload()
	self.ud:Unload()
	self.id = false
end

function handle:IsValid()
	return self.ud:IsValid()
end

function handle:IsLoading()
	return self.ud:IsLoading()
end

function handle:SetLoadingPriority(...)
	return self.ud:SetLoadingPriority(...)
end

function handle:ImageSize()
	return self.ud:ImageSize()
end

function NewImageHandle()
	return setmetatable({ ud = rawNewImageHandle(), id = false }, handle)
end

-- Texture 0 is the built-in white texture used for solid rectangles.
-- Texture coordinates and/or a texture-array stack index (1-based, then an
-- unused mask) may follow the rectangle or quad.
function DrawImage(img, left, top, width, height, tcLeft, tcTop, tcRight, tcBottom, stackIdx)
	local id = 0
	if img then
		id = img.id
		if not id then
			return
		end
	end
	if tcBottom ~= nil then
		drawImage(id, stackIdx or 1, left, top, width, height, tcLeft, tcTop, tcRight, tcBottom)
	else
		drawImage(id, tcLeft or 1, left, top, width, height, 0, 0, 1, 1)
	end
end

function DrawImageQuad(img, x1, y1, x2, y2, x3, y3, x4, y4, s1, t1, s2, t2, s3, t3, s4, t4, stackIdx)
	local id = 0
	if img then
		id = img.id
		if not id then
			return
		end
	end
	if t4 ~= nil then
		drawQuad(id, stackIdx or 1, x1, y1, x2, y2, x3, y3, x4, y4, s1, t1, s2, t2, s3, t3, s4, t4)
	else
		drawQuad(id, s1 or 1, x1, y1, x2, y2, x3, y3, x4, y4, 0, 0, 1, 0, 1, 1, 0, 1)
	end
end

function SetDrawLayer(layer, subLayer)
	if layer then
		setLayer(1, layer, subLayer or 0)
	else
		setLayer(0, 0, subLayer or 0)
	end
end

function SetDrawColor(r, g, b, a)
	if type(r) == "string" then
		return rawSetDrawColor(r)
	end
	setColor(r, g, b, a or 1)
end
