//! The Tailscale page: connect the service to a tailnet, see its hosts, leave.
//!
//! The server owns the access check (administrator only) and the node; the page only renders the
//! snapshot it is given and asks for connect or leave.

use std::time::Duration;

use icarus_panel_kit::{
    http::{get, request_json},
    i18n::tr,
};
use leptos::leptos_dom::helpers::set_interval_with_handle;
use leptos::prelude::*;
use serde::Deserialize;

const DATA: &str = "/api/plugins/tailscale/data";

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct StatusView {
    state: String,
    auth_url: Option<String>,
    error: Option<String>,
    node: Option<NodeView>,
    tailnet: Option<String>,
    hosts: Vec<HostView>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct NodeView {
    name: String,
    ipv4: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct HostView {
    name: String,
    ipv4: String,
    online: Option<bool>,
}

pub fn page() -> impl IntoView {
    let data = RwSignal::new(None::<StatusView>);
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);

    Effect::new(move |_| {
        leptos::task::spawn_local(async move {
            match get::<StatusView>(&format!("{DATA}/status")).await {
                Ok(status) => data.set(Some(status)),
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let handle = set_interval_with_handle(
        move || {
            leptos::task::spawn_local(async move {
                if let Ok(status) = get::<StatusView>(&format!("{DATA}/status")).await {
                    data.set(Some(status));
                    error.set(None);
                }
            });
        },
        Duration::from_secs(2),
    )
    .ok();
    on_cleanup(move || {
        if let Some(handle) = handle {
            handle.clear();
        }
    });

    let connect = Callback::new(move |()| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        // Open the tab in the click itself so the browser does not treat the later URL as a popup.
        let blank =
            web_sys::window().and_then(|window| window.open_with_url("about:blank").ok().flatten());
        leptos::task::spawn_local(async move {
            match request_json::<StatusView, _>(
                "POST",
                &format!("{DATA}/connect"),
                &serde_json::json!({}),
            )
            .await
            {
                Ok(status) => {
                    if let Some(url) = status.auth_url.clone() {
                        match blank.as_ref() {
                            Some(window) => {
                                let _ = window.location().set_href(&url);
                            }
                            None => {
                                if let Some(window) = web_sys::window() {
                                    let _ = window.open_with_url_and_target_and_features(
                                        &url,
                                        "_blank",
                                        "noopener,noreferrer",
                                    );
                                }
                            }
                        }
                    } else if let Some(window) = blank.as_ref() {
                        let _ = window.close();
                    }
                    data.set(Some(status));
                }
                Err(cause) => {
                    if let Some(window) = blank.as_ref() {
                        let _ = window.close();
                    }
                    error.set(Some(cause));
                }
            }
            busy.set(false);
        });
    });

    let leave = Callback::new(move |()| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            match request_json::<StatusView, _>(
                "POST",
                &format!("{DATA}/leave"),
                &serde_json::json!({}),
            )
            .await
            {
                Ok(status) => data.set(Some(status)),
                Err(cause) => error.set(Some(cause)),
            }
            busy.set(false);
        });
    });

    view! {
        <div class="ts-page">
            <div class="cap-head">
                <h2 class="cap-title">{move || tr("Tailscale")}</h2>
            </div>
            {move || {
                error
                    .get()
                    .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
            }}
            {move || data.get().map(|status| view_for(status, busy, connect, leave))}
        </div>
    }
}

fn action_row(
    primary: Option<AnyView>,
    busy: RwSignal<bool>,
    leave: Callback<()>,
    cancel_label: &'static str,
    extra: Option<AnyView>,
) -> AnyView {
    view! {
        <div class="ts-actions">
            {primary}
            {extra}
            <button
                class="btn-ghost"
                type="button"
                disabled=move || busy.get()
                on:click=move |_| leave.run(())
            >
                {move || tr(cancel_label)}
            </button>
        </div>
    }
    .into_any()
}

fn view_for(
    status: StatusView,
    busy: RwSignal<bool>,
    connect: Callback<()>,
    leave: Callback<()>,
) -> AnyView {
    match status.state.as_str() {
        "disconnected" => view! {
            <div class="ts-actions">
                <button
                    class="btn-primary"
                    type="button"
                    disabled=move || busy.get()
                    on:click=move |_| connect.run(())
                >
                    {move || tr("Connect to tailnet")}
                </button>
            </div>
        }
        .into_any(),
        "connecting" => view! {
            <p class="ts-status">{move || tr("Connecting…")}</p>
            {action_row(None, busy, leave, "Cancel", None)}
        }
        .into_any(),
        "authorizing" => {
            let primary = status.auth_url.clone().map(|url| {
                view! {
                    <a class="btn-primary" href=url target="_blank" rel="noopener noreferrer">
                        {move || tr("Open Tailscale")}
                    </a>
                }
                .into_any()
            });
            view! {
                <p class="ts-status">{move || tr("Confirm the device in Tailscale.")}</p>
                {action_row(primary, busy, leave, "Cancel", None)}
            }
            .into_any()
        }
        "approving" => view! {
            <p class="ts-status">
                {move || tr("Waiting for approval in Tailscale.")}
            </p>
            {action_row(None, busy, leave, "Cancel", None)}
        }
        .into_any(),
        "connected" => {
            let node = status.node.clone();
            let tailnet = status.tailnet.clone();
            let hosts = status.hosts.clone();
            let header = match node {
                Some(node) => view! {
                    <div class="ts-self">
                        <div class="ts-self-text">
                            <span class="ts-self-name">{node.name}</span>
                            <span class="ts-self-ip">{node.ipv4}</span>
                            {tailnet
                                .map(|tailnet| view! { <span class="ts-tailnet">{tailnet}</span> })}
                        </div>
                        <button
                            class="btn-ghost"
                            type="button"
                            disabled=move || busy.get()
                            on:click=move |_| leave.run(())
                        >
                            {move || tr("Leave tailnet")}
                        </button>
                    </div>
                }
                .into_any(),
                None => ().into_any(),
            };
            let host_list = if hosts.is_empty() {
                view! {
                    <p class="ts-empty">{move || tr("No other devices on this tailnet.")}</p>
                }
                .into_any()
            } else {
                view! {
                    <div class="ts-hosts">
                        {hosts
                            .into_iter()
                            .map(|host| {
                                let online = host.online;
                                let label = if online == Some(true) {
                                    tr("Online")
                                } else {
                                    tr("Offline")
                                };
                                let dot_class = if online == Some(true) {
                                    "ts-dot ts-dot--on"
                                } else {
                                    "ts-dot ts-dot--off"
                                };
                                view! {
                                    <div class="ts-host">
                                        <span class=dot_class title=label.clone() aria-label=label></span>
                                        <span class="ts-host-name">{host.name}</span>
                                        <span class="ts-host-ip">{host.ipv4}</span>
                                    </div>
                                }
                            })
                            .collect_view()}
                    </div>
                }
                .into_any()
            };
            view! {
                {header}
                <div class="ts-hosts-head">{move || tr("Hosts")}</div>
                {host_list}
            }
            .into_any()
        }
        _ => {
            let message = status
                .error
                .clone()
                .unwrap_or_else(|| tr("Tailscale is not connected."));
            view! {
                <p class="admin-error" role="alert">{message}</p>
                <div class="ts-actions">
                    <button
                        class="btn-primary"
                        type="button"
                        disabled=move || busy.get()
                        on:click=move |_| connect.run(())
                    >
                        {move || tr("Connect again")}
                    </button>
                    <button
                        class="btn-ghost"
                        type="button"
                        disabled=move || busy.get()
                        on:click=move |_| leave.run(())
                    >
                        {move || tr("Leave tailnet")}
                    </button>
                </div>
            }
            .into_any()
        }
    }
}
