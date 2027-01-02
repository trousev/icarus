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

    // The live viewer gets JPEG screencast frames from the same session.
    let mut frames = None;
    for _ in 0..30 {
        if let Some((_, receiver)) = manager.subscribe(chat) {
            frames = Some(receiver);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let mut frames = frames.expect("the live screencast did not start");
    let frame = tokio::time::timeout(std::time::Duration::from_secs(8), frames.recv())
        .await
        .expect("no screencast frame within 8s")
        .expect("screencast channel closed");
    assert!(
        frame.jpeg.starts_with("/9j/"),
        "frame is not JPEG base64: {:.40}",
        frame.jpeg
    );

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

#[tokio::test]
async fn moli_browser_searches_cats_on_duckduckgo() {
    if !enabled() {
        eprintln!("ICARUS_DOCKER_TESTS is not set: skipping the real DuckDuckGo search");
        return;
    }
    let chat = Uuid::new_v4();
    let pi = format!("icarus-pi-test-{chat}-ddg00001");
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
        .open("https://duckduckgo.com")
        .await
        .expect("open DuckDuckGo");
    let input = page
        .elements
        .iter()
        .find(|element| {
            (element.role == "input" || element.role == "textarea")
                && (element.kind.as_deref() == Some("search")
                    || element.name.to_lowercase().contains("search")
                    || element
                        .placeholder
                        .as_deref()
                        .is_some_and(|p| p.to_lowercase().contains("search")))
        })
        .cloned()
        .unwrap_or_else(|| panic!("no search input on DuckDuckGo: {page:?}"));

    let typed = browser
        .fill(
            &BrowserTarget::Ref {
                r#ref: input.r#ref.clone(),
            },
            "cats",
        )
        .await
        .expect("type cats");
    assert!(typed.message.contains("Entered text"), "{}", typed.message);
    browser.press("Enter").await.expect("submit search");
    browser
        .wait(Some(6000), None)
        .await
        .expect("wait for results");
    let results = browser.snapshot(false).await.expect("snapshot results");
    let haystack = format!("{} {} {}", results.title, results.text, results.url).to_lowercase();
    assert!(
        haystack.contains("cat")
            && results.url.contains("duckduckgo.com")
            && results.url.contains("q=cats"),
        "DuckDuckGo did not search for cats: {results:?}"
    );
    assert!(
        results
            .elements
            .iter()
            .any(|element| element.role == "link" && !element.name.is_empty()),
        "DuckDuckGo results had no links: {results:?}"
    );
    assert!(
        results.text.to_lowercase().contains("cat"),
        "DuckDuckGo results text did not mention cats: {results:?}"
    );

    docker(&["rm", "-f", &pi]).await;
    manager.shutdown().await;
}
