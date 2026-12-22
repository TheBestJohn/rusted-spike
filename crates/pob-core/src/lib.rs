//! A SimpleGraphic-compatible host for Path of Building's Lua code.
//!
//! The frontend owns the window and GPU. Each frame it feeds input to [`App`],
//! calls [`App::frame`], then draws [`App::with_draw_cmds`] after applying
//! [`App::take_texture_updates`] and acting on [`App::take_requests`].

pub mod dds;
pub mod draw;
pub mod escape;
pub mod filesearch;
#[cfg(unix)]
mod forkpool;
pub mod host;
pub mod luastate;
pub mod modules;
pub mod socket;
pub mod subscript;
pub mod text;
pub mod textures;
pub mod workers;

use std::path::PathBuf;

use mlua::{IntoLuaMulti, Lua, MultiValue, Value};

pub use draw::{DrawCmd, Rect, Vertex};
pub use host::{Paths, Platform, Request};
pub use textures::{TexFlags, TexUpdate};

use host::{HostState, call_callback};
use subscript::{SubMsg, to_multi};

#[derive(Clone, Debug)]
pub struct AppConfig {
    /// The launch script, normally src/Launch.lua.
    pub launch_script: PathBuf,
    pub runtime_path: PathBuf,
    pub user_path: PathBuf,
    /// SimpleGraphic font directory (runtime/SimpleGraphic/Fonts).
    pub font_dir: PathBuf,
    /// Arguments passed to the script as `...` and the global `arg`.
    pub args: Vec<String>,
    /// Image decoding threads; 0 decodes everything synchronously.
    pub image_threads: usize,
    /// Display scale factor (physical pixels per logical pixel).
    pub screen_scale: f32,
    /// Initial live UI zoom (1.0 = none).
    pub ui_zoom: f32,
}

pub struct App {
    lua: luastate::LuaState,
    last_error: Option<String>,
    /// Text shown briefly after a zoom change, and when to hide it.
    notice: Option<(String, std::time::Instant)>,
}

impl App {
    pub fn new(cfg: AppConfig, platform: Box<dyn Platform>) -> Result<Self, String> {
        let script_dir = cfg
            .launch_script
            .parent()
            .map(|p| p.to_path_buf())
            .ok_or("launch script has no parent directory")?;
        let script_dir = canonical_path(&script_dir).map_err(|e| format!("{}: {e}", script_dir.display()))?;
        // PoB opens Data/, TreeData/ etc. relative to the script directory.
        std::env::set_current_dir(&script_dir).map_err(|e| e.to_string())?;
        let paths = Paths { script: script_dir, runtime: cfg.runtime_path, user: cfg.user_path };

        // SAFETY: PoB is trusted application code and uses debug, jit and ffi.
        let lua = unsafe { luastate::LuaState::new() };
        let state = HostState {
            draw: Default::default(),
            textures: textures::TextureStore::new(cfg.image_threads),
            text: text::TextSystem::new(&cfg.font_dir)?,
            input: Default::default(),
            paths: paths.clone(),
            clear_color: [0.0, 0.0, 0.0, 1.0],
            requests: Vec::new(),
            platform,
            subs: Default::default(),
            dpi_scale_override: 0,
            screen_scale: if cfg.screen_scale > 0.0 { cfg.screen_scale } else { 1.0 },
            ui_zoom: if cfg.ui_zoom > 0.0 { cfg.ui_zoom } else { 1.0 },
        };
        lua.set_app_data(state);
        let init = || -> mlua::Result<()> {
            host::register_common(&lua, paths.clone())?;
            host::register_main(&lua)?;
            host::register_fast_draw(&lua)?;
            // Runner hooks add functions here; they run before and after each OnFrame.
            lua.globals().set("__pobTicks", lua.create_table()?)?;
            workers::register(&lua, paths.clone())?;
            let arg = lua.create_sequence_from(cfg.args.iter().cloned())?;
            arg.raw_set(0, cfg.launch_script.to_string_lossy().to_string())?;
            lua.globals().set("arg", arg)?;
            let mut code = std::fs::read(&cfg.launch_script).map_err(mlua::Error::external)?;
            // Like luaL_loadfile, ignore a leading '#' line (Launch.lua starts "#@ SimpleGraphic").
            if code.first() == Some(&b'#') {
                code.splice(0..0, *b"--");
            }
            let name = format!("@{}", cfg.launch_script.display());
            lua.load(code).set_name(name).call::<()>(cfg.args.clone().into_lua_multi(&lua)?)?;
            install_update_check(&lua, paths.script.parent().unwrap_or(&paths.script))?;
            Ok(())
        };
        init().map_err(|e| e.to_string())?;
        let mut app = Self { lua, last_error: None, notice: None };
        app.callback("OnInit", ());
        Ok(app)
    }

    fn state(&self) -> mlua::AppDataRefMut<'_, HostState> {
        self.lua.app_data_mut::<HostState>().expect("host state")
    }

    /// Run a callback, recording and printing any error instead of propagating it.
    fn callback(&mut self, name: &str, args: impl IntoLuaMulti) -> Option<MultiValue> {
        let result = args.into_lua_multi(&self.lua).and_then(|a| call_callback(&self.lua, name, a));
        match result {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("Error in {name}: {e}");
                if self.last_error.as_deref() != Some(msg.as_str()) {
                    eprintln!("{msg}");
                }
                self.last_error = Some(msg);
                None
            }
        }
    }

    /// Run a Lua file in the app's global environment (for benchmarks and tooling).
    pub fn exec_file(&mut self, path: &std::path::Path) -> Result<(), String> {
        let code = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        self.lua
            .load(code)
            .set_name(format!("@{}", path.display()))
            .exec()
            .map_err(|e| e.to_string())
    }

    /// Run the runner's hooks (`__pobTicks`), which install themselves once
    /// the PoB objects they wrap exist.
    fn hooks_tick(&self) {
        let Ok(ticks) = self.lua.globals().get::<mlua::Table>("__pobTicks") else { return };
        for tick in ticks.sequence_values::<mlua::Function>().flatten() {
            if let Err(e) = tick.call::<()>(()) {
                eprintln!("runner hook: {e}");
            }
        }
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Run one frame at the given framebuffer size.
    pub fn frame(&mut self, width: u32, height: u32) {
        {
            let mut s = self.state();
            s.textures.poll();
            let scale = s.effective_scale();
            s.draw.begin_frame(width, height, scale);
        }
        let msgs = self.state().subs.poll();
        for m in msgs {
            match m {
                SubMsg::Call { name, args } => {
                    let a = to_multi(&self.lua, &args).unwrap_or_default();
                    let mut full = MultiValue::new();
                    full.push_back(Value::String(self.lua.create_string(&name).expect("string")));
                    full.extend(a);
                    self.callback("OnSubCall", full);
                }
                SubMsg::Finished { id, rets } => {
                    let mut full = to_multi(&self.lua, &rets).unwrap_or_default();
                    full.push_front(Value::Integer(id as i64));
                    self.callback("OnSubFinished", full);
                }
                SubMsg::Error { id, err } => {
                    self.callback("OnSubError", (id, err));
                }
            }
        }
        self.hooks_tick();
        self.callback("OnFrame", ());
        // CalcsTab usually loads during a frame, so check again afterwards.
        self.hooks_tick();
        if let Some((msg, until)) = &self.notice {
            if std::time::Instant::now() < *until {
                let mut guard = self.state();
                let s = &mut *guard;
                s.draw.layer = i32::MAX;
                s.draw.sub = 0;
                s.draw.reset_viewport();
                let (vw, _) = s.draw.virtual_size();
                let font = text::font_index("VAR BOLD");
                let w = s.text.width(20.0, font, msg.as_bytes(), s.draw.scale) + 24.0;
                let x = (vw as f32 - w) / 2.0;
                s.draw.color = [0.0, 0.0, 0.0, 0.8];
                s.draw.rect(draw::TEX_WHITE, x, 40.0, w, 32.0, [0.0, 0.0, 1.0, 1.0], [0.0, 0.0, 0.0, 0.8]);
                s.draw.color = [1.0, 1.0, 1.0, 1.0];
                s.text.draw(&mut s.draw, &mut s.textures, x + 12.0, 46.0, text::Align::Left, 20.0, font, msg.as_bytes());
            } else {
                self.notice = None;
            }
        }
        if let Some(err) = self.last_error.clone() {
            let mut guard = self.state();
            let s = &mut *guard;
            s.draw.layer = i32::MAX;
            s.draw.reset_viewport();
            s.draw.color = [1.0, 0.3, 0.3, 1.0];
            let font = text::font_index("FIXED");
            s.text.draw(&mut s.draw, &mut s.textures, 4.0, 4.0, text::Align::Left, 16.0, font, err.as_bytes());
        }
        self.state().draw.finish();
    }

    /// Run `f` over this frame's draw commands, sorted into draw order.
    pub fn with_draw_cmds<R>(&self, f: impl FnOnce(&[DrawCmd]) -> R) -> R {
        f(&self.lua.app_data_ref::<HostState>().expect("host state").draw.cmds)
    }

    pub fn clear_color(&self) -> [f32; 4] {
        self.state().clear_color
    }

    pub fn take_texture_updates(&self) -> Vec<TexUpdate> {
        self.state().textures.take_updates()
    }

    pub fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut self.state().requests)
    }

    /// The display's scale factor (physical pixels per logical pixel).
    pub fn set_screen_scale(&self, scale: f32) {
        self.state().screen_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    }

    pub fn ui_zoom(&self) -> f32 {
        self.state().ui_zoom
    }

    /// Set the live UI zoom (clamped to 50%-300%) and show it briefly. Takes effect next frame.
    pub fn set_ui_zoom(&mut self, zoom: f32) -> f32 {
        let z = (zoom.clamp(0.5, 3.0) * 10.0).round() / 10.0;
        self.state().ui_zoom = z;
        let msg = format!("UI zoom {:.0}%", z * 100.0);
        self.notice = Some((msg, std::time::Instant::now() + std::time::Duration::from_millis(1200)));
        z
    }

    // ---- input

    /// Cursor position in physical pixels.
    pub fn set_cursor(&self, x: f32, y: f32) {
        self.state().input.cursor = (x, y);
    }

    pub fn key_down(&mut self, key: &str, double_click: bool) {
        self.state().input.keys_down.insert(key.to_string());
        self.callback("OnKeyDown", (key.to_string(), double_click));
    }

    pub fn key_up(&mut self, key: &str) {
        self.state().input.keys_down.remove(key);
        self.callback("OnKeyUp", key.to_string());
    }

    /// A wheel notch: SimpleGraphic reports it as a key release only.
    pub fn wheel(&mut self, up: bool) {
        self.callback("OnKeyUp", if up { "WHEELUP" } else { "WHEELDOWN" });
    }

    pub fn char_input(&mut self, c: char) {
        self.callback("OnChar", c.to_string());
    }

    /// Ask the script whether it may close (unsaved builds prompt here).
    pub fn can_exit(&mut self) -> bool {
        match self.callback("CanExit", ()) {
            Some(r) => !matches!(r.front(), Some(Value::Boolean(false))),
            None => true,
        }
    }

    pub fn shutdown(&mut self) {
        self.callback("OnExit", ());
    }
}

/// `std::fs::canonicalize`, minus Windows' verbatim prefix. Windows returns
/// `\\?\C:\...`, which breaks PoB twice over: Lua's package.path replaces every
/// `?` with the module name (`require "xml"` then looks in `\\xml\C:\...`), and
/// verbatim paths do not accept the `/` separators PoB appends.
pub fn canonical_path(path: &std::path::Path) -> std::io::Result<PathBuf> {
    let path = std::fs::canonicalize(path)?;
    if cfg!(windows) {
        if let Some(plain) = strip_verbatim(&path.to_string_lossy()) {
            return Ok(PathBuf::from(plain));
        }
    }
    Ok(path)
}

/// `\\?\C:\dir` -> `C:\dir`, `\\?\UNC\server\share` -> `\\server\share`;
/// None when `path` is not verbatim.
fn strip_verbatim(path: &str) -> Option<String> {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        Some(format!(r"\\{rest}"))
    } else {
        path.strip_prefix(r"\\?\").map(str::to_string)
    }
}

/// The release marker CI writes beside `src/` (ci/package.py): which game the
/// package is for and which release it came from, as JSON. A checkout has none.
pub const RELEASE_MARKER: &str = "rusted-spike.json";

/// Install the runner's update check. It reads the release marker in the
/// package root, the folder that holds `src/`; POB_UPDATE_REPO, when set, points
/// the check at another repository (for testing).
fn install_update_check(lua: &Lua, root: &std::path::Path) -> mlua::Result<()> {
    let info = lua.create_table()?;
    if let Ok(marker) = std::fs::read_to_string(root.join(RELEASE_MARKER)) {
        info.set("marker", marker)?;
    }
    if let Some(repo) = std::env::var("POB_UPDATE_REPO").ok().filter(|r| !r.is_empty()) {
        info.set("repo", repo)?;
    }
    info.set("checkScript", include_str!("update_check.lua"))?;
    lua.globals().set("__pobRunnerInfo", info)?;
    lua.load(include_str!("update.lua")).set_name("=update").exec()
}

#[cfg(test)]
mod tests {
    use super::strip_verbatim;

    #[test]
    fn strips_windows_verbatim_prefix() {
        assert_eq!(strip_verbatim(r"\\?\C:\Users\pob\src").as_deref(), Some(r"C:\Users\pob\src"));
        assert_eq!(strip_verbatim(r"\\?\UNC\nas\share\pob").as_deref(), Some(r"\\nas\share\pob"));
        assert_eq!(strip_verbatim(r"C:\Users\pob"), None);
        assert_eq!(strip_verbatim("/home/pob"), None);
    }
}
