fn main() {
    slint_build::compile("ui/app.slint").expect("Failed to compile Slint UI");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=app-icon.rc");
        println!("cargo:rerun-if-changed=assets/molvi-flow.ico");
        embed_resource::compile("app-icon.rc", embed_resource::NONE)
            .manifest_required()
            .expect("Failed to embed the Molvi Flow icon");
    }
}
