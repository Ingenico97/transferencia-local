fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon.png");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Transferencia Local");
        res.set(
            "FileDescription",
            "Transferencia Local - Chat personal P2P en red local",
        );
        if let Err(e) = res.compile() {
            panic!("failed to compile Windows icon resource: {e}");
        }
    }
}
