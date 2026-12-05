//! `cargo build` должен работать на чистом клоне — до того, как собрана панель.
//!
//! Если `web/dist` ещё нет, кладём заглушку. В release пустая панель — ошибка сборки,
//! а не тихая поставка бинарника с «соберите фронт».

use std::path::Path;

fn main() {
    println!("cargo::rerun-if-changed=../../web/dist");

    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    if dist.join("index.html").exists() {
        return;
    }
    if std::env::var("PROFILE").as_deref() == Ok("release") {
        println!("cargo::error=web/dist не собран: pnpm -C web install && pnpm -C web build");
        return;
    }
    std::fs::create_dir_all(&dist).expect("каталог web/dist");
    std::fs::write(
        dist.join("index.html"),
        "<!doctype html><meta charset=\"utf-8\"><title>Икар</title><p>Панель не собрана: pnpm -C web build</p>",
    )
    .expect("заглушка панели");
}
