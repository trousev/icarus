//! An object from the left panel that is not a chat: the plugin that owns its kind renders it.

use icarus_core::PanelItem;
use icarus_panel_kit::{alive::Alive, http::get, i18n::tr};
use leptos::prelude::*;

#[component]
pub fn ObjectView(item_id: Signal<Option<String>>) -> impl IntoView {
    let item = RwSignal::new(None::<PanelItem>);
    let error = RwSignal::new(None::<String>);
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }

    Effect::new(move |_| {
        let Some(id) = item_id.get() else {
            item.set(None);
            return;
        };
        let alive = alive.clone();
        leptos::task::spawn_local(async move {
            let loaded = get::<PanelItem>(&format!("/api/panel/items/{id}")).await;
            if !alive.is_alive() {
                return;
            }
            match loaded {
                Ok(loaded) => {
                    error.set(None);
                    item.set(Some(loaded));
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    view! {
        {move || {
            error
                .get()
                .map(|message| {
                    view! {
                        <div class="admin" id="objectView">
                            <div class="admin-inner">
                                <p class="admin-error" role="alert">{message}</p>
                            </div>
                        </div>
                    }
                })
        }}
        {move || {
            item.get()
                .map(|item| {
                    let plugin = item.plugin.clone().unwrap_or_default();
                    let kind = item.kind.clone();
                    match icarus_panel_plugins::object(&plugin, &kind) {
                        Some(object) => (object.view)(item).into_any(),
                        None => {
                            view! {
                                <div class="admin" id="objectView">
                                    <div class="admin-inner">
                                        <p class="admin-error" role="alert">
                                            {tr("No plugin renders this object.")}
                                        </p>
                                    </div>
                                </div>
                            }
                                .into_any()
                        }
                    }
                })
        }}
    }
}
