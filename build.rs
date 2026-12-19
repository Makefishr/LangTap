fn main() {
    for file in ["res/app.rc", "res/app.ico", "res/app.manifest"] {
        println!("cargo:rerun-if-changed={file}");
    }
    embed_resource::compile("res/app.rc", embed_resource::NONE)
        .manifest_required()
        .unwrap();
}
