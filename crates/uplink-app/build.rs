//! Embeds the Windows icon, version info and a DPI-aware manifest into `uplink-ui.exe`.

fn main() {
    println!("cargo:rerun-if-changed=resources");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // 0x800 = LOAD_LIBRARY_SEARCH_SYSTEM32 for load-time imports
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        // The debug build overflows the default 1 MiB main-thread stack while building the shell
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("resources/icon.ico")
        .set_manifest_file("resources/uplink-ui.manifest")
        .set("ProductName", "Arcane Uplink")
        .set("FileDescription", "Arcane Uplink")
        .set("OriginalFilename", "uplink-ui.exe");
    if let Err(error) = res.compile() {
        println!("cargo:warning=failed to embed Windows resources: {error}");
        std::process::exit(1);
    }
}
