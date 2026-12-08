//! `cargo build` must work on a clean clone — before the panel is built.
//!
//! When `web/dist` is missing we write a stub. In release an empty panel is a build error,
//! not a silent delivery of a binary that says "build the frontend".

use std::path::Path;

fn main() {
    println!("cargo::rerun-if-changed=../../web/dist");

    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    if dist.join("index.html").exists() {
        return;
    }
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo::error=web/dist is not built: pnpm -C web install && pnpm -C web build");
        return;
    }
    std::fs::create_dir_all(&dist).expect("web/dist directory");
    std::fs::write(
        dist.join("index.html"),
        "<!doctype html><meta charset=\"utf-8\"><title>Icarus</title><p>Panel is not built: pnpm -C web build</p>",
    )
    .expect("panel stub");
}
