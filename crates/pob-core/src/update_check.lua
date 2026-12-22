-- Update check subscript (runner-only), run by update.lua in place of PoB's
-- UpdateCheck.lua. Lists the runner repo's releases, keeps those whose tag
-- starts with this game's prefix ("poe1-", "poe2-"), and returns "release" when
-- the newest is newer than this package's tag, else "none"; or nil and an error
-- message. The release details go back through __pobUpdateRelease.
local apiUrl, prefix, current, connectionProtocol, proxyURL, noSSL = ...

local curl = require("lcurl.safe")
local json = require("dkjson")

-- Compare versions by their numbers, after the game prefix:
-- "poe1-v2.69.1-2" > "poe1-v2.69.1" > "poe1-v2.69".
local function numbers(v)
	local t = {}
	v = tostring(v)
	if v:sub(1, #prefix) == prefix then
		v = v:sub(#prefix + 1)
	end
	for n in v:gmatch("%d+") do
		t[#t + 1] = tonumber(n)
	end
	return t
end
local function isNewer(a, b)
	local x, y = numbers(a), numbers(b)
	for i = 1, math.max(#x, #y) do
		local p, q = x[i] or 0, y[i] or 0
		if p ~= q then
			return p > q
		end
	end
	return false
end

UpdateProgress("Checking...")
local body = {}
local easy = curl.easy()
easy:setopt_url(apiUrl)
easy:setopt(curl.OPT_USERAGENT, "Rusted Spike update check")
easy:setopt(curl.OPT_HTTPHEADER, { "Accept: application/vnd.github+json" })
easy:setopt(curl.OPT_FOLLOWLOCATION, 1)
if connectionProtocol then
	easy:setopt(curl.OPT_IPRESOLVE, connectionProtocol)
end
if proxyURL then
	easy:setopt(curl.OPT_PROXY, proxyURL)
end
if noSSL then
	easy:setopt(curl.OPT_SSL_VERIFYPEER, 0)
	easy:setopt(curl.OPT_SSL_VERIFYHOST, 0)
end
easy:setopt_writefunction(function(data)
	body[#body + 1] = data
	return true
end)
local _, err = easy:perform()
local code = easy:getinfo(curl.INFO_RESPONSE_CODE)
easy:close()
if err then
	return nil, "Could not reach GitHub: " .. err:msg()
end
if code == 404 then
	return nil, "No releases found at " .. apiUrl
elseif code ~= 200 then
	return nil, "GitHub returned HTTP " .. tostring(code)
end

local releases = json.decode(table.concat(body))
if type(releases) ~= "table" then
	return nil, "Unexpected response from GitHub"
end
local release
for _, r in ipairs(releases) do
	if type(r) == "table" and type(r.tag_name) == "string" and r.tag_name:sub(1, #prefix) == prefix
		and not r.draft and not r.prerelease and (not release or isNewer(r.tag_name, release.tag_name)) then
		release = r
	end
end
if not release or not isNewer(release.tag_name, current) then
	return "none"
end
__pobUpdateRelease(release.tag_name, type(release.html_url) == "string" and release.html_url or "",
	type(release.body) == "string" and release.body or "")
return "release"
