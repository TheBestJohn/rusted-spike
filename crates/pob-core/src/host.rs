//! The SimpleGraphic API as Lua globals.

use std::cell::RefCell;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Instant;

use mlua::{Lua, MultiValue, Table, UserData, UserDataMethods, Value, Variadic};

use crate::draw::{DrawState, TEX_WHITE};
use crate::escape;
use crate::filesearch::FileSearch;
use crate::subscript::{SVal, SubScripts};
use crate::text::{Align, TextSystem, font_index};
use crate::textures::{TexFlags, TextureStore};

const REG_MAIN: &str = "pob.mainObject";
const REG_CALLBACKS: &str = "pob.callbacks";

#[derive(Clone, Debug)]
pub struct Paths {
    /// Directory holding the launch script (src/).
    pub script: PathBuf,
    /// Directory holding runtime files (runtime/, with lua/ inside).
    pub runtime: PathBuf,
    /// Per-user data directory.
    pub user: PathBuf,
}

/// Window/OS services the frontend provides synchronously.
pub trait Platform {
    fn get_clipboard(&mut self) -> Option<String>;
    fn set_clipboard(&mut self, text: &str);
    fn open_url(&mut self, url: &str);
}

/// Requests the frontend handles after each frame.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    SetTitle(String),
    ShowCursor(bool),
    SetCursorPos(f32, f32),
    Exit,
    Restart,
}

#[derive(Default)]
pub struct InputState {
    pub keys_down: std::collections::HashSet<String>,
    pub cursor: (f32, f32),
}

pub struct HostState {
    pub draw: DrawState,
    pub textures: TextureStore,
    pub text: TextSystem,
    pub input: InputState,
    pub paths: Paths,
    pub clear_color: [f32; 4],
    pub requests: Vec<Request>,
    pub platform: Box<dyn Platform>,
    pub subs: SubScripts,
    /// UI scaling override percentage from PoB's options; 0 means use the system scale.
    pub dpi_scale_override: i32,
    /// The display's scale factor, from the frontend.
    pub screen_scale: f32,
    /// Live UI zoom from the runner (Ctrl+Shift +/-), on top of everything else.
    pub ui_zoom: f32,
}

impl HostState {
    /// Physical pixels per virtual unit, as GetScreenScale reports it.
    pub fn effective_scale(&self) -> f32 {
        let base = if self.dpi_scale_override > 0 { self.dpi_scale_override as f32 / 100.0 } else { self.screen_scale };
        base * self.ui_zoom
    }
}

fn st(lua: &Lua) -> mlua::AppDataRefMut<'_, HostState> {
    lua.app_data_mut::<HostState>().expect("host state missing")
}

fn time_origin() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

fn path_str(p: &std::path::Path) -> String {
    p.to_string_lossy().trim_end_matches('/').to_string()
}

/// Inflate zlib- or gzip-wrapped DEFLATE data (detected from the header).
pub fn inflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let r = if data.starts_with(&[0x1f, 0x8b]) {
        flate2::read::MultiGzDecoder::new(data).read_to_end(&mut out)
    } else {
        flate2::read::ZlibDecoder::new(data).read_to_end(&mut out)
    };
    r.map(|_| out).map_err(|e| e.to_string())
}

pub fn deflate(data: &[u8], gzip: bool) -> Vec<u8> {
    let level = flate2::Compression::best();
    if gzip {
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), level);
        enc.write_all(data).expect("in-memory write");
        enc.finish().expect("in-memory write")
    } else {
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), level);
        enc.write_all(data).expect("in-memory write");
        enc.finish().expect("in-memory write")
    }
}

/// Functions with no frame/window state: available in the main state and in subscripts.
pub fn register_common(lua: &Lua, paths: Paths) -> mlua::Result<()> {
    time_origin();
    let g = lua.globals();

    let p = paths.clone();
    g.set("GetScriptPath", lua.create_function(move |_, ()| Ok(path_str(&p.script)))?)?;
    let p = paths.clone();
    g.set("GetRuntimePath", lua.create_function(move |_, ()| Ok(path_str(&p.runtime)))?)?;
    let p = paths.clone();
    g.set("GetUserPath", lua.create_function(move |_, ()| Ok(path_str(&p.user)))?)?;
    g.set(
        "GetWorkDir",
        lua.create_function(|_, ()| Ok(std::env::current_dir().map(|d| path_str(&d)).unwrap_or_default()))?,
    )?;
    g.set("SetWorkDir", lua.create_function(|_, dir: String| Ok(std::env::set_current_dir(dir).is_ok()))?)?;
    g.set(
        "MakeDir",
        lua.create_function(|_, dir: String| match std::fs::create_dir_all(&dir) {
            Ok(()) => Ok((Some(true), None)),
            Err(e) => Ok((None, Some(e.to_string()))),
        })?,
    )?;
    g.set(
        "RemoveDir",
        lua.create_function(|_, (dir, recursive): (String, Option<bool>)| {
            let r = if recursive.unwrap_or(false) { std::fs::remove_dir_all(&dir) } else { std::fs::remove_dir(&dir) };
            match r {
                Ok(()) => Ok((true, None)),
                Err(e) => Ok((false, Some(e.to_string()))),
            }
        })?,
    )?;
    g.set("GetTime", lua.create_function(|_, ()| Ok(time_origin().elapsed().as_millis() as f64))?)?;
    g.set(
        "Inflate",
        lua.create_function(|lua, data: mlua::LuaString| match inflate(&data.as_bytes()) {
            Ok(out) => Ok((Some(lua.create_string(out)?), None)),
            Err(e) => Ok((None, Some(e))),
        })?,
    )?;
    g.set(
        "Deflate",
        lua.create_function(|lua, (data, gzip): (mlua::LuaString, Option<bool>)| {
            lua.create_string(deflate(&data.as_bytes(), gzip.unwrap_or(false)))
        })?,
    )?;
    g.set(
        "NewFileSearch",
        lua.create_function(|lua, (spec, dirs): (String, Option<bool>)| match FileSearch::new(&spec, dirs.unwrap_or(false)) {
            Some(fs) => Ok(Value::UserData(lua.create_userdata(fs)?)),
            None => Ok(Value::Nil),
        })?,
    )?;
    g.set(
        "__hostPrint",
        lua.create_function(|_, s: mlua::LuaString| {
            println!("{}", String::from_utf8_lossy(&s.as_bytes()));
            Ok(())
        })?,
    )?;

    // Module search path: script dir, then runtime/lua, as SimpleGraphic sets it.
    let package: Table = g.get("package")?;
    let rt = path_str(&paths.runtime);
    let sc = path_str(&paths.script);
    package.set("path", format!("{sc}/?.lua;{sc}/?/init.lua;{rt}/lua/?.lua;{rt}/lua/?/init.lua;./?.lua"))?;
    package.set("cpath", "")?;
    crate::modules::register(lua)?;

    lua.load(include_str!("prelude.lua")).set_name("=prelude").exec()?;
    Ok(())
}

pub struct ImageHandle {
    id: Option<u32>,
    released: Rc<RefCell<Vec<u32>>>,
}

impl ImageHandle {
    fn release(&mut self) {
        if let Some(id) = self.id.take() {
            self.released.borrow_mut().push(id);
        }
    }
}

impl Drop for ImageHandle {
    fn drop(&mut self) {
        self.release();
    }
}

impl UserData for ImageHandle {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method_mut("Load", |lua, this, (file, flags): (String, MultiValue)| {
            this.release();
            // Callers forward `...`, which may hold nils; only strings are flags.
            let flags: Vec<String> = flags
                .iter()
                .filter_map(|v| if let Value::String(s) = v { Some(s.to_string_lossy()) } else { None })
                .collect();
            let (tf, is_async) = TexFlags::parse(flags.iter().map(|s| s.as_str()));
            let mut s = st(lua);
            let path = PathBuf::from(&file);
            this.id = s.textures.load(&path, tf, is_async);
            Ok(())
        });
        m.add_method_mut("Unload", |_, this, ()| {
            this.release();
            Ok(())
        });
        m.add_method("IsValid", |lua, this, ()| Ok(this.id.is_some_and(|id| st(lua).textures.is_valid(id))));
        m.add_method("IsLoading", |lua, this, ()| Ok(this.id.is_some_and(|id| st(lua).textures.is_loading(id))));
        m.add_method("SetLoadingPriority", |_, _, _: MultiValue| Ok(()));
        m.add_method("ImageSize", |lua, this, ()| Ok(this.id.map_or((0, 0), |id| st(lua).textures.size(id))));
        // Texture id for the FFI drawing path (fastdraw.lua); nil when nothing is loaded.
        m.add_method("GetId", |_, this, ()| Ok(this.id));
    }
}

/// The texture to draw: the handle's image, or its layer `stack` (1-based) when
/// it is a texture array. None when it is not ready to draw.
fn image_id(lua: &Lua, v: &Value, stack: u32) -> mlua::Result<Option<u32>> {
    match v {
        Value::Nil => Ok(Some(TEX_WHITE)),
        Value::UserData(ud) => {
            let h = ud.borrow::<ImageHandle>()?;
            Ok(h.id.and_then(|id| st(lua).textures.layer(id, stack)))
        }
        _ => Err(mlua::Error::runtime("expected image handle or nil")),
    }
}

fn coerce_bytes(lua: &Lua, v: Value) -> mlua::Result<Vec<u8>> {
    Ok(lua.coerce_string(v)?.map(|s| s.as_bytes().to_vec()).unwrap_or_default())
}

fn num(v: Option<&Value>) -> Option<f32> {
    match v {
        Some(Value::Integer(i)) => Some(*i as f32),
        Some(Value::Number(n)) => Some(*n as f32),
        _ => None,
    }
}

/// Functions that touch the frame, window, or input state.
pub fn register_main(lua: &Lua) -> mlua::Result<()> {
    let g = lua.globals();
    lua.set_named_registry_value(REG_CALLBACKS, lua.create_table()?)?;

    // ---- callbacks
    g.set(
        "SetMainObject",
        lua.create_function(|lua, obj: Value| lua.set_named_registry_value(REG_MAIN, obj))?,
    )?;
    g.set("GetMainObject", lua.create_function(|lua, ()| lua.named_registry_value::<Value>(REG_MAIN))?)?;
    g.set(
        "SetCallback",
        lua.create_function(|lua, (name, f): (String, Value)| {
            lua.named_registry_value::<Table>(REG_CALLBACKS)?.set(name, f)
        })?,
    )?;
    g.set(
        "GetCallback",
        lua.create_function(|lua, name: String| lua.named_registry_value::<Table>(REG_CALLBACKS)?.get::<Value>(name))?,
    )?;

    // ---- rendering
    g.set("RenderInit", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
    g.set(
        "GetScreenSize",
        lua.create_function(|lua, ()| {
            let s = st(lua);
            Ok((s.draw.screen.0, s.draw.screen.1))
        })?,
    )?;
    g.set("GetScreenScale", lua.create_function(|lua, ()| Ok(st(lua).effective_scale()))?)?;
    g.set(
        "GetDPIScaleOverridePercent",
        lua.create_function(|lua, ()| Ok(st(lua).dpi_scale_override))?,
    )?;
    g.set(
        "SetDPIScaleOverridePercent",
        lua.create_function(|lua, p: Option<i32>| {
            st(lua).dpi_scale_override = p.unwrap_or(0).max(0);
            Ok(())
        })?,
    )?;
    g.set(
        "SetClearColor",
        lua.create_function(|lua, (r, gr, b, a): (f32, f32, f32, Option<f32>)| {
            st(lua).clear_color = [r, gr, b, a.unwrap_or(1.0)];
            Ok(())
        })?,
    )?;
    g.set(
        "SetDrawLayer",
        lua.create_function(|lua, (layer, sub): (Option<i32>, Option<i32>)| {
            let mut s = st(lua);
            if let Some(l) = layer {
                s.draw.layer = l;
            }
            s.draw.sub = sub.unwrap_or(0);
            Ok(())
        })?,
    )?;
    g.set(
        "GetDrawLayer",
        lua.create_function(|lua, ()| {
            let s = st(lua);
            Ok((s.draw.layer, s.draw.sub))
        })?,
    )?;
    g.set(
        "SetViewport",
        lua.create_function(|lua, a: Variadic<f32>| {
            let mut s = st(lua);
            if a.len() >= 4 {
                s.draw.viewport = crate::draw::Rect { x: a[0] as i32, y: a[1] as i32, w: a[2] as i32, h: a[3] as i32 };
            } else {
                s.draw.reset_viewport();
            }
            Ok(())
        })?,
    )?;
    g.set(
        "SetDrawColor",
        lua.create_function(|lua, a: MultiValue| {
            let mut s = st(lua);
            match a.front() {
                Some(Value::String(esc)) => {
                    let b = esc.as_bytes();
                    if let Some((c, _)) = escape::escape_at(&b, 0) {
                        s.draw.color = [c[0], c[1], c[2], 1.0];
                    }
                }
                _ => {
                    let r = num(a.get(0)).unwrap_or(1.0);
                    let gr = num(a.get(1)).unwrap_or(1.0);
                    let b = num(a.get(2)).unwrap_or(1.0);
                    let al = num(a.get(3)).unwrap_or(1.0);
                    s.draw.color = [r, gr, b, al];
                }
            }
            Ok(())
        })?,
    )?;
    g.set(
        "GetDrawColor",
        lua.create_function(|lua, ()| {
            let [r, gr, b, a] = st(lua).draw.color;
            Ok((r, gr, b, a))
        })?,
    )?;
    // Only alpha blending is used by PoB.
    g.set("SetBlendMode", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
    g.set(
        "DrawImage",
        lua.create_function(|lua, a: MultiValue| {
            let n = |i: usize| num(a.get(i));
            let (Some(x), Some(y), Some(w), Some(h)) = (n(1), n(2), n(3), n(4)) else {
                return Err(mlua::Error::runtime("DrawImage: expected left, top, width, height"));
            };
            // Texture coordinates and/or a stack index (then an unused mask) may follow.
            let (tc, stack) = match (n(5), n(6), n(7), n(8)) {
                (Some(l), Some(t), Some(r), Some(b)) => ([l, t, r, b], n(9)),
                _ => ([0.0, 0.0, 1.0, 1.0], n(5)),
            };
            let stack = stack.unwrap_or(1.0) as u32;
            let Some(tex) = image_id(lua, a.get(0).unwrap_or(&Value::Nil), stack)? else { return Ok(()) };
            let mut s = st(lua);
            let color = s.draw.color;
            s.draw.rect(tex, x, y, w, h, tc, color);
            Ok(())
        })?,
    )?;
    g.set(
        "DrawImageQuad",
        lua.create_function(|lua, a: MultiValue| {
            let n = |i: usize| num(a.get(i)).unwrap_or(0.0);
            let pts = [[n(1), n(2)], [n(3), n(4)], [n(5), n(6)], [n(7), n(8)]];
            let (uvs, stack) = if num(a.get(16)).is_some() {
                ([[n(9), n(10)], [n(11), n(12)], [n(13), n(14)], [n(15), n(16)]], num(a.get(17)))
            } else {
                ([[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], num(a.get(9)))
            };
            let stack = stack.unwrap_or(1.0) as u32;
            let Some(tex) = image_id(lua, a.get(0).unwrap_or(&Value::Nil), stack)? else { return Ok(()) };
            let mut s = st(lua);
            let color = s.draw.color;
            s.draw.quad(tex, pts, uvs, color);
            Ok(())
        })?,
    )?;
    g.set(
        "DrawString",
        lua.create_function(|lua, (left, top, align, height, font, text): (f32, f32, Option<String>, f32, Option<String>, Value)| {
            let text = coerce_bytes(lua, text)?;
            let mut guard = st(lua);
            let s = &mut *guard;
            s.text.draw(
                &mut s.draw,
                &mut s.textures,
                left,
                top,
                Align::from_name(align.as_deref().unwrap_or("LEFT")),
                height,
                font_index(font.as_deref().unwrap_or("VAR")),
                &text,
            );
            Ok(())
        })?,
    )?;
    g.set(
        "DrawStringWidth",
        lua.create_function(|lua, (height, font, text): (f32, Option<String>, Value)| {
            let text = coerce_bytes(lua, text)?;
            let s = st(lua);
            Ok(s.text.width(height, font_index(font.as_deref().unwrap_or("VAR")), &text, s.effective_scale()))
        })?,
    )?;
    g.set(
        "DrawStringCursorIndex",
        lua.create_function(|lua, (height, font, text, cx, cy): (f32, Option<String>, Value, f32, f32)| {
            let text = coerce_bytes(lua, text)?;
            let s = st(lua);
            let font = font_index(font.as_deref().unwrap_or("VAR"));
            Ok(s.text.cursor_index(height, font, &text, cx, cy, s.effective_scale()))
        })?,
    )?;
    g.set(
        "StripEscapes",
        lua.create_function(|lua, text: Value| {
            let text = coerce_bytes(lua, text)?;
            lua.create_string(escape::strip(&text))
        })?,
    )?;
    g.set("GetAsyncCount", lua.create_function(|lua, ()| Ok(st(lua).textures.loading_count()))?)?;
    g.set(
        "NewImageHandle",
        lua.create_function(|lua, ()| {
            let released = st(lua).textures.released_queue();
            lua.create_userdata(ImageHandle { id: None, released })
        })?,
    )?;

    // ---- window, input, OS
    g.set(
        "SetWindowTitle",
        lua.create_function(|lua, t: String| {
            st(lua).requests.push(Request::SetTitle(t));
            Ok(())
        })?,
    )?;
    g.set(
        "GetCursorPos",
        lua.create_function(|lua, ()| {
            let s = st(lua);
            let (x, y) = s.input.cursor;
            let k = s.effective_scale();
            Ok(((x / k).floor() as i32, (y / k).floor() as i32))
        })?,
    )?;
    g.set(
        "SetCursorPos",
        lua.create_function(|lua, (x, y): (f32, f32)| {
            let mut s = st(lua);
            let k = s.effective_scale();
            s.requests.push(Request::SetCursorPos(x * k, y * k));
            Ok(())
        })?,
    )?;
    g.set(
        "ShowCursor",
        lua.create_function(|lua, show: bool| {
            st(lua).requests.push(Request::ShowCursor(show));
            Ok(())
        })?,
    )?;
    g.set("IsKeyDown", lua.create_function(|lua, key: String| Ok(st(lua).input.keys_down.contains(&key)))?)?;
    g.set(
        "Copy",
        lua.create_function(|lua, text: Value| {
            let text = coerce_bytes(lua, text)?;
            st(lua).platform.set_clipboard(&String::from_utf8_lossy(&text));
            Ok(())
        })?,
    )?;
    g.set("Paste", lua.create_function(|lua, ()| Ok(st(lua).platform.get_clipboard()))?)?;
    g.set(
        "OpenURL",
        lua.create_function(|lua, url: String| {
            st(lua).platform.open_url(&url);
            Ok(())
        })?,
    )?;
    g.set(
        "SpawnProcess",
        lua.create_function(|_, (cmd, args): (String, Option<String>)| {
            let mut c = std::process::Command::new(cmd);
            if let Some(a) = args {
                c.args(a.split_whitespace());
            }
            Ok(c.spawn().is_ok())
        })?,
    )?;
    g.set("SetForeground", lua.create_function(|_, ()| Ok(()))?)?;
    g.set("SetProfiling", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
    g.set("TakeScreenshot", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
    g.set("GetCloudProvider", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
    g.set(
        "Restart",
        lua.create_function(|lua, ()| {
            st(lua).requests.push(Request::Restart);
            Ok(())
        })?,
    )?;
    g.set(
        "Exit",
        lua.create_function(|lua, msg: Option<String>| {
            if let Some(m) = msg {
                eprintln!("{m}");
            }
            st(lua).requests.push(Request::Exit);
            Ok(())
        })?,
    )?;

    // ---- subscripts
    g.set(
        "LaunchSubScript",
        lua.create_function(|lua, a: MultiValue| {
            let mut it = a.into_iter();
            let script = match it.next() {
                Some(Value::String(s)) => s.as_bytes().to_vec(),
                _ => return Err(mlua::Error::runtime("LaunchSubScript: expected script text")),
            };
            // The function list names host functions to copy; every common one is always present.
            let _funcs = it.next();
            let subs = match it.next() {
                Some(Value::String(s)) => s
                    .to_str()?
                    .split(',')
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty())
                    .collect(),
                _ => Vec::new(),
            };
            let args: Vec<SVal> = it.map(|v| SVal::from_lua(&v)).collect();
            let mut guard = st(lua);
            let s = &mut *guard;
            Ok(s.subs.launch(s.paths.clone(), script, subs, args))
        })?,
    )?;
    g.set(
        "AbortSubScript",
        lua.create_function(|lua, id: u32| {
            st(lua).subs.abort(id);
            Ok(())
        })?,
    )?;
    g.set("IsSubScriptRunning", lua.create_function(|lua, id: u32| Ok(st(lua).subs.is_running(id)))?)?;
    Ok(())
}

// ---- FFI drawing path (see fastdraw.lua)

thread_local! {
    /// The main Lua state on this thread, for the FFI drawing functions.
    static FFI_LUA: RefCell<Option<mlua::WeakLua>> = const { RefCell::new(None) };
}

/// Run `f` on the host state if it is available and not already borrowed.
fn with_ffi_state(f: impl FnOnce(&mut HostState)) {
    FFI_LUA.with(|cell| {
        let Some(lua) = cell.borrow().as_ref().and_then(|w| w.try_upgrade()) else { return };
        if let Ok(Some(mut s)) = lua.try_app_data_mut::<HostState>() {
            f(&mut s);
        }
    });
}

#[allow(clippy::too_many_arguments)]
extern "C" fn ffi_draw_image(tex: u32, stack: u32, x: f32, y: f32, w: f32, h: f32, l: f32, t: f32, r: f32, b: f32) {
    with_ffi_state(|s| {
        if let Some(tex) = s.textures.layer(tex, stack) {
            let color = s.draw.color;
            s.draw.rect(tex, x, y, w, h, [l, t, r, b], color);
        }
    });
}

#[allow(clippy::too_many_arguments)]
extern "C" fn ffi_draw_quad(
    tex: u32,
    stack: u32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    x3: f32,
    y3: f32,
    x4: f32,
    y4: f32,
    s1: f32,
    t1: f32,
    s2: f32,
    t2: f32,
    s3: f32,
    t3: f32,
    s4: f32,
    t4: f32,
) {
    with_ffi_state(|s| {
        if let Some(tex) = s.textures.layer(tex, stack) {
            let color = s.draw.color;
            s.draw.quad(tex, [[x1, y1], [x2, y2], [x3, y3], [x4, y4]], [[s1, t1], [s2, t2], [s3, t3], [s4, t4]], color);
        }
    });
}

/// SetDrawLayer: `has_layer` is 0 when Lua passed nil, which keeps the current layer.
extern "C" fn ffi_set_layer(has_layer: i32, layer: i32, sub: i32) {
    with_ffi_state(|s| {
        if has_layer != 0 {
            s.draw.layer = layer;
        }
        s.draw.sub = sub;
    });
}

extern "C" fn ffi_set_color(r: f32, g: f32, b: f32, a: f32) {
    with_ffi_state(|s| s.draw.color = [r, g, b, a]);
}

/// Install the FFI drawing path, unless POB_NO_FFI is set or ffi is unavailable.
pub fn register_fast_draw(lua: &Lua) -> mlua::Result<()> {
    if std::env::var_os("POB_NO_FFI").is_some() {
        return Ok(());
    }
    FFI_LUA.with(|cell| *cell.borrow_mut() = Some(lua.weak()));
    let ptr = |p: *const ()| Value::LightUserData(mlua::LightUserData(p as *mut std::ffi::c_void));
    let fns = lua.create_table()?;
    fns.set("drawImage", ptr(ffi_draw_image as *const ()))?;
    fns.set("drawQuad", ptr(ffi_draw_quad as *const ()))?;
    fns.set("setColor", ptr(ffi_set_color as *const ()))?;
    fns.set("setLayer", ptr(ffi_set_layer as *const ()))?;
    lua.globals().set("__pobFFI", fns)?;
    lua.load(include_str!("fastdraw.lua")).set_name("=fastdraw").exec()
}

/// Call a host callback: a SetCallback function if registered, else the main
/// object's method with the object as `self`. Returns None if neither exists.
pub fn call_callback(lua: &Lua, name: &str, args: MultiValue) -> mlua::Result<Option<MultiValue>> {
    let cbs: Table = lua.named_registry_value(REG_CALLBACKS)?;
    if let Value::Function(f) = cbs.get::<Value>(name)? {
        return f.call(args).map(Some);
    }
    let main: Value = lua.named_registry_value(REG_MAIN)?;
    if let Value::Table(t) = &main {
        if let Value::Function(f) = t.get::<Value>(name)? {
            let mut full = args;
            full.push_front(main.clone());
            return f.call(full).map(Some);
        }
    }
    Ok(None)
}
