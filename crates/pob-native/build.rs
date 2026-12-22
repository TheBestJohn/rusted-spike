//! Windows builds: embed Path of Building's icon in rusted-spike.exe, so Explorer
//! and shortcuts show it. CI sets RUSTED_SPIKE_ICON to the .ico that
//! ci/peicon.py takes from upstream's launcher; without it nothing is embedded
//! (the window still shows the icon file from the package).

fn main() {
    println!("cargo:rerun-if-env-changed=RUSTED_SPIKE_ICON");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Some(icon) = std::env::var("RUSTED_SPIKE_ICON").ok().filter(|v| !v.is_empty()) else {
        return;
    };
    println!("cargo:rerun-if-changed={icon}");
    let mut res = winresource::WindowsResource::new();
    res.set_icon(&icon);
    if let Err(e) = res.compile() {
        panic!("embedding {icon}: {e}");
    }
}
