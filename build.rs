fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    if std::env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some(std::ffi::OsStr::new("windows")) {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Clipardos");
        res.set("FileDescription", "Clipardos");
        res.set("InternalName", "Clipardos");
        res.set("OriginalFilename", "Clipardos.exe");
        res.set("CompanyName", "Falks");
        res.set("LegalCopyright", "Copyright (c) 2026 Falks - licencia GPL-3.0");
        let pkg = env!("CARGO_PKG_VERSION");
        let win_ver = match pkg.split('.').collect::<Vec<_>>().as_slice() {
            [a, b, c, ..] => format!("{a}.{b}.{c}.0"),
            [a, b] => format!("{a}.{b}.0.0"),
            [a] => format!("{a}.0.0.0"),
            _ => "1.0.0.0".to_string(),
        };
        res.set("FileVersion", &win_ver);
        res.set("ProductVersion", &win_ver);
        let _ = res.compile();
    }
}
