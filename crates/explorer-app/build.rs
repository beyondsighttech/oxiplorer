fn main() {
    println!("cargo:rerun-if-changed=assets/oxiplorer.manifest");
    println!("cargo:rerun-if-changed=assets/oxiplorer.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.2.0".to_string());
        let mut res = winresource::WindowsResource::new();
        res.set_manifest_file("assets/oxiplorer.manifest");
        res.set_icon("assets/oxiplorer.ico");
        res.set("ProductName", "OxiPlorer");
        res.set(
            "FileDescription",
            "OxiPlorer — Fast Screen-Reader-First Windows File Explorer & Shell",
        );
        res.set("CompanyName", "Aakash / BeyondSightTech");
        res.set("InternalName", "oxiplorer");
        res.set("OriginalFilename", "oxiplorer.exe");
        res.set("LegalCopyright", "Copyright (c) 2026 Aakash (MIT License)");
        res.set("ProductVersion", &ver);
        res.set("FileVersion", &ver);
        res.compile()
            .expect("failed to compile Windows resource & version info for OxiPlorer");
    }
}
