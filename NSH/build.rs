//! Embeds the Mailstream icon (`assets/app.rc`) in the Windows executable; other targets get
//! theirs from their bundle (`scripts/nsh-bundle.sh` on macOS).
fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/AppIcon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/app.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("embed the Windows icon resource");
    }
}
