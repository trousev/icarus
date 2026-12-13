//! `cargo build` must work on a clean clone — before the panel is built.
//!
//! When `crates/panel/dist` is missing we write a stub. In release an empty panel is a build error,
//! not a silent delivery of a binary that says "build the frontend".

use std::path::Path;

fn main() {
    // The product version: MAJOR.MINOR from Cargo.toml plus the commit count (./script/version).
    // A local build without it reports the Cargo version, which is only a base.
    let version = std::env::var("ICARUS_VERSION")
        .ok()
        .map(|version| version.trim().to_owned())
        .filter(|version| !version.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    println!("cargo:rustc-env=ICARUS_VERSION={version}");
    println!("cargo:rerun-if-env-changed=ICARUS_VERSION");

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
