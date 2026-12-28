//! The chat's MCP sign-in: a card while a call waits, and the browser dialog it opens.
//!
//! The model never sees this card. An MCP tool call holds the turn; this component polls the one
//! waiter the service has for the chat and offers the person the sign-in link. When the grant
//! lands, the waiter is gone, the card disappears and the call continues on its own. Cancelling
//! is the one decision the model hears about.

use std::time::Duration;

use crate::{
    http::{get, post_json},
    i18n::{tr, trp},
    icons::LockIcon,
    js,
};
use leptos::leptos_dom::helpers::set_interval_with_handle;
use leptos::prelude::*;
use serde::Deserialize;

const DATA: &str = "/api/plugins/mcp/data";

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Pending {
    server: String,
    name: String,
}

#[derive(Deserialize)]
struct Start {
    url: String,
}

#[component]
pub fn McpAuthCard(
    chat: Signal<String>,
    /// A turn is running: only then can the MCP tool be waiting for a browser sign-in.
    #[prop(into)]
    active: Signal<bool>,
) -> impl IntoView {
    let pending = RwSignal::new(None::<Pending>);
    let dialog = RwSignal::new(false);
    let url = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);

    let handle = set_interval_with_handle(
        move || {
            let chat = chat.get_untracked();
            if chat.is_empty() || !active.get_untracked() {
                pending.set(None);
                return;
            }
            leptos::task::spawn_local(async move {
                let result = get::<Option<Pending>>(&format!("{DATA}/pending?chat={chat}")).await;
                if let Ok(found) = result {
                    pending.set(found);
                }
            });
        },
        Duration::from_millis(2000),
    )
    .ok();
    on_cleanup(move || {
        if let Some(handle) = handle {
            handle.clear();
        }
    });

    // The waiter disappears when the grant lands or the person cancels: either way the dialog
    // has nothing left to show.
    Effect::new(move |_| {
        if pending.get().is_none() {
            dialog.set(false);
        }
    });

    let open = move |_| {
        let Some(current) = pending.get_untracked() else {
            return;
        };
        let chat_id = chat.get_untracked();
        error.set(None);
        url.set(None);
        dialog.set(true);
        leptos::task::spawn_local(async move {
            match post_json::<Start, _>(
                &format!("{DATA}/oauth/start"),
                &serde_json::json!({ "id": current.server, "chat": chat_id }),
            )
            .await
            {
                Ok(start) => url.set(Some(start.url)),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let cancel = move |_| {
        let chat_id = chat.get_untracked();
        dialog.set(false);
        leptos::task::spawn_local(async move {
            let _ = post_json::<serde_json::Value, _>(
                &format!("{DATA}/oauth/cancel"),
                &serde_json::json!({ "chat": chat_id }),
            )
            .await;
        });
    };

    view! {
        {move || {
            pending
                .get()
                .map(|current| {
                    let label = tr("Sign in via the browser");
                    view! {
                        <div class="mcp-auth-card">
                            <div class="mcp-auth-card-head">
                                <span class="mcp-auth-card-ic" aria-hidden="true">
                                    <LockIcon />
                                </span>
                                <div class="mcp-auth-card-title">
                                    {trp("Sign-in required for {name}", &[("name", &current.name)])}
                                </div>
                            </div>
                            <p class="mcp-auth-card-desc">
                                {trp(
                                    "To continue, sign in to the MCP server “{name}” through the browser.",
                                    &[("name", &current.name)],
                                )}
                            </p>
                            <div class="mcp-auth-card-actions">
                                <button class="mcp-auth-btn" type="button" on:click=open>
                                    <LockIcon />
                                    <span>{label}</span>
                                </button>
                            </div>
                        </div>
                    }
                })
        }}
        {move || {
            dialog
                .get()
                .then(|| {
                    let name = pending
                        .get()
                        .map(|pending| pending.name)
                        .unwrap_or_default();
                    let provider = trp("Sign in to {name}", &[("name", &name)]);
                    view! {
                        <div
                            class="mcp-auth-overlay"
                            role="dialog"
                            aria-modal="true"
                            aria-label=move || tr("Sign in to MCP via the browser")
                            on:click=move |event: web_sys::MouseEvent| {
                                let same = match (event.target(), event.current_target()) {
                                    (Some(target), Some(current)) => {
                                        wasm_bindgen::JsValue::from(target)
                                            == wasm_bindgen::JsValue::from(current)
                                    }
                                    _ => false,
                                };
                                if same {
                                    dialog.set(false);
                                }
                            }
                        >
                            <div class="mcp-auth-modal">
                                <div class="mcp-auth-modal-head">
                                    <span class="mcp-auth-modal-ic" aria-hidden="true">
                                        <LockIcon />
                                    </span>
                                    <div class="mcp-auth-modal-title">
                                        {move || tr("Sign in to MCP via the browser")}
                                    </div>
                                </div>
                                <div class="mcp-auth-browser">
                                    <div class="mcp-auth-browser-bar">
                                        <span class="mcp-auth-browser-dots" aria-hidden="true">
                                            <i></i>
                                            <i></i>
                                            <i></i>
                                        </span>
                                        <span class="mcp-auth-browser-url">
                                            {move || {
                                                url.get()
                                                    .or_else(|| {
                                                        error
                                                            .get()
                                                            .map(|error| {
                                                                trp("The sign-in could not start: {error}", &[("error", &error)])
                                                            })
                                                    })
                                                    .unwrap_or_else(|| tr("Preparing the sign-in…"))
                                            }}
                                        </span>
                                    </div>
                                    <div class="mcp-auth-browser-body">
                                        <p class="mcp-auth-modal-text">
                                            {move || tr("Please click here to sign in to MCP via the browser.")}
                                        </p>
                                        <button
                                            class="mcp-auth-btn"
                                            type="button"
                                            on:click=move |_| {
                                                if let Some(url) = url.get_untracked() {
                                                    let _ = js::window().open_with_url_and_target(&url, "_blank");
                                                }
                                            }
                                        >
                                            <LockIcon />
                                            <span>{provider}</span>
                                        </button>
                                    </div>
                                </div>
                                <div class="mcp-auth-modal-actions">
                                    <button class="btn-ghost" type="button" on:click=cancel>
                                        {move || tr("Cancel")}
                                    </button>
                                </div>
                            </div>
                        </div>
                    }
                })
        }}
    }
}
