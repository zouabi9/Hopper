//! Embeds the Hopper icon into the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon/hopper.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon/hopper.ico");
        res.compile().expect("embedding the Windows icon");
    }
}
