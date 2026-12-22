//! A pool of background Lua states running PoB headless, used to precompute
//! node power in parallel (see power.lua and power_worker.lua).
//!
//! Each worker boots PoB through upstream's HeadlessWrapper.lua, then loops:
//! take a job from the shared queue; if the job belongs to a newer generation
//! than the build it has loaded, load that generation's build first (and report
//! a baseline so the main state can check the worker agrees with it); run the
//! job; send the result. Starting a new generation drops queued older jobs.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use mlua::{Function, Lua, Table, UserData, UserDataMethods, Value};

use crate::host::{Paths, register_common};

/// Plain Lua data that can cross between Lua states.
#[derive(Clone, Debug)]
pub enum Data {
    Nil,
    Bool(bool),
    Int(i64),
    Num(f64),
    Str(Vec<u8>),
    Table(Vec<(Data, Data)>),
}

const MAX_DEPTH: usize = 12;

impl Data {
    /// Deep-copy a value. Functions, userdata and threads become nil; a table
    /// seen again on the current path (a cycle) becomes nil.
    pub fn from_lua(v: &Value) -> Data {
        fn go(v: &Value, depth: usize, path: &mut HashSet<usize>) -> Data {
            match v {
                Value::Boolean(b) => Data::Bool(*b),
                Value::Integer(i) => Data::Int(*i),
                Value::Number(n) => Data::Num(*n),
                Value::String(s) => Data::Str(s.as_bytes().to_vec()),
                Value::Table(t) if depth < MAX_DEPTH => {
                    let ptr = t.to_pointer() as usize;
                    if !path.insert(ptr) {
                        return Data::Nil;
                    }
                    let mut out = Vec::new();
                    for (k, v) in t.pairs::<Value, Value>().flatten() {
                        let k = go(&k, depth + 1, path);
                        if matches!(k, Data::Nil) {
                            continue;
                        }
                        let v = go(&v, depth + 1, path);
                        if !matches!(v, Data::Nil) {
                            out.push((k, v));
                        }
                    }
                    path.remove(&ptr);
                    Data::Table(out)
                }
                _ => Data::Nil,
            }
        }
        go(v, 0, &mut HashSet::new())
    }

    pub fn to_lua(&self, lua: &Lua) -> mlua::Result<Value> {
        Ok(match self {
            Data::Nil => Value::Nil,
            Data::Bool(b) => Value::Boolean(*b),
            Data::Int(i) => Value::Integer(*i),
            Data::Num(n) => Value::Number(*n),
            Data::Str(s) => Value::String(lua.create_string(s)?),
            Data::Table(entries) => {
                let t = lua.create_table_with_capacity(0, entries.len())?;
                for (k, v) in entries {
                    t.raw_set(k.to_lua(lua)?, v.to_lua(lua)?)?;
                }
                Value::Table(t)
            }
        })
    }
}

impl Data {
    /// Append a compact binary encoding (for sending between processes).
    pub fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Data::Nil => out.push(0),
            Data::Bool(b) => out.extend([1, *b as u8]),
            Data::Int(i) => {
                out.push(2);
                out.extend(i.to_le_bytes());
            }
            Data::Num(n) => {
                out.push(3);
                out.extend(n.to_le_bytes());
            }
            Data::Str(s) => {
                out.push(4);
                out.extend((s.len() as u32).to_le_bytes());
                out.extend(s);
            }
            Data::Table(entries) => {
                out.push(5);
                out.extend((entries.len() as u32).to_le_bytes());
                for (k, v) in entries {
                    k.encode(out);
                    v.encode(out);
                }
            }
        }
    }

    /// Decode one value from the front of `buf`, advancing it.
    pub fn decode(buf: &mut &[u8]) -> Option<Data> {
        fn take<'a>(buf: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
            if buf.len() < n {
                return None;
            }
            let (a, b) = buf.split_at(n);
            *buf = b;
            Some(a)
        }
        let tag = take(buf, 1)?[0];
        Some(match tag {
            0 => Data::Nil,
            1 => Data::Bool(take(buf, 1)?[0] != 0),
            2 => Data::Int(i64::from_le_bytes(take(buf, 8)?.try_into().ok()?)),
            3 => Data::Num(f64::from_le_bytes(take(buf, 8)?.try_into().ok()?)),
            4 => {
                let n = u32::from_le_bytes(take(buf, 4)?.try_into().ok()?) as usize;
                Data::Str(take(buf, n)?.to_vec())
            }
            5 => {
                let n = u32::from_le_bytes(take(buf, 4)?.try_into().ok()?) as usize;
                let mut entries = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    let k = Data::decode(buf)?;
                    let v = Data::decode(buf)?;
                    entries.push((k, v));
                }
                Data::Table(entries)
            }
            _ => return None,
        })
    }
}

enum Reply {
    Ready,
    Failed { worker: usize, err: String },
    Setup { worker: usize, generation: u64, summary: Data },
    Result { generation: u64, key: Vec<u8>, data: Data },
    Error { generation: u64, key: Vec<u8>, err: String },
}

struct Job {
    generation: u64,
    key: Vec<u8>,
    data: Data,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<VecDeque<Job>>,
    wake: Condvar,
    /// The current generation and its setup data (the build to load).
    setup: Mutex<(u64, Option<Arc<Data>>)>,
    generation: AtomicU64,
    shutdown: AtomicBool,
    alive: AtomicUsize,
}

pub struct WorkerPool {
    paths: Paths,
    shared: Arc<Shared>,
    tx: Sender<Reply>,
    rx: Receiver<Reply>,
    started: usize,
    ready: usize,
    failed: usize,
}

impl WorkerPool {
    pub fn new(paths: Paths) -> Self {
        let (tx, rx) = channel();
        Self { paths, shared: Arc::default(), tx, rx, started: 0, ready: 0, failed: 0 }
    }

    fn start(&mut self, count: usize, boot: &'static str) {
        while self.started < count {
            let worker = self.started;
            self.started += 1;
            self.shared.alive.fetch_add(1, Ordering::SeqCst);
            let (paths, shared, tx) = (self.paths.clone(), self.shared.clone(), self.tx.clone());
            let spawned = std::thread::Builder::new()
                .name(format!("pob-power-{worker}"))
                .stack_size(16 << 20)
                .spawn(move || {
                    run_worker(worker, &paths, &shared, &tx, boot);
                    shared.alive.fetch_sub(1, Ordering::SeqCst);
                });
            if let Err(e) = spawned {
                self.shared.alive.fetch_sub(1, Ordering::SeqCst);
                let _ = self.tx.send(Reply::Failed { worker, err: e.to_string() });
            }
        }
    }

    /// Start a new generation: replace queued work with `jobs` for the build in `setup`.
    fn begin(&self, setup: Data, jobs: Vec<(Vec<u8>, Data)>) -> u64 {
        let generation = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        *self.shared.setup.lock().unwrap() = (generation, Some(Arc::new(setup)));
        let mut q = self.shared.queue.lock().unwrap();
        q.clear();
        q.extend(jobs.into_iter().map(|(key, data)| Job { generation, key, data }));
        drop(q);
        self.shared.wake.notify_all();
        generation
    }

    fn cancel(&self) {
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        self.shared.queue.lock().unwrap().clear();
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        self.shared.queue.lock().unwrap().clear();
        self.shared.wake.notify_all();
    }
}

fn run_worker(worker: usize, paths: &Paths, shared: &Shared, tx: &Sender<Reply>, boot: &str) {
    // SAFETY: PoB is trusted application code and needs debug/jit/ffi, as in the main state.
    let lua = unsafe { crate::luastate::LuaState::new() };
    let booted = (|| -> mlua::Result<(Function, Function)> {
        register_common(&lua, paths.clone())?;
        load_power_jobs(&lua)?;
        lua.load(boot).set_name("=power_worker").exec()?;
        let g = lua.globals();
        Ok((g.get("__pobApplySetup")?, g.get("__pobRunJob")?))
    })();
    let (apply_setup, run_job) = match booted {
        Ok(f) => f,
        Err(e) => {
            let _ = tx.send(Reply::Failed { worker, err: e.to_string() });
            return;
        }
    };
    let _ = tx.send(Reply::Ready);
    let mut loaded: u64 = 0;
    // A build that failed to load is not retried for each of its jobs.
    let mut failed_gen: u64 = 0;
    loop {
        let job = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if shared.shutdown.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(j) = q.pop_front() {
                    break j;
                }
                q = shared.wake.wait(q).unwrap();
            }
        };
        if job.generation != shared.generation.load(Ordering::SeqCst) {
            continue;
        }
        if failed_gen == job.generation {
            let _ = tx.send(Reply::Error { generation: job.generation, key: job.key, err: "build failed to load".into() });
            continue;
        }
        if loaded != job.generation {
            let setup = {
                let s = shared.setup.lock().unwrap();
                if s.0 != job.generation {
                    continue;
                }
                s.1.clone()
            };
            let Some(setup) = setup else { continue };
            let summary = setup.to_lua(&lua).and_then(|s| apply_setup.call::<Value>(s));
            match summary {
                Ok(v) => {
                    loaded = job.generation;
                    let _ = tx.send(Reply::Setup { worker, generation: job.generation, summary: Data::from_lua(&v) });
                }
                Err(e) => {
                    failed_gen = job.generation;
                    let _ = tx.send(Reply::Error { generation: job.generation, key: job.key, err: format!("setup: {e}") });
                    continue;
                }
            }
        }
        // The job returns its output and, optionally, the key it computed for it.
        let result = job.data.to_lua(&lua).and_then(|d| run_job.call::<(Value, Option<mlua::LuaString>)>(d));
        let reply = match result {
            Ok((v, key)) => Reply::Result {
                generation: job.generation,
                key: key.map_or(job.key, |k| k.as_bytes().to_vec()),
                data: Data::from_lua(&v),
            },
            Err(e) => Reply::Error { generation: job.generation, key: job.key, err: e.to_string() },
        };
        if tx.send(reply).is_err() {
            return;
        }
    }
}

fn bytes(lua: &Lua, b: &[u8]) -> mlua::Result<Value> {
    Ok(Value::String(lua.create_string(b)?))
}

impl UserData for WorkerPool {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // pool:start(n): make sure n workers exist. Returns ready, failed, started counts.
        m.add_method_mut("start", |_, this, n: usize| {
            this.start(n, include_str!("power_worker.lua"));
            Ok((this.ready, this.failed, this.started))
        });
        m.add_method("status", |_, this, ()| {
            Ok((this.ready, this.failed, this.shared.alive.load(Ordering::SeqCst)))
        });
        // pool:begin(setup, jobs): jobs is an array of { key = string, job = table }. Returns the generation.
        m.add_method("begin", |_, this, (setup, jobs): (Value, Table)| {
            let mut list = Vec::new();
            for entry in jobs.sequence_values::<Table>() {
                let entry = entry?;
                let key: mlua::LuaString = entry.get("key")?;
                list.push((key.as_bytes().to_vec(), Data::from_lua(&entry.get::<Value>("job")?)));
            }
            Ok(this.begin(Data::from_lua(&setup), list))
        });
        m.add_method("cancel", |_, this, ()| {
            this.cancel();
            Ok(())
        });
        // pool:poll(waitMs): replies since the last poll, waiting up to waitMs for the first.
        m.add_method_mut("poll", |lua, this, wait_ms: Option<u64>| {
            let out = lua.create_table()?;
            let mut first = match wait_ms {
                Some(ms) if ms > 0 => this.rx.recv_timeout(Duration::from_millis(ms)).ok(),
                _ => None,
            };
            loop {
                let reply = match first.take() {
                    Some(r) => r,
                    None => match this.rx.try_recv() {
                        Ok(r) => r,
                        Err(_) => break,
                    },
                };
                let t = lua.create_table()?;
                match reply {
                    Reply::Ready => {
                        this.ready += 1;
                        continue;
                    }
                    Reply::Failed { worker, err } => {
                        this.failed += 1;
                        t.set("type", "failed")?;
                        t.set("worker", worker)?;
                        t.set("err", err)?;
                    }
                    Reply::Setup { worker, generation, summary } => {
                        t.set("type", "setup")?;
                        t.set("worker", worker)?;
                        t.set("gen", generation)?;
                        t.set("data", summary.to_lua(lua)?)?;
                    }
                    Reply::Result { generation, key, data } => {
                        t.set("type", "result")?;
                        t.set("gen", generation)?;
                        t.set("key", bytes(lua, &key)?)?;
                        t.set("data", data.to_lua(lua)?)?;
                    }
                    Reply::Error { generation, key, err } => {
                        t.set("type", "error")?;
                        t.set("gen", generation)?;
                        t.set("key", bytes(lua, &key)?)?;
                        t.set("err", err)?;
                    }
                }
                out.raw_push(t)?;
            }
            Ok(out)
        });
    }
}

/// The node-power job code shared by workers and forked processes, as `__pobPowerJobs`.
fn load_power_jobs(lua: &Lua) -> mlua::Result<()> {
    let jobs: Table = lua.load(include_str!("power_jobs.lua")).set_name("=power_jobs").eval()?;
    lua.globals().set("__pobPowerJobs", jobs)
}

/// Install `__pobWorkers` and the node-power hook in the main state, unless
/// POB_POWER_WORKERS=0, or memory is too short for one worker. The pool
/// starts no threads until a build is opened.
pub fn register(lua: &Lua, paths: Paths) -> mlua::Result<()> {
    // Fork copies of the main process where there is fork(), unless POB_POWER_FORK=0.
    #[cfg(unix)]
    let fork = std::env::var("POB_POWER_FORK").map_or(true, |v| v.trim() != "0");
    #[cfg(not(unix))]
    let fork = false;
    let count = match std::env::var("POB_POWER_WORKERS") {
        Ok(v) => v.trim().parse::<usize>().unwrap_or(0),
        Err(_) if fork => default_forks(),
        Err(_) => default_workers(),
    };
    if count == 0 {
        match available_mb() {
            Some(mb) if std::env::var_os("POB_POWER_WORKERS").is_none() => {
                log::info!("parallel node power off: {mb} MB of memory available")
            }
            _ => log::info!("parallel node power off"),
        }
        return Ok(());
    }
    if fork {
        #[cfg(unix)]
        crate::forkpool::register(lua)?;
        log::info!("parallel node power: {count} forked processes");
    } else {
        lua.globals().set("__pobWorkers", WorkerPool::new(paths))?;
        log::info!("parallel node power: {count} worker threads");
    }
    lua.globals().set("__pobWorkerCount", count)?;
    load_power_jobs(lua)?;
    lua.load(include_str!("power.lua")).set_name("=power").exec()
}

/// Each worker holds a full PoB (data, tree, build): about 650 MB of RSS measured.
const WORKER_MB: u64 = 700;
/// Left free for the main state, which peaks near 1.6 GB, and the rest of the system.
const RESERVE_MB: u64 = 2048;

/// One fewer than the CPU count (the UI keeps a core), at most 6, and no more
/// than available memory allows. Past 4-6 workers the gain is small, since
/// loading the build into each worker costs the same however many there are.
pub fn default_workers() -> usize {
    let cpus = std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1).clamp(1, 6));
    match available_mb() {
        Some(mb) => cpus.min((mb.saturating_sub(RESERVE_MB) / WORKER_MB) as usize),
        None => cpus.min(4),
    }
}

/// Forked children share the parent's memory, and together they hold about
/// 3 GB of uncollected garbage at the end of a run, however many there are
/// (measured on the spec builds). So: one fewer than the CPU count, at most 12,
/// or none when that much memory is not free.
#[cfg(unix)]
const FORK_RUN_MB: u64 = 3072;

#[cfg(unix)]
fn default_forks() -> usize {
    let cpus = std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1).clamp(1, 12));
    match available_mb() {
        Some(mb) if mb < RESERVE_MB + FORK_RUN_MB => 0,
        _ => cpus,
    }
}
#[cfg(not(unix))]
fn default_forks() -> usize {
    0
}

/// Memory available to start new processes or threads without swapping:
/// MemAvailable from /proc/meminfo on Linux, ullAvailPhys from
/// GlobalMemoryStatusEx on Windows (both count reclaimable cache). None elsewhere.
#[cfg(not(windows))]
fn available_mb() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

#[cfg(windows)]
fn available_mb() -> Option<u64> {
    // MEMORYSTATUSEX, from sysinfoapi.h.
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    // SAFETY: status is a correctly sized MEMORYSTATUSEX with length set, as the call requires.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    Some(status.avail_phys / (1024 * 1024))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_round_trip() {
        let d = Data::Table(vec![
            (Data::Str(b"x".to_vec()), Data::Num(1.5)),
            (Data::Int(3), Data::Table(vec![(Data::Bool(true), Data::Str(vec![0, 255]))])),
        ]);
        let mut buf = Vec::new();
        d.encode(&mut buf);
        let mut rest = &buf[..];
        let back = Data::decode(&mut rest).unwrap();
        assert!(rest.is_empty());
        assert_eq!(format!("{d:?}"), format!("{back:?}"));
    }

    #[test]
    fn deep_copy_round_trip() {
        let a = Lua::new();
        let v: Value = a
            .load(r#"local t = { x = 1.5, n = 3, s = "hi", sub = { 1, 2, { deep = true } }, f = print }
                     t.self = t
                     return t"#)
            .eval()
            .unwrap();
        let d = Data::from_lua(&v);
        let b = Lua::new();
        b.globals().set("t", d.to_lua(&b).unwrap()).unwrap();
        b.load(r#"assert(t.x == 1.5 and t.n == 3 and t.s == "hi")
                   assert(t.sub[3].deep == true and #t.sub == 3)
                   assert(t.f == nil and t.self == nil)"#)
            .exec()
            .unwrap();
    }
}
