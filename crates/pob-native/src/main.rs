//! `rusted-spike`: run Path of Building on Linux and Windows.
//!
//! ```text
//! rusted-spike [--root DIR] [--headless [--frames N]] [-- script args...]
//! ```

// A GUI app on Windows: no console window in release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod window;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use pob_core::{App, AppConfig, Platform, Request};

struct Options {
    root: Option<PathBuf>,
    headless: bool,
    frames: Option<u32>,
    size: (u32, u32),
    screenshot: Option<PathBuf>,
    scale: Option<f32>,
    exec: Vec<PathBuf>,
    script_args: Vec<String>,
}

fn usage() -> ! {
    eprintln!(
        "usage: rusted-spike [--root DIR] [--headless] [--frames N] [--size WxH] [--screenshot FILE] [--scale F] [--exec FILE.lua]... [-- script args...]\n\
         \n\
         --root DIR   Path of Building checkout (holds src/Launch.lua and runtime/).\n\
                      Default: searched upward from the current directory and the executable.\n\
         --headless   Run without a window (default 3 frames), then exit.\n\
         --frames N   Exit after N frames.\n\
         --screenshot FILE  With a window: save the last frame as PNG before exiting.\n\
         --scale F    Override the display scale factor (e.g. 2 for 200%).\n\
         --exec FILE  After startup and one frame, run FILE in the app's Lua state."
    );
    std::process::exit(2)
}

fn parse_args() -> Options {
    let mut o = Options { root: None, headless: false, frames: None, size: (1600, 900), screenshot: None, scale: None, exec: Vec::new(), script_args: Vec::new() };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--root" => o.root = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--headless" => o.headless = true,
            "--frames" => o.frames = Some(args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage())),
            "--exec" => o.exec.push(args.next().unwrap_or_else(|| usage()).into()),
            "--scale" => o.scale = Some(args.next().and_then(|n| n.parse().ok()).unwrap_or_else(|| usage())),
            "--screenshot" => o.screenshot = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--size" => {
                let s = args.next().unwrap_or_else(|| usage());
                let (w, h) = s.split_once('x').unwrap_or_else(|| usage());
                o.size = (w.parse().unwrap_or_else(|_| usage()), h.parse().unwrap_or_else(|_| usage()));
            }
            "--" => o.script_args.extend(args.by_ref()),
            "-h" | "--help" => usage(),
            _ => o.script_args.push(a),
        }
    }
    o
}

fn is_root(dir: &Path) -> bool {
    dir.join("src/Launch.lua").is_file() && dir.join("runtime").is_dir()
}

fn find_root(explicit: Option<PathBuf>) -> Result<PathBuf, String> {
    if let Some(r) = explicit {
        return if is_root(&r) { Ok(r) } else { Err(format!("{}: no src/Launch.lua and runtime/ here", r.display())) };
    }
    let mut starts = vec![std::env::current_dir().map_err(|e| e.to_string())?];
    if let Some(exe_dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        starts.push(exe_dir);
    }
    for start in starts {
        // A release has PoB next to the executable; a development checkout of
        // Rusted Spike keeps upstream PoB in PathOfBuilding/.
        for dir in start.ancestors() {
            for candidate in [dir.to_path_buf(), dir.join("PathOfBuilding")] {
                if is_root(&candidate) {
                    return Ok(candidate);
                }
            }
        }
    }
    Err("could not find a Path of Building checkout; pass --root".into())
}

/// What SimpleGraphic's GetUserPath returns; PoB adds "Path of Building/".
/// Windows: Documents, as SimpleGraphic. Elsewhere: the data directory
/// (Linux: $XDG_DATA_HOME or ~/.local/share).
fn user_dir() -> PathBuf {
    let dir = if cfg!(windows) { dirs::document_dir() } else { dirs::data_dir() };
    dir.unwrap_or_else(|| PathBuf::from("."))
}

pub fn make_config(root: &Path, args: Vec<String>) -> AppConfig {
    let root = pob_core::canonical_path(root).unwrap_or_else(|_| root.to_path_buf());
    let runtime = root.join("runtime");
    AppConfig {
        launch_script: root.join("src/Launch.lua"),
        font_dir: runtime.join("SimpleGraphic/Fonts"),
        runtime_path: runtime,
        user_path: user_dir(),
        args,
        image_threads: std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4)),
        screen_scale: 1.0,
        ui_zoom: crate::window::load_zoom().unwrap_or(1.0),
    }
}

pub fn open_url(url: &str) {
    use std::process::Command;
    let launched = if cfg!(windows) {
        // Not "cmd /c start": cmd would split the URL at each '&'.
        Command::new("rundll32").arg("url.dll,FileProtocolHandler").arg(url).spawn()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(url).spawn()
    } else {
        Command::new("xdg-open").arg(url).spawn()
    };
    if let Err(e) = launched {
        eprintln!("could not open {url}: {e}");
    }
}

/// Clipboard kept in memory, for headless runs.
struct HeadlessPlatform {
    clipboard: Option<String>,
}

impl Platform for HeadlessPlatform {
    fn get_clipboard(&mut self) -> Option<String> {
        self.clipboard.clone()
    }
    fn set_clipboard(&mut self, text: &str) {
        self.clipboard = Some(text.to_string());
    }
    fn open_url(&mut self, url: &str) {
        println!("[OpenURL] {url}");
    }
}

fn run_headless(cfg: AppConfig, frames: u32, size: (u32, u32), exec: &[PathBuf]) -> ExitCode {
    let mut app = match App::new(cfg, Box::new(HeadlessPlatform { clipboard: None })) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("startup failed: {e}");
            return ExitCode::FAILURE;
        }
    };
    if !exec.is_empty() {
        app.frame(size.0, size.1);
        for f in exec {
            // Resolve against the directory pob was started in; App::new changed the cwd.
            if let Err(e) = app.exec_file(f) {
                eprintln!("{e}");
                return ExitCode::FAILURE;
            }
        }
    }
    for n in 0..frames {
        let t = std::time::Instant::now();
        app.frame(size.0, size.1);
        let cmds = app.with_draw_cmds(|c| c.len());
        let _ = app.take_texture_updates();
        println!("[frame {n}] {cmds} quads in {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        for r in app.take_requests() {
            match r {
                Request::Exit => return ExitCode::SUCCESS,
                Request::SetTitle(t) => println!("[title] {t}"),
                _ => {}
            }
        }
    }
    if let Some(e) = app.last_error() {
        eprintln!("last error: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let opts = parse_args();
    let root = match find_root(opts.root) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut cfg = make_config(&root, opts.script_args);
    if let Some(s) = opts.scale {
        cfg.screen_scale = s;
    }
    let start_dir = std::env::current_dir().unwrap_or_default();
    let exec: Vec<PathBuf> = opts.exec.iter().map(|p| start_dir.join(p)).collect();
    if opts.headless {
        let frames = opts.frames.unwrap_or(if exec.is_empty() { 3 } else { 0 });
        run_headless(cfg, frames, opts.size, &exec)
    } else {
        match window::run(cfg, opts.frames, opts.screenshot, opts.scale, exec) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        }
    }
}
