//! The MCP page: the servers, their access, their switch and their sign-in.
//!
//! Permissions are the server's: the page only offers what `canEdit` allows and never decides
//! on its own. A token is never shown — the page knows only its last four characters.

use std::{collections::HashSet, time::Duration};

use icarus_panel_kit::{
    http::{get, post_json, send},
    i18n::{tr, trn, trp},
    icons::{CheckIcon, LockIcon, ShareIcon},
    js, ShareDialog,
};
use leptos::leptos_dom::helpers::set_interval_with_handle;
use leptos::prelude::*;
use serde::{Deserialize, Serialize};

const DATA: &str = "/api/plugins/mcp/data";

// ---------------------------------------------------------------- the server's shapes

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Tool {
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Server {
    id: String,
    name: String,
    description: String,
    transport: String,
    auth: String,
    url: String,
    command: String,
    args: Vec<String>,
    header_name: String,
    prefix: String,
    role: String,
    enabled: bool,
    authorized: bool,
    #[serde(default)]
    has_grant: bool,
    token_hint: Option<String>,
    tools: Vec<Tool>,
    can_edit: bool,
    can_delete: bool,
    #[serde(default)]
    can_share: bool,
}

#[derive(Clone, Debug, Deserialize)]
struct Overview {
    servers: Vec<Server>,
    admin: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Draft {
    name: String,
    description: String,
    transport: String,
    auth: String,
    url: String,
    /// The address as saved: a token is kept only while the address stays the same.
    original_url: String,
    command: String,
    args: String,
    header_name: String,
    prefix: String,
    token: String,
    authorized: bool,
    has_grant: bool,
    token_hint: Option<String>,
}

impl Draft {
    fn new() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            transport: "http".to_owned(),
            auth: "none".to_owned(),
            url: String::new(),
            original_url: String::new(),
            command: String::new(),
            args: String::new(),
            header_name: "Authorization".to_owned(),
            prefix: "Bearer".to_owned(),
            token: String::new(),
            authorized: false,
            has_grant: false,
            token_hint: None,
        }
    }

    fn from_server(server: &Server) -> Self {
        Self {
            name: server.name.clone(),
            description: server.description.clone(),
            transport: server.transport.clone(),
            auth: server.auth.clone(),
            url: server.url.clone(),
            original_url: server.url.clone(),
            command: server.command.clone(),
            args: server.args.join(" "),
            header_name: server.header_name.clone(),
            prefix: server.prefix.clone(),
            token: String::new(),
            authorized: server.authorized,
            has_grant: server.has_grant,
            token_hint: server.token_hint.clone(),
        }
    }

    fn valid(&self) -> bool {
        if self.name.trim().is_empty() {
            return false;
        }
        if self.transport == "stdin" {
            if self.command.trim().is_empty() {
                return false;
            }
        } else if !(self.url.trim().starts_with("http://")
            || self.url.trim().starts_with("https://"))
            || !self.url.trim().contains('.')
        {
            return false;
        }
        if self.auth == "bearer" {
            if self.header_name.trim().is_empty() {
                return false;
            }
            if self.token.trim().is_empty() && self.token_hint.is_none() {
                return false;
            }
        }
        true
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ServerWrite {
    name: String,
    description: String,
    transport: String,
    auth: String,
    url: String,
    command: String,
    args: String,
    header_name: String,
    prefix: String,
    token: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckWrite {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    transport: String,
    auth: String,
    url: String,
    header_name: String,
    prefix: String,
    token: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct CheckResult {
    ok: bool,
    #[serde(default)]
    tools: Vec<Tool>,
    error: Option<String>,
    #[serde(default)]
    needs_auth: bool,
}

#[derive(Deserialize)]
struct StartResult {
    url: String,
}

// ---------------------------------------------------------------- labels

fn transport_label(transport: &str) -> String {
    match transport {
        "stdin" => tr("STDIN"),
        _ => tr("HTTP"),
    }
}

fn auth_label(auth: &str) -> String {
    match auth {
        "bearer" => tr("Bearer"),
        "oauth" => tr("OAuth"),
        _ => tr("None"),
    }
}

fn role_label(role: &str) -> String {
    match role {
        "owner" => tr("Owner"),
        "editor" => tr("Editor"),
        "viewer" => tr("Viewer"),
        other => other.to_owned(),
    }
}

fn endpoint(server: &Server) -> String {
    if server.transport == "stdin" {
        let mut parts = vec![server.command.clone()];
        parts.extend(server.args.iter().cloned());
        format!(
            "stdin: {}",
            parts
                .join(" ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        )
    } else {
        server.url.clone()
    }
}

fn edit(draft: RwSignal<Option<Draft>>, change: impl FnOnce(&mut Draft)) {
    draft.update(|slot| {
        if let Some(draft) = slot {
            change(draft);
        }
    });
}

// ---------------------------------------------------------------- the page

pub fn page() -> impl IntoView {
    let data = RwSignal::new(None::<Overview>);
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);
    let editing = RwSignal::new(None::<String>);
    let creating = RwSignal::new(false);
    let draft = RwSignal::new(None::<Draft>);
    let open = RwSignal::new(HashSet::<String>::new());

    Effect::new(move |_| {
        let _ = version.get();
        leptos::task::spawn_local(async move {
            match get::<Overview>(&format!("{DATA}/overview")).await {
                Ok(overview) => {
                    data.set(Some(overview));
                    error.set(None);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let saved = Callback::new(move |_| {
        editing.set(None);
        creating.set(false);
        draft.set(None);
        version.update(|value| *value += 1);
    });
    let cancelled = Callback::new(move |_| {
        editing.set(None);
        creating.set(false);
        draft.set(None);
    });

    let start_new = Callback::new(move |_| {
        creating.set(true);
        editing.set(None);
        draft.set(Some(Draft::new()));
    });
    let start_edit = Callback::new(move |server: Server| {
        creating.set(false);
        editing.set(Some(server.id.clone()));
        open.update(|set| {
            set.insert(server.id.clone());
        });
        draft.set(Some(Draft::from_server(&server)));
    });

    view! {
        <div class="cap-head">
            <h2 class="cap-title">{move || tr("MCP")}</h2>
            <p class="cap-desc">
                {move || {
                    tr(
                        "Connections to Model Context Protocol servers add their tools and data to the agent. Every server has a transport type and an authorization method.",
                    )
                }}
            </p>
        </div>
        {move || {
            error
                .get()
                .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
        }}
        {move || {
            data.get()
                .map(|overview| {
                    let admin = overview.admin;
                    let total = overview.servers.len();
                    let enabled = overview.servers.iter().filter(|server| server.enabled).count();
                    let on = enabled.to_string();
                    let all = total.to_string();
                    let rows = overview
                        .servers
                        .into_iter()
                        .map(|server| {
                            let is_editing = editing.get().as_deref() == Some(server.id.as_str());
                            view! {
                                <ServerRow
                                    server=server
                                    admin=admin
                                    open=open
                                    editing=is_editing
                                    draft=draft
                                    on_edit=start_edit
                                    on_saved=saved
                                    on_cancel=cancelled
                                    error=error
                                    version=version
                                />
                            }
                        })
                        .collect_view();
                    let form = creating
                        .get()
                        .then(|| {
                            view! {
                                <div class="provider-editor ws-editor mcp-editor">
                                    <McpEditor
                                        draft=draft
                                        server_id=None
                                        is_edit=false
                                        on_saved=saved
                                        on_cancel=cancelled
                                        error=error
                                    />
                                </div>
                            }
                        });
                    let add = (!creating.get() && editing.get().is_none())
                        .then(|| {
                            view! {
                                <button
                                    class="provider-add"
                                    type="button"
                                    on:click=move |_| start_new.run(())
                                >
                                    <svg
                                        viewBox="0 0 20 20"
                                        fill="none"
                                        stroke="currentColor"
                                        stroke-width="1.9"
                                        stroke-linecap="round"
                                        aria-hidden="true"
                                    >
                                        <path d="M10 4.5v11M4.5 10h11"></path>
                                    </svg>
                                    <span>{move || tr("Add an MCP server")}</span>
                                </button>
                            }
                        });
                    view! {
                        <div class="ext-toolbar">
                            <div class="ext-counter">
                                {trp("Connected {on} of {total}", &[("on", &on), ("total", &all)])}
                            </div>
                            <div class="ext-hint">
                                {move || tr("The checkbox turns a server on or off for you")}
                            </div>
                        </div>
                        {if total == 0 && !creating.get() && editing.get().is_none() {
                            view! {
                                <div class="provider-empty">{move || tr("No MCP servers yet.")}</div>
                            }
                                .into_any()
                        } else if total == 0 {
                            ().into_any()
                        } else {
                            view! { <div class="ext-list">{rows}</div> }.into_any()
                        }}
                        {form}
                        {add}
                    }
                })
        }}
    }
}

#[component]
fn ServerRow(
    server: Server,
    admin: bool,
    open: RwSignal<HashSet<String>>,
    editing: bool,
    draft: RwSignal<Option<Draft>>,
    on_edit: Callback<Server>,
    on_saved: Callback<()>,
    on_cancel: Callback<()>,
    error: RwSignal<Option<String>>,
    version: RwSignal<u32>,
) -> impl IntoView {
    let id_for_toggle = server.id.clone();
    let id_for_more = server.id.clone();
    let id_for_open = server.id.clone();
    let name = server.name.clone();
    let is_open = Memo::new(move |_| open.get().contains(&id_for_open));
    let toggle_label = trp("Turn the MCP server “{name}” on or off", &[("name", &name)]);
    let enabled = server.enabled;
    let server_for_edit = server.clone();

    let toggle = move |event| {
        let id = id_for_toggle.clone();
        let enabled = event_target_checked(&event);
        leptos::task::spawn_local(async move {
            match post_json::<Server, _>(
                &format!("{DATA}/servers/{id}/toggle"),
                &serde_json::json!({ "enabled": enabled }),
            )
            .await
            {
                Ok(_) => {
                    error.set(None);
                    version.update(|value| *value += 1);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    view! {
        <div class=move || {
            let mut class = String::from("ext-row");
            if !enabled {
                class.push_str(" is-disabled");
            }
            if is_open.get() {
                class.push_str(" is-open");
            }
            class
        }>
            <div class="ext-head">
                <input
                    class="memory-check ext-check"
                    type="checkbox"
                    prop:checked=enabled
                    aria-label=toggle_label
                    on:change=toggle
                />
                <div class="ext-title-line">
                    <div class="ext-name">{server.name.clone()}</div>
                    <div class="ext-tags">
                        <span class="ext-tag mcp-tag--type">
                            {transport_label(&server.transport)}
                        </span>
                        <span class=format!("ext-tag mcp-tag--{}", server.auth)>
                            {auth_label(&server.auth)}
                        </span>
                        <span class="ext-tag mcp-tag--access">
                            {role_label(&server.role)}
                        </span>
                    </div>
                </div>
                <div class="ext-desc-line">
                    <span class="ext-desc">{server.description.clone()}</span>
                    {(!editing)
                        .then(|| {
                            view! {
                                <button
                                    class="ext-more"
                                    type="button"
                                    aria-expanded=move || is_open.get().to_string()
                                    on:click=move |_| {
                                        let id = id_for_more.clone();
                                        open.update(|set| {
                                            if !set.remove(&id) {
                                                set.insert(id);
                                            }
                                        });
                                    }
                                >
                                    {move || if is_open.get() { tr("Collapse") } else { tr("Details") }}
                                </button>
                            }
                        })}
                </div>
            </div>
            {move || {
                if !is_open.get() && !editing {
                    return ().into_any();
                }
                if editing {
                    view! {
                        <div class="mcp-inline-editor">
                            <div class="provider-editor ws-editor mcp-editor">
                                <McpEditor
                                    draft=draft
                                    server_id=Some(server_for_edit.id.clone())
                                    is_edit=true
                                    on_saved=on_saved
                                    on_cancel=on_cancel
                                    error=error
                                />
                            </div>
                        </div>
                    }
                        .into_any()
                } else {
                    view! {
                        <McpDetails
                            server=server_for_edit.clone()
                            admin=admin
                            on_edit=on_edit
                            version=version
                            error=error
                        />
                    }
                        .into_any()
                }
            }}
        </div>
    }
}

#[component]
fn McpDetails(
    server: Server,
    admin: bool,
    on_edit: Callback<Server>,
    version: RwSignal<u32>,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let server_for_edit = server.clone();
    let edit = move |_| on_edit.run(server_for_edit.clone());
    let share_open = RwSignal::new(false);
    let share_base = format!("/api/access/mcp_server/{}", server.id);
    let share_title = tr("Share MCP server");
    let share_subtitle = tr("Invite people or open access for everyone.");
    let share_noun = tr("MCP server");
    let authorized = RwSignal::new(server.authorized);
    let has_grant = RwSignal::new(server.has_grant);
    let signing = RwSignal::new(false);
    let signing_out = RwSignal::new(false);
    let server_id = StoredValue::new(server.id.clone());
    let server_name = server.name.clone();
    let sign_out_label = StoredValue::new(trp("Sign out of {name}", &[("name", &server_name)]));
    let sign_in = move |_| {
        let id = server_id.get_value();
        leptos::task::spawn_local(async move {
            if let Ok(start) = post_json::<StartResult, _>(
                &format!("{DATA}/oauth/start"),
                &serde_json::json!({ "id": id }),
            )
            .await
            {
                let _ = js::window().open_with_url_and_target(&start.url, "_blank");
                signing.set(true);
            }
        });
    };
    let sign_out = move |_| {
        let id = server_id.get_value();
        signing_out.set(true);
        leptos::task::spawn_local(async move {
            match send("DELETE", &format!("{DATA}/servers/{id}/oauth")).await {
                Ok(()) => {
                    authorized.set(false);
                    has_grant.set(false);
                    signing.set(false);
                    signing_out.set(false);
                    error.set(None);
                    version.update(|value| *value += 1);
                }
                Err(cause) => {
                    signing_out.set(false);
                    error.set(Some(cause));
                }
            }
        });
    };
    let handle = set_interval_with_handle(
        move || {
            if !signing.get_untracked() {
                return;
            }
            let id = server_id.get_value();
            leptos::task::spawn_local(async move {
                let Ok(overview) = get::<Overview>(&format!("{DATA}/overview")).await else {
                    return;
                };
                if overview
                    .servers
                    .iter()
                    .any(|server| server.id == id && server.authorized)
                {
                    authorized.set(true);
                    has_grant.set(true);
                    signing.set(false);
                }
            });
        },
        Duration::from_millis(1500),
    )
    .ok();
    on_cleanup(move || {
        if let Some(handle) = handle {
            handle.clear();
        }
    });
    let transport = if server.transport == "stdin" {
        tr("STDIN")
    } else {
        tr("HTTP")
    };
    let auth = auth_label(&server.auth);
    let auth_kind = server.auth.clone();
    let header_name = server.header_name.clone();
    let prefix = server.prefix.clone();
    let token_hint = server.token_hint.clone();
    let note = Signal::derive(move || {
        if auth_kind == "bearer" {
            match &token_hint {
                Some(hint) => {
                    let prefix = if prefix.trim().is_empty() {
                        String::new()
                    } else {
                        format!("{} ", prefix.trim())
                    };
                    trp(
                        "Header {header}: {prefix}•••• {hint}",
                        &[
                            ("header", &header_name),
                            ("prefix", &prefix),
                            ("hint", hint),
                        ],
                    )
                }
                None => tr("A token is needed."),
            }
        } else if auth_kind == "oauth" {
            if authorized.get() {
                tr("Signed in through OAuth.")
            } else if has_grant.get() {
                tr("The saved OAuth sign-in has expired. Sign in again or sign out.")
            } else {
                tr("Sign-in through OAuth is required.")
            }
        } else {
            tr("Requests go without authorization.")
        }
    });
    let tools = server.tools.clone();
    let endpoint = endpoint(&server);
    view! {
        <div class="ext-details">
            <div class="ext-section">
                <div class="ext-section-head">
                    <div class="ext-section-label">{move || tr("Transport")}</div>
                    <div class="ext-section-actions">
                        {server.can_share
                            .then(|| {
                                view! {
                                    <button
                                        class="btn-ghost mcp-share-btn"
                                        type="button"
                                        aria-haspopup="dialog"
                                        on:click=move |_| share_open.set(true)
                                    >
                                        <ShareIcon />
                                        <span>{move || tr("Share")}</span>
                                    </button>
                                }
                            })}
                        {server.can_edit
                            .then(|| {
                                view! {
                                    <button class="btn-ghost mcp-edit-btn" type="button" on:click=edit>
                                        {move || tr("Edit")}
                                    </button>
                                }
                            })}
                    </div>
                </div>
                <div class="mcp-detail">
                    <span class="ext-tag mcp-tag--type">{transport}</span>
                    <div class="mcp-endpoint">{endpoint}</div>
                </div>
            </div>
            <div class="ext-section">
                <div class="ext-section-label">{move || tr("Authorization")}</div>
                <div class="mcp-detail">
                    <span class=format!("ext-tag mcp-tag--{}", server.auth)>{auth}</span>
                    <div class="ext-note">{move || note.get()}</div>
                    {(server.auth == "oauth")
                        .then(|| {
                            view! {
                                <div class="mcp-auth-actions">
                                    <button
                                        class=move || {
                                            if authorized.get() {
                                                "btn-ghost mcp-login-btn is-done"
                                            } else {
                                                "btn-ghost mcp-login-btn"
                                            }
                                        }
                                        type="button"
                                        disabled=move || authorized.get() || signing.get()
                                        on:click=sign_in
                                    >
                                        {move || {
                                            if authorized.get() {
                                                view! { <CheckIcon /> <span>{tr("Signed in")}</span> }
                                                    .into_any()
                                            } else {
                                                view! { <LockIcon /> <span>{tr("Sign in")}</span> }
                                                    .into_any()
                                            }
                                        }}
                                    </button>
                                    {move || {
                                        has_grant
                                            .get()
                                            .then(|| {
                                                view! {
                                                    <button
                                                        class="btn-ghost mcp-signout-btn"
                                                        type="button"
                                                        aria-label=move || sign_out_label.get_value()
                                                        disabled=move || signing_out.get()
                                                        on:click=sign_out
                                                    >
                                                        {move || tr("Sign out")}
                                                    </button>
                                                }
                                            })
                                    }}
                                </div>
                            }
                        })}
                </div>
            </div>
            <div class="ext-section">
                <div class="ext-section-label">{move || tr("Tools")}</div>
                <ToolChips tools=tools />
            </div>
            <ShareDialog
                base=share_base
                open=share_open
                title=share_title
                subtitle=share_subtitle
                noun=share_noun
                link=None
                allow_members=admin
            />
        </div>
    }
}

#[component]
fn ToolChips(tools: Vec<Tool>) -> impl IntoView {
    if tools.is_empty() {
        view! {
            <div class="ext-tool-list">
                <span class="ext-note">
                    {move || tr("The server has not announced its tools yet.")}
                </span>
            </div>
        }
        .into_any()
    } else {
        view! {
            <div class="ext-tool-list">
                {tools
                    .into_iter()
                    .map(|tool| view! { <span class="ext-tool">{tool.name}</span> })
                    .collect_view()}
            </div>
        }
        .into_any()
    }
}

// ---------------------------------------------------------------- the form

#[component]
fn McpEditor(
    draft: RwSignal<Option<Draft>>,
    server_id: Option<String>,
    is_edit: bool,
    on_saved: Callback<()>,
    on_cancel: Callback<()>,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let check = RwSignal::new(None::<CheckResult>);
    let checking = RwSignal::new(false);
    let login_waiting = RwSignal::new(false);
    let signing_out = RwSignal::new(false);
    let server_id = StoredValue::new(server_id);

    let valid = Memo::new(move |_| draft.get().map(|draft| draft.valid()).unwrap_or(false));

    let save = move |_| {
        let Some(current) = draft.get_untracked() else {
            return;
        };
        let body = ServerWrite {
            name: current.name.trim().to_owned(),
            description: current.description.trim().to_owned(),
            transport: current.transport.clone(),
            auth: current.auth.clone(),
            url: if current.transport == "stdin" {
                String::new()
            } else {
                current.url.trim().to_owned()
            },
            command: if current.transport == "stdin" {
                current.command.trim().to_owned()
            } else {
                String::new()
            },
            args: if current.transport == "stdin" {
                current.args.trim().to_owned()
            } else {
                String::new()
            },
            header_name: current.header_name.trim().to_owned(),
            prefix: current.prefix.trim().to_owned(),
            token: current.token.trim().to_owned(),
        };
        let id = server_id.get_value();
        leptos::task::spawn_local(async move {
            let result = match &id {
                Some(id) => {
                    icarus_panel_kit::http::request_json::<Server, _>(
                        "PUT",
                        &format!("{DATA}/servers/{id}"),
                        &body,
                    )
                    .await
                }
                None => post_json::<Server, _>(&format!("{DATA}/servers"), &body).await,
            };
            match result {
                Ok(_) => on_saved.run(()),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let cancel = move |_| on_cancel.run(());

    let run_check = move |_| {
        let Some(current) = draft.get_untracked() else {
            return;
        };
        let body = CheckWrite {
            id: server_id.get_value(),
            transport: current.transport.clone(),
            auth: current.auth.clone(),
            url: current.url.trim().to_owned(),
            header_name: current.header_name.clone(),
            prefix: current.prefix.clone(),
            token: current.token.clone(),
        };
        checking.set(true);
        check.set(None);
        leptos::task::spawn_local(async move {
            let result = post_json::<CheckResult, _>(&format!("{DATA}/check"), &body).await;
            checking.set(false);
            match result {
                Ok(result) => check.set(Some(result)),
                Err(cause) => check.set(Some(CheckResult {
                    ok: false,
                    tools: Vec::new(),
                    error: Some(cause),
                    needs_auth: false,
                })),
            }
        });
    };

    let sign_in = move |_| {
        let Some(id) = server_id.get_value() else {
            check.set(Some(CheckResult {
                ok: false,
                tools: Vec::new(),
                error: Some(tr("Save the server first, then sign in.")),
                needs_auth: false,
            }));
            return;
        };
        leptos::task::spawn_local(async move {
            match post_json::<StartResult, _>(
                &format!("{DATA}/oauth/start"),
                &serde_json::json!({ "id": id }),
            )
            .await
            {
                Ok(start) => {
                    let _ = js::window().open_with_url_and_target(&start.url, "_blank");
                    login_waiting.set(true);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let sign_out = move |_| {
        let Some(id) = server_id.get_value() else {
            return;
        };
        signing_out.set(true);
        leptos::task::spawn_local(async move {
            match send("DELETE", &format!("{DATA}/servers/{id}/oauth")).await {
                Ok(()) => {
                    login_waiting.set(false);
                    signing_out.set(false);
                    error.set(None);
                    edit(draft, |draft| {
                        draft.authorized = false;
                        draft.has_grant = false;
                    });
                }
                Err(cause) => {
                    signing_out.set(false);
                    error.set(Some(cause));
                }
            }
        });
    };

    let remove = move |_| {
        let Some(id) = server_id.get_value() else {
            return;
        };
        leptos::task::spawn_local(async move {
            match send("DELETE", &format!("{DATA}/servers/{id}")).await {
                Ok(()) => on_saved.run(()),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    // While a sign-in is open, watch the list: when the server reports a grant, the button says
    // so without a reload.
    let handle = set_interval_with_handle(
        move || {
            if !login_waiting.get_untracked() {
                return;
            }
            let Some(id) = server_id.get_value() else {
                return;
            };
            leptos::task::spawn_local(async move {
                let Ok(overview) = get::<Overview>(&format!("{DATA}/overview")).await else {
                    return;
                };
                let authorized = overview
                    .servers
                    .iter()
                    .any(|server| server.id == id && server.authorized);
                if authorized {
                    edit(draft, |draft| {
                        draft.authorized = true;
                        draft.has_grant = true;
                    });
                    login_waiting.set(false);
                }
            });
        },
        Duration::from_millis(1500),
    )
    .ok();
    on_cleanup(move || {
        if let Some(handle) = handle {
            handle.clear();
        }
    });

    view! {
        <div class="settings-row-head">
            <div class="settings-row-title">
                {move || if is_edit { tr("Edit the MCP server") } else { tr("New MCP server") }}
            </div>
        </div>
        <div class="persona-top-row">
            <div class="settings-row">
                <div class="settings-row-head">
                    <div class="settings-row-title">{move || tr("Name")}</div>
                </div>
                <label class="field">
                    <input
                        type="text"
                        placeholder=move || tr("For example, GitLab")
                        autocomplete="off"
                        prop:value=move || draft.get().map(|draft| draft.name).unwrap_or_default()
                        on:input=move |event| edit(draft, |draft| draft.name = event_target_value(&event))
                    />
                </label>
            </div>
        </div>
        <div class="settings-row">
            <div class="settings-row-head">
                <div class="settings-row-title">{move || tr("Description")}</div>
            </div>
            <label class="field">
                <input
                    type="text"
                    placeholder=move || tr("A sentence about what the server offers")
                    autocomplete="off"
                    prop:value=move || {
                        draft.get().map(|draft| draft.description).unwrap_or_default()
                    }
                    on:input=move |event| edit(draft, |draft| draft.description = event_target_value(&event))
                />
            </label>
        </div>
        <div class="ws-inline-row">
            <div class="settings-row">
                <div class="settings-row-head">
                    <div class="settings-row-title">{move || tr("Type")}</div>
                </div>
                <div class="segmented" role="group" aria-label=move || tr("MCP transport type")>
                    {[("http", "HTTP"), ("stdin", "STDIN")]
                        .into_iter()
                        .map(|(key, label)| {
                            view! {
                                <button
                                    class=move || {
                                        if draft.get().map(|draft| draft.transport == key).unwrap_or(false) {
                                            "segmented-btn is-on"
                                        } else {
                                            "segmented-btn"
                                        }
                                    }
                                    type="button"
                                    aria-pressed=move || {
                                        draft
                                            .get()
                                            .map(|draft| draft.transport == key)
                                            .unwrap_or(false)
                                            .to_string()
                                    }
                                    on:click=move |_| {
                                        edit(draft, |draft| draft.transport = key.to_owned())
                                    }
                                >
                                    {tr(label)}
                                </button>
                            }
                        })
                        .collect_view()}
                </div>
            </div>
            <div class="settings-row">
                <div class="settings-row-head">
                    <div class="settings-row-title">{move || tr("Authorization")}</div>
                </div>
                <div class="segmented" role="group" aria-label=move || tr("Authorization method")>
                    {[("none", "None"), ("bearer", "Bearer"), ("oauth", "OAuth")]
                        .into_iter()
                        .map(|(key, label)| {
                            view! {
                                <button
                                    class=move || {
                                        if draft.get().map(|draft| draft.auth == key).unwrap_or(false) {
                                            "segmented-btn is-on"
                                        } else {
                                            "segmented-btn"
                                        }
                                    }
                                    type="button"
                                    aria-pressed=move || {
                                        draft
                                            .get()
                                            .map(|draft| draft.auth == key)
                                            .unwrap_or(false)
                                            .to_string()
                                    }
                                    on:click=move |_| edit(draft, |draft| draft.auth = key.to_owned())
                                >
                                    {tr(label)}
                                </button>
                            }
                        })
                        .collect_view()}
                </div>
            </div>
        </div>
        <div class="settings-row" hidden=move || {
            draft.get().map(|draft| draft.transport == "stdin").unwrap_or(false)
        }>
            <div class="settings-row-head">
                <div class="settings-row-title">{move || tr("Server URL")}</div>
            </div>
            <label class="field">
                <input
                    type="text"
                    placeholder="https://example.com/mcp"
                    autocomplete="off"
                    spellcheck="false"
                    prop:value=move || draft.get().map(|draft| draft.url).unwrap_or_default()
                    on:input=move |event| edit(draft, |draft| draft.url = event_target_value(&event))
                />
            </label>
        </div>
        <div class="settings-row" hidden=move || {
            draft.get().map(|draft| draft.transport != "stdin").unwrap_or(true)
        }>
            <div class="settings-row-head">
                <div class="settings-row-title">{move || tr("Run command")}</div>
            </div>
            <label class="field">
                <input
                    type="text"
                    placeholder="npx"
                    autocomplete="off"
                    spellcheck="false"
                    prop:value=move || draft.get().map(|draft| draft.command).unwrap_or_default()
                    on:input=move |event| edit(draft, |draft| draft.command = event_target_value(&event))
                />
            </label>
        </div>
        <div class="settings-row" hidden=move || {
            draft.get().map(|draft| draft.transport != "stdin").unwrap_or(true)
        }>
            <div class="settings-row-head">
                <div class="settings-row-title">{move || tr("Arguments")}</div>
            </div>
            <label class="field">
                <input
                    type="text"
                    placeholder="-y @scope/server-name"
                    autocomplete="off"
                    spellcheck="false"
                    prop:value=move || draft.get().map(|draft| draft.args).unwrap_or_default()
                    on:input=move |event| edit(draft, |draft| draft.args = event_target_value(&event))
                />
            </label>
        </div>
        <div class="settings-row" hidden=move || {
            draft.get().map(|draft| draft.auth != "bearer").unwrap_or(true)
        }>
            <div class="settings-row-head">
                <div class="settings-row-title">{move || tr("HTTP header")}</div>
            </div>
            <label class="field">
                <input
                    type="text"
                    placeholder="Authorization"
                    autocomplete="off"
                    spellcheck="false"
                    prop:value=move || draft.get().map(|draft| draft.header_name).unwrap_or_default()
                    on:input=move |event| edit(draft, |draft| draft.header_name = event_target_value(&event))
                />
            </label>
        </div>
        <div class="settings-row" hidden=move || {
            draft.get().map(|draft| draft.auth != "bearer").unwrap_or(true)
        }>
            <div class="settings-row-head">
                <div class="settings-row-title">{move || tr("Prefix")}</div>
            </div>
            <label class="field">
                <input
                    type="text"
                    placeholder=move || tr("Bearer (may be empty)")
                    autocomplete="off"
                    spellcheck="false"
                    prop:value=move || draft.get().map(|draft| draft.prefix).unwrap_or_default()
                    on:input=move |event| edit(draft, |draft| draft.prefix = event_target_value(&event))
                />
            </label>
        </div>
        <div class="settings-row" hidden=move || {
            draft.get().map(|draft| draft.auth != "bearer").unwrap_or(true)
        }>
            <div class="settings-row-head">
                <div class="settings-row-title">{move || tr("Token")}</div>
            </div>
            <label class="field">
                <input
                    type="password"
                    autocomplete="off"
                    spellcheck="false"
                    placeholder=move || {
                        // The stored token travels with the address, so a new address means the
                        // token is gone: the server refuses the save without a new one.
                        let kept = draft
                            .get()
                            .is_some_and(|draft| draft.url.trim() == draft.original_url);
                        if is_edit && kept && draft.get().and_then(|draft| draft.token_hint).is_some() {
                            tr("Leave empty to keep the stored token")
                        } else {
                            tr("The token")
                        }
                    }
                    prop:value=move || draft.get().map(|draft| draft.token).unwrap_or_default()
                    on:input=move |event| edit(draft, |draft| draft.token = event_target_value(&event))
                />
            </label>
        </div>
        <div class="provider-actions">
            <button
                class="btn-primary"
                type="button"
                disabled=move || !valid.get()
                on:click=save
            >
                {move || if is_edit { tr("Save") } else { tr("Add") }}
            </button>
            <button class="btn-ghost" type="button" on:click=cancel>
                {move || tr("Cancel")}
            </button>
            <button
                class="btn-ghost mcp-check-btn"
                type="button"
                disabled=move || checking.get()
                on:click=run_check
            >
                {move || {
                    if checking.get() {
                        view! {
                            <span class="mcp-check-spin" aria-hidden="true"></span>
                            <span>{tr("Check the connection")}</span>
                        }
                            .into_any()
                    } else {
                        view! { <span>{tr("Check the connection")}</span> }.into_any()
                    }
                }}
            </button>
            <button
                class=move || {
                    if draft.get().map(|draft| draft.authorized).unwrap_or(false) {
                        "btn-ghost mcp-login-btn is-done"
                    } else {
                        "btn-ghost mcp-login-btn"
                    }
                }
                type="button"
                hidden=move || draft.get().map(|draft| draft.auth != "oauth").unwrap_or(true)
                disabled=move || {
                    draft.get().map(|draft| draft.authorized).unwrap_or(false)
                }
                on:click=sign_in
            >
                {move || {
                    if draft.get().map(|draft| draft.authorized).unwrap_or(false) {
                        view! { <CheckIcon /> <span>{tr("Signed in")}</span> }.into_any()
                    } else {
                        view! { <LockIcon /> <span>{tr("Sign in")}</span> }.into_any()
                    }
                }}
            </button>
            <button
                class="btn-ghost mcp-signout-btn"
                type="button"
                hidden=move || {
                    draft
                        .get()
                        .map(|draft| draft.auth != "oauth" || !draft.has_grant)
                        .unwrap_or(true)
                }
                disabled=move || signing_out.get()
                on:click=sign_out
            >
                {move || tr("Sign out")}
            </button>
            {(is_edit).then(|| {
                view! {
                    <button
                        class="btn-danger mcp-delete-btn"
                        type="button"
                        aria-label=move || tr("Delete the MCP server")
                        on:click=remove
                    >
                        {move || tr("Delete")}
                    </button>
                }
            })}
        </div>
        {move || {
            check
                .get()
                .map(|result| {
                    let class = if result.ok {
                        "provider-status is-ok"
                    } else {
                        "provider-status is-error"
                    };
                    let text = if result.ok {
                        let count = result.tools.len();
                        trn(
                            "Connection succeeded — the server announced {count} tool:",
                            "Connection succeeded — the server announced {count} tools:",
                            count,
                        )
                    } else {
                        result
                            .error
                            .clone()
                            .unwrap_or_else(|| tr("The connection failed."))
                    };
                    view! {
                        <div class="mcp-check-result">
                            <div class=class>{text}</div>
                            {(!result.tools.is_empty())
                                .then(|| view! { <ToolChips tools=result.tools.clone() /> })}
                        </div>
                    }
                })
        }}
    }
}
