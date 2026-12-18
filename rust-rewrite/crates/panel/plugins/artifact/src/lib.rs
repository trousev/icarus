//! Artifacts: the page that lists them and the screen that renders one with its chat.

mod share;

use icarus_core::{ObjectRole, PanelItem};
use icarus_panel_kit::alive::Alive;
use icarus_panel_kit::chat::Conversation;
use icarus_panel_kit::{
    http::{get, post_json, request_json},
    i18n::tr,
    icons::{PencilIcon, ShareIcon, XIcon},
    js,
};
use leptos::ev;
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen::JsValue;

const DATA: &str = "/api/plugins/artifact/data";

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtifactView {
    item_id: String,
    chat_id: String,
    title: String,
    role: ObjectRole,
}

#[derive(Clone, Debug, Deserialize)]
struct ArtifactList {
    artifacts: Vec<ArtifactView>,
}

fn open_object(item_id: &str) {
    js::go(&format!("/objects/{item_id}"), false);
}

pub fn page() -> impl IntoView {
    let data = RwSignal::new(None::<ArtifactList>);
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }

    let alive_list = alive.clone();
    Effect::new(move |_| {
        let _ = version.get();
        let alive = alive_list.clone();
        leptos::task::spawn_local(async move {
            let loaded = get::<ArtifactList>(&format!("{DATA}/artifacts")).await;
            if !alive.is_alive() {
                return;
            }
            match loaded {
                Ok(list) => {
                    error.set(None);
                    data.set(Some(list));
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let alive_create = alive.clone();
    let create = move |_| {
        let alive = alive_create.clone();
        leptos::task::spawn_local(async move {
            let created =
                post_json::<ArtifactView, _>(&format!("{DATA}/artifacts"), &serde_json::json!({}))
                    .await;
            if !alive.is_alive() {
                return;
            }
            match created {
                Ok(created) => open_object(&created.item_id),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    view! {
        <div class="cap-head">
            <h2 class="cap-title">{move || tr("Artifacts")}</h2>
            <button class="cap-action" type="button" on:click=create>
                {move || tr("New artifact")}
            </button>
        </div>
        <p class="cap-lede">
            {move || {
                tr(
                    "HTML reports that live in the left panel. A chat beside each one edits it on the fly.",
                )
            }}
        </p>
        {move || {
            error
                .get()
                .map(|message| view! { <p class="admin-error" role="alert">{message}</p> })
        }}
        {move || {
            data.get()
                .map(|list| {
                    if list.artifacts.is_empty() {
                        return view! {
                            <div class="empty-note">{move || tr("No artifacts yet.")}</div>
                        }
                            .into_any();
                    }
                    view! {
                        <div class="artifact-cards">
                            {list
                                .artifacts
                                .into_iter()
                                .map(|artifact| {
                                    let item_id = artifact.item_id.clone();
                                    view! {
                                        <button
                                            class="artifact-card"
                                            type="button"
                                            on:click=move |_| open_object(&item_id)
                                        >
                                            <span class="artifact-card-kicker">
                                                {move || tr("HTML artifact")}
                                            </span>
                                            <span class="artifact-card-title">{artifact.title.clone()}</span>
                                        </button>
                                    }
                                })
                                .collect_view()}
                        </div>
                    }
                        .into_any()
                })
        }}
    }
}

/// The artifact screen: the rendered document on the left and the chat that edits it on the
/// right. The chat is the same [`Conversation`] the main screen mounts; it is hidden from the
/// sidebar because the artifact plugin created it that way.
pub fn object(item: PanelItem) -> AnyView {
    let id = item.id.clone();
    let save_id = item.id.clone();
    let share_id = item.id.clone();
    let page = format!("{DATA}/artifacts/{id}/page");
    let data = RwSignal::new(None::<ArtifactView>);
    let error = RwSignal::new(None::<String>);
    let version = RwSignal::new(0u32);
    let discuss = RwSignal::new(true);
    let share_open = RwSignal::new(false);
    let can_write =
        Signal::derive(move || data.get().is_some_and(|artifact| artifact.role.can_write()));
    let can_share =
        Signal::derive(move || data.get().is_some_and(|artifact| artifact.role.can_share()));
    let read_only = Signal::derive(move || !can_write.get());
    let frame = NodeRef::<leptos::html::Iframe>::new();
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }

    Effect::new(move |_| {
        let _ = version.get();
        let id = id.clone();
        let alive = alive.clone();
        leptos::task::spawn_local(async move {
            let loaded = get::<ArtifactView>(&format!("{DATA}/artifacts/{id}")).await;
            if !alive.is_alive() {
                return;
            }
            match loaded {
                Ok(artifact) => {
                    error.set(None);
                    data.set(Some(artifact));
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    let refresh = Callback::new(move |_| {
        version.update(|value| *value += 1);
        js::announce_items_changed();
    });

    let notify_editing = Callback::new(move |enabled: bool| {
        let Some(iframe) = frame.get_untracked() else {
            return;
        };
        let Some(window) = iframe.content_window() else {
            return;
        };
        let message = js_sys::Object::new();
        let _ = js_sys::Reflect::set(
            &message,
            &JsValue::from_str("type"),
            &JsValue::from_str("icarus:artifact-editing"),
        );
        let _ = js_sys::Reflect::set(
            &message,
            &JsValue::from_str("enabled"),
            &JsValue::from_bool(enabled),
        );
        let _ = window.post_message(&message.into(), "*");
    });
    Effect::new(move |_| notify_editing.run(discuss.get() && can_write.get()));

    let message = window_event_listener(ev::message, move |event: web_sys::MessageEvent| {
        if !can_write.get_untracked() {
            return;
        }
        let data = event.data();
        let kind = js_sys::Reflect::get(&data, &JsValue::from_str("type"))
            .ok()
            .and_then(|value| value.as_string());
        if kind.as_deref() != Some("icarus:artifact-html") {
            return;
        }
        let Some(html) = js_sys::Reflect::get(&data, &JsValue::from_str("html"))
            .ok()
            .and_then(|value| value.as_string())
        else {
            return;
        };
        let id = save_id.clone();
        leptos::task::spawn_local(async move {
            let saved = request_json::<ArtifactView, _>(
                "PATCH",
                &format!("{DATA}/artifacts/{id}"),
                &serde_json::json!({ "html": html }),
            )
            .await;
            match saved {
                Ok(_) => error.set(None),
                Err(cause) => error.set(Some(cause)),
            }
        });
    });
    on_cleanup(move || message.remove());

    view! {
        <div class="artifact-workspace" id="artifactView">
            <div class="artifact-pane">
                {move || {
                    error
                        .get()
                        .map(|message| {
                            view! { <p class="admin-error" role="alert">{message}</p> }
                        })
                }}
                <div class="artifact-scroll">
                    <iframe
                        node_ref=frame
                        class="artifact-frame"
                        title=move || {
                            data.get()
                                .map(|data| data.title)
                                .unwrap_or_else(|| tr("Artifact"))
                        }
                        sandbox="allow-scripts"
                        src=move || format!("{page}?v={}", version.get())
                        on:load=move |_| {
                            notify_editing.run(discuss.get_untracked() && can_write.get_untracked())
                        }
                    ></iframe>
                </div>
                <button
                    class="edit-fab"
                    type="button"
                    aria-label=move || tr("Edit with chat")
                    title=move || tr("Edit with chat")
                    hidden=move || discuss.get() || !can_write.get()
                    on:click=move |_| discuss.set(true)
                >
                    <span class="edit-fab-icon" aria-hidden="true">
                        <PencilIcon />
                    </span>
                </button>
            </div>
            {move || {
                discuss
                    .get()
                    .then(|| {
                        let chat = Signal::derive(move || data.get().map(|data| data.chat_id));
                        view! {
                            <aside class="discuss" aria-label=move || tr("Artifact chat")>
                                <div class="discuss-head">
                                    {move || {
                                        can_share
                                            .get()
                                            .then(|| {
                                                view! {
                                                    <button
                                                        class="icon-btn discuss-share"
                                                        type="button"
                                                        aria-label=move || tr("Share artifact")
                                                        title=move || tr("Share")
                                                        aria-haspopup="dialog"
                                                        on:click=move |_| share_open.set(true)
                                                    >
                                                        <ShareIcon />
                                                    </button>
                                                }
                                            })
                                    }}
                                    <button
                                        class="icon-btn discuss-close"
                                        type="button"
                                        aria-label=move || tr("Hide the chat")
                                        on:click=move |_| discuss.set(false)
                                    >
                                        <XIcon />
                                    </button>
                                </div>
                                <Conversation
                                    chat_id=chat
                                    on_changed=refresh
                                    side=true
                                    read_only=read_only
                                />
                            </aside>
                        }
                    })
            }}
            <share::ShareDialog item_id=share_id open=share_open />
        </div>
    }
    .into_any()
}
