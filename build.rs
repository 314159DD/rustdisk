// Bettet das Icon in die exe ein.
fn main() {
    println!("cargo:rerun-if-changed=brand/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("brand/icon.ico");
        res.compile().expect("icon resource");
    }
}
