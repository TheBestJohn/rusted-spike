//! LaunchSubScript: run a script in its own Lua state on a worker thread.
//! Only plain values (nil, booleans, numbers, strings) cross between states.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use mlua::{IntoLua, Lua, MultiValue, Value};

use crate::host::{Paths, register_common};

#[derive(Clone, Debug)]
pub enum SVal {
    Nil,
    Bool(bool),
    Int(i64),
    Num(f64),
    Str(Vec<u8>),
}

impl SVal {
    pub fn from_lua(v: &Value) -> SVal {
        match v {
            Value::Boolean(b) => SVal::Bool(*b),
            Value::Integer(i) => SVal::Int(*i),
            Value::Number(n) => SVal::Num(*n),
            Value::String(s) => SVal::Str(s.as_bytes().to_vec()),
            _ => SVal::Nil,
        }
    }

    pub fn to_lua(&self, lua: &Lua) -> mlua::Result<Value> {
        Ok(match self {
            SVal::Nil => Value::Nil,
            SVal::Bool(b) => Value::Boolean(*b),
            SVal::Int(i) => i.into_lua(lua)?,
            SVal::Num(n) => Value::Number(*n),
            SVal::Str(s) => Value::String(lua.create_string(s)?),
        })
    }
}

pub fn to_multi(lua: &Lua, vals: &[SVal]) -> mlua::Result<MultiValue> {
    vals.iter().map(|v| v.to_lua(lua)).collect()
}

pub enum SubMsg {
    Call { name: String, args: Vec<SVal> },
    Finished { id: u32, rets: Vec<SVal> },
    Error { id: u32, err: String },
}

pub struct SubScripts {
    next_id: u32,
    running: HashMap<u32, Arc<AtomicBool>>,
    tx: Sender<SubMsg>,
    rx: Receiver<SubMsg>,
}

impl Default for SubScripts {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self { next_id: 1, running: HashMap::new(), tx, rx }
    }
}

impl SubScripts {
    pub fn launch(&mut self, paths: Paths, script: Vec<u8>, sub_funcs: Vec<String>, args: Vec<SVal>) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        let abort = Arc::new(AtomicBool::new(false));
        self.running.insert(id, abort.clone());
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name(format!("pob-sub-{id}"))
            .spawn(move || {
                let msg = match run(&paths, &script, &sub_funcs, &args, &tx, &abort) {
                    Ok(rets) => SubMsg::Finished { id, rets },
                    Err(e) => SubMsg::Error { id, err: e.to_string() },
                };
                let _ = tx.send(msg);
            })
            .expect("spawn subscript");
        id
    }

    pub fn abort(&mut self, id: u32) {
        if let Some(flag) = self.running.remove(&id) {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub fn is_running(&self, id: u32) -> bool {
        self.running.contains_key(&id)
    }

    /// Drain pending messages. Aborted scripts' results are dropped.
    pub fn poll(&mut self) -> Vec<SubMsg> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            match &m {
                SubMsg::Finished { id, .. } | SubMsg::Error { id, .. } => {
                    if self.running.remove(id).is_none() {
                        continue;
                    }
                }
                SubMsg::Call { .. } => {}
            }
            out.push(m);
        }
        out
    }
}

fn run(
    paths: &Paths,
    script: &[u8],
    sub_funcs: &[String],
    args: &[SVal],
    tx: &Sender<SubMsg>,
    abort: &Arc<AtomicBool>,
) -> mlua::Result<Vec<SVal>> {
    // SAFETY: the script is the application's own code, as in SimpleGraphic,
    // and needs debug/ffi/jit like the main state.
    let lua = unsafe { Lua::unsafe_new() };
    register_common(&lua, paths.clone())?;
    let g = lua.globals();
    for name in sub_funcs {
        let tx = tx.clone();
        let fname = name.clone();
        g.set(
            name.as_str(),
            lua.create_function(move |_, a: MultiValue| {
                let args = a.iter().map(SVal::from_lua).collect();
                let _ = tx.send(SubMsg::Call { name: fname.clone(), args });
                Ok(())
            })?,
        )?;
    }
    let flag = abort.clone();
    lua.set_hook(mlua::HookTriggers::new().every_nth_instruction(10_000), move |_, _| {
        if flag.load(Ordering::Relaxed) {
            Err(mlua::Error::runtime("subscript aborted"))
        } else {
            Ok(mlua::VmState::Continue)
        }
    })?;
    let func = lua.load(script).set_name("=subscript").into_function()?;
    let rets: MultiValue = func.call(to_multi(&lua, args)?)?;
    Ok(rets.iter().map(SVal::from_lua).collect())
}
