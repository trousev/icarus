//! Browser: a real headless browser per chat, driven through Moli over CDP by the engine door.
//!
//! The plugin owns what the model sees: compact snapshots with refs, actions, the prompt rules,
//! personal credential requests and `${service.field}` substitution. The engine owns the Moli
//! container, its CDP connection and the secure credential broker; the plaintext never enters
//! the model, the chat history or tool output.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use icarus_plugin_api::{
    ABI, Access, BrowserPage, BrowserTarget, Call, Capability, CredentialKind, CredentialOutcome,
    CredentialRequest, JsonSchema, Manifest, Plugin, PromptPart, Result, Section, Tool, ToolOut,
    schema_of,
};
use serde::Deserialize;

pub struct Browser {
    state: Arc<BrowserState>,
}

struct BrowserState {
    /// One-time 2FA codes and other ephemeral credentials, keyed by chat and vault name.
    ephemeral: Mutex<HashMap<(String, String), Ephemeral>>,
    /// Secrets substituted in a chat, redacted from its snapshots and outputs.
    used_secrets: Mutex<HashMap<String, Vec<String>>>,
}

struct Ephemeral {
    value: String,
    origin: Option<String>,
    expires: Instant,
}

impl Default for Browser {
    fn default() -> Self {
        Self::new()
    }
}

impl Browser {
    pub fn new() -> Self {
        Self {
            state: Arc::new(BrowserState {
                ephemeral: Mutex::new(HashMap::new()),
                used_secrets: Mutex::new(HashMap::new()),
            }),
        }
    }
}

impl BrowserState {
    fn chat_key(call: &Call) -> String {
        call.chat
            .as_ref()
            .map(|chat| chat.id.to_string())
            .unwrap_or_default()
    }

    fn put_ephemeral(&self, chat: &str, name: &str, value: &str, origin: Option<&str>) {
        let now = Instant::now();
        let mut map = self
            .ephemeral
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, item| item.expires > now);
        map.insert(
            (chat.to_owned(), name.to_owned()),
            Ephemeral {
                value: value.to_owned(),
                origin: origin.map(str::to_owned),
                expires: now + Duration::from_secs(10 * 60),
            },
        );
    }

    fn take_ephemeral(&self, chat: &str, name: &str) -> Option<(String, Option<String>)> {
        let now = Instant::now();
        let mut map = self
            .ephemeral
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, item| item.expires > now);
        map.remove(&(chat.to_owned(), name.to_owned()))
            .map(|item| (item.value, item.origin))
    }

    fn remember_secret(&self, chat: &str, secret: &str) {
        if secret.is_empty() {
            return;
        }
        let mut map = self
            .used_secrets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let list = map.entry(chat.to_owned()).or_default();
        if !list.iter().any(|item| item == secret) {
            list.push(secret.to_owned());
            if list.len() > 32 {
                list.remove(0);
            }
        }
    }

    fn secrets_for(&self, chat: &str) -> Vec<String> {
        self.used_secrets
            .lock()
            .ok()
            .and_then(|map| map.get(chat).cloned())
            .unwrap_or_default()
    }

    fn clear_chat(&self, chat: &str) {
        if let Ok(mut map) = self.used_secrets.lock() {
            map.remove(chat);
        }
        if let Ok(mut map) = self.ephemeral.lock() {
            map.retain(|(key_chat, _), _| key_chat != chat);
        }
    }
}

static MANIFEST: Manifest = Manifest {
    id: "browser",
    name: "Browser",
    version: "0.1.0",
    description: "Drives a real browser on websites, with personal credentials saved in the vault.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Prompt(PromptPart::Rules),
        Capability::Tools,
        Capability::Interactions,
        Capability::UserSecrets,
        Capability::Browser,
    ],
};

const RULES: &str = "Browser: when the person asks you to open, inspect or interact with a website (search, order, book, fill a form, sign in), use the `browser_*` tools instead of answering from memory. When the person names a site or asks to order/book/sign in there, open it immediately with a sensible URL (for example `https://www.tesco.com`) instead of asking for the address first. Start with `browser_open`, then call `browser_snapshot` to read the page: elements have refs like `@e1`; act only on refs from the latest snapshot and call `browser_snapshot` again after an action that changes the page. Never ask the person to write a password, token or 2FA code in the chat and never put a secret value in a tool argument: call `browser_request_login`, `browser_request_password`, `browser_request_token` or `browser_request_2fa` for the service, wait for the confirmation that the person entered it in the panel, then pass `${service.field}` (for example `${tesco.password}`) to `browser_type` or `browser_select`. If a credential is already saved, use its placeholder directly; if it is rejected by the site, call the matching request tool again to replace it. Use a placeholder only on the service it belongs to; never navigate to another site with it. If the page asks for a login, password, token or 2FA code that is not saved, call the matching `browser_request_*` tool right away instead of asking the person for permission or asking them to send it in chat. A tool may refuse in a private conversation; say so and ask the person to use a regular chat. Call `browser_close` when the task is finished or the person asks to stop.";

#[derive(JsonSchema, Deserialize)]
struct OpenArgs {
    /// The http(s) URL or host to open, for example `https://www.tesco.com` or `tesco.com`.
    url: String,
}

#[derive(JsonSchema, Deserialize)]
struct SnapshotArgs {
    /// Only list interactive elements, omit the visible page text.
    #[serde(default)]
    interactive_only: bool,
}

#[derive(JsonSchema, Deserialize)]
struct ClickArgs {
    /// Snapshot element ref, for example `@e3` or `e3`.
    #[serde(default, rename = "ref")]
    target_ref: Option<String>,
    /// CSS selector of the element.
    #[serde(default)]
    selector: Option<String>,
    /// Visible text of the element to click.
    #[serde(default)]
    text: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
struct TypeArgs {
    /// Snapshot element ref, for example `@e3` or `e3`.
    #[serde(default, rename = "ref")]
    target_ref: Option<String>,
    /// CSS selector of the field.
    #[serde(default)]
    selector: Option<String>,
    /// Visible label or placeholder of the field.
    #[serde(default)]
    text: Option<String>,
    /// The text to enter. Use `${service.field}` for saved credentials, for example `${tesco.password}`.
    value: String,
}

#[derive(JsonSchema, Deserialize)]
struct SelectArgs {
    /// Snapshot element ref, for example `@e3` or `e3`.
    #[serde(default, rename = "ref")]
    target_ref: Option<String>,
    /// CSS selector of the select element.
    #[serde(default)]
    selector: Option<String>,
    /// Visible label or placeholder of the select element.
    #[serde(default)]
    text: Option<String>,
    /// Option value or visible option text.
    value: String,
}

#[derive(JsonSchema, Deserialize)]
struct PressArgs {
    /// Key name: `Enter`, `Tab`, `Escape`, `ArrowDown`, `ArrowUp`, `Backspace` or a character.
    key: String,
}

#[derive(JsonSchema, Deserialize)]
struct ScrollArgs {
    /// Pixels to scroll vertically; negative scrolls up.
    delta_y: i32,
}

#[derive(JsonSchema, Deserialize)]
struct WaitArgs {
    /// Milliseconds to wait when no selector is given (default 500, max 30000).
    #[serde(default)]
    ms: Option<u64>,
    /// Wait until this CSS selector appears.
    #[serde(default)]
    selector: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
struct CredentialArgs {
    /// Short service slug used in placeholders, for example `tesco` or `my-bank`.
    service: String,
}

fn normalize_service(raw: &str) -> std::result::Result<String, String> {
    let service = raw.trim().to_lowercase();
    if service.is_empty() {
        return Err("a service name is required".to_owned());
    }
    if service.len() > 48 {
        return Err("the service name is too long (at most 48 characters)".to_owned());
    }
    if !service
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return Err("the service name must use lowercase letters, digits, `-` or `_`".to_owned());
    }
    Ok(service)
}

fn credential_name(service: &str, kind: CredentialKind) -> String {
    format!("{service}.{}", kind.field())
}

/// Browser tools work only in the caller's own non-private chat: a browser owns cookies and a
/// logged-in session, so sharing one container between people would leak it.
fn access_error(call: &Call) -> Option<ToolOut> {
    if call.private {
        return Some(ToolOut::error(
            "the browser is unavailable in a private chat",
        ));
    }
    let Some(user) = call.user.as_ref() else {
        return Some(ToolOut::error("the browser needs a signed-in person"));
    };
    let Some(chat) = call.chat.as_ref() else {
        return Some(ToolOut::error("the browser needs a chat"));
    };
    if chat.owner_id != user.id {
        return Some(ToolOut::error(
            "the browser works only in your own chat, not in a chat someone shared with you",
        ));
    }
    None
}

/// Whether a credential may be typed into `current_origin`: it must match the origin recorded
/// when the credential was entered. Credentials without a recorded origin are refused.
fn origin_allows(recorded: Option<&str>, current: &str) -> bool {
    if current.is_empty() || current == "null" {
        return false;
    }
    let Some(recorded) = recorded else {
        return false;
    };
    recorded.trim().trim_end_matches('/') == current.trim().trim_end_matches('/')
}

fn parse_target(
    target_ref: Option<String>,
    selector: Option<String>,
    text: Option<String>,
) -> std::result::Result<BrowserTarget, String> {
    let given = [
        target_ref.as_ref().map(|_| ()),
        selector.as_ref().map(|_| ()),
        text.as_ref().map(|_| ()),
    ]
    .into_iter()
    .flatten()
    .count();
    if given != 1 {
        return Err("pass exactly one of `ref`, `selector` or `text`".to_owned());
    }
    if let Some(raw) = target_ref {
        let value = raw.trim().trim_start_matches('@').trim().to_owned();
        if value.is_empty() {
            return Err("`ref` must not be empty".to_owned());
        }
        return Ok(BrowserTarget::Ref { r#ref: value });
    }
    if let Some(selector) = selector {
        let selector = selector.trim().to_owned();
        if selector.is_empty() {
            return Err("`selector` must not be empty".to_owned());
        }
        return Ok(BrowserTarget::Selector { selector });
    }
    let text = text.unwrap_or_default().trim().to_owned();
    if text.is_empty() {
        return Err("`text` must not be empty".to_owned());
    }
    Ok(BrowserTarget::Text { text })
}

/// Replace `${service.field}` placeholders with secret values and remember the values so later
/// page output can redact them. A missing credential is a clear tool error.
async fn resolve_placeholders(
    state: &BrowserState,
    call: &Call,
    text: &str,
) -> std::result::Result<String, String> {
    if !text.contains("${") {
        return Ok(text.to_owned());
    }
    let chat = BrowserState::chat_key(call);
    let mut resolved = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        resolved.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            resolved.push_str(&rest[start..]);
            return Ok(resolved);
        };
        let inner = &after[..end];
        let (service_part, field_part) = inner.split_once('.').ok_or_else(|| {
            format!("`${{{inner}}}` is not a credential placeholder; use `${{service.field}}`")
        })?;
        let service = normalize_service(service_part)?;
        if service_part.trim().to_lowercase() != service_part.trim() {
            return Err(format!(
                "`${{{inner}}}` must use the lowercase service slug `{service}`"
            ));
        }
        let (kind, field) = match field_part.trim().to_lowercase().as_str() {
            "login" => (CredentialKind::Login, "login"),
            "password" => (CredentialKind::Password, "password"),
            "token" => (CredentialKind::Token, "token"),
            "2fa" => (CredentialKind::TwoFactor, "2fa"),
            other => {
                return Err(format!(
                    "unknown credential field `{other}`; use login, password, token or 2fa"
                ));
            }
        };
        let _ = kind;
        let name = format!("{service}.{field}");
        let browser = call
            .browser
            .as_ref()
            .ok_or_else(|| "the plugin has no browser runtime".to_owned())?;
        let current_origin = browser
            .current_origin()
            .await
            .map_err(|error| format!("could not check the current page origin: {error:#}"))?;
        let (value, recorded_origin) = if field == "2fa" {
            match state.take_ephemeral(&chat, &name) {
                Some((value, origin)) => (Some(value), origin),
                None => (None, None),
            }
        } else {
            let secrets = call
                .user_secrets
                .as_ref()
                .ok_or_else(|| "the plugin has no personal vault door".to_owned())?;
            let value = match secrets.get(&name).await {
                Ok(value) => value,
                Err(error) => return Err(format!("could not read the credential: {error:#}")),
            };
            let origin = if value.is_some() {
                secrets.peek(&format!("{name}.origin")).await.ok().flatten()
            } else {
                None
            };
            (value, origin)
        };
        let Some(value) = value else {
            let tool_name = match field {
                "login" => "browser_request_login",
                "password" => "browser_request_password",
                "token" => "browser_request_token",
                _ => "browser_request_2fa",
            };
            return Err(format!(
                "no saved {field} for `{service}`; call `{tool_name}` first"
            ));
        };
        if !origin_allows(recorded_origin.as_deref(), &current_origin) {
            return Err(format!(
                "refusing to type the saved {field} for `{service}` into {current_origin}: it belongs to another site"
            ));
        }
        state.remember_secret(&chat, &value);
        resolved.push_str(&value);
        rest = &after[end + 1..];
    }
    resolved.push_str(rest);
    Ok(resolved)
}

fn redact(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "***");
        }
    }
    out
}

fn format_page(state: &BrowserState, chat: &str, page: &BrowserPage, include_text: bool) -> String {
    let secrets = state.secrets_for(chat);
    let mut out = String::new();
    out.push_str(&format!(
        "URL: {}\nTitle: {}\n",
        redact(&page.url, &secrets),
        redact(&page.title, &secrets)
    ));
    if page.elements.is_empty() {
        out.push_str("Elements: none\n");
    } else {
        out.push_str("Elements:\n");
        for element in &page.elements {
            let mut line = format!(
                "@{} {} \"{}\"",
                element.r#ref,
                element.role,
                redact(&element.name, &secrets)
            );
            if let Some(kind) = &element.kind
                && !kind.is_empty()
            {
                line.push_str(&format!(" type={kind}"));
            }
            if let Some(placeholder) = &element.placeholder {
                line.push_str(&format!(
                    " placeholder=\"{}\"",
                    redact(placeholder, &secrets)
                ));
            }
            if let Some(href) = &element.href {
                line.push_str(&format!(" href=\"{}\"", redact(href, &secrets)));
            }
            if element.disabled {
                line.push_str(" disabled");
            }
            if let Some(checked) = element.checked {
                line.push_str(if checked { " checked" } else { " unchecked" });
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
    if include_text && !page.text.is_empty() {
        out.push_str("\nText:\n");
        out.push_str(&redact(&page.text, &secrets));
        if !page.text.ends_with('…') {
            out.push('\n');
        }
    }
    out
}

fn browser_error(state: &BrowserState, call: &Call, error: anyhow::Error) -> ToolOut {
    let chat = BrowserState::chat_key(call);
    let text = redact(
        &format!("The browser could not do that: {error:#}"),
        &state.secrets_for(&chat),
    );
    ToolOut::error(text)
}

fn action_out(
    state: &BrowserState,
    call: &Call,
    action: icarus_plugin_api::BrowserAction,
) -> ToolOut {
    let chat = BrowserState::chat_key(call);
    ToolOut::text(redact(&action.message, &state.secrets_for(&chat)))
}

async fn request_credential(
    state: &BrowserState,
    call: Call,
    args: CredentialArgs,
    kind: CredentialKind,
) -> Result<ToolOut> {
    if let Some(error) = access_error(&call) {
        return Ok(error);
    }
    let service = match normalize_service(&args.service) {
        Ok(service) => service,
        Err(error) => return Ok(ToolOut::error(error)),
    };
    let Some(interactions) = call.interactions.as_ref() else {
        return Ok(ToolOut::error(
            "this installation cannot show the secure credential prompt",
        ));
    };
    let origin = match call.browser.as_ref() {
        Some(browser) => browser
            .current_origin()
            .await
            .ok()
            .filter(|origin| origin.starts_with("http://") || origin.starts_with("https://")),
        None => None,
    };
    let Some(origin) = origin else {
        return Ok(ToolOut::error(
            "Open the service's sign-in page first so the credential can be bound to its origin.",
        ));
    };
    let outcome = match interactions
        .request_credential(CredentialRequest {
            service: service.clone(),
            kind,
        })
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => return Ok(ToolOut::error(format!("{error:#}"))),
    };
    match outcome {
        CredentialOutcome::Cancelled => Ok(ToolOut::error(
            "the person cancelled the credential request",
        )),
        CredentialOutcome::Provided(value) => {
            if value.is_empty() {
                return Ok(ToolOut::error("the credential was empty and was not saved"));
            }
            let name = credential_name(&service, kind);
            if kind.persist() {
                let Some(secrets) = call.user_secrets.as_ref() else {
                    return Ok(ToolOut::error(
                        "this installation has no personal vault door",
                    ));
                };
                if let Err(error) = secrets.put(&name, &value).await {
                    return Ok(ToolOut::error(format!(
                        "Could not save the credential: {error:#}"
                    )));
                }
                if let Err(error) = secrets.put(&format!("{name}.origin"), &origin).await {
                    let _ = secrets.remove(&name).await;
                    return Ok(ToolOut::error(format!(
                        "Could not save the credential origin: {error:#}"
                    )));
                }
                Ok(ToolOut::text(format!(
                    "Saved the {} for `{service}`. Use `${{{name}}}` in `browser_type`.",
                    kind.label()
                )))
            } else {
                let chat = BrowserState::chat_key(&call);
                state.put_ephemeral(&chat, &name, &value, Some(&origin));
                Ok(ToolOut::text(format!(
                    "Received the 2FA code for `{service}`. Use `${{{name}}}` in `browser_type` now; it is not saved."
                )))
            }
        }
    }
}

#[icarus_plugin_api::async_trait]
impl Plugin for Browser {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        if call.private {
            return vec![Section::rules(
                "Browser",
                "This is a private conversation: the browser tools are unavailable. If the person asks to interact with a website, tell them to use a regular chat.",
            )];
        }
        vec![Section::rules("Browser", RULES).order(40)]
    }

    fn tools(&self) -> Vec<Tool> {
        let state = Arc::clone(&self.state);
        let open_state = Arc::clone(&state);
        let snapshot_state = Arc::clone(&state);
        let type_state = Arc::clone(&state);
        let select_state = Arc::clone(&state);
        let click_state = Arc::clone(&state);
        let press_state = Arc::clone(&state);
        let scroll_state = Arc::clone(&state);
        let wait_state = Arc::clone(&state);
        let back_state = Arc::clone(&state);
        let reload_state = Arc::clone(&state);
        let close_state = Arc::clone(&state);
        let login_state = Arc::clone(&state);
        let password_state = Arc::clone(&state);
        let token_state = Arc::clone(&state);
        let twofa_state = Arc::clone(&state);
        vec![
            Tool::write(
                "browser_open",
                "Open a URL in the chat's browser and return the page title, URL, interactive elements with refs and visible text. Starts the browser on first use.",
            )
            .min_access(Access::User)
            .schema(schema_of::<OpenArgs>())
            .handle(move |args: OpenArgs, call: Call| {
                let state = Arc::clone(&open_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.open(&args.url).await {
                        Ok(page) => Ok(ToolOut::text(format_page(
                            &state,
                            &BrowserState::chat_key(&call),
                            &page,
                            true,
                        ))),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_snapshot",
                "Read the current page: URL, title, interactive elements with refs and visible text. Call after any action that changes the page.",
            )
            .min_access(Access::User)
            .schema(schema_of::<SnapshotArgs>())
            .handle(move |args: SnapshotArgs, call: Call| {
                let state = Arc::clone(&snapshot_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.snapshot(args.interactive_only).await {
                        Ok(page) => Ok(ToolOut::text(format_page(
                            &state,
                            &BrowserState::chat_key(&call),
                            &page,
                            !args.interactive_only,
                        ))),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_click",
                "Click an element by snapshot ref (`@e3`), CSS selector, or visible text.",
            )
            .min_access(Access::User)
            .schema(schema_of::<ClickArgs>())
            .handle(move |args: ClickArgs, call: Call| {
                let state = Arc::clone(&click_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    let target = match parse_target(args.target_ref, args.selector, args.text) {
                        Ok(target) => target,
                        Err(error) => return Ok(ToolOut::error(error)),
                    };
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.click(&target).await {
                        Ok(action) => Ok(action_out(&state, &call, action)),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_type",
                "Type text into an input, textarea, select or contenteditable element. The value may contain `${service.field}` placeholders resolved from the person's vault; never pass a real secret value.",
            )
            .min_access(Access::User)
            .schema(schema_of::<TypeArgs>())
            .handle(move |args: TypeArgs, call: Call| {
                let state = Arc::clone(&type_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    let target = match parse_target(args.target_ref, args.selector, args.text) {
                        Ok(target) => target,
                        Err(error) => return Ok(ToolOut::error(error)),
                    };
                    let value = match resolve_placeholders(&state, &call, &args.value).await {
                        Ok(value) => value,
                        Err(error) => return Ok(ToolOut::error(error)),
                    };
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.fill(&target, &value).await {
                        Ok(action) => Ok(action_out(&state, &call, action)),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_select",
                "Choose an option in a select element by snapshot ref, CSS selector or visible label. The value may be a `${service.field}` placeholder.",
            )
            .min_access(Access::User)
            .schema(schema_of::<SelectArgs>())
            .handle(move |args: SelectArgs, call: Call| {
                let state = Arc::clone(&select_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    let target = match parse_target(args.target_ref, args.selector, args.text) {
                        Ok(target) => target,
                        Err(error) => return Ok(ToolOut::error(error)),
                    };
                    let value = match resolve_placeholders(&state, &call, &args.value).await {
                        Ok(value) => value,
                        Err(error) => return Ok(ToolOut::error(error)),
                    };
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.select(&target, &value).await {
                        Ok(action) => Ok(action_out(&state, &call, action)),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_press",
                "Press a key in the focused element, for example Enter, Tab, Escape or ArrowDown.",
            )
            .min_access(Access::User)
            .schema(schema_of::<PressArgs>())
            .handle(move |args: PressArgs, call: Call| {
                let state = Arc::clone(&press_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.press(&args.key).await {
                        Ok(action) => Ok(action_out(&state, &call, action)),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_scroll",
                "Scroll the page vertically by a number of pixels (positive down, negative up).",
            )
            .min_access(Access::User)
            .schema(schema_of::<ScrollArgs>())
            .handle(move |args: ScrollArgs, call: Call| {
                let state = Arc::clone(&scroll_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.scroll(args.delta_y).await {
                        Ok(action) => Ok(action_out(&state, &call, action)),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_wait",
                "Wait for a number of milliseconds or until a CSS selector appears.",
            )
            .min_access(Access::User)
            .schema(schema_of::<WaitArgs>())
            .handle(move |args: WaitArgs, call: Call| {
                let state = Arc::clone(&wait_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.wait(args.ms, args.selector.as_deref()).await {
                        Ok(action) => Ok(action_out(&state, &call, action)),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_back",
                "Go back to the previous page in the chat's browser.",
            )
            .min_access(Access::User)
            .handle(move |_args: serde_json::Value, call: Call| {
                let state = Arc::clone(&back_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.back().await {
                        Ok(action) => Ok(action_out(&state, &call, action)),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_reload",
                "Reload the current page in the chat's browser.",
            )
            .min_access(Access::User)
            .handle(move |_args: serde_json::Value, call: Call| {
                let state = Arc::clone(&reload_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.reload().await {
                        Ok(action) => Ok(action_out(&state, &call, action)),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_close",
                "Close the chat's browser container when the task is finished or the person asks to stop.",
            )
            .min_access(Access::User)
            .handle(move |_args: serde_json::Value, call: Call| {
                let state = Arc::clone(&close_state);
                async move {
                    if let Some(error) = access_error(&call) {
                        return Ok(error);
                    }
                    state.clear_chat(&BrowserState::chat_key(&call));
                    let Some(browser) = call.browser.as_ref() else {
                        return Ok(ToolOut::error("this plugin has no browser runtime"));
                    };
                    match browser.close().await {
                        Ok(()) => Ok(ToolOut::text("Browser closed.")),
                        Err(error) => Ok(browser_error(&state, &call, error)),
                    }
                }
            }),
            Tool::write(
                "browser_request_login",
                "Ask the person to enter the login for a service in the secure panel card; saves it in their vault and returns only confirmation.",
            )
            .min_access(Access::User)
            .schema(schema_of::<CredentialArgs>())
            .handle(move |args: CredentialArgs, call: Call| {
                let state = Arc::clone(&login_state);
                async move { request_credential(&state, call, args, CredentialKind::Login).await }
            }),
            Tool::write(
                "browser_request_password",
                "Ask the person to enter the password for a service in the secure panel card; saves it in their vault and returns only confirmation.",
            )
            .min_access(Access::User)
            .schema(schema_of::<CredentialArgs>())
            .handle(move |args: CredentialArgs, call: Call| {
                let state = Arc::clone(&password_state);
                async move {
                    request_credential(&state, call, args, CredentialKind::Password).await
                }
            }),
            Tool::write(
                "browser_request_token",
                "Ask the person to enter an access token for a service in the secure panel card; saves it in their vault and returns only confirmation.",
            )
            .min_access(Access::User)
            .schema(schema_of::<CredentialArgs>())
            .handle(move |args: CredentialArgs, call: Call| {
                let state = Arc::clone(&token_state);
                async move { request_credential(&state, call, args, CredentialKind::Token).await }
            }),
            Tool::write(
                "browser_request_2fa",
                "Ask the person to enter a 2FA code for a service in the secure panel card; the code is not saved and can be used once via `${service.2fa}`.",
            )
            .min_access(Access::User)
            .schema(schema_of::<CredentialArgs>())
            .handle(move |args: CredentialArgs, call: Call| {
                let state = Arc::clone(&twofa_state);
                async move {
                    request_credential(&state, call, args, CredentialKind::TwoFactor).await
                }
            }),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_slugs_are_normalized_and_validated() {
        assert_eq!(normalize_service(" Tesco ").unwrap(), "tesco");
        assert_eq!(normalize_service("my-bank_2").unwrap(), "my-bank_2");
        assert!(normalize_service("").is_err());
        assert!(normalize_service("bad service").is_err());
        assert!(normalize_service("../../etc").is_err());
    }

    #[test]
    fn targets_require_exactly_one_locator() {
        assert_eq!(
            parse_target(Some(" @e3 ".to_owned()), None, None).unwrap(),
            BrowserTarget::Ref {
                r#ref: "e3".to_owned()
            }
        );
        assert_eq!(
            parse_target(None, Some("button".to_owned()), None).unwrap(),
            BrowserTarget::Selector {
                selector: "button".to_owned()
            }
        );
        assert!(parse_target(None, None, None).is_err());
        assert!(parse_target(Some("e1".to_owned()), Some("a".to_owned()), None).is_err());
    }

    #[test]
    fn credentials_are_bound_to_their_origin() {
        assert!(origin_allows(
            Some("https://www.tesco.com"),
            "https://www.tesco.com"
        ));
        assert!(!origin_allows(
            Some("https://www.tesco.com"),
            "https://evil.example"
        ));
        assert!(!origin_allows(
            Some("https://www.tesco.com"),
            "https://tesco.evil.com"
        ));
        assert!(!origin_allows(None, "https://www.tesco.com"));
        assert!(!origin_allows(None, "https://evil.example"));
        assert!(!origin_allows(Some("https://www.tesco.com"), "null"));
    }

    #[test]
    fn secrets_are_redacted_from_page_output() {
        let state = BrowserState {
            ephemeral: Mutex::new(HashMap::new()),
            used_secrets: Mutex::new(HashMap::new()),
        };
        state.remember_secret("chat", "hunter2-secret");
        let page = BrowserPage {
            url: "https://example.com".to_owned(),
            title: "Welcome hunter2-secret".to_owned(),
            text: "Your password hunter2-secret was shown".to_owned(),
            elements: vec![icarus_plugin_api::BrowserElement {
                r#ref: "e1".to_owned(),
                role: "input".to_owned(),
                name: "hunter2-secret".to_owned(),
                kind: None,
                placeholder: None,
                href: None,
                disabled: false,
                checked: None,
            }],
        };
        let text = format_page(&state, "chat", &page, true);
        assert!(!text.contains("hunter2-secret"));
        assert!(text.contains("***"));
    }

    #[test]
    fn click_schema_uses_the_documented_ref_field() {
        let schema = schema_of::<ClickArgs>();
        let properties = schema["properties"].as_object().unwrap();
        assert!(properties.contains_key("ref"), "{schema}");
    }

    #[test]
    fn manifest_has_the_browser_surface() {
        let manifest = Browser::new().manifest();
        assert_eq!(manifest.id, "browser");
        assert!(manifest.has(Capability::Tools));
        assert!(manifest.has(Capability::Interactions));
        assert!(manifest.has(Capability::UserSecrets));
        assert!(manifest.has(Capability::Browser));
        assert!(manifest.has(Capability::Prompt(PromptPart::Rules)));
    }
}
