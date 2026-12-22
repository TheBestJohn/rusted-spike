//! Windowed frontend: winit for the window and input, glutin for the GL context.

use std::ffi::CString;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

use glutin::config::{ConfigTemplateBuilder, GlConfig};
use glutin::context::{ContextApi, ContextAttributesBuilder, GlProfile, NotCurrentGlContext, PossiblyCurrentContext, Version};
use glutin::display::{GetGlDisplay, GlDisplay};
use glutin::surface::{GlSurface, Surface, SwapInterval, WindowSurface};
use glutin_winit::{DisplayBuilder, GlWindow};
use pob_core::{App, AppConfig, Platform, Request};
use pob_render::{Renderer, ShaderVersion};
use raw_window_handle::HasWindowHandle;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{Icon, Window, WindowId};

const DOUBLE_CLICK_TIME: Duration = Duration::from_millis(500);
const DOUBLE_CLICK_DIST: f64 = 4.0;

struct DesktopPlatform {
    clipboard: Option<arboard::Clipboard>,
}

impl Platform for DesktopPlatform {
    fn get_clipboard(&mut self) -> Option<String> {
        self.clipboard.as_mut()?.get_text().ok()
    }
    fn set_clipboard(&mut self, text: &str) {
        if let Some(cb) = self.clipboard.as_mut() {
            if let Err(e) = cb.set_text(text) {
                log::warn!("clipboard: {e}");
            }
        }
    }
    fn open_url(&mut self, url: &str) {
        crate::open_url(url);
    }
}

fn new_app(cfg: &AppConfig, scale: f64) -> Result<App, String> {
    let clipboard = arboard::Clipboard::new().map_err(|e| log::warn!("clipboard unavailable: {e}")).ok();
    let mut cfg = cfg.clone();
    cfg.screen_scale = scale as f32;
    App::new(cfg, Box::new(DesktopPlatform { clipboard }))
}

struct Gfx {
    window: Window,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
    renderer: Renderer,
}

struct Handler {
    cfg: AppConfig,
    app: Option<App>,
    gfx: Option<Gfx>,
    error: Option<String>,
    cursor: PhysicalPosition<f64>,
    last_click: Option<(Instant, PhysicalPosition<f64>, MouseButton)>,
    modifiers: winit::keyboard::ModifiersState,
    frames_done: u32,
    scale_override: Option<f32>,
    exit_after: Option<u32>,
    screenshot: Option<std::path::PathBuf>,
    /// Lua files to run after the first frame (--exec).
    exec: Vec<std::path::PathBuf>,
}

fn save_screenshot(gl: &glow::Context, w: u32, h: u32, path: &std::path::Path) -> Result<(), String> {
    use glow::HasContext;
    let mut px = vec![0u8; (w * h * 4) as usize];
    unsafe {
        gl.read_pixels(0, 0, w as i32, h as i32, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut px)));
    }
    let row = (w * 4) as usize;
    let flipped: Vec<u8> = px.chunks_exact(row).rev().flatten().copied().collect();
    let mut img = image::RgbaImage::from_raw(w, h, flipped).ok_or("bad framebuffer size")?;
    img.pixels_mut().for_each(|p| p[3] = 255);
    img.save(path).map_err(|e| e.to_string())
}

fn key_name(event: &KeyEvent) -> Option<String> {
    let named = |n: &str| Some(n.to_string());
    match event.key_without_modifiers() {
        Key::Named(k) => match k {
            NamedKey::Backspace => named("BACK"),
            NamedKey::Tab => named("TAB"),
            NamedKey::Enter => named("RETURN"),
            NamedKey::Escape => named("ESCAPE"),
            NamedKey::Shift => named("SHIFT"),
            NamedKey::Control => named("CTRL"),
            NamedKey::Alt => named("ALT"),
            NamedKey::Pause => named("PAUSE"),
            NamedKey::PageUp => named("PAGEUP"),
            NamedKey::PageDown => named("PAGEDOWN"),
            NamedKey::End => named("END"),
            NamedKey::Home => named("HOME"),
            NamedKey::PrintScreen => named("PRINTSCREEN"),
            NamedKey::Insert => named("INSERT"),
            NamedKey::Delete => named("DELETE"),
            NamedKey::ArrowUp => named("UP"),
            NamedKey::ArrowDown => named("DOWN"),
            NamedKey::ArrowLeft => named("LEFT"),
            NamedKey::ArrowRight => named("RIGHT"),
            NamedKey::NumLock => named("NUMLOCK"),
            NamedKey::ScrollLock => named("SCROLLLOCK"),
            NamedKey::Space => named(" "),
            NamedKey::F1 => named("F1"),
            NamedKey::F2 => named("F2"),
            NamedKey::F3 => named("F3"),
            NamedKey::F4 => named("F4"),
            NamedKey::F5 => named("F5"),
            NamedKey::F6 => named("F6"),
            NamedKey::F7 => named("F7"),
            NamedKey::F8 => named("F8"),
            NamedKey::F9 => named("F9"),
            NamedKey::F10 => named("F10"),
            NamedKey::F11 => named("F11"),
            NamedKey::F12 => named("F12"),
            NamedKey::F13 => named("F13"),
            NamedKey::F14 => named("F14"),
            NamedKey::F15 => named("F15"),
            _ => None,
        },
        Key::Character(s) => {
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Some(c.to_lowercase().collect()),
                _ => None,
            }
        }
        _ => None,
    }
}

fn zoom_file() -> Option<std::path::PathBuf> {
    // Linux: $XDG_CONFIG_HOME or ~/.config; Windows: %APPDATA%.
    Some(dirs::config_dir()?.join("rusted-spike/zoom"))
}

pub fn load_zoom() -> Option<f32> {
    std::fs::read_to_string(zoom_file()?).ok()?.trim().parse().ok().filter(|z: &f32| *z > 0.0)
}

fn save_zoom(z: f32) {
    let Some(path) = zoom_file() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&path, format!("{z}\n")) {
        log::warn!("could not save zoom to {}: {e}", path.display());
    }
}

fn button_name(b: MouseButton) -> Option<&'static str> {
    Some(match b {
        MouseButton::Left => "LEFTBUTTON",
        MouseButton::Right => "RIGHTBUTTON",
        MouseButton::Middle => "MIDDLEBUTTON",
        MouseButton::Back => "MOUSE4",
        MouseButton::Forward => "MOUSE5",
        _ => return None,
    })
}

/// Path of Building's icon, which release packages carry as rusted-spike.ico
/// beside `runtime/` (ci/peicon.py takes it from upstream's launcher).
fn window_icon(cfg: &AppConfig) -> Option<Icon> {
    let path = cfg.runtime_path.parent()?.join("rusted-spike.ico");
    if !path.is_file() {
        return None;
    }
    // The ICO decoder picks the largest image in the file.
    let img = match image::open(&path) {
        Ok(img) => img.into_rgba8(),
        Err(e) => {
            log::warn!("{}: {e}", path.display());
            return None;
        }
    };
    let (w, h) = img.dimensions();
    Icon::from_rgba(img.into_raw(), w, h).map_err(|e| log::warn!("{}: {e}", path.display())).ok()
}

fn create_gfx(el: &ActiveEventLoop, cfg: &AppConfig) -> Result<Gfx, String> {
    let attrs = Window::default_attributes()
        .with_title("Path of Building")
        .with_window_icon(window_icon(cfg))
        .with_inner_size(LogicalSize::new(1440.0, 900.0))
        .with_min_inner_size(LogicalSize::new(800.0, 600.0));
    let template = ConfigTemplateBuilder::new().with_alpha_size(8);
    let (window, gl_config) = DisplayBuilder::new()
        .with_window_attributes(Some(attrs))
        .build(el, template, |configs| configs.max_by_key(|c| c.num_samples()).expect("no GL config"))
        .map_err(|e| format!("could not create window: {e}"))?;
    let window = window.ok_or("no window created")?;
    let raw = window.window_handle().map_err(|e| e.to_string())?.as_raw();
    let display = gl_config.display();

    let gl33 = ContextAttributesBuilder::new()
        .with_profile(GlProfile::Core)
        .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
        .build(Some(raw));
    let gles3 = ContextAttributesBuilder::new().with_context_api(ContextApi::Gles(Some(Version::new(3, 0)))).build(Some(raw));
    let (not_current, version) = unsafe {
        match display.create_context(&gl_config, &gl33) {
            Ok(c) => (c, ShaderVersion::Gl33),
            Err(_) => (
                display.create_context(&gl_config, &gles3).map_err(|e| format!("no GL 3.3 or GLES 3.0 context: {e}"))?,
                ShaderVersion::Gles30,
            ),
        }
    };
    let surface_attrs = window.build_surface_attributes(Default::default()).map_err(|e| e.to_string())?;
    let surface = unsafe { display.create_window_surface(&gl_config, &surface_attrs) }.map_err(|e| e.to_string())?;
    let context = not_current.make_current(&surface).map_err(|e| e.to_string())?;
    if let Err(e) = surface.set_swap_interval(&context, SwapInterval::Wait(NonZeroU32::new(1).unwrap())) {
        log::warn!("vsync unavailable: {e}");
    }
    let gl = unsafe {
        glow::Context::from_loader_function(|s| {
            let s = CString::new(s).expect("GL symbol name");
            display.get_proc_address(&s)
        })
    };
    let renderer = unsafe { Renderer::new(gl, version)? };
    Ok(Gfx { window, surface, context, renderer })
}

impl Handler {
    /// Ctrl+Shift zoom: +1 / -1 steps of 10%, 0 resets. Returns true if handled.
    fn zoom(&mut self, step: i32) -> bool {
        let Some(app) = self.app.as_mut() else { return false };
        let z = if step == 0 { 1.0 } else { app.ui_zoom() + step as f32 * 0.1 };
        let z = app.set_ui_zoom(z);
        save_zoom(z);
        true
    }

    fn zoom_hotkeys(&self) -> bool {
        self.modifiers.control_key() && self.modifiers.shift_key()
    }

    fn fail(&mut self, el: &ActiveEventLoop, e: String) {
        self.error = Some(e);
        el.exit();
    }

    fn handle_requests(&mut self, el: &ActiveEventLoop) {
        let Some(app) = self.app.as_mut() else { return };
        for r in app.take_requests() {
            match r {
                Request::SetTitle(t) => {
                    if let Some(g) = &self.gfx {
                        g.window.set_title(&t);
                    }
                }
                Request::ShowCursor(show) => {
                    if let Some(g) = &self.gfx {
                        g.window.set_cursor_visible(show);
                    }
                }
                Request::SetCursorPos(x, y) => {
                    if let Some(g) = &self.gfx {
                        let _ = g.window.set_cursor_position(PhysicalPosition::new(x as f64, y as f64));
                    }
                }
                Request::Exit => {
                    app.shutdown();
                    el.exit();
                    return;
                }
                Request::Restart => {
                    app.shutdown();
                    self.app = None;
                    if let Some(g) = &mut self.gfx {
                        g.renderer.clear_textures();
                    }
                    let scale = self.scale_override.map(f64::from).or(self.gfx.as_ref().map(|g| g.window.scale_factor())).unwrap_or(1.0);
                    match new_app(&self.cfg, scale) {
                        Ok(a) => self.app = Some(a),
                        Err(e) => return self.fail(el, format!("restart failed: {e}")),
                    }
                    return;
                }
            }
        }
    }

    fn redraw(&mut self, el: &ActiveEventLoop) {
        let (Some(app), Some(g)) = (self.app.as_mut(), self.gfx.as_mut()) else { return };
        let size = g.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        app.frame(size.width, size.height);
        g.renderer.apply(app.take_texture_updates());
        let clear = app.clear_color();
        app.with_draw_cmds(|cmds| g.renderer.render(size.width, size.height, clear, cmds));
        self.frames_done += 1;
        if self.frames_done == 1 {
            for f in std::mem::take(&mut self.exec) {
                if let Err(e) = app.exec_file(&f) {
                    eprintln!("{e}");
                }
            }
        }
        let last = self.exit_after.is_some_and(|n| self.frames_done >= n);
        if last {
            if let Some(path) = &self.screenshot {
                match save_screenshot(g.renderer.gl(), size.width, size.height, path) {
                    Ok(()) => println!("saved {}", path.display()),
                    Err(e) => eprintln!("screenshot failed: {e}"),
                }
            }
        }
        if let Err(e) = g.surface.swap_buffers(&g.context) {
            log::warn!("swap failed: {e}");
        }
        if last {
            app.shutdown();
            el.exit();
            return;
        }
        self.handle_requests(el);
    }
}

impl ApplicationHandler for Handler {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        match create_gfx(el, &self.cfg) {
            Ok(g) => self.gfx = Some(g),
            Err(e) => return self.fail(el, e),
        }
        let scale = self.scale_override.map(f64::from).or(self.gfx.as_ref().map(|g| g.window.scale_factor())).unwrap_or(1.0);
        match new_app(&self.cfg, scale) {
            Ok(a) => self.app = Some(a),
            Err(e) => return self.fail(el, format!("startup failed: {e}")),
        }
        self.handle_requests(el);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                let can_exit = self.app.as_mut().is_none_or(|a| a.can_exit());
                if can_exit {
                    if let Some(a) = self.app.as_mut() {
                        a.shutdown();
                    }
                    el.exit();
                }
            }
            WindowEvent::Resized(size) => {
                if let Some(g) = &self.gfx {
                    if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
                        g.surface.resize(&g.context, w, h);
                    }
                }
            }
            WindowEvent::RedrawRequested => self.redraw(el),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if let (Some(a), None) = (&self.app, self.scale_override) {
                    a.set_screen_scale(scale_factor as f32);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = position;
                if let Some(a) = &self.app {
                    a.set_cursor(position.x as f32, position.y as f32);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let (Some(app), Some(name)) = (self.app.as_mut(), button_name(button)) else { return };
                match state {
                    ElementState::Pressed => {
                        let now = Instant::now();
                        let double = self.last_click.is_some_and(|(t, p, b)| {
                            b == button
                                && now - t < DOUBLE_CLICK_TIME
                                && (p.x - self.cursor.x).abs() <= DOUBLE_CLICK_DIST
                                && (p.y - self.cursor.y).abs() <= DOUBLE_CLICK_DIST
                        });
                        self.last_click = if double { None } else { Some((now, self.cursor, button)) };
                        app.key_down(name, double);
                    }
                    ElementState::Released => app.key_up(name),
                }
            }
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y as f64,
                    MouseScrollDelta::PixelDelta(p) => p.y / 40.0,
                };
                if self.zoom_hotkeys() && dy != 0.0 {
                    self.zoom(if dy > 0.0 { 1 } else { -1 });
                    return;
                }
                let Some(app) = self.app.as_mut() else { return };
                if dy != 0.0 {
                    let notches = dy.abs().round().max(1.0) as u32;
                    for _ in 0..notches {
                        app.wheel(dy > 0.0);
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if self.zoom_hotkeys() && event.state == ElementState::Pressed {
                    let step = match event.key_without_modifiers() {
                        Key::Character(c) if c == "=" || c == "+" => Some(1),
                        Key::Character(c) if c == "-" || c == "_" => Some(-1),
                        Key::Character(c) if c == "0" || c == ")" => Some(0),
                        _ => None,
                    };
                    if let Some(step) = step {
                        self.zoom(step);
                        return;
                    }
                }
                let Some(app) = self.app.as_mut() else { return };
                if let Some(name) = key_name(&event) {
                    match event.state {
                        ElementState::Pressed => app.key_down(&name, false),
                        ElementState::Released => app.key_up(&name),
                    }
                }
                if event.state == ElementState::Pressed {
                    if let Some(text) = &event.text {
                        for c in text.chars().filter(|c| !c.is_control()) {
                            app.char_input(c);
                        }
                    }
                }
                self.handle_requests(el);
            }
            WindowEvent::Focused(false) => {
                // Releases that happen while unfocused are never seen; drop held keys.
                if let Some(app) = self.app.as_mut() {
                    for k in ["CTRL", "SHIFT", "ALT", "LEFTBUTTON", "RIGHTBUTTON", "MIDDLEBUTTON"] {
                        app.key_up(k);
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _el: &ActiveEventLoop) {
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }
}

pub fn run(
    cfg: AppConfig,
    exit_after: Option<u32>,
    screenshot: Option<std::path::PathBuf>,
    scale_override: Option<f32>,
    exec: Vec<std::path::PathBuf>,
) -> Result<(), String> {
    let el = EventLoop::new().map_err(|e| e.to_string())?;
    el.set_control_flow(ControlFlow::Poll);
    let exit_after = exit_after.or(screenshot.as_ref().map(|_| 30));
    let mut h = Handler {
        cfg,
        app: None,
        gfx: None,
        error: None,
        cursor: PhysicalPosition::new(0.0, 0.0),
        last_click: None,
        modifiers: Default::default(),
        frames_done: 0,
        exit_after,
        screenshot,
        scale_override,
        exec,
    };
    el.run_app(&mut h).map_err(|e| e.to_string())?;
    // Drop GL objects while the context is still alive.
    drop(h.app.take());
    drop(h.gfx.take());
    h.error.map_or(Ok(()), Err)
}
