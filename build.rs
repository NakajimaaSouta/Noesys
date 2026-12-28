// Embeds the app icon (assets/noesys.ico) in the Windows executables.
fn main() {
    println!("cargo:rerun-if-changed=assets/noesys.rc");
    println!("cargo:rerun-if-changed=assets/noesys.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/noesys.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
}
