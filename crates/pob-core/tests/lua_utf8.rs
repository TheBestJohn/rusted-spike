//! lua-utf8 shim, exercised the way PoB's Common.lua and EditControl.lua call it.

use mlua::Lua;

#[test]
fn lua_utf8_behaves_like_the_c_module() {
    let lua = Lua::new();
    let utf8: mlua::Value = lua.load(include_str!("../src/lua_utf8.lua")).eval().unwrap();
    lua.globals().set("utf8", utf8).unwrap();
    lua.load(
        r#"
        local function eq(a, b, msg) assert(a == b, (msg or "") .. ": " .. tostring(a) .. " ~= " .. tostring(b)) end
        eq(utf8.reverse("abc"), "cba", "reverse")
        eq(utf8.reverse("a\226\128\175b"), "b\226\128\175a", "reverse multibyte")
        eq(utf8.len("a\195\169b"), 3, "len")
        eq(utf8.sub("a\195\169bc", 2), "\195\169bc", "sub from")
        eq(utf8.sub("a\195\169bc", 2, 3), "\195\169b", "sub range")
        eq(utf8.sub("abc", -2), "bc", "sub negative")
        -- thousands separators, as formatNumSep does
        local rev = utf8.reverse("1234567")
        eq(utf8.reverse((utf8.gsub(rev, "(%d%d%d)", "%1,"))), "1,234,567", "numsep")
        eq(utf8.find(",123", ",", 1, 2), 1, "find plain")
        local s, e = utf8.find("\195\169x", "x", 1, true)
        eq(s, 2, "find char start") eq(e, 2, "find char end")
        -- caret movement over byte positions
        local buf = "a\195\169b"
        eq(utf8.next(buf, 4, -1), 2, "prev over multibyte")
        eq(utf8.next(buf, 2, 1), 4, "next over multibyte")
        eq(utf8.next(buf, 4, 1), nil, "next past end")
        eq(utf8.next(buf, 1, -1), nil, "prev before start")
        eq(#utf8.match("foo bar", "%w*$"), 3, "match")
        eq(utf8.char(72, 233, 8364), "H\195\169\226\130\172", "char")
        eq(utf8.codepoint("\226\130\172"), 8364, "codepoint")
    "#,
    )
    .exec()
    .unwrap();
}
