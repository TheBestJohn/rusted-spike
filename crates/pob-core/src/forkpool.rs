//! Node power in forked copies of the main process (Unix only; see power.lua).
//!
//! `fork()` gives each child the main Lua state as it is at that moment: PoB,
//! its data and the calculated build, shared copy-on-write with the parent.
//! Nothing is booted or loaded again, and the child's state is the parent's,
//! so results need no cross-checking beyond what power.lua samples.
//!
//! The child runs Lua code only, then `_exit`s: it must not touch the window,
//! GL, or anything another thread of the parent owned, since only the forking
//! thread exists in a child. Jobs are numbered 1..=n; children take the next
//! number from a counter in shared memory, so faster children take more.
//! Results go back over one pipe per child, read by a thread in the parent.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use mlua::{Lua, UserData, UserDataMethods, Value};

use crate::workers::Data;

const FRAME_RESULT: u8 = 0;
const FRAME_ERROR: u8 = 1;
const FRAME_STATS: u8 = 2;

enum Reply {
    Result { generation: u64, key: Vec<u8>, data: Data },
    Error { generation: u64, key: Vec<u8>, err: String },
    /// A child exited; `dirty_kb` is the memory it did not share with the parent.
    Done { generation: u64, child: usize, ok: bool, dirty_kb: Option<u64> },
}

/// State inside a child process.
struct Child {
    out: File,
    counter: *const AtomicUsize,
    jobs: usize,
}

pub struct ForkPool {
    generation: u64,
    pids: Vec<libc::pid_t>,
    tx: Sender<Reply>,
    rx: Receiver<Reply>,
    child: Option<Child>,
}

impl ForkPool {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Self { generation: 0, pids: Vec::new(), tx, rx, child: None }
    }

    /// Kill the children of the current generation.
    fn cancel(&mut self) {
        for pid in self.pids.drain(..) {
            // SAFETY: plain syscall on a pid this process forked; the reader
            // thread reaps it.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }

    /// Fork `n` children for `jobs` jobs. Returns 0 in the parent, and the
    /// child's number (1..=n) in each child.
    fn fork(&mut self, n: usize, jobs: usize) -> mlua::Result<usize> {
        self.cancel();
        self.generation += 1;
        let generation = self.generation;
        // SAFETY: anonymous shared mapping for one counter, checked below.
        let counter = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                std::mem::size_of::<AtomicUsize>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if counter == libc::MAP_FAILED {
            return Err(mlua::Error::runtime("mmap failed"));
        }
        let counter = counter as *const AtomicUsize;
        // SAFETY: the mapping is zeroed, which is a valid AtomicUsize.
        unsafe { (*counter).store(0, Ordering::SeqCst) };
        for index in 1..=n {
            let mut fds = [0; 2];
            // SAFETY: fds has room for the two descriptors.
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                break;
            }
            // SAFETY: fork; the child only runs Lua and then _exits.
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                // Child: keep the write end; the parent's other children and
                // threads do not exist here.
                // SAFETY: closing our copy of the read end; fds[1] becomes owned by File.
                unsafe { libc::close(fds[0]) };
                self.pids.clear();
                self.child = Some(Child { out: unsafe { File::from_raw_fd(fds[1]) }, counter, jobs });
                return Ok(index);
            }
            // SAFETY: the parent does not write; later children must not inherit it.
            unsafe { libc::close(fds[1]) };
            if pid < 0 {
                unsafe { libc::close(fds[0]) };
                break;
            }
            self.pids.push(pid);
            // SAFETY: fds[0] is a fresh descriptor owned by this File from now on.
            let pipe = unsafe { File::from_raw_fd(fds[0]) };
            let tx = self.tx.clone();
            std::thread::Builder::new()
                .name(format!("pob-fork-{index}"))
                .spawn(move || read_child(pipe, pid, index, generation, tx))
                .map_err(mlua::Error::external)?;
        }
        // The children have their own mapping now.
        // SAFETY: unmapping the region mapped above, in the parent only.
        unsafe { libc::munmap(counter as *mut libc::c_void, std::mem::size_of::<AtomicUsize>()) };
        Ok(0)
    }

    fn child(&mut self) -> mlua::Result<&mut Child> {
        self.child.as_mut().ok_or_else(|| mlua::Error::runtime("not in a forked child"))
    }
}

fn read_child(mut pipe: File, pid: libc::pid_t, child: usize, generation: u64, tx: Sender<Reply>) {
    let mut dirty_kb = None;
    let mut len = [0u8; 4];
    while pipe.read_exact(&mut len).is_ok() {
        let mut frame = vec![0; u32::from_le_bytes(len) as usize];
        if pipe.read_exact(&mut frame).is_err() {
            break;
        }
        let Some((&kind, mut rest)) = frame.split_first() else { break };
        let reply = match kind {
            FRAME_STATS => {
                dirty_kb = rest.get(..8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
                continue;
            }
            FRAME_RESULT | FRAME_ERROR => {
                let Some(Data::Str(key)) = Data::decode(&mut rest) else { break };
                let Some(data) = Data::decode(&mut rest) else { break };
                if kind == FRAME_RESULT {
                    Reply::Result { generation, key, data }
                } else {
                    let err = match data {
                        Data::Str(s) => String::from_utf8_lossy(&s).into_owned(),
                        _ => String::new(),
                    };
                    Reply::Error { generation, key, err }
                }
            }
            _ => break,
        };
        if tx.send(reply).is_err() {
            break;
        }
    }
    let mut status = 0;
    // SAFETY: reaping our own child.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    let ok = libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0;
    let _ = tx.send(Reply::Done { generation, child, ok, dirty_kb });
}

fn write_frame(out: &mut File, kind: u8, body: &[u8]) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(body.len() + 5);
    frame.extend(((body.len() + 1) as u32).to_le_bytes());
    frame.push(kind);
    frame.extend(body);
    out.write_all(&frame)
}

/// Memory this process has written since the fork (not shared with the parent).
fn private_dirty_kb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup").ok()?;
    let sum = text
        .lines()
        .filter(|l| l.starts_with("Private_Dirty:") || l.starts_with("Private_Clean:"))
        .filter_map(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
        .sum();
    Some(sum)
}

impl UserData for ForkPool {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        // forker:fork(n, jobs) -> 0 in the parent, 1..=n in a child; the generation; children started.
        m.add_method_mut("fork", |_, this, (n, jobs): (usize, usize)| {
            let index = this.fork(n, jobs)?;
            Ok((index, this.generation, this.pids.len()))
        });
        m.add_method_mut("cancel", |_, this, ()| {
            this.cancel();
            Ok(())
        });
        // Child: the next job number, or nil when none are left.
        m.add_method_mut("next", |_, this, ()| {
            let c = this.child()?;
            // SAFETY: the shared mapping lives until this process exits.
            let i = unsafe { (*c.counter).fetch_add(1, Ordering::SeqCst) } + 1;
            Ok((i <= c.jobs).then_some(i))
        });
        // Child: send a result (or, with fail, an error message) for key.
        m.add_method_mut("send", |_, this, (key, v): (mlua::LuaString, Value)| {
            let mut body = Vec::new();
            Data::Str(key.as_bytes().to_vec()).encode(&mut body);
            Data::from_lua(&v).encode(&mut body);
            write_frame(&mut this.child()?.out, FRAME_RESULT, &body).map_err(mlua::Error::external)
        });
        m.add_method_mut("fail", |_, this, (key, err): (mlua::LuaString, mlua::LuaString)| {
            let mut body = Vec::new();
            Data::Str(key.as_bytes().to_vec()).encode(&mut body);
            Data::Str(err.as_bytes().to_vec()).encode(&mut body);
            write_frame(&mut this.child()?.out, FRAME_ERROR, &body).map_err(mlua::Error::external)
        });
        // Child: report memory use and leave without running any destructors.
        m.add_method_mut("exit", |_, this, ()| -> mlua::Result<()> {
            if let Ok(c) = this.child() {
                let kb = private_dirty_kb().unwrap_or(0);
                let _ = write_frame(&mut c.out, FRAME_STATS, &kb.to_le_bytes());
            }
            // SAFETY: ends the child immediately; nothing of the parent's is shared mutably.
            unsafe { libc::_exit(0) }
        });
        // Parent: replies since the last poll, waiting up to waitMs for the first.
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
                    Reply::Result { generation, key, data } => {
                        t.set("type", "result")?;
                        t.set("gen", generation)?;
                        t.set("key", lua.create_string(&key)?)?;
                        t.set("data", data.to_lua(lua)?)?;
                    }
                    Reply::Error { generation, key, err } => {
                        t.set("type", "error")?;
                        t.set("gen", generation)?;
                        t.set("key", lua.create_string(&key)?)?;
                        t.set("err", err)?;
                    }
                    Reply::Done { generation, child, ok, dirty_kb } => {
                        t.set("type", "done")?;
                        t.set("gen", generation)?;
                        t.set("child", child)?;
                        t.set("ok", ok)?;
                        t.set("dirtyKB", dirty_kb)?;
                    }
                }
                out.raw_push(t)?;
            }
            Ok(out)
        });
    }
}

impl Drop for ForkPool {
    fn drop(&mut self) {
        if self.child.is_none() {
            self.cancel();
        }
    }
}

/// Make `__pobFork` available to power.lua.
pub fn register(lua: &Lua) -> mlua::Result<()> {
    lua.globals().set("__pobFork", ForkPool::new())
}
