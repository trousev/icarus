//! The read-only live browser panel in a chat: polls whether the chat has an active browser
//! session and streams Moli screencast JPEG frames into a right-side panel. The user only watches.

use std::{cell::RefCell, time::Duration};

use icarus_panel_kit::alive::Alive;
use icarus_panel_kit::http::get;
use icarus_panel_kit::i18n::tr;
use icarus_panel_kit::icons::{GlobeIcon, XIcon};
use icarus_panel_kit::resize::{PanelResizer, PanelSide};
use leptos::leptos_dom::helpers::set_interval_with_handle;
use leptos::prelude::*;
use serde::Deserialize;
use wasm_bindgen::{closure::Closure, JsCast};

const POLL: Duration = Duration::from_millis(1000);

#[derive(Deserialize)]
struct BrowserStatus {
    active: bool,
}

fn encode(value: &str) -> String {
    js_sys::encode_uri_component(value)
        .as_string()
        .unwrap_or_default()
}

#[derive(Default)]
struct Slot {
    source: RefCell<Option<(String, web_sys::EventSource)>>,
}

impl Slot {
    fn close(&self) {
        if let Some((_, source)) = self.source.borrow_mut().take() {
            source.set_onmessage(None);
            source.set_onerror(None);
            source.close();
        }
    }

    fn open(&self, chat: &str, frame: RwSignal<Option<String>>, alive: &Alive) {
        if self
            .source
            .borrow()
            .as_ref()
            .is_some_and(|(current, _)| current == chat)
        {
            return;
        }
        self.close();
        let url = format!("/api/browser/live?chat={}", encode(chat));
        let Ok(source) = web_sys::EventSource::new(&url) else {
            return;
        };
        let on_message = {
            let alive = alive.clone();
            Closure::<dyn FnMut(web_sys::MessageEvent)>::new(
                move |message: web_sys::MessageEvent| {
                    if !alive.is_alive() {
                        return;
                    }
                    if let Some(data) = message.data().as_string() {
                        frame.set(Some(format!("data:image/jpeg;base64,{data}")));
                    }
                },
            )
        };
        source.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        on_message.forget();
        let on_error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {});
        source.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        on_error.forget();
        *self.source.borrow_mut() = Some((chat.to_owned(), source));
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.close();
    }
}

#[component]
pub fn BrowserLive(chat: Signal<String>, visible: Signal<bool>) -> impl IntoView {
    let active = RwSignal::new(false);
    let open = RwSignal::new(false);
    let dismissed = RwSignal::new(false);
    let frame = RwSignal::new(None::<String>);
    let slot = StoredValue::new_local(Slot::default());
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }

    let alive_poll = alive.clone();
    let handle = set_interval_with_handle(
        move || {
            let chat = chat.get_untracked();
            if chat.is_empty() || !visible.get_untracked() {
                slot.with_value(Slot::close);
                active.set(false);
                open.set(false);
                frame.set(None);
                return;
            }
            let alive = alive_poll.clone();
            leptos::task::spawn_local(async move {
                let status =
                    get::<BrowserStatus>(&format!("/api/browser/status?chat={}", encode(&chat)))
                        .await;
                if !alive.is_alive() {
                    return;
                }
                match status {
                    Ok(BrowserStatus { active: true }) => {
                        let was_active = active.get_untracked();
                        active.set(true);
                        if !was_active {
                            dismissed.set(false);
                            open.set(true);
                            frame.set(None);
                        }
                        if !dismissed.get_untracked() {
                            open.set(true);
                        }
                        if open.get_untracked() {
                            slot.with_value(|slot| slot.open(&chat, frame, &alive));
                        } else {
                            slot.with_value(Slot::close);
                        }
                    }
                    _ => {
                        if active.get_untracked() {
                            slot.with_value(Slot::close);
                            active.set(false);
                            open.set(false);
                            dismissed.set(false);
                            frame.set(None);
                        }
                    }
                }
            });
        },
        POLL,
    )
    .ok();
    on_cleanup(move || {
        if let Some(handle) = handle {
            handle.clear();
        }
    });

    let close = Callback::new(move |_: ()| {
        dismissed.set(true);
        open.set(false);
        frame.set(None);
        slot.with_value(Slot::close);
    });
    let reopen = Callback::new(move |_: ()| {
        dismissed.set(false);
        open.set(true);
        let chat = chat.get_untracked();
        if !chat.is_empty() {
            slot.with_value(|slot| slot.open(&chat, frame, &alive));
        }
    });

    view! {
        {move || {
            (active.get() && !open.get())
                .then(|| {
                    view! {
                        <button
                            class="edit-fab browser-open-btn"
                            type="button"
                            aria-label=move || tr("Browser view")
                            title=move || tr("Browser view")
                            aria-expanded="false"
                            aria-controls="browserPanel"
                            on:click=move |_| reopen.run(())
                        >
                            <GlobeIcon />
                        </button>
                    }
                })
        }}
        <Show when=move || active.get() && open.get()>
            <PanelResizer
                apply_to="browserPanel"
                property="--panel-w"
                side=PanelSide::Right
                storage_key="browser"
                min=280.0
                default_width=520.0
                label=Signal::derive(move || tr("Resize browser panel"))
                class="is-browser"
            />
            <aside class="browser-panel" id="browserPanel" aria-label=move || tr("Browser view")>
                <button
                    class="icon-btn browser-close"
                    type="button"
                    aria-label=move || tr("Close browser view")
                    title=move || tr("Close browser view")
                    aria-controls="browserPanel"
                    on:click=move |_| close.run(())
                >
                    <XIcon />
                </button>
                <div class="browser-live" aria-live="polite">
                    {move || match frame.get() {
                        Some(src) => view! { <img class="browser-frame" src=src alt=move || tr("Live browser") /> }.into_any(),
                        None => view! { <p class="browser-note">{move || tr("Waiting for the browser…")}</p> }.into_any(),
                    }}
                </div>
            </aside>
        </Show>
    }
}
