//! The browser runtime for plugins: one Moli container per chat, tied to the chat's pi container,
//! driven over Chrome DevTools Protocol.
//!
//! Moli (`lexmount/moli`) is a small Rust browser engine, not Chromium. The container shares the
//! pi container's PID namespace, so killing pi kills the browser process at kernel level even if
//! this service disappears; `--rm` removes the container when its processes exit.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, bail};
use icarus_plugin_api::{Browser, BrowserAction, BrowserElement, BrowserPage, BrowserTarget};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

use futures_util::{SinkExt, StreamExt};

const CDP_PORT: &str = "9222";
const START_TIMEOUT: Duration = Duration::from_secs(10);
const READY_TIMEOUT: Duration = Duration::from_secs(15);

pub struct BrowserManager {
    image: String,
    tag: String,
    sessions: Mutex<HashMap<Uuid, Arc<Session>>>,
}

struct Session {
    container: String,
    port: u16,
    op: tokio::sync::Mutex<()>,
}

fn install_tag(data_dir: &std::path::Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in data_dir.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:08x}", hash as u32)
}

impl BrowserManager {
    pub fn new(image: impl Into<String>, data_dir: &std::path::Path) -> Self {
        Self {
            image: image.into(),
            tag: install_tag(data_dir),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn door(self: &Arc<Self>, chat_id: Option<Uuid>) -> Arc<dyn Browser> {
        Arc::new(BrowserDoor {
            manager: Arc::clone(self),
            chat_id,
        })
    }

    /// Graceful service shutdown: remove every browser container we started.
    pub async fn shutdown(&self) {
        let sessions: Vec<(Uuid, Arc<Session>)> = {
            let map = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.iter()
                .map(|(id, session)| (*id, Arc::clone(session)))
                .collect()
        };
        for (chat_id, session) in sessions {
            if let Err(error) = docker(&["rm", "-f", &session.container]).await {
                tracing::warn!(container = %session.container, error = %error, "could not remove browser container");
            }
            tracing::info!(chat = %chat_id, "browser container stopped");
        }
        if let Ok(mut map) = self.sessions.lock() {
            map.clear();
        }
    }

    fn existing(&self, chat_id: Uuid) -> Option<Arc<Session>> {
        self.sessions
            .lock()
            .ok()
            .and_then(|map| map.get(&chat_id).cloned())
    }

    async fn ensure(&self, chat_id: Uuid) -> anyhow::Result<Arc<Session>> {
        if let Some(session) = self.existing(chat_id) {
            let running = docker(&[
                "ps",
                "-q",
                "--filter",
                &format!("name=^{}$", session.container),
            ])
            .await
            .map(|out| !out.trim().is_empty())
            .unwrap_or(false);
            if running {
                return Ok(session);
            }
            self.remove_session(chat_id).await;
        }
        self.start(chat_id).await
    }

    async fn remove_session(&self, chat_id: Uuid) {
        let session = self
            .sessions
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&chat_id));
        if let Some(session) = session {
            let _ = docker(&["rm", "-f", &session.container]).await;
        }
    }

    async fn start(&self, chat_id: Uuid) -> anyhow::Result<Arc<Session>> {
        let pi = pi_container(chat_id).await?;
        let container = format!("icarus-browser-{}-{}", self.tag, chat_id);
        let _ = docker(&["rm", "-f", &container]).await;
        let pid = format!("container:{pi}");
        let label = format!("pro.trousev.icarus.chat={chat_id}");
        let outcome = docker(&[
            "run",
            "-d",
            "--rm",
            "--name",
            &container,
            "--label",
            &label,
            "--pid",
            &pid,
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--user",
            "65532:65532",
            "--read-only",
            "--tmpfs",
            "/tmp:rw,nosuid,nodev,size=128m,mode=1777",
            "--tmpfs",
            "/dev/shm:size=64m",
            "--publish",
            "127.0.0.1::9222",
            "--memory",
            "512m",
            "--pids-limit",
            "256",
            &self.image,
            "serve",
            "--lazy",
            "--port",
            CDP_PORT,
            "--host",
            "0.0.0.0",
        ])
        .await;
        if let Err(error) = outcome {
            let _ = docker(&["rm", "-f", &container]).await;
            return Err(error).context("starting the Moli browser container");
        }
        let port = match published_port(&container).await {
            Ok(port) => port,
            Err(error) => {
                let _ = docker(&["rm", "-f", &container]).await;
                return Err(error);
            }
        };
        if let Err(error) = wait_cdp(port).await {
            let _ = docker(&["rm", "-f", &container]).await;
            return Err(error);
        }
        let session = Arc::new(Session {
            container,
            port,
            op: tokio::sync::Mutex::new(()),
        });
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(chat_id, Arc::clone(&session));
        Ok(session)
    }
}

struct BrowserDoor {
    manager: Arc<BrowserManager>,
    chat_id: Option<Uuid>,
}

impl BrowserDoor {
    fn chat(&self) -> anyhow::Result<Uuid> {
        self.chat_id
            .ok_or_else(|| anyhow::anyhow!("the browser needs a chat"))
    }
}

#[async_trait::async_trait]
impl Browser for BrowserDoor {
    async fn open(&self, url: &str) -> anyhow::Result<BrowserPage> {
        let url = url.trim();
        if url.is_empty() {
            bail!("a URL is required");
        }
        let normalized = if url.contains("://") {
            url.to_owned()
        } else {
            format!("https://{url}")
        };
        if !normalized.starts_with("http://") && !normalized.starts_with("https://") {
            bail!("the browser opens http(s) URLs only");
        }
        let session = self.manager.ensure(self.chat()?).await?;
        let _guard = session.op.lock().await;
        let mut cdp = Cdp::connect(session.port).await?;
        cdp.call("Page.enable", json!({})).await?;
        cdp.call("Page.navigate", json!({"url": normalized}))
            .await?;
        wait_ready(&mut cdp).await?;
        snapshot_with(&mut cdp).await
    }

    async fn current_origin(&self) -> anyhow::Result<String> {
        let chat = self.chat()?;
        let session = self
            .manager
            .existing(chat)
            .ok_or_else(|| anyhow::anyhow!("no browser session is open"))?;
        let _guard = session.op.lock().await;
        let mut cdp = Cdp::connect(session.port).await?;
        let value = evaluate(&mut cdp, "location.origin").await?;
        Ok(value.as_str().unwrap_or("null").to_owned())
    }

    async fn snapshot(&self, interactive_only: bool) -> anyhow::Result<BrowserPage> {
        let session = self.manager.ensure(self.chat()?).await?;
        let _guard = session.op.lock().await;
        let mut cdp = Cdp::connect(session.port).await?;
        let mut page = snapshot_with(&mut cdp).await?;
        if interactive_only {
            page.text.clear();
        }
        Ok(page)
    }

    async fn click(&self, target: &BrowserTarget) -> anyhow::Result<BrowserAction> {
        let session = self.manager.ensure(self.chat()?).await?;
        let _guard = session.op.lock().await;
        let mut cdp = Cdp::connect(session.port).await?;
        let script = format!(
            r#"(function(t){{
                const find=()=>{{
                    if(t.by==='ref') return document.querySelector('[data-icarus-ref="'+t.ref+'"]');
                    if(t.by==='selector') return document.querySelector(t.selector);
                    const all=[...document.querySelectorAll('a,button,input,select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=radio],[role=tab],[role=menuitem],[contenteditable=true]')];
                    const wanted=(t.text||'').trim().toLowerCase();
                    return all.find(e=>((e.innerText||e.getAttribute('aria-label')||e.getAttribute('placeholder')||e.value||'').replace(/\s+/g,' ').trim().toLowerCase().includes(wanted)));
                }};
                const el=find();
                if(!el) throw new Error('element not found');
                el.scrollIntoView({{block:'center',inline:'center'}});
                el.click();
                return {{tag:el.tagName.toLowerCase(),name:(el.innerText||el.getAttribute('aria-label')||el.getAttribute('placeholder')||'').replace(/\s+/g,' ').trim().slice(0,80)}};
            }})({})"#,
            target_json(target)
        );
        let result = evaluate(&mut cdp, &script).await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        wait_ready(&mut cdp).await?;
        let tag = result
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or("element");
        let name = result.get("name").and_then(Value::as_str).unwrap_or("");
        let message = if name.is_empty() {
            format!("Clicked {tag}.")
        } else {
            format!("Clicked {tag} “{name}”.")
        };
        Ok(BrowserAction { message })
    }

    async fn fill(&self, target: &BrowserTarget, value: &str) -> anyhow::Result<BrowserAction> {
        let session = self.manager.ensure(self.chat()?).await?;
        let _guard = session.op.lock().await;
        let mut cdp = Cdp::connect(session.port).await?;
        let script = format!(
            r#"(function(t,v){{
                let el=null;
                if(t.by==='ref') el=document.querySelector('[data-icarus-ref="'+t.ref+'"]');
                else if(t.by==='selector') el=document.querySelector(t.selector);
                else {{
                    const all=[...document.querySelectorAll('input,textarea,select,[contenteditable=true]')];
                    const wanted=(t.text||'').trim().toLowerCase();
                    el=all.find(e=>((e.getAttribute('aria-label')||e.getAttribute('placeholder')||e.name||e.id||'').toLowerCase().includes(wanted)));
                }}
                if(!el) throw new Error('element not found');
                if(el.disabled || el.readOnly) throw new Error('element is not editable');
                el.scrollIntoView({{block:'center',inline:'center'}});
                el.focus();
                const tag=el.tagName.toLowerCase();
                if(tag==='select') {{
                    const option=[...el.options].find(o=>o.value===v || (o.textContent||'').trim()===v);
                    if(!option) throw new Error('option not found');
                    el.value=option.value;
                }} else if(el.isContentEditable) {{
                    el.textContent=v;
                }} else {{
                    const proto=tag==='textarea'?HTMLTextAreaElement.prototype:HTMLInputElement.prototype;
                    const setter=Object.getOwnPropertyDescriptor(proto,'value').set;
                    setter.call(el,v);
                }}
                if(tag==='input'||tag==='textarea'||tag==='select') {{
                    el.dispatchEvent(new Event('input',{{bubbles:true}}));
                    el.dispatchEvent(new Event('change',{{bubbles:true}}));
                }} else {{
                    el.dispatchEvent(new InputEvent('input',{{bubbles:true,inputType:'insertText',data:v}}));
                }}
                const label=(el.getAttribute('aria-label')||el.getAttribute('placeholder')||el.getAttribute('name')||el.id||'').slice(0,80);
                return {{tag,label}};
            }})({},{})"#,
            target_json(target),
            serde_json::to_string(value)?
        );
        let result = evaluate(&mut cdp, &script).await?;
        let tag = result.get("tag").and_then(Value::as_str).unwrap_or("field");
        let label = result.get("label").and_then(Value::as_str).unwrap_or("");
        let message = if label.is_empty() {
            format!("Entered text into {tag}.")
        } else {
            format!("Entered text into {tag} “{label}”.")
        };
        Ok(BrowserAction { message })
    }

    async fn select(&self, target: &BrowserTarget, value: &str) -> anyhow::Result<BrowserAction> {
        self.fill(target, value).await
    }

    async fn press(&self, key: &str) -> anyhow::Result<BrowserAction> {
        let session = self.manager.ensure(self.chat()?).await?;
        let _guard = session.op.lock().await;
        let mut cdp = Cdp::connect(session.port).await?;
        let key = key.trim();
        if key.is_empty() {
            bail!("a key is required");
        }
        let (code, vk) = match key.to_lowercase().as_str() {
            "enter" | "return" => ("Enter", 13),
            "tab" => ("Tab", 9),
            "escape" | "esc" => ("Escape", 27),
            "backspace" => ("Backspace", 8),
            "delete" => ("Delete", 46),
            "arrowdown" | "down" => ("ArrowDown", 40),
            "arrowup" | "up" => ("ArrowUp", 38),
            "arrowleft" | "left" => ("ArrowLeft", 37),
            "arrowright" | "right" => ("ArrowRight", 39),
            " " | "space" => ("Space", 32),
            _ => (key, 0),
        };
        let mut params = json!({"type": "rawKeyDown", "key": key, "code": code});
        if vk > 0 {
            params["windowsVirtualKeyCode"] = json!(vk);
            params["nativeVirtualKeyCode"] = json!(vk);
        }
        cdp.call("Input.dispatchKeyEvent", params.clone()).await?;
        let mut up = params;
        up["type"] = json!("keyUp");
        cdp.call("Input.dispatchKeyEvent", up).await?;
        if matches!(key.to_lowercase().as_str(), "enter" | "return" | "tab") {
            tokio::time::sleep(Duration::from_millis(150)).await;
            wait_ready(&mut cdp).await?;
        }
        Ok(BrowserAction {
            message: format!("Pressed {key}."),
        })
    }

    async fn scroll(&self, delta_y: i32) -> anyhow::Result<BrowserAction> {
        let session = self.manager.ensure(self.chat()?).await?;
        let _guard = session.op.lock().await;
        let mut cdp = Cdp::connect(session.port).await?;
        let script = format!(
            "(()=>{{window.scrollBy(0,{delta_y});return {{y:Math.round(window.scrollY),h:document.documentElement.scrollHeight}};}})()"
        );
        let result = evaluate(&mut cdp, &script).await?;
        let y = result.get("y").and_then(Value::as_i64).unwrap_or(0);
        let h = result.get("h").and_then(Value::as_i64).unwrap_or(0);
        Ok(BrowserAction {
            message: format!("Scrolled to y={y} of {h}."),
        })
    }

    async fn wait(&self, ms: Option<u64>, selector: Option<&str>) -> anyhow::Result<BrowserAction> {
        let session = self.manager.ensure(self.chat()?).await?;
        let _guard = session.op.lock().await;
        if let Some(selector) = selector.map(str::trim).filter(|value| !value.is_empty()) {
            let deadline =
                tokio::time::Instant::now() + Duration::from_millis(ms.unwrap_or(5000).min(30000));
            let mut cdp = Cdp::connect(session.port).await?;
            let script = format!(
                "({}).querySelector({}) !== null",
                "document",
                serde_json::to_string(selector)?
            );
            loop {
                if evaluate(&mut cdp, &script)
                    .await
                    .ok()
                    .and_then(|v| v.as_bool())
                    == Some(true)
                {
                    return Ok(BrowserAction {
                        message: format!("Element “{selector}” appeared."),
                    });
                }
                if tokio::time::Instant::now() >= deadline {
                    bail!("the element “{selector}” did not appear in time");
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }
        tokio::time::sleep(Duration::from_millis(ms.unwrap_or(500).min(30000))).await;
        Ok(BrowserAction {
            message: "Waited.".to_owned(),
        })
    }

    async fn back(&self) -> anyhow::Result<BrowserAction> {
        let session = self.manager.ensure(self.chat()?).await?;
        let _guard = session.op.lock().await;
        let mut cdp = Cdp::connect(session.port).await?;
        evaluate(&mut cdp, "history.back(); true").await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        wait_ready(&mut cdp).await?;
        Ok(BrowserAction {
            message: "Went back.".to_owned(),
        })
    }

    async fn reload(&self) -> anyhow::Result<BrowserAction> {
        let session = self.manager.ensure(self.chat()?).await?;
        let _guard = session.op.lock().await;
        let mut cdp = Cdp::connect(session.port).await?;
        cdp.call("Page.enable", json!({})).await?;
        cdp.call("Page.reload", json!({})).await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        wait_ready(&mut cdp).await?;
        Ok(BrowserAction {
            message: "Reloaded.".to_owned(),
        })
    }

    async fn close(&self) -> anyhow::Result<()> {
        self.manager.remove_session(self.chat()?).await;
        Ok(())
    }
}

fn target_json(target: &BrowserTarget) -> String {
    serde_json::to_string(target).unwrap_or_else(|_| "{}".to_owned())
}

async fn pi_container(chat_id: Uuid) -> anyhow::Result<String> {
    let output = docker(&[
        "ps",
        "--format",
        "{{.Names}}",
        "--filter",
        "name=icarus-pi-",
    ])
    .await?;
    let needle = format!("-{chat_id}-");
    output
        .lines()
        .map(str::trim)
        .find(|name| name.starts_with("icarus-pi-") && name.contains(&needle))
        .map(str::to_owned)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "the chat's agent container is not running; the browser starts inside a turn"
            )
        })
}

async fn published_port(container: &str) -> anyhow::Result<u16> {
    let output = docker(&["port", container, &format!("{CDP_PORT}/tcp")]).await?;
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Docker did not report the browser port"))?;
    let port = line
        .rsplit(':')
        .next()
        .and_then(|port| port.parse::<u16>().ok())
        .ok_or_else(|| anyhow::anyhow!("unexpected Docker port line `{line}`"))?;
    Ok(port)
}

async fn wait_cdp(port: u16) -> anyhow::Result<()> {
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + START_TIMEOUT;
    let url = format!("http://127.0.0.1:{port}/json/version");
    loop {
        if let Ok(response) = client.get(&url).send().await
            && response.status().is_success()
        {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("the Moli browser did not start its CDP server in time");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn docker(args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new("docker")
        .args(args)
        .output()
        .await
        .context("running docker: docker is not installed or not running")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        bail!("docker {}: {detail}", args.first().copied().unwrap_or(""));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

struct Cdp {
    stream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    next_id: u64,
}

impl Cdp {
    async fn connect(port: u16) -> anyhow::Result<Self> {
        let client = reqwest::Client::new();
        let list: Value = client
            .get(format!("http://127.0.0.1:{port}/json/list"))
            .send()
            .await
            .context("listing Moli CDP targets")?
            .error_for_status()
            .context("listing Moli CDP targets")?
            .json()
            .await
            .context("reading Moli CDP targets")?;
        let ws_url = list
            .as_array()
            .and_then(|targets| {
                targets
                    .iter()
                    .find(|target| target.get("type").and_then(Value::as_str) == Some("page"))
                    .and_then(|target| target.get("webSocketDebuggerUrl"))
                    .and_then(Value::as_str)
            })
            .ok_or_else(|| anyhow::anyhow!("Moli has no page target"))?;
        // Moli binds 0.0.0.0 inside the container and reports that address in its CDP URLs;
        // the published port lives on 127.0.0.1 on the host.
        let mut ws_url = url::Url::parse(ws_url).context("parsing the Moli CDP URL")?;
        ws_url
            .set_host(Some("127.0.0.1"))
            .map_err(|_| anyhow::anyhow!("invalid Moli CDP host"))?;
        ws_url
            .set_port(Some(port))
            .map_err(|_| anyhow::anyhow!("invalid Moli CDP port"))?;
        let (stream, _) = tokio_tungstenite::connect_async(ws_url.as_str())
            .await
            .context("connecting to Moli CDP")?;
        Ok(Self { stream, next_id: 1 })
    }

    async fn call(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let request = json!({"id": id, "method": method, "params": params});
        self.stream
            .send(Message::Text(request.to_string().into()))
            .await
            .context("sending a CDP command")?;
        loop {
            let message = self
                .stream
                .next()
                .await
                .ok_or_else(|| anyhow::anyhow!("the Moli CDP connection closed"))?
                .context("reading a CDP reply")?;
            match message {
                Message::Text(text) => {
                    let value: Value =
                        serde_json::from_str(&text).context("parsing a CDP reply")?;
                    if value.get("id").and_then(Value::as_u64) != Some(id) {
                        continue;
                    }
                    if let Some(error) = value.get("error") {
                        let message = error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("CDP command failed");
                        bail!("{message}");
                    }
                    return Ok(value.get("result").cloned().unwrap_or(Value::Null));
                }
                Message::Ping(payload) => {
                    let _ = self.stream.send(Message::Pong(payload)).await;
                }
                Message::Close(_) => bail!("the Moli CDP connection closed"),
                _ => {}
            }
        }
    }
}

async fn evaluate(cdp: &mut Cdp, expression: &str) -> anyhow::Result<Value> {
    let result = cdp
        .call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
            }),
        )
        .await?;
    if let Some(exception) = result.get("exceptionDetails") {
        let text = exception
            .get("exception")
            .and_then(|exception| exception.get("description"))
            .and_then(Value::as_str)
            .or_else(|| exception.get("text").and_then(Value::as_str))
            .unwrap_or("browser script failed");
        bail!("{text}");
    }
    Ok(result
        .get("result")
        .and_then(|value| value.get("value"))
        .cloned()
        .unwrap_or(Value::Null))
}

async fn wait_ready(cdp: &mut Cdp) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    loop {
        if evaluate(cdp, "document.readyState")
            .await
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .as_deref()
            == Some("complete")
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("the page did not finish loading in time");
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

const SNAPSHOT_JS: &str = r#"(function(){
    document.querySelectorAll('[data-icarus-ref]').forEach(e=>e.removeAttribute('data-icarus-ref'));
    const visible=el=>{
        const r=el.getBoundingClientRect();
        const s=getComputedStyle(el);
        return r.width>0 && r.height>0 && s.visibility!=='hidden' && s.display!=='none';
    };
    const labelledBy=el=>{
        const id=el.getAttribute('aria-labelledby');
        if(!id) return '';
        return id.split(/\s+/).map(x=>document.getElementById(x)?.innerText||'').join(' ').trim();
    };
    const labelFor=el=>{
        if(el.id){
            const l=document.querySelector('label[for="'+CSS.escape(el.id)+'"]');
            if(l) return l.innerText||'';
        }
        const p=el.closest('label');
        return p?(p.innerText||''):'';
    };
    const selector='a,button,input,select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=radio],[role=tab],[role=menuitem],[contenteditable=true]';
    let idx=0;
    const elements=[];
    for(const el of document.querySelectorAll(selector)){
        if(elements.length>=120) break;
        if(!visible(el)) continue;
        const tag=el.tagName.toLowerCase();
        const type=(el.getAttribute('type')||'').toLowerCase();
        if(tag==='input' && (type==='hidden' || type==='file')) continue;
        idx++;
        const ref='e'+idx;
        el.setAttribute('data-icarus-ref',ref);
        let role = tag==='a'?'link':tag==='summary'?'button':tag==='input'?(type==='checkbox'?'checkbox':type==='radio'?'radio':(type==='submit'||type==='button')?'button':'input'):tag;
        if(tag!=='a' && tag!=='button' && tag!=='input' && tag!=='select' && tag!=='textarea'){
            const explicit=el.getAttribute('role');
            if(explicit) role=explicit;
        }
        if(el.isContentEditable) role='input';
        let name=(el.getAttribute('aria-label')||labelledBy(el)||el.getAttribute('placeholder')||labelFor(el)||el.innerText||el.getAttribute('title')||el.getAttribute('alt')||'').replace(/\s+/g,' ').trim();
        if(name.length>160) name=name.slice(0,160)+'…';
        const item={ref,role,name};
        if(tag==='input'||tag==='button'||el.isContentEditable){ if(type) item.kind=type; }
        const ph=el.getAttribute('placeholder');
        if(ph) item.placeholder=ph;
        if(tag==='a'){ const href=el.getAttribute('href'); if(href) item.href=href.slice(0,300); }
        if(el.disabled || el.getAttribute('aria-disabled')==='true') item.disabled=true;
        if(type==='checkbox'||type==='radio'||el.getAttribute('role')==='checkbox'||el.getAttribute('role')==='radio'){
            item.checked = (el.checked===true) || el.getAttribute('aria-checked')==='true';
        }
        elements.push(item);
    }
    let text=(document.body && document.body.innerText || '').replace(/\s+/g,' ').trim();
    if(text.length>6000) text=text.slice(0,6000)+'…';
    return {url:location.href,title:document.title||'',text,elements};
})()"#;

#[derive(Deserialize)]
struct RawPage {
    url: String,
    title: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    elements: Vec<RawElement>,
}

#[derive(Deserialize)]
struct RawElement {
    #[serde(rename = "ref")]
    r#ref: String,
    role: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    placeholder: Option<String>,
    #[serde(default)]
    href: Option<String>,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    checked: Option<bool>,
}

async fn snapshot_with(cdp: &mut Cdp) -> anyhow::Result<BrowserPage> {
    let value = evaluate(cdp, SNAPSHOT_JS).await?;
    let raw: RawPage = serde_json::from_value(value).context("parsing the page snapshot")?;
    Ok(BrowserPage {
        url: raw.url,
        title: raw.title,
        text: raw.text,
        elements: raw
            .elements
            .into_iter()
            .map(|element| BrowserElement {
                r#ref: element.r#ref,
                role: element.role,
                name: element.name,
                kind: element.kind,
                placeholder: element.placeholder,
                href: element.href,
                disabled: element.disabled,
                checked: element.checked,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installation_tag_is_stable_and_short() {
        let a = install_tag(std::path::Path::new("/tmp/icarus-a"));
        let b = install_tag(std::path::Path::new("/tmp/icarus-a"));
        let c = install_tag(std::path::Path::new("/tmp/icarus-b"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 8);
    }
}
