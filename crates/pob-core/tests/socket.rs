//! socket.core against a real client, as PoB's OAuth callback server uses it.

use std::io::{Read, Write};
use std::net::TcpStream;

use mlua::Lua;

fn lua_with_socket() -> Lua {
    let lua = Lua::new();
    let m = pob_core::socket::module(&lua).unwrap();
    lua.globals().set("core", m).unwrap();
    lua
}

#[test]
fn server_accepts_and_answers() {
    let lua = lua_with_socket();
    let port: u16 = lua
        .load(
            r#"
            server = core.tcp4()
            assert(server:bind("localhost", 0))
            assert(server:listen(1))
            local host, port, family = server:getsockname()
            assert(host == "127.0.0.1" and family == "inet")
            return port
            "#,
        )
        .eval()
        .unwrap();

    let client = std::thread::spawn(move || {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(b"GET /?code=a HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut reply = String::new();
        s.read_to_string(&mut reply).unwrap();
        reply
    });

    lua.load(
        r#"
        server:settimeout(5)
        local c = assert(server:accept())
        c:settimeout(5)
        local line, err = c:receive("*l")
        assert(line == "GET /?code=a HTTP/1.1", tostring(line) .. " " .. tostring(err))
        assert(c:receive() == "Host: x")
        assert(c:send("HTTP/1.1 200 OK\r\n\r\nhi") == 21)
        c:close()
        -- Nothing else connects: accept times out the LuaSocket way.
        server:settimeout(0.05)
        local none, terr = server:accept()
        assert(none == nil and terr == "timeout", tostring(terr))
        server:close()
        "#,
    )
    .exec()
    .unwrap();
    assert_eq!(client.join().unwrap(), "HTTP/1.1 200 OK\r\n\r\nhi");
}

#[test]
fn receive_reports_closed_with_partial_data() {
    let lua = lua_with_socket();
    let port: u16 = lua
        .load(r#"server = core.tcp4(); assert(server:bind("127.0.0.1", 0)); local _, p = server:getsockname(); return p"#)
        .eval()
        .unwrap();
    let client = std::thread::spawn(move || {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(b"no newline").unwrap();
    });
    lua.load(
        r#"
        server:settimeout(5)
        local c = assert(server:accept())
        c:settimeout(5)
        local line, err, partial = c:receive("*l")
        assert(line == nil and err == "closed" and partial == "no newline", tostring(err))
        "#,
    )
    .exec()
    .unwrap();
    client.join().unwrap();
}

#[test]
fn bind_in_use_and_helpers() {
    let lua = lua_with_socket();
    lua.load(
        r#"
        local a = core.tcp4()
        assert(a:bind("127.0.0.1", 0))
        local _, port = a:getsockname()
        local ok, err = core.tcp4():bind("127.0.0.1", port)
        assert(ok == nil and err == "address already in use", tostring(err))
        -- newtry/protect turn nil, err into a returned error.
        local f = core.protect(function() local try = core.newtry(); try(nil, "boom") end)
        local r, e = f()
        assert(r == nil and e == "boom")
        assert(core.skip(1, "a", "b") == "b")
        assert(core.dns.getaddrinfo("localhost")[1].addr)
        "#,
    )
    .exec()
    .unwrap();
}
