//! Native Lua modules PoB loads with `require`, registered in `package.preload`:
//! `lua-utf8` (plain Lua) and `lcurl.safe` (the easy-interface subset PoB uses).

use mlua::{Lua, Table, Value};

pub fn register(lua: &Lua) -> mlua::Result<()> {
    let preload: Table = lua.globals().get::<Table>("package")?.get("preload")?;
    preload.set(
        "lua-utf8",
        lua.create_function(|lua, ()| lua.load(include_str!("lua_utf8.lua")).set_name("=lua-utf8").eval::<Value>())?,
    )?;
    let curl = lua.create_function(|lua, ()| curl::module(lua))?;
    preload.set("lcurl.safe", curl.clone())?;
    preload.set("lcurl", curl)?;
    preload.set("socket.core", lua.create_function(|lua, ()| crate::socket::module(lua))?)?;
    Ok(())
}

mod curl {
    use std::time::Duration;

    use mlua::{Function, Lua, MetaMethod, Table, UserData, UserDataMethods, Value};

    // libcurl's option and info numbers, so values match real lcurl.
    const OPT_TIMEOUT: i64 = 13;
    const OPT_POST: i64 = 47;
    const OPT_FOLLOWLOCATION: i64 = 52;
    const OPT_SSL_VERIFYPEER: i64 = 64;
    const OPT_CONNECTTIMEOUT: i64 = 78;
    const OPT_SSL_VERIFYHOST: i64 = 81;
    const OPT_IPRESOLVE: i64 = 113;
    const OPT_URL: i64 = 10002;
    const OPT_PROXY: i64 = 10004;
    const OPT_POSTFIELDS: i64 = 10015;
    const OPT_USERAGENT: i64 = 10018;
    const OPT_HTTPHEADER: i64 = 10023;
    const OPT_ACCEPT_ENCODING: i64 = 10102;
    const INFO_EFFECTIVE_URL: i64 = 0x100001;
    const INFO_REDIRECT_URL: i64 = 0x100031;
    const INFO_RESPONSE_CODE: i64 = 0x200002;
    const INFO_SIZE_DOWNLOAD: i64 = 0x300008;

    pub fn module(lua: &Lua) -> mlua::Result<Table> {
        let m = lua.create_table()?;
        m.set("easy", lua.create_function(|_, _: mlua::MultiValue| Ok(Easy::default()))?)?;
        for (name, v) in [
            ("OPT_TIMEOUT", OPT_TIMEOUT),
            ("OPT_POST", OPT_POST),
            ("OPT_FOLLOWLOCATION", OPT_FOLLOWLOCATION),
            ("OPT_SSL_VERIFYPEER", OPT_SSL_VERIFYPEER),
            ("OPT_CONNECTTIMEOUT", OPT_CONNECTTIMEOUT),
            ("OPT_SSL_VERIFYHOST", OPT_SSL_VERIFYHOST),
            ("OPT_IPRESOLVE", OPT_IPRESOLVE),
            ("OPT_URL", OPT_URL),
            ("OPT_PROXY", OPT_PROXY),
            ("OPT_POSTFIELDS", OPT_POSTFIELDS),
            ("OPT_USERAGENT", OPT_USERAGENT),
            ("OPT_HTTPHEADER", OPT_HTTPHEADER),
            ("OPT_ACCEPT_ENCODING", OPT_ACCEPT_ENCODING),
            ("INFO_EFFECTIVE_URL", INFO_EFFECTIVE_URL),
            ("INFO_REDIRECT_URL", INFO_REDIRECT_URL),
            ("INFO_RESPONSE_CODE", INFO_RESPONSE_CODE),
            ("INFO_SIZE_DOWNLOAD", INFO_SIZE_DOWNLOAD),
            ("IPRESOLVE_WHATEVER", 0),
            ("IPRESOLVE_V4", 1),
            ("IPRESOLVE_V6", 2),
        ] {
            m.set(name, v)?;
        }
        Ok(m)
    }

    #[derive(Default)]
    struct Easy {
        url: Option<String>,
        headers: Vec<String>,
        user_agent: Option<String>,
        post: bool,
        post_fields: Option<Vec<u8>>,
        follow: bool,
        proxy: Option<String>,
        no_verify: bool,
        timeout: Option<u64>,
        write_fn: Option<Function>,
        header_fn: Option<Function>,
        response_code: i64,
        redirect_url: Option<String>,
        effective_url: Option<String>,
        size_download: f64,
    }

    struct CurlError(String);

    impl UserData for CurlError {
        fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
            m.add_method("msg", |_, this, ()| Ok(this.0.clone()));
            m.add_method("name", |_, _, ()| Ok("ERROR"));
            m.add_method("no", |_, _, ()| Ok(1));
            m.add_meta_method(MetaMethod::ToString, |_, this, ()| Ok(format!("[CURL-EASY][ERROR] {}", this.0)));
        }
    }

    fn truthy(v: &Value) -> bool {
        match v {
            Value::Nil | Value::Boolean(false) => false,
            Value::Integer(0) => false,
            Value::Number(n) => *n != 0.0,
            _ => true,
        }
    }

    fn as_string(v: &Value) -> Option<String> {
        match v {
            Value::String(s) => Some(s.to_string_lossy()),
            Value::Integer(i) => Some(i.to_string()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }

    fn url_escape(s: &[u8]) -> String {
        let mut out = String::with_capacity(s.len());
        for &b in s {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    impl Easy {
        fn set(&mut self, opt: i64, v: Value) -> mlua::Result<()> {
            match opt {
                OPT_URL => self.url = as_string(&v),
                OPT_USERAGENT => self.user_agent = as_string(&v),
                OPT_PROXY => self.proxy = as_string(&v).filter(|s| !s.is_empty()),
                OPT_POST => self.post = truthy(&v),
                OPT_FOLLOWLOCATION => self.follow = truthy(&v),
                OPT_SSL_VERIFYPEER | OPT_SSL_VERIFYHOST => self.no_verify |= !truthy(&v),
                OPT_TIMEOUT => self.timeout = as_string(&v).and_then(|s| s.parse().ok()),
                OPT_POSTFIELDS => {
                    self.post = true;
                    self.post_fields = match &v {
                        Value::String(s) => Some(s.as_bytes().to_vec()),
                        _ => as_string(&v).map(String::into_bytes),
                    };
                }
                OPT_HTTPHEADER => {
                    self.headers.clear();
                    if let Value::Table(t) = v {
                        for h in t.sequence_values::<String>() {
                            self.headers.push(h?);
                        }
                    }
                }
                // Decompression is automatic; IP family selection is left to the resolver.
                OPT_ACCEPT_ENCODING | OPT_IPRESOLVE | OPT_CONNECTTIMEOUT => {}
                _ => log::debug!("lcurl: ignoring option {opt}"),
            }
            Ok(())
        }

        fn perform(&mut self, lua: &Lua) -> Result<(), String> {
            let url = self.url.clone().ok_or("No URL set")?;
            let mut cfg = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .max_redirects(if self.follow { 10 } else { 0 })
                .max_redirects_will_error(false)
                .timeout_global(Some(Duration::from_secs(self.timeout.unwrap_or(300))));
            if let Some(p) = &self.proxy {
                cfg = cfg.proxy(Some(ureq::Proxy::new(p).map_err(|e| e.to_string())?));
            }
            if self.no_verify {
                cfg = cfg.tls_config(ureq::tls::TlsConfig::builder().disable_verification(true).build());
            }
            let agent: ureq::Agent = cfg.build().into();

            let mut header_pairs: Vec<(String, String)> = self
                .headers
                .iter()
                .filter_map(|h| h.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
                .collect();
            let has = |pairs: &[(String, String)], name: &str| pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
            if let Some(ua) = &self.user_agent {
                if !has(&header_pairs, "User-Agent") {
                    header_pairs.push(("User-Agent".into(), ua.clone()));
                }
            }
            let result = if self.post {
                if !has(&header_pairs, "Content-Type") {
                    header_pairs.push(("Content-Type".into(), "application/x-www-form-urlencoded".into()));
                }
                let mut req = agent.post(&url);
                for (k, v) in &header_pairs {
                    req = req.header(k, v);
                }
                req.send(self.post_fields.as_deref().unwrap_or(&[]))
            } else {
                let mut req = agent.get(&url);
                for (k, v) in &header_pairs {
                    req = req.header(k, v);
                }
                req.call()
            };
            let resp = result.map_err(|e| e.to_string())?;
            self.response_code = resp.status().as_u16() as i64;
            self.effective_url = Some(url.clone());
            self.redirect_url = if resp.status().is_redirection() {
                resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string)
            } else {
                None
            };
            let mut header_lines = vec![format!("HTTP/1.1 {}\r\n", resp.status())];
            for (k, v) in resp.headers() {
                header_lines.push(format!("{}: {}\r\n", k, String::from_utf8_lossy(v.as_bytes())));
            }
            header_lines.push("\r\n".into());
            let body = resp
                .into_body()
                .with_config()
                .limit(1 << 30)
                .read_to_vec()
                .map_err(|e| e.to_string())?;
            self.size_download = body.len() as f64;

            if let Some(f) = &self.header_fn {
                for line in header_lines {
                    f.call::<Value>(line).map_err(|e| e.to_string())?;
                }
            }
            if let Some(f) = &self.write_fn {
                if !body.is_empty() {
                    let s = lua.create_string(&body).map_err(|e| e.to_string())?;
                    f.call::<Value>(s).map_err(|e| e.to_string())?;
                }
            }
            Ok(())
        }
    }

    impl UserData for Easy {
        fn add_methods<M: UserDataMethods<Self>>(m: &mut M) {
            m.add_function("setopt", |_, (ud, opt, v): (mlua::AnyUserData, i64, Value)| {
                ud.borrow_mut::<Easy>()?.set(opt, v)?;
                Ok(ud)
            });
            for (name, opt) in [
                ("setopt_url", OPT_URL),
                ("setopt_useragent", OPT_USERAGENT),
                ("setopt_proxy", OPT_PROXY),
                ("setopt_post", OPT_POST),
                ("setopt_postfields", OPT_POSTFIELDS),
                ("setopt_followlocation", OPT_FOLLOWLOCATION),
                ("setopt_httpheader", OPT_HTTPHEADER),
                ("setopt_ssl_verifypeer", OPT_SSL_VERIFYPEER),
                ("setopt_ssl_verifyhost", OPT_SSL_VERIFYHOST),
                ("setopt_accept_encoding", OPT_ACCEPT_ENCODING),
                ("setopt_timeout", OPT_TIMEOUT),
            ] {
                m.add_function(name, move |_, (ud, v): (mlua::AnyUserData, Value)| {
                    ud.borrow_mut::<Easy>()?.set(opt, v)?;
                    Ok(ud)
                });
            }
            m.add_function("setopt_writefunction", |_, (ud, f): (mlua::AnyUserData, Option<Function>)| {
                ud.borrow_mut::<Easy>()?.write_fn = f;
                Ok(ud)
            });
            m.add_function("setopt_headerfunction", |_, (ud, f): (mlua::AnyUserData, Option<Function>)| {
                ud.borrow_mut::<Easy>()?.header_fn = f;
                Ok(ud)
            });
            m.add_function("perform", |lua, ud: mlua::AnyUserData| {
                // Take the callbacks out so they can run without a borrow held on `ud`.
                let mut easy = std::mem::take(&mut *ud.borrow_mut::<Easy>()?);
                let r = easy.perform(lua);
                *ud.borrow_mut::<Easy>()? = easy;
                match r {
                    Ok(()) => Ok((Value::UserData(ud), Value::Nil)),
                    Err(e) => Ok((Value::Nil, Value::UserData(lua.create_userdata(CurlError(e))?))),
                }
            });
            m.add_method("getinfo", |lua, this, info: i64| {
                Ok(match info {
                    INFO_RESPONSE_CODE => Value::Integer(this.response_code),
                    INFO_SIZE_DOWNLOAD => Value::Number(this.size_download),
                    INFO_REDIRECT_URL => match &this.redirect_url {
                        Some(u) => Value::String(lua.create_string(u)?),
                        None => Value::Nil,
                    },
                    INFO_EFFECTIVE_URL => match &this.effective_url {
                        Some(u) => Value::String(lua.create_string(u)?),
                        None => Value::Nil,
                    },
                    _ => Value::Nil,
                })
            });
            m.add_method("getinfo_response_code", |_, this, ()| Ok(this.response_code));
            m.add_method("getinfo_redirect_url", |_, this, ()| Ok(this.redirect_url.clone()));
            m.add_method("escape", |_, _, s: mlua::LuaString| Ok(url_escape(&s.as_bytes())));
            m.add_method_mut("close", |_, this, ()| {
                *this = Easy::default();
                Ok(())
            });
            m.add_method_mut("reset", |_, this, ()| {
                *this = Easy::default();
                Ok(())
            });
        }
    }
}
