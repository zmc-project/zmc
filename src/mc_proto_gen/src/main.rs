//! Генерує `src/mc_proto/src/opsbox_capnp.rs` зі схеми `src/mc_proto/schema/opsbox.capnp`.
//! Потребує компілятора `capnp` у `PATH`; запускається з `script/gen-capnp.sh`.

fn main() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../mc_proto");
    let out = root.join("src");
    capnpc::CompilerCommand::new()
        .src_prefix(root.join("schema"))
        .file(root.join("schema/opsbox.capnp"))
        .output_path(&out)
        .run()
        .expect("capnp compile");
}
