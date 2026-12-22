//! Image handles and texture lifetime. Decoding happens here; the renderer only
//! receives `TexUpdate`s to apply to the GPU.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use crate::dds::{self, Dds, Format};
use crate::draw::TEX_WHITE;

#[derive(Clone, Copy, Debug, Default)]
pub struct TexFlags {
    pub clamp: bool,
    pub mipmap: bool,
    pub nearest: bool,
}

impl TexFlags {
    pub fn parse<'a>(flags: impl Iterator<Item = &'a str>) -> (Self, bool) {
        let mut f = TexFlags::default();
        let mut is_async = false;
        for flag in flags {
            match flag {
                "CLAMP" => f.clamp = true,
                "MIPMAP" => f.mipmap = true,
                "NEAREST" => f.nearest = true,
                "ASYNC" => is_async = true,
                _ => {}
            }
        }
        (f, is_async)
    }
}

pub enum TexUpdate {
    Create { id: u32, width: u32, height: u32, rgba: Vec<u8>, flags: TexFlags },
    /// A texture with its own mip chain (`levels[0]` is full size), possibly
    /// block-compressed. The renderer decodes it if the GPU cannot take `format`.
    CreateLevels { id: u32, width: u32, height: u32, format: Format, levels: Vec<Vec<u8>>, flags: TexFlags },
    Sub { id: u32, x: u32, y: u32, width: u32, height: u32, rgba: Vec<u8> },
    Delete { id: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Loading,
    Ready,
    Failed,
}

struct Entry {
    state: State,
    width: u32,
    height: u32,
    /// Texture-array layers; layer n (1-based) has texture id `id + n - 1`.
    layers: u32,
}

enum Pixels {
    Rgba(u32, u32, Vec<u8>),
    Dds(Dds),
}

struct Decoded {
    id: u32,
    result: Result<Pixels, String>,
    flags: TexFlags,
}

struct Job {
    id: u32,
    path: PathBuf,
    flags: TexFlags,
}

pub struct TextureStore {
    next_id: u32,
    entries: HashMap<u32, Entry>,
    updates: Vec<TexUpdate>,
    jobs: Option<Sender<Job>>,
    results: Receiver<Decoded>,
    result_tx: Sender<Decoded>,
    /// Ids whose Lua handle was collected or unloaded; drained every frame.
    released: Rc<RefCell<Vec<u32>>>,
}

pub fn decode_file(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let img = image::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let rgba = img.into_rgba8();
    Ok((rgba.width(), rgba.height(), rgba.into_raw()))
}

fn read_pixels(path: &Path) -> Result<Pixels, String> {
    if dds::is_dds(path) {
        dds::load(path).map(Pixels::Dds)
    } else {
        decode_file(path).map(|(w, h, rgba)| Pixels::Rgba(w, h, rgba))
    }
}

/// Width, height and layer count from the file header.
fn read_shape(path: &Path) -> Result<(u32, u32, u32), String> {
    if dds::is_dds(path) {
        dds::read_info(path).map(|i| (i.width, i.height, i.layers))
    } else {
        image::image_dimensions(path).map(|(w, h)| (w, h, 1)).map_err(|e| format!("{}: {e}", path.display()))
    }
}

impl TextureStore {
    pub fn new(worker_threads: usize) -> Self {
        let (result_tx, results) = channel::<Decoded>();
        let jobs = if worker_threads > 0 {
            let (tx, rx) = channel::<Job>();
            let rx = Arc::new(Mutex::new(rx));
            for n in 0..worker_threads {
                let rx = rx.clone();
                let out = result_tx.clone();
                std::thread::Builder::new()
                    .name(format!("pob-image-{n}"))
                    .spawn(move || {
                        loop {
                            let job = match rx.lock().unwrap().recv() {
                                Ok(j) => j,
                                Err(_) => return,
                            };
                            let result = read_pixels(&job.path);
                            if out.send(Decoded { id: job.id, result, flags: job.flags }).is_err() {
                                return;
                            }
                        }
                    })
                    .expect("spawn image worker");
            }
            Some(tx)
        } else {
            None
        };
        let mut store = Self {
            next_id: TEX_WHITE + 1,
            entries: HashMap::new(),
            updates: Vec::new(),
            jobs,
            results,
            result_tx,
            released: Rc::new(RefCell::new(Vec::new())),
        };
        store.updates.push(TexUpdate::Create {
            id: TEX_WHITE,
            width: 1,
            height: 1,
            rgba: vec![255; 4],
            flags: TexFlags { clamp: true, nearest: true, mipmap: false },
        });
        store
    }

    pub fn released_queue(&self) -> Rc<RefCell<Vec<u32>>> {
        self.released.clone()
    }

    /// Start loading an image. Returns its id, or None if the file cannot be used.
    pub fn load(&mut self, path: &Path, flags: TexFlags, is_async: bool) -> Option<u32> {
        let id = self.next_id;
        if is_async && self.jobs.is_some() {
            // Read the header now so ImageSize answers immediately, like SimpleGraphic.
            let (w, h, layers) = match read_shape(path) {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("image load failed: {e}");
                    return None;
                }
            };
            self.next_id += layers;
            self.entries.insert(id, Entry { state: State::Loading, width: w, height: h, layers });
            let job = Job { id, path: path.to_path_buf(), flags };
            if self.jobs.as_ref().unwrap().send(job).is_err() {
                let _ = self.result_tx.send(Decoded { id, result: Err("loader stopped".into()), flags });
            }
            Some(id)
        } else {
            let pixels = match read_pixels(path) {
                Ok(v) => v,
                Err(e) => {
                    log::warn!("image load failed: {e}");
                    return None;
                }
            };
            let layers = match &pixels {
                Pixels::Rgba(..) => 1,
                Pixels::Dds(d) => d.info.layers,
            };
            self.next_id += layers;
            self.entries.insert(id, Entry { state: State::Loading, width: 0, height: 0, layers });
            self.finish(id, pixels, flags);
            Some(id)
        }
    }

    pub fn unload(&mut self, id: u32) {
        if let Some(e) = self.entries.remove(&id) {
            for layer in 0..e.layers {
                self.updates.push(TexUpdate::Delete { id: id + layer });
            }
        }
    }

    /// Mark a decoded image ready and queue its upload.
    fn finish(&mut self, id: u32, pixels: Pixels, flags: TexFlags) {
        let Some(entry) = self.entries.get_mut(&id) else { return };
        entry.state = State::Ready;
        match pixels {
            Pixels::Rgba(w, h, rgba) => {
                (entry.width, entry.height) = (w, h);
                self.updates.push(TexUpdate::Create { id, width: w, height: h, rgba, flags });
            }
            Pixels::Dds(d) => {
                let info = d.info;
                (entry.width, entry.height) = (info.width, info.height);
                for (layer, levels) in d.levels.into_iter().enumerate() {
                    self.updates.push(TexUpdate::CreateLevels {
                        id: id + layer as u32,
                        width: info.width,
                        height: info.height,
                        format: info.format,
                        levels,
                        flags,
                    });
                }
            }
        }
    }

    /// The texture to draw for layer `stack` (1-based) of image `id`, if it is
    /// ready. Images that are not arrays ignore `stack`.
    pub fn layer(&self, id: u32, stack: u32) -> Option<u32> {
        if id == TEX_WHITE {
            return Some(id);
        }
        let e = self.entries.get(&id).filter(|e| e.state == State::Ready)?;
        if e.layers <= 1 {
            return Some(id);
        }
        let stack = stack.max(1);
        (stack <= e.layers).then(|| id + stack - 1)
    }

    /// Collect finished decodes and released handles. Call once per frame.
    pub fn poll(&mut self) {
        while let Ok(d) = self.results.try_recv() {
            match d.result {
                Ok(pixels) => self.finish(d.id, pixels, d.flags),
                Err(e) => {
                    log::warn!("image load failed: {e}");
                    if let Some(entry) = self.entries.get_mut(&d.id) {
                        entry.state = State::Failed;
                    }
                }
            }
        }
        let released: Vec<u32> = self.released.borrow_mut().drain(..).collect();
        for id in released {
            self.unload(id);
        }
    }

    pub fn is_ready(&self, id: u32) -> bool {
        id == TEX_WHITE || self.entries.get(&id).is_some_and(|e| e.state == State::Ready)
    }

    pub fn is_loading(&self, id: u32) -> bool {
        self.entries.get(&id).is_some_and(|e| e.state == State::Loading)
    }

    pub fn is_valid(&self, id: u32) -> bool {
        self.entries.get(&id).is_some_and(|e| e.state != State::Failed)
    }

    pub fn size(&self, id: u32) -> (u32, u32) {
        self.entries.get(&id).map_or((0, 0), |e| (e.width, e.height))
    }

    pub fn loading_count(&self) -> usize {
        self.entries.values().filter(|e| e.state == State::Loading).count()
    }

    pub fn push_update(&mut self, u: TexUpdate) {
        self.updates.push(u);
    }

    pub fn take_updates(&mut self) -> Vec<TexUpdate> {
        std::mem::take(&mut self.updates)
    }
}
