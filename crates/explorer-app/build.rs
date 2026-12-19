fn main() {
    println!("cargo:rerun-if-changed=assets/oxiplorer.manifest");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        res.set_manifest_file("assets/oxiplorer.manifest");
        res.compile()
            .expect("failed to compile Windows resource manifest for OxiPlorer");
    }
}
