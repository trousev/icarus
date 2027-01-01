//! `cargo build` must work on a clean clone — before the panel is built.
//!
//! When `crates/panel/dist` is not built we point rust-embed at the checked-in `panel-stub`
//! directory (the ignored `dist/.gitkeep` keeps the watched directory present on a clean clone).
//! Never write into `crates/panel/dist` from here: it is a watched build-script input, so creating
//! the stub there made cargo rebuild the service and every integration test on the next command.
//! In release an empty panel is a build error, not a silent delivery of a binary that says
//! "build the frontend".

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

    // Source revision for operations: ICARUS_REVISION wins (a release can pin it), otherwise the
    // short git hash of the checkout. A clean archive without .git simply has no revision.
    let revision = std::env::var("ICARUS_REVISION")
        .ok()
        .map(|revision| revision.trim().to_owned())
        .filter(|revision| !revision.is_empty())
        .or_else(|| {
            std::process::Command::new("git")
                .args(["rev-parse", "--short", "HEAD"])
                .output()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .filter(|revision| !revision.is_empty())
        })
        .unwrap_or_default();
    println!("cargo:rustc-env=ICARUS_REVISION={revision}");
    println!("cargo:rerun-if-env-changed=ICARUS_REVISION");

    println!("cargo::rerun-if-changed=../panel/dist");

    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../panel/dist");
    if dist.join("index.html").exists() {
        println!("cargo:rustc-env=ICARUS_PANEL_DIST=../panel/dist");
        return;
    }
    println!("cargo:rustc-env=ICARUS_PANEL_DIST=panel-stub");
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo::error=crates/panel/dist is not built: ./script/panel --release");
    }
}
