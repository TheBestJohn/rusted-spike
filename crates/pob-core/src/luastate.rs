//! The long-lived Lua states: the main state and the power workers.
//!
//! mlua's constructors pass every allocation through a Rust allocator that
//! counts memory and then calls the system allocator. PoB allocates heavily:
//! on Windows that made node power 6-20% slower than in stock PoB, and on
//! LuaJIT's own allocator it matches or beats stock. So on Windows these states
//! are made by LuaJIT ([`LuaJitState`]).
//!
//! Elsewhere they stay on mlua's allocator: glibc's malloc showed no
//! measurable gap, and node power's forked processes ran slower on LuaJIT's.

use std::mem::ManuallyDrop;
use std::ops::Deref;

use mlua::{Lua, ffi};

/// The main state or a power worker's: on LuaJIT's allocator on Windows, on
/// mlua's elsewhere. Dereferences to the mlua [`Lua`] handle.
pub struct LuaState {
    #[cfg(windows)]
    inner: LuaJitState,
    #[cfg(not(windows))]
    inner: Lua,
}

impl LuaState {
    /// # Safety
    /// As `Lua::unsafe_new`: debug, jit and ffi are open to the code it runs.
    pub unsafe fn new() -> Self {
        #[cfg(windows)]
        let inner = unsafe { LuaJitState::new() };
        #[cfg(not(windows))]
        let inner = unsafe { Lua::unsafe_new() };
        Self { inner }
    }
}

impl Deref for LuaState {
    type Target = Lua;
    fn deref(&self) -> &Lua {
        &self.inner
    }
}

/// A state created by LuaJIT (`luaL_newstate`, so on its own allocator) with
/// every standard library open, and handed to mlua as a foreign state. mlua
/// does not close foreign states; this closes it on drop (PoB's Restart drops
/// the whole state, workers included). Nothing may keep a `Lua` clone, or any
/// value from the state, past the drop.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct LuaJitState {
    lua: ManuallyDrop<Lua>,
    state: *mut ffi::lua_State,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl LuaJitState {
    /// # Safety
    /// As `Lua::unsafe_new`: debug, jit and ffi are open to the code it runs.
    pub unsafe fn new() -> Self {
        unsafe {
            let state = ffi::luaL_newstate();
            assert!(!state.is_null(), "LuaJIT could not create a Lua state");
            ffi::luaL_openlibs(state);
            let lua = Lua::get_or_init_from_ptr(state).clone();
            Self { lua: ManuallyDrop::new(lua), state }
        }
    }
}

impl Deref for LuaJitState {
    type Target = Lua;
    fn deref(&self) -> &Lua {
        &self.lua
    }
}

impl Drop for LuaJitState {
    fn drop(&mut self) {
        // SAFETY: our handle goes first; mlua's own reference to the state lives in
        // the registry and is released by lua_close, as for any foreign state.
        unsafe {
            ManuallyDrop::drop(&mut self.lua);
            ffi::lua_close(self.state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Open, use and close states repeatedly, with the kinds of values the host
    // puts in them: app data, Rust functions, userdata, tables and coroutines.
    fn exercise(lua: &Lua) {
        struct Data(Vec<u8>);
        #[allow(dead_code)]
        struct Ud(u32);
        impl mlua::UserData for Ud {}
        lua.set_app_data(Data(vec![0; 1024]));
        let add = lua.create_function(|_, (a, b): (i64, i64)| Ok(a + b)).unwrap();
        lua.globals().set("add", add).unwrap();
        lua.globals().set("ud", Ud(7)).unwrap();
        let n: i64 = lua
            .load("local t = {} for i = 1, 1000 do t[i] = tostring(i) .. 'x' end
                    local co = coroutine.wrap(function(a) return add(a, #t) end)
                    return co(1) + (jit and 1 or 0) + (require('ffi') and 1 or 0)")
            .eval()
            .unwrap();
        assert_eq!(n, 1003);
        assert_eq!(lua.app_data_ref::<Data>().unwrap().0.len(), 1024);
        assert!(matches!(lua.globals().get::<mlua::Value>("ud").unwrap(), mlua::Value::UserData(_)));
    }

    #[test]
    fn luajit_states_open_and_close_cleanly() {
        for _ in 0..50 {
            let lua = unsafe { LuaJitState::new() };
            exercise(&lua);
        }
    }

    #[test]
    fn platform_state_works() {
        let lua = unsafe { LuaState::new() };
        exercise(&lua);
    }
}
