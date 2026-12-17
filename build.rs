fn main() {
    println!("cargo:rerun-if-changed=assets/windows-icon.rc");
    println!("cargo:rerun-if-changed=assets/listary-translate-plugin.ico");
    embed_resource::compile("assets/windows-icon.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("failed to embed the Windows application icon");
}
