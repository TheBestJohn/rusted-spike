//! LuaSocket's C core (`socket.core`) on std::net, for the `socket.lua` that
//! PoB ships in runtime/lua. PoB uses it for the local server that receives
//! the pathofexile.com login redirect (src/LaunchServer.lua), so this covers
//! TCP: bind/listen/accept, connect, receive/send with timeouts, names, and
//! DNS lookups, with LuaSocket's return conventions and error strings.

use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use mlua::{Lua, MultiValue, Table, UserData, UserDataMethods, Value};

#[derive(Clone, Copy, PartialEq)]
enum Family {
    Any,
    Inet,
    Inet6,
}

impl Family {
    fn accepts(self, addr: &SocketAddr) -> bool {
        match self {
            Family::Any => true,
            Family::Inet => addr.is_ipv4(),
            Family::Inet6 => addr.is_ipv6(),
        }
    }
}

enum State {
    /// Created, not yet bound or connected.
    Master,
    Server(TcpListener),
    Client(TcpStream),
    Closed,
}

pub struct Tcp {
    family: Family,
    state: State,
    /// None blocks; LuaSocket's settimeout(nil or negative).
    timeout: Option<Duration>,
    /// Bytes read past the end of the last receive.
    buf: Vec<u8>,
}

impl Tcp {
    fn new(family: Family) -> Self {
        Tcp { family, state: State::Master, timeout: None, buf: Vec::new() }
    }

    fn client(stream: TcpStream, family: Family) -> Self {
        Tcp { family, state: State::Client(stream), timeout: None, buf: Vec::new() }
    }

    fn deadline(&self) -> Option<Instant> {
        self.timeout.map(|t| Instant::now() + t)
    }
}

/// LuaSocket's error strings for the cases callers check.
fn err_str(e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::AddrInUse => "address already in use".into(),
        ErrorKind::ConnectionRefused => "connection refused".into(),
        ErrorKind::TimedOut | ErrorKind::WouldBlock => "timeout".into(),
        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe | ErrorKind::UnexpectedEof => {
            "closed".into()
        }
        _ => e.to_string(),
    }
}

fn resolve(host: &str, port: u16, family: Family) -> Result<Vec<SocketAddr>, String> {
    let host = match host {
        "*" if family == Family::Inet6 => "::",
        "*" => "0.0.0.0",
        h => h,
    };
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|_| "host not found".to_string())?
        .filter(|a| family.accepts(a))
        .collect();
    if addrs.is_empty() { Err("host not found".into()) } else { Ok(addrs) }
}

fn family_name(addr: &SocketAddr) -> &'static str {
    if addr.is_ipv4() { "inet" } else { "inet6" }
}

/// `nil, err` as Lua returns.
fn fail(lua: &Lua, err: impl Into<String>) -> mlua::Result<MultiValue> {
    Ok(MultiValue::from_vec(vec![Value::Nil, Value::String(lua.create_string(err.into())?)]))
}

fn connect(host: &str, port: u16, family: Family, timeout: Option<Duration>) -> Result<TcpStream, String> {
    let mut last = "host not found".to_string();
    for addr in resolve(host, port, family)? {
        let res = match timeout {
            Some(t) => TcpStream::connect_timeout(&addr, t.max(Duration::from_millis(1))),
            None => TcpStream::connect(addr),
        };
        match res {
            Ok(s) => return Ok(s),
            Err(e) => last = err_str(&e),
        }
    }
    Err(last)
}

enum Pattern {
    Line,
    All,
    Bytes(usize),
}

impl Tcp {
    /// Read more bytes into buf. Ok(false) at end of stream.
    fn fill(&mut self, deadline: Option<Instant>) -> Result<bool, String> {
        let State::Client(stream) = &mut self.state else { return Err("closed".into()) };
        let wait = match deadline {
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err("timeout".into());
                }
                Some(left)
            }
            None => None,
        };
        stream.set_read_timeout(wait).map_err(|e| err_str(&e))?;
        let mut chunk = [0u8; 8192];
        match stream.read(&mut chunk) {
            Ok(0) => Ok(false),
            Ok(n) => {
                self.buf.extend_from_slice(&chunk[..n]);
                Ok(true)
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => Ok(true),
            Err(e) => Err(err_str(&e)),
        }
    }

    /// LuaSocket's receive: Ok(data), or Err((error, partial data)).
    fn receive(&mut self, pattern: Pattern) -> Result<Vec<u8>, (String, Vec<u8>)> {
        let deadline = self.deadline();
        loop {
            match pattern {
                Pattern::Line => {
                    if let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
                        let mut line: Vec<u8> = self.buf.drain(..=i).collect();
                        line.pop();
                        line.retain(|&b| b != b'\r');
                        return Ok(line);
                    }
                }
                Pattern::Bytes(n) if self.buf.len() >= n => return Ok(self.buf.drain(..n).collect()),
                _ => {}
            }
            match self.fill(deadline) {
                Ok(true) => {}
                Ok(false) => {
                    let rest = std::mem::take(&mut self.buf);
                    return match pattern {
                        Pattern::All => Ok(rest),
                        _ => Err(("closed".into(), rest)),
                    };
                }
                Err(e) => {
                    let rest = std::mem::take(&mut self.buf);
                    return Err((e, rest));
                }
            }
        }
    }

    fn accept(&mut self) -> Result<Tcp, String> {
        let State::Server(listener) = &self.state else { return Err("closed".into()) };
        let deadline = self.deadline();
        listener.set_nonblocking(true).map_err(|e| err_str(&e))?;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).map_err(|e| err_str(&e))?;
                    return Ok(Tcp::client(stream, self.family));
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Err("timeout".into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(e) => return Err(err_str(&e)),
            }
        }
    }
}

fn parse_pattern(v: &Value) -> mlua::Result<Pattern> {
    Ok(match v {
        Value::Nil => Pattern::Line,
        Value::Integer(n) => Pattern::Bytes((*n).max(0) as usize),
        Value::Number(n) => Pattern::Bytes(n.max(0.0) as usize),
        Value::String(s) => match s.to_str()?.trim_start_matches('*') {
            "l" => Pattern::Line,
            "a" => Pattern::All,
            other => return Err(mlua::Error::runtime(format!("invalid receive pattern '{other}'"))),
        },
        _ => return Err(mlua::Error::runtime("invalid receive pattern")),
    })
}

impl UserData for Tcp {
    fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
        m.add_method_mut("bind", |lua, this, (host, port): (String, u16)| {
            let addrs = match resolve(&host, port, this.family) {
                Ok(a) => a,
                Err(e) => return fail(lua, e),
            };
            let mut last = String::new();
            for addr in addrs {
                match TcpListener::bind(addr) {
                    Ok(l) => {
                        this.state = State::Server(l);
                        return Ok(MultiValue::from_vec(vec![Value::Integer(1)]));
                    }
                    Err(e) => last = err_str(&e),
                }
            }
            fail(lua, last)
        });
        // std binds and listens in one step; the backlog is the system's.
        m.add_method("listen", |lua, this, _backlog: Option<i64>| match this.state {
            State::Server(_) => Ok(MultiValue::from_vec(vec![Value::Integer(1)])),
            _ => fail(lua, "not bound"),
        });
        m.add_method_mut("accept", |lua, this, ()| match this.accept() {
            Ok(client) => Ok(MultiValue::from_vec(vec![Value::UserData(lua.create_userdata(client)?)])),
            Err(e) => fail(lua, e),
        });
        m.add_method_mut("connect", |lua, this, (host, port): (String, u16)| {
            match connect(&host, port, this.family, this.timeout) {
                Ok(s) => {
                    this.state = State::Client(s);
                    Ok(MultiValue::from_vec(vec![Value::Integer(1)]))
                }
                Err(e) => fail(lua, e),
            }
        });
        m.add_method_mut("settimeout", |_, this, (t, _mode): (Option<f64>, Option<String>)| {
            this.timeout = t.filter(|t| *t >= 0.0).map(Duration::from_secs_f64);
            Ok(1)
        });
        m.add_method_mut("receive", |lua, this, (pattern, prefix): (Value, Option<mlua::LuaString>)| {
            let pattern = parse_pattern(&pattern)?;
            let mut out = prefix.map(|p| p.as_bytes().to_vec()).unwrap_or_default();
            match this.receive(pattern) {
                Ok(data) => {
                    out.extend(data);
                    Ok(MultiValue::from_vec(vec![Value::String(lua.create_string(&out)?)]))
                }
                Err((err, partial)) => {
                    out.extend(partial);
                    Ok(MultiValue::from_vec(vec![
                        Value::Nil,
                        Value::String(lua.create_string(err)?),
                        Value::String(lua.create_string(&out)?),
                    ]))
                }
            }
        });
        m.add_method_mut("send", |lua, this, (data, i, j): (mlua::LuaString, Option<i64>, Option<i64>)| {
            let bytes = data.as_bytes();
            let len = bytes.len() as i64;
            let norm = |v: i64| if v < 0 { len + v + 1 } else { v };
            let start = norm(i.unwrap_or(1)).max(1);
            let end = norm(j.unwrap_or(-1)).min(len);
            let State::Client(stream) = &mut this.state else { return fail(lua, "closed") };
            if start > end {
                return Ok(MultiValue::from_vec(vec![Value::Integer(start - 1)]));
            }
            let _ = stream.set_write_timeout(this.timeout.filter(|t| !t.is_zero()));
            match stream.write_all(&bytes[(start - 1) as usize..end as usize]) {
                Ok(()) => Ok(MultiValue::from_vec(vec![Value::Integer(end)])),
                Err(e) => Ok(MultiValue::from_vec(vec![
                    Value::Nil,
                    Value::String(lua.create_string(err_str(&e))?),
                    Value::Integer(start - 1),
                ])),
            }
        });
        m.add_method("getsockname", |lua, this, ()| {
            let addr = match &this.state {
                State::Server(l) => l.local_addr(),
                State::Client(s) => s.local_addr(),
                _ => return fail(lua, "not bound"),
            };
            match addr {
                Ok(a) => Ok(MultiValue::from_vec(vec![
                    Value::String(lua.create_string(a.ip().to_string())?),
                    Value::Integer(a.port() as i64),
                    Value::String(lua.create_string(family_name(&a))?),
                ])),
                Err(e) => fail(lua, err_str(&e)),
            }
        });
        m.add_method("getpeername", |lua, this, ()| {
            let State::Client(s) = &this.state else { return fail(lua, "not connected") };
            match s.peer_addr() {
                Ok(a) => Ok(MultiValue::from_vec(vec![
                    Value::String(lua.create_string(a.ip().to_string())?),
                    Value::Integer(a.port() as i64),
                    Value::String(lua.create_string(family_name(&a))?),
                ])),
                Err(e) => fail(lua, err_str(&e)),
            }
        });
        m.add_method("shutdown", |_, this, how: Option<String>| {
            if let State::Client(s) = &this.state {
                let how = match how.as_deref() {
                    Some("receive") => Shutdown::Read,
                    Some("send") => Shutdown::Write,
                    _ => Shutdown::Both,
                };
                let _ = s.shutdown(how);
            }
            Ok(1)
        });
        // Options are accepted and ignored except for TCP_NODELAY.
        m.add_method("setoption", |_, this, (name, value): (String, Value)| {
            if let (State::Client(s), "tcp-nodelay") = (&this.state, name.as_str()) {
                let _ = s.set_nodelay(matches!(value, Value::Boolean(true)));
            }
            Ok(1)
        });
        m.add_method("getfd", |_, this, ()| Ok(if matches!(this.state, State::Closed) { -1 } else { 0 }));
        m.add_method("dirty", |_, this, ()| Ok(!this.buf.is_empty()));
        m.add_method_mut("close", |_, this, ()| {
            this.state = State::Closed;
            this.buf.clear();
            Ok(1)
        });
        m.add_meta_method(mlua::MetaMethod::ToString, |_, this, ()| {
            Ok(match this.state {
                State::Master => "tcp{master}",
                State::Server(_) => "tcp{server}",
                State::Client(_) => "tcp{client}",
                State::Closed => "tcp{closed}",
            })
        });
    }
}

fn addrinfo(lua: &Lua, host: &str) -> mlua::Result<MultiValue> {
    let addrs = match resolve(host, 0, Family::Any) {
        Ok(a) => a,
        Err(e) => return fail(lua, e),
    };
    let list = lua.create_table()?;
    for a in addrs {
        let t = lua.create_table()?;
        t.set("family", family_name(&a))?;
        t.set("addr", a.ip().to_string())?;
        list.raw_push(t)?;
    }
    Ok(MultiValue::from_vec(vec![Value::Table(list)]))
}

pub fn module(lua: &Lua) -> mlua::Result<Table> {
    let m = lua.create_table()?;
    m.set("_VERSION", "LuaSocket 3.0 (Rusted Spike)")?;
    m.set("tcp", lua.create_function(|_, ()| Ok(Tcp::new(Family::Any)))?)?;
    m.set("tcp4", lua.create_function(|_, ()| Ok(Tcp::new(Family::Inet)))?)?;
    m.set("tcp6", lua.create_function(|_, ()| Ok(Tcp::new(Family::Inet6)))?)?;
    m.set(
        "connect",
        lua.create_function(
            |lua, (host, port, _lhost, _lport, family): (String, u16, Option<String>, Option<u16>, Option<String>)| {
                let family = match family.as_deref() {
                    Some("inet") => Family::Inet,
                    Some("inet6") => Family::Inet6,
                    _ => Family::Any,
                };
                match connect(&host, port, family, None) {
                    Ok(s) => Ok(MultiValue::from_vec(vec![Value::UserData(lua.create_userdata(Tcp::client(s, family))?)])),
                    Err(e) => fail(lua, e),
                }
            },
        )?,
    )?;
    m.set(
        "gettime",
        lua.create_function(|_, ()| {
            Ok(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()))
        })?,
    )?;
    m.set(
        "sleep",
        lua.create_function(|_, s: f64| {
            if s > 0.0 {
                std::thread::sleep(Duration::from_secs_f64(s));
            }
            Ok(())
        })?,
    )?;

    let dns = lua.create_table()?;
    dns.set("getaddrinfo", lua.create_function(|lua, host: String| addrinfo(lua, &host))?)?;
    dns.set(
        "toip",
        lua.create_function(|lua, host: String| match resolve(&host, 0, Family::Any) {
            Ok(a) => Ok(MultiValue::from_vec(vec![Value::String(lua.create_string(a[0].ip().to_string())?)])),
            Err(e) => fail(lua, e),
        })?,
    )?;
    dns.set(
        "gethostname",
        lua.create_function(|_, ()| {
            Ok(std::fs::read_to_string("/proc/sys/kernel/hostname")
                .map(|s| s.trim().to_string())
                .or_else(|_| std::env::var("COMPUTERNAME"))
                .unwrap_or_else(|_| "localhost".into()))
        })?,
    )?;
    dns.set(
        "tohostname",
        lua.create_function(|lua, addr: String| match addr.parse::<IpAddr>() {
            Ok(_) => Ok(MultiValue::from_vec(vec![Value::String(lua.create_string(&addr)?)])),
            Err(_) => fail(lua, "host not found"),
        })?,
    )?;
    m.set("dns", dns)?;

    // newtry/protect/skip, as LuaSocket defines them (socket.lua calls newtry on load).
    let helpers: Table = lua
        .load(
            r#"
            local M = {}
            local errmt = {}
            function M.newtry(finalizer)
                return function(...)
                    local ok = ...
                    if ok then return ... end
                    if finalizer then pcall(finalizer) end
                    error(setmetatable({ (select(2, ...)) }, errmt), 0)
                end
            end
            function M.protect(f)
                return function(...)
                    local r = { pcall(f, ...) }
                    if r[1] then return unpack(r, 2, table.maxn(r)) end
                    local e = r[2]
                    if type(e) == "table" and getmetatable(e) == errmt then return nil, e[1] end
                    error(e, 0)
                end
            end
            function M.skip(d, ...)
                return select(d + 1, ...)
            end
            return M
            "#,
        )
        .set_name("=socket.core")
        .eval()?;
    for name in ["newtry", "protect", "skip"] {
        m.set(name, helpers.get::<Value>(name)?)?;
    }
    Ok(m)
}
