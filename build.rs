fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some(std::ffi::OsStr::new("windows")) {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Clipardos");
        res.set("FileDescription", "Clipardos");
        res.set("InternalName", "Clipardos");
        res.set("OriginalFilename", "Clipardos.exe");
        res.set("CompanyName", "Falks");
        res.set("LegalCopyright", "Copyright (c) 2026 Falks - licencia GPL-3.0");
        res.set("FileVersion", "1.0.0.0");
        res.set("ProductVersion", "1.0.0.0");
        let _ = res.compile();
    }
}
