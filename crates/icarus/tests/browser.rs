//! Real Docker + Moli smoke test. Gated by ICARUS_DOCKER_TESTS=1 like the pi bridge test.

use std::{path::Path, sync::Arc};

use icarus::browser::BrowserManager;
use icarus_plugin_api::BrowserTarget;
use uuid::Uuid;

fn enabled() -> bool {
    std::env::var("ICARUS_DOCKER_TESTS").ok().as_deref() == Some("1")
}

fn image() -> String {
    std::env::var("ICARUS_BROWSER_IMAGE").unwrap_or_else(|_| "icarus-moli:1.1.39".to_owned())
}

async fn docker(args: &[&str]) -> String {
    let output = tokio::process::Command::new("docker")
        .args(args)
        .output()
        .await
        .expect("docker");
    assert!(
        output.status.success(),
        "docker {:?}: {}{}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[tokio::test]
async fn moli_browser_opens_clicks_and_dies_with_pi() {
    if !enabled() {
        eprintln!("ICARUS_DOCKER_TESTS is not set: skipping the real Moli browser run");
        return;
    }
    let chat = Uuid::new_v4();
    let pi = format!("icarus-pi-test-{chat}-deadbeef");
    docker(&[
        "run",
        "-d",
        "--name",
        &pi,
        "debian:bookworm-slim",
        "sleep",
        "180",
    ])
    .await;
    let manager = Arc::new(BrowserManager::new(
        image(),
        Path::new(&format!("/tmp/icarus-browser-{chat}")),
    ));
    let browser = manager.door(Some(chat));

    let page = browser
        .open("https://example.com")
        .await
        .expect("open example.com");
    assert!(page.url.contains("example.com"), "{page:?}");
    assert!(page.title.to_lowercase().contains("example"), "{page:?}");
    assert!(!page.elements.is_empty(), "{page:?}");

    // Click the first link through the real CDP connection and see the navigation.
    let clicked = browser
        .click(&BrowserTarget::Ref {
            r#ref: page.elements[0].r#ref.clone(),
        })
        .await
        .expect("click");
    assert!(clicked.message.contains("Clicked"), "{}", clicked.message);
    let after = browser.snapshot(false).await.expect("snapshot");
    assert_ne!(after.url, page.url, "{after:?}");

    // Killing the pi container must kill the browser container through the shared PID namespace.
    docker(&["rm", "-f", &pi]).await;
    let mut gone = false;
    for _ in 0..50 {
        let remaining = docker(&[
            "ps",
            "-a",
            "-q",
            "--filter",
            &format!("label=pro.trousev.icarus.chat={chat}"),
        ])
        .await;
        if remaining.trim().is_empty() {
            gone = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(gone, "the browser container survived the pi container");
    manager.shutdown().await;
}
