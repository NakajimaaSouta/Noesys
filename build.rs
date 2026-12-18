// Embeds the app icon (assets/lumen.ico) in the Windows executables.
fn main() {
    println!("cargo:rerun-if-changed=assets/lumen.rc");
    println!("cargo:rerun-if-changed=assets/lumen.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/lumen.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
}
