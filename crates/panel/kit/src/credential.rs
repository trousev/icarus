//! The secure credential card: a browser tool waits while the person enters one secret in the
//! panel. The value goes straight to the credential broker endpoint, never into the chat feed.

use std::time::Duration;

use crate::{
    http::{get, post_json},
    i18n::{tr, trp},
    icons::LockIcon,
};
use leptos::leptos_dom::helpers::set_interval_with_handle;
use leptos::prelude::*;
use serde::{Deserialize, Serialize};

const PENDING: &str = "/api/credentials/pending";
const SUBMIT: &str = "/api/credentials/submit";
const CANCEL: &str = "/api/credentials/cancel";

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Pending {
    id: String,
    service: String,
    kind: String,
}

#[derive(Serialize)]
struct Submit {
    id: String,
    value: String,
}

#[derive(Serialize)]
struct Cancel {
    id: String,
}

fn title(service: &str, kind: &str) -> String {
    match kind {
        "login" => trp("Enter login for {service}", &[("service", service)]),
        "password" => trp("Enter password for {service}", &[("service", service)]),
        "token" => trp("Enter token for {service}", &[("service", service)]),
        _ => trp("Enter 2FA code for {service}", &[("service", service)]),
    }
}

fn submit_label(kind: &str) -> String {
    if kind == "2fa" {
        tr("Continue")
    } else {
        tr("Save and continue")
    }
}

#[component]
pub fn CredentialCard(
    chat: Signal<String>,
    /// A turn is running: only then can a browser tool be waiting for a credential.
    #[prop(into)]
    active: Signal<bool>,
) -> impl IntoView {
    let pending = RwSignal::new(None::<Pending>);
    let value = RwSignal::new(String::new());
    let saving = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);

    let handle = set_interval_with_handle(
        move || {
            let chat = chat.get_untracked();
            if chat.is_empty() || !active.get_untracked() {
                pending.set(None);
                return;
            }
            leptos::task::spawn_local(async move {
                let result = get::<Option<Pending>>(&format!(
                    "{PENDING}?chat={}",
                    js_sys::encode_uri_component(&chat)
                ))
                .await;
                if let Ok(found) = result {
                    let changed = pending
                        .get_untracked()
                        .as_ref()
                        .map(|current| current.id.as_str())
                        != found.as_ref().map(|current| current.id.as_str());
                    if changed {
                        value.set(String::new());
                        error.set(None);
                        saving.set(false);
                    }
                    pending.set(found);
                }
            });
        },
        Duration::from_millis(1000),
    )
    .ok();
    on_cleanup(move || {
        if let Some(handle) = handle {
            handle.clear();
        }
    });

    let submit = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let Some(current) = pending.get_untracked() else {
            return;
        };
        if saving.get_untracked() || value.get_untracked().trim().is_empty() {
            return;
        }
        saving.set(true);
        error.set(None);
        let secret = value.get_untracked();
        leptos::task::spawn_local(async move {
            match post_json::<serde_json::Value, _>(
                SUBMIT,
                &Submit {
                    id: current.id,
                    value: secret,
                },
            )
            .await
            {
                Ok(_) => {
                    value.set(String::new());
                    pending.set(None);
                }
                Err(cause) => {
                    if cause.contains("no longer waiting") {
                        error.set(Some(tr(
                            "This request has expired — ask the assistant to try again.",
                        )));
                    } else {
                        error.set(Some(tr("Could not save it — please try again.")));
                    }
                }
            }
            saving.set(false);
        });
    };

    let cancel = move |_| {
        let Some(current) = pending.get_untracked() else {
            return;
        };
        saving.set(true);
        error.set(None);
        leptos::task::spawn_local(async move {
            let _ = post_json::<serde_json::Value, _>(CANCEL, &Cancel { id: current.id }).await;
            value.set(String::new());
            pending.set(None);
            saving.set(false);
        });
    };

    view! {
        {move || {
            pending.get().map(|current| {
                let password = matches!(current.kind.as_str(), "password" | "token");
                let numeric = current.kind == "2fa";
                let autocomplete = match current.kind.as_str() {
                    "password" => "current-password",
                    "2fa" => "one-time-code",
                    _ => "off",
                };
                let heading = title(&current.service, &current.kind);
                let aria_label = heading.clone();
                let label = submit_label(&current.kind);
                view! {
                    <form class="mcp-auth-card credential-card" on:submit=submit>
                        <div class="mcp-auth-card-head">
                            <span class="mcp-auth-card-ic" aria-hidden="true">
                                <LockIcon />
                            </span>
                            <div class="mcp-auth-card-title">{heading}</div>
                        </div>
                        <input
                            class="credential-card-input"
                            type=if password { "password" } else { "text" }
                            inputmode=if numeric { Some("numeric") } else { None }
                            autocomplete=autocomplete
                            spellcheck="false"
                            aria-label=aria_label
                            prop:value=move || value.get()
                            disabled=move || saving.get()
                            on:input=move |event| value.set(event_target_value(&event))
                        />
                        {move || error.get().map(|message| view! {
                            <div class="credential-card-error" role="alert">{message}</div>
                        })}
                        <div class="mcp-auth-card-actions">
                            <button
                                class="mcp-auth-btn"
                                type="submit"
                                disabled=move || saving.get() || value.get().trim().is_empty()
                            >
                                {label}
                            </button>
                            <button
                                class="btn-ghost"
                                type="button"
                                disabled=move || saving.get()
                                on:click=cancel
                            >
                                {move || tr("Cancel")}
                            </button>
                        </div>
                    </form>
                }
            })
        }}
    }
}
