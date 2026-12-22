use mlua::{Lua, UserData};

struct Thing(#[allow(dead_code)] Vec<u8>);
impl UserData for Thing {}

#[test]
fn safe_new_userdata_gc() {
    let lua = Lua::new();
    lua.globals().set("mk", lua.create_function(|lua, ()| lua.create_userdata(Thing(vec![1]))).unwrap()).unwrap();
    lua.load("local t = mk() t = nil collectgarbage('collect')").exec().unwrap();
}

#[test]
fn unsafe_new_userdata_gc() {
    let lua = unsafe { Lua::unsafe_new() };
    lua.globals().set("mk", lua.create_function(|lua, ()| lua.create_userdata(Thing(vec![1]))).unwrap()).unwrap();
    lua.load("local t = mk() t = nil collectgarbage('collect')").exec().unwrap();
}
