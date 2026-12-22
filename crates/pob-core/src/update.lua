-- Update check for runner builds (runner-only; PoB's files are untouched).
--
-- PoB's own updater (UpdateCheck.lua / UpdateApply.lua) downloads files from
-- upstream PoB and the Windows SimpleGraphic runtime, which a runner build must
-- never apply. This runs after Launch.lua defines `launch` and before OnInit:
--   * launch:CheckForUpdate checks the runner's GitHub releases instead, as the
--     same "UPDATE" subscript, so PoB's button, toasts and errors work as usual.
--     Only releases for this package's game count: the release marker
--     (rusted-spike.json, written by ci/package.py) names the game, its tag
--     prefix ("poe1-", "poe2-") and this package's tag.
--   * A newer release shows "Update Ready"; its popup shows the release notes
--     and opens the release page.
--   * PoB's first-run update (LoadModule("UpdateCheck")) is skipped.
-- PoB's dev mode (running from a git checkout) still turns checks off, and a
-- folder without a marker never checks: it did not come from a release.

local info = __pobRunnerInfo
__pobRunnerInfo = nil
if type(info) ~= "table" or type(launch) ~= "table" or type(launch.CheckForUpdate) ~= "function" then
	return
end

local marker
if info.marker then
	local ok, json = pcall(require, "dkjson")
	local decoded = ok and json.decode(info.marker)
	if type(decoded) == "table" and type(decoded.game) == "string" and type(decoded.tag) == "string"
		and type(decoded.repo) == "string" then
		marker = decoded
	else
		ConPrintf("Rusted Spike: ignoring an unreadable rusted-spike.json")
	end
end
local apiUrl = marker and ("https://api.github.com/repos/" .. (info.repo or marker.repo) .. "/releases?per_page=100")
local release

-- Called from the check subscript (through launch:OnSubCall).
function __pobUpdateRelease(tag, url, notes)
	release = { tag = tag, url = url, notes = notes }
end

function launch:CheckForUpdate(inBackground)
	if self.updateCheckRunning then
		return
	end
	self.lastUpdateCheck = GetTime()
	if not marker then
		self.updateMsg = "Not a Rusted Spike release: updates are not checked."
		return
	end
	self.updateCheckBackground = inBackground
	self.updateMsg = "Initialising..."
	self.updateProgress = "Checking..."
	local id = LaunchSubScript(info.checkScript, "", "ConPrintf,UpdateProgress,__pobUpdateRelease",
		apiUrl, marker.game .. "-", marker.tag, self.connectionProtocol, self.proxyURL, self.noSSL or false)
	if id then
		self.subScripts[id] = { type = "UPDATE" }
		self.updateCheckRunning = true
	end
end

local origApplyUpdate = launch.ApplyUpdate
function launch:ApplyUpdate(mode)
	if mode == "release" then
		if release and release.url ~= "" then
			OpenURL(release.url)
		end
		return
	end
	return origApplyUpdate(self, mode)
end

local rawLoadModule = LoadModule
function LoadModule(name, ...)
	if name == "UpdateCheck" then
		return "none"
	end
	return rawLoadModule(name, ...)
end

local function openReleasePopup(main)
	local lines = { { height = 20, "^7Rusted Spike " .. release.tag } }
	-- Release notes are GitHub markdown: drop comments, show headings larger,
	-- strip bold markers.
	local notes = release.notes:gsub("\r", ""):gsub("<!%-%-.-%-%->", "")
	for line in (notes .. "\n"):gmatch("([^\n]*)\n") do
		line = line:gsub("%*%*", "")
		local heading = line:match("^#+%s*(.*)")
		if heading then
			lines[#lines + 1] = { height = 8 }
			lines[#lines + 1] = { height = 18, "^7" .. heading }
		elseif line:match("%S") or (lines[#lines] and lines[#lines][1]) then
			lines[#lines + 1] = { height = 14, "^7" .. line:gsub("^%* ", "  - ") }
		end
	end
	local controls = {}
	controls.changeLog = new("TextListControl"):TextListControl(nil, { 0, 20, 780, 542 }, nil, lines)
	controls.open = new("ButtonControl"):ButtonControl(nil, { -80, 570, 140, 20 }, "Open release page", function()
		main:ClosePopup()
		launch:ApplyUpdate("release")
	end)
	controls.cancel = new("ButtonControl"):ButtonControl(nil, { 80, 570, 80, 20 }, "Cancel", function()
		main:ClosePopup()
	end)
	main:OpenPopup(800, 600, "Update Available", controls)
end

-- Once Main exists: show release notes in place of PoB's changelog popup, and
-- word the toast for a release (PoB's says an update was downloaded).
local hooked
__pobTicks[#__pobTicks + 1] = function()
	local main = launch.main
	if type(main) ~= "table" then
		return
	end
	if not hooked and type(main.OpenUpdatePopup) == "function" then
		hooked = true
		local origOpenUpdatePopup = main.OpenUpdatePopup
		main.OpenUpdatePopup = function(self, ...)
			if launch.updateAvailable == "release" and release then
				return openReleasePopup(self)
			end
			return origOpenUpdatePopup(self, ...)
		end
	end
	if launch.updateAvailable == "release" and release and not main.updateAvailableShown and ToastNotification then
		main.updateAvailableShown = true
		ToastNotification:Add(string.format("Update Available\nRusted Spike %s is out.\nClick Update Ready to see what changed.", release.tag))
	end
end
