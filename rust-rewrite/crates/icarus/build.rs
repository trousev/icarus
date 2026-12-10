//! `cargo build` must work on a clean clone — before the panel is built.
//!
//! When `crates/panel/dist` is missing we write a stub. In release an empty panel is a build error,
//! not a silent delivery of a binary that says "build the frontend".

use std::path::Path;

fn main() {
    println!("cargo::rerun-if-changed=../panel/dist");

    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../panel/dist");
    if dist.join("index.html").exists() {
        return;
    }
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo::error=crates/panel/dist is not built: ./script/panel --release");
        return;
    }
    std::fs::create_dir_all(&dist).expect("crates/panel/dist directory");
    std::fs::write(
        dist.join("index.html"),
        "<!doctype html><meta charset=\"utf-8\"><title>Icarus</title><p>Panel is not built: ./script/panel</p>",
    )
    .expect("panel stub");
}
