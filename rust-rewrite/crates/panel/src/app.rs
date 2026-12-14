//! The panel: the sidebar, the screens and the chat feed.

use std::collections::HashSet;

use icarus_core::{ChatAttachment, ChatFolder, ChatMessage, ChatSummary, Profile};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::admin::{AdminController, AdminDetail, AdminNav};
use crate::api::{self, PluginSummary};
use crate::chat::{
    apply_stream_event, ChatMenu, ChatRow, Composer, DraftAttachment, GuestScreen,
    ImpersonationBanner, Lightbox, MessageView, PersonaPicker, Typing,
};
use crate::i18n::{has_locale_override, is_locale, set_locale, tr};
use crate::icons::{ArrowLeftIcon, AttachIcon, ChevronLeftIcon, ChevronUpIcon, MenuIcon, PlusIcon};
use crate::js;
use crate::logo::{IcarusDefs, IcarusMark};
use crate::maintenance::Maintenance;
use crate::mcp_auth::McpAuthCard;
use crate::parts::{tr_signal, RowText};
use crate::plugins::Plugins as PluginsScreen;
use crate::providers::Providers;
use crate::route::{
    self, plugin_page_path, Route, SettingsSection, ADMIN_PATH, MAINTENANCE_PATH, NEW_CHAT_PATH,
    PLUGINS_PATH, PROVIDERS_PATH,
};
use crate::section_header::SectionHeader;
use crate::settings::Settings;

type Suggestion = (fn() -> String, fn() -> String);

/// The suggestions become the prompt, so they are translated when the card is rendered.
fn suggestions() -> [Suggestion; 3] {
    [
        (
            || tr("Put together a palette for a warm dark theme"),
            || tr("A dark background and one accent"),
        ),
        (
            || tr("Suggest a minimal set of components"),
            || tr("For a chat interface"),
        ),
        (
            || tr("How to describe the voice of Icarus"),
            || tr("Tone, vocabulary and examples"),
        ),
    ]
}

type SettingsEntry = (SettingsSection, fn() -> String, bool);

fn settings_sections() -> [SettingsEntry; 2] {
    [
        (SettingsSection::Personal, || tr("Personal settings"), false),
        (SettingsSection::Security, || tr("Security"), true),
    ]
}

#[derive(Clone)]
struct ChatMenuState {
    chat_id: String,
    right: f64,
    top: f64,
    bottom: f64,
}

#[component]
pub fn App() -> impl IntoView {
    let _language = crate::i18n::init();

    let chats = RwSignal::new(Vec::<ChatSummary>::new());
    let folders = RwSignal::new(Vec::<ChatFolder>::new());
    let messages = RwSignal::new(Vec::<ChatMessage>::new());
    let draft = RwSignal::new(String::new());
    let pending_chat_id = RwSignal::new(None::<String>);
    let drafts = RwSignal::new(Vec::<DraftAttachment>::new());
    let persona_picker = RwSignal::new(None::<api::PersonaPicker>);
    let persona_choice = RwSignal::new(None::<String>);
    let uploading = RwSignal::new(false);
    let dragging = RwSignal::new(false);
    let lightbox = RwSignal::new(None::<(Vec<ChatAttachment>, usize)>);
    let error = RwSignal::new(None::<String>);
    let collapsed = RwSignal::new(false);
    let drawer = RwSignal::new(false);
    let mobile = RwSignal::new(js::is_mobile());
    let menu = RwSignal::new(None::<ChatMenuState>);
    let pinned_collapsed = RwSignal::new(false);
    let collapsed_folders = RwSignal::new(HashSet::<String>::new());
    let dragged_chat_id = RwSignal::new(None::<String>);
    let drop_target = RwSignal::new(None::<String>);
    let profile_menu = RwSignal::new(false);
    let profile = RwSignal::new(None::<Profile>);
    let plugins = RwSignal::new(Vec::<PluginSummary>::new());
    let plugins_version = RwSignal::new(0u32);
    let identity_version = RwSignal::new(0u32);
    let path = RwSignal::new(js::pathname());
    let thread_ref = NodeRef::<leptos::html::Section>::new();
    let textarea_ref = NodeRef::<leptos::html::Textarea>::new();

    let active_ref = StoredValue::new(None::<String>);
    let load_ref = StoredValue::new(0u64);

    let route = Memo::new(move |_| route::parse(&path.get()));
    let active_id = Memo::new(move |_| match route.get() {
        Route::Chat { chat_id } => chat_id,
        _ => None,
    });
    let settings_section = Memo::new(move |_| match route.get() {
        Route::Settings { section } => section,
        _ => SettingsSection::Personal,
    });
    let is_chat = Memo::new(move |_| matches!(route.get(), Route::Chat { .. }));
    let is_admin = Memo::new(move |_| matches!(route.get(), Route::Admin));
    let is_settings = Memo::new(move |_| matches!(route.get(), Route::Settings { .. }));
    let is_providers = Memo::new(move |_| matches!(route.get(), Route::Providers));
    let is_plugins = Memo::new(move |_| matches!(route.get(), Route::Plugins));
    let is_maintenance = Memo::new(move |_| matches!(route.get(), Route::Maintenance));
    let plugin_page = Memo::new(move |_| match route.get() {
        Route::PluginPage { plugin, page } => Some((plugin, page)),
        _ => None,
    });
    // "AI capabilities" is one drawer: providers, the switches, maintenance and every plugin page.
    let capabilities_open = Memo::new(move |_| {
        is_providers.get()
            || is_plugins.get()
            || is_maintenance.get()
            || plugin_page.get().is_some()
    });

    let signed_in = Memo::new(move |_| {
        profile
            .get()
            .map(|profile| profile.role != "guest")
            .unwrap_or(false)
    });
    let welcome = Memo::new(move |_| active_id.get().is_none() || messages.get().is_empty());
    let sending = Memo::new(move |_| pending_chat_id.get().is_some());
    let busy = Memo::new(move |_| sending.get() || uploading.get());
    let typing = Memo::new(move |_| {
        pending_chat_id.get().is_some() && pending_chat_id.get() == active_id.get()
    });
    let any_working = Memo::new(move |_| chats.get().iter().any(|chat| chat.working));
    // The voice of the open chat: the persona it was bound to, or the author's choice on a new
    // one; "Icarus" when the personas plugin is switched off or has nothing to say.
    let active_persona = Memo::new(move |_| {
        let data = persona_picker.get();
        if active_id.get().is_none() {
            if let Some(id) = persona_choice.get() {
                if let Some(found) = data
                    .as_ref()
                    .and_then(|data| data.choices.iter().find(|choice| choice.id == id))
                {
                    return Some(found.clone());
                }
            }
        }
        data.and_then(|data| data.active)
    });
    let persona_choices = Memo::new(move |_| {
        persona_picker
            .get()
            .map(|data| data.choices)
            .unwrap_or_default()
    });
    let assistant_name = Memo::new(move |_| {
        active_persona
            .get()
            .map(|persona| persona.name)
            .unwrap_or_else(|| "Icarus".to_owned())
    });

    let pinned_chats = Memo::new(move |_| {
        chats
            .get()
            .into_iter()
            .filter(|chat| chat.pinned)
            .collect::<Vec<_>>()
    });
    let recent_chats = Memo::new(move |_| {
        chats
            .get()
            .into_iter()
            .filter(|chat| !chat.pinned && chat.folder_id.is_none())
            .collect::<Vec<_>>()
    });
    let sorted_folders = Memo::new(move |_| {
        let mut list = folders.get();
        list.sort_by(|left, right| js::locale_compare(&left.name, &right.name, "ru"));
        list
    });

    let navigate = move |to: &str| {
        js::go(to, false);
        path.set(to.to_owned());
    };

    // The browser's Back button and manual address edits.
    {
        let handler = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            path.set(js::pathname());
        });
        let _ = js::window()
            .add_event_listener_with_callback("popstate", handler.as_ref().unchecked_ref());
        handler.forget();
    }

    // The URL names the open chat; a chat created by the composer is already in memory, so it
    // marks itself open before navigating and this effect leaves its stream alone.
    {
        Effect::new(move |_| {
            if !signed_in.get() || !is_chat.get() {
                return;
            }
            let Some(id) = active_id.get() else {
                active_ref.set_value(None);
                load_ref.update_value(|value| *value += 1);
                return;
            };
            if active_ref.get_value().as_deref() == Some(id.as_str()) {
                return;
            }
            active_ref.set_value(Some(id.clone()));
            let request = load_ref.get_value() + 1;
            load_ref.set_value(request);
            leptos::task::spawn_local(async move {
                match api::get_chat(&id).await {
                    Ok(chat) => {
                        if load_ref.get_value() != request {
                            return;
                        }
                        messages.set(chat.messages);
                        chats.update(|list| {
                            if let Some(item) = list.iter_mut().find(|item| item.id == chat.id) {
                                item.title = chat.title.clone();
                                item.unread = false;
                            }
                        });
                        let read_id = chat.id.clone();
                        leptos::task::spawn_local(async move {
                            let _ = api::mark_chat_read(&read_id).await;
                        });
                        error.set(None);
                    }
                    Err(cause) => {
                        if load_ref.get_value() == request {
                            error.set(Some(cause));
                        }
                    }
                }
            });
        });
    }

    // Load the lists when the person is known or the identity changed.
    Effect::new(move |_| {
        if !signed_in.get() {
            return;
        }
        let _ = identity_version.get();
        leptos::task::spawn_local(async move {
            let (chats_result, folders_result) =
                futures_join(api::list_chats(), api::list_folders()).await;
            if let Ok(list) = chats_result {
                let active = active_id.get_untracked();
                chats.set(
                    list.into_iter()
                        .map(|mut chat| {
                            if active.as_deref() == Some(chat.id.as_str()) {
                                chat.unread = false;
                            }
                            chat
                        })
                        .collect(),
                );
            }
            if let Ok(list) = folders_result {
                folders.set(list);
            }
        });
    });

    // The plugin list decides what "AI capabilities" shows; it is reloaded on every navigation
    // so a switch on the Plugins screen is visible in the sidebar at once.
    Effect::new(move |_| {
        let _ = route.get();
        let _ = plugins_version.get();
        if !signed_in.get() {
            return;
        }
        leptos::task::spawn_local(async move {
            if let Ok(list) = api::list_plugins().await {
                plugins.set(list);
            }
        });
    });

    // The persona picker belongs to the chat: the plugin resolves its default and remembers the
    // chosen one. A switched-off plugin answers 404, and the chat keeps the product's own name.
    Effect::new(move |_| {
        let _ = identity_version.get();
        let chat = active_id.get();
        if !signed_in.get() {
            return;
        }
        persona_choice.set(None);
        leptos::task::spawn_local(async move {
            match api::persona_picker(chat.as_deref()).await {
                Ok(picker) => persona_picker.set(Some(picker)),
                Err(_) => persona_picker.set(None),
            }
        });
    });

    // A path the panel does not know is not worth keeping in the address bar.
    Effect::new(move |_| {
        if matches!(route.get(), Route::Unknown) {
            js::go(NEW_CHAT_PATH, true);
            path.set(NEW_CHAT_PATH.to_owned());
        }
    });

    Effect::new(move |_| {
        leptos::task::spawn_local(async move {
            match api::get_profile().await {
                Ok(next) => {
                    if !has_locale_override() && is_locale(&next.ui_language) {
                        set_locale(&next.ui_language);
                    }
                    profile.set(Some(next));
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

    // The narrow layout: the sidebar becomes a drawer.
    {
        let handler = Closure::<dyn FnMut(web_sys::MediaQueryListEvent)>::new(move |_| {
            let narrow = js::is_mobile();
            mobile.set(narrow);
            if !narrow {
                drawer.set(false);
            }
        });
        if let Ok(Some(query)) = js::window().match_media("(max-width: 860px)") {
            let _ =
                query.add_event_listener_with_callback("change", handler.as_ref().unchecked_ref());
        }
        handler.forget();
    }

    // The composer grows with its text, up to eight lines.
    Effect::new(move |_| {
        let _ = draft.get();
        let _ = active_id.get();
        if let Some(textarea) = textarea_ref.get() {
            let style = web_sys::HtmlElement::style(&textarea);
            let _ = style.set_property("height", "auto");
            let height = textarea.scroll_height().min(168);
            let _ = style.set_property("height", &format!("{height}px"));
        }
    });

    // The feed follows the last message.
    Effect::new(move |_| {
        let _ = active_id.get();
        let _ = messages.get();
        let _ = pending_chat_id.get();
        let thread = thread_ref;
        // The frame callback scrolls once and has nothing to track.
        js::request_animation_frame(move || {
            if let Some(section) = thread.get_untracked() {
                section.set_scroll_top(section.scroll_height());
            }
        });
    });

    // While pi works, refresh the statuses every three seconds; at the same time
    // the unread mark is cleared from the open chat if the answer arrived while we were on it.
    {
        let interval = StoredValue::new(None::<i32>);
        let interval_for_effect = interval;
        Effect::new(move |_| {
            if let Some(handle) = interval_for_effect.get_value() {
                js::window().clear_interval_with_handle(handle);
                interval_for_effect.set_value(None);
            }
            if !any_working.get() {
                return;
            }
            let handler = Closure::<dyn FnMut()>::new(move || {
                leptos::task::spawn_local(async move {
                    if let Ok(mut list) = api::list_chats().await {
                        let active = active_ref.get_value();
                        if let Some(current) = active
                            .as_ref()
                            .and_then(|id| list.iter_mut().find(|chat| &chat.id == id))
                        {
                            if current.unread {
                                current.unread = false;
                                let id = current.id.clone();
                                leptos::task::spawn_local(async move {
                                    let _ = api::mark_chat_read(&id).await;
                                });
                            }
                        }
                        chats.set(list);
                    }
                });
            });
            if let Ok(handle) = js::window().set_interval_with_callback_and_timeout_and_arguments_0(
                handler.as_ref().unchecked_ref(),
                3000,
            ) {
                interval_for_effect.set_value(Some(handle));
            }
            handler.forget();
        });
    }

    // A dropped file must not navigate away from the panel.
    {
        let handler =
            Closure::<dyn FnMut(web_sys::DragEvent)>::new(move |event: web_sys::DragEvent| {
                if let Some(transfer) = event.data_transfer() {
                    if js::types_include(&transfer, "Files") {
                        event.prevent_default();
                    }
                }
            });
        let document = js::document();
        let _ =
            document.add_event_listener_with_callback("dragover", handler.as_ref().unchecked_ref());
        let _ = document.add_event_listener_with_callback("drop", handler.as_ref().unchecked_ref());
        handler.forget();
    }

    // The chat menu closes on Escape and on a viewport resize.
    Effect::new(move |_| {
        if menu.get().is_none() {
            return;
        }
        let key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(
            move |event: web_sys::KeyboardEvent| {
                if event.key() == "Escape" {
                    menu.set(None);
                }
            },
        );
        let resize = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| menu.set(None));
        let document = js::document();
        let _ = document.add_event_listener_with_callback("keydown", key.as_ref().unchecked_ref());
        let _ = js::window()
            .add_event_listener_with_callback("resize", resize.as_ref().unchecked_ref());
        key.forget();
        resize.forget();
    });

    // The profile menu closes on Escape and on an outside click.
    Effect::new(move |_| {
        if !profile_menu.get() {
            return;
        }
        let key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(
            move |event: web_sys::KeyboardEvent| {
                if event.key() == "Escape" {
                    profile_menu.set(false);
                }
            },
        );
        let click = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| profile_menu.set(false));
        let document = js::document();
        let _ = document.add_event_listener_with_callback("keydown", key.as_ref().unchecked_ref());
        let _ = document.add_event_listener_with_callback("click", click.as_ref().unchecked_ref());
        key.forget();
        click.forget();
    });

    // The image viewer owns the keyboard while it is open.
    Effect::new(move |_| {
        if lightbox.get().is_none() {
            return;
        }
        let key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(
            move |event: web_sys::KeyboardEvent| {
                if event.key() == "Escape" {
                    lightbox.set(None);
                    return;
                }
                if event.key() != "ArrowLeft" && event.key() != "ArrowRight" {
                    return;
                }
                event.prevent_default();
                let step: isize = if event.key() == "ArrowRight" { 1 } else { -1 };
                lightbox.update(|state| {
                    if let Some((images, index)) = state {
                        if images.len() < 2 {
                            return;
                        }
                        let length = images.len() as isize;
                        *index = ((*index as isize + step + length) % length) as usize;
                    }
                });
            },
        );
        let document = js::document();
        let _ = document.add_event_listener_with_callback("keydown", key.as_ref().unchecked_ref());
        if let Some(body) = document.body() {
            let _ = body.class_list().add_1("lightbox-open");
        }
        key.forget();
        on_cleanup(move || {
            if let Some(body) = js::document().body() {
                let _ = body.class_list().remove_1("lightbox-open");
            }
        });
    });

    // Uploads and identity changes go through actions so the screens can show their own progress.
    let avatar_change = Action::new_local(|file: &web_sys::File| {
        let file = file.clone();
        async move { api::upload_avatar(&file).await }
    });
    let avatar_clear = Action::new_local(|_: &()| async move { api::clear_avatar().await });
    let ui_language = Action::new_local(|language: &String| {
        let language = language.clone();
        async move { api::update_ui_language(&language).await }
    });
    Effect::new(move |_| {
        if let Some(Ok(next)) = avatar_change.value().get() {
            profile.set(Some(next));
        }
    });
    Effect::new(move |_| {
        if let Some(Ok(next)) = avatar_clear.value().get() {
            profile.set(Some(next));
        }
    });
    Effect::new(move |_| {
        if let Some(Ok(next)) = ui_language.value().get() {
            if is_locale(&next.ui_language) {
                set_locale(&next.ui_language);
            }
            profile.set(Some(next));
        }
    });

    let adopt_identity = move || {
        navigate(NEW_CHAT_PATH);
        profile_menu.set(false);
        menu.set(None);
        chats.set(Vec::new());
        draft.set(String::new());
        leptos::task::spawn_local(async move {
            if let Ok(next) = api::get_profile().await {
                if is_locale(&next.ui_language) {
                    set_locale(&next.ui_language);
                }
                profile.set(Some(next));
            }
            identity_version.update(|version| *version += 1);
        });
    };

    let admin = AdminController::new(
        Signal::derive(move || is_admin.get()),
        Callback::new(move |_| adopt_identity()),
    );

    let leave_impersonation = move || {
        leptos::task::spawn_local(async move {
            if let Err(cause) = api::stop_impersonation().await {
                error.set(Some(cause));
            }
            if let Ok(next) = api::get_profile().await {
                if is_locale(&next.ui_language) {
                    set_locale(&next.ui_language);
                }
                profile.set(Some(next));
            }
            identity_version.update(|version| *version += 1);
        });
    };

    let enter_admin = move || {
        profile_menu.set(false);
        navigate(ADMIN_PATH);
        drawer.set(false);
        menu.set(None);
    };
    let enter_settings = move || {
        profile_menu.set(false);
        navigate(route::settings_path(SettingsSection::Personal));
        drawer.set(false);
        menu.set(None);
    };
    let enter_providers = move || {
        profile_menu.set(false);
        navigate(PROVIDERS_PATH);
        drawer.set(false);
        menu.set(None);
    };
    let back_to_chats = move || {
        match active_ref.get_value() {
            Some(id) => navigate(&route::chat_path(&id)),
            None => navigate(NEW_CHAT_PATH),
        }
        drawer.set(false);
    };
    let open_chat = move |id: String| {
        navigate(&route::chat_path(&id));
        drawer.set(false);
    };
    let new_chat = move || {
        navigate(NEW_CHAT_PATH);
        draft.set(String::new());
        persona_choice.set(None);
        drafts.update(|list| {
            for item in list.drain(..) {
                let _ = web_sys::Url::revoke_object_url(&item.url);
            }
        });
        error.set(None);
        drawer.set(false);
        js::request_animation_frame(move || {
            if let Some(textarea) = textarea_ref.get() {
                let _ = textarea.focus();
            }
        });
    };

    let patch_chat = move |chat: ChatSummary, changes: api::ChatChangesOwned| {
        leptos::task::spawn_local(async move {
            match api::update_chat(&chat.id, &changes).await {
                Ok(updated) => chats.update(|list| {
                    if let Some(item) = list.iter_mut().find(|item| item.id == updated.id) {
                        *item = updated;
                    }
                }),
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let toggle_pin = move |chat: ChatSummary| {
        menu.set(None);
        let changes = api::ChatChangesOwned {
            pinned: Some(!chat.pinned),
            ..Default::default()
        };
        patch_chat(chat, changes);
    };
    let move_to_folder = move |chat: ChatSummary, folder: ChatFolder| {
        menu.set(None);
        collapsed_folders.update(|set| {
            set.remove(&folder.id);
        });
        patch_chat(
            chat,
            api::ChatChangesOwned {
                folder_id: Some(Some(folder.id.clone())),
                ..Default::default()
            },
        );
    };
    let remove_from_folder = move |chat: ChatSummary| {
        menu.set(None);
        patch_chat(
            chat,
            api::ChatChangesOwned {
                folder_id: Some(None),
                ..Default::default()
            },
        );
    };
    let rename_chat = move |chat: ChatSummary, title: String| {
        menu.set(None);
        let title = title.trim().to_owned();
        if title.is_empty() || title == chat.title {
            return;
        }
        patch_chat(
            chat,
            api::ChatChangesOwned {
                title: Some(title),
                ..Default::default()
            },
        );
    };
    let create_chat_folder = move |chat: ChatSummary, name: String| {
        menu.set(None);
        let name = name.trim().to_owned();
        leptos::task::spawn_local(async move {
            match api::create_folder(&name, Some(&chat.id)).await {
                Ok(folder) => {
                    folders.update(|list| list.push(folder.clone()));
                    chats.update(|list| {
                        if let Some(item) = list.iter_mut().find(|item| item.id == chat.id) {
                            item.folder_id = Some(folder.id.clone());
                            item.pinned = false;
                        }
                    });
                    collapsed_folders.update(|set| {
                        set.remove(&folder.id);
                    });
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };
    let toggle_folder = move |id: String| {
        collapsed_folders.update(|set| {
            if !set.remove(&id) {
                set.insert(id);
            }
        });
    };

    let start_chat_drag = move |event: web_sys::DragEvent, chat: ChatSummary| {
        if let Some(transfer) = event.data_transfer() {
            transfer.set_effect_allowed("move");
            let _ = transfer.set_data("text/plain", &chat.id);
        }
        dragged_chat_id.set(Some(chat.id));
    };
    let end_chat_drag = move || {
        dragged_chat_id.set(None);
        drop_target.set(None);
    };
    let allow_chat_drop = move |event: web_sys::DragEvent, target: String| {
        let allowed = match event.data_transfer() {
            Some(transfer) => {
                dragged_chat_id.get().is_some() || js::types_include(&transfer, "text/plain")
            }
            None => false,
        };
        if !allowed {
            return;
        }
        event.prevent_default();
        if let Some(transfer) = event.data_transfer() {
            transfer.set_drop_effect("move");
        }
        drop_target.set(Some(target));
    };
    let leave_chat_drop = move |target: String| {
        if drop_target.get().as_deref() == Some(target.as_str()) {
            drop_target.set(None);
        }
    };
    let drop_chat = move |event: web_sys::DragEvent, target: String| {
        event.prevent_default();
        let id = event
            .data_transfer()
            .and_then(|transfer| transfer.get_data("text/plain").ok())
            .filter(|id| !id.is_empty())
            .or_else(|| dragged_chat_id.get());
        dragged_chat_id.set(None);
        drop_target.set(None);
        let Some(id) = id else {
            return;
        };
        let Some(chat) = chats.get().into_iter().find(|chat| chat.id == id) else {
            return;
        };
        if target == "pinned" {
            if !chat.pinned {
                patch_chat(
                    chat,
                    api::ChatChangesOwned {
                        pinned: Some(true),
                        ..Default::default()
                    },
                );
            }
            return;
        }
        if target == "recent" {
            if chat.pinned || chat.folder_id.is_some() {
                patch_chat(
                    chat,
                    api::ChatChangesOwned {
                        pinned: Some(false),
                        folder_id: Some(None),
                        ..Default::default()
                    },
                );
            }
            return;
        }
        if let Some(folder) = folders.get().into_iter().find(|folder| folder.id == target) {
            if chat.folder_id.as_ref() != Some(&folder.id) || chat.pinned {
                move_to_folder(chat, folder);
            }
        }
    };

    let add_files = move |files: Vec<web_sys::File>| {
        if files.is_empty() {
            return;
        }
        drafts.update(|list| {
            for file in files {
                let url = web_sys::Url::create_object_url_with_blob(&file).unwrap_or_default();
                list.push(DraftAttachment { file, url });
            }
        });
    };
    let remove_draft = move |index: usize| {
        drafts.update(|list| {
            if index < list.len() {
                let item = list.remove(index);
                let _ = web_sys::Url::revoke_object_url(&item.url);
            }
        });
    };

    let handle_drag_over = move |event: web_sys::DragEvent| {
        if let Some(transfer) = event.data_transfer() {
            if js::types_include(&transfer, "Files") {
                event.prevent_default();
                dragging.set(true);
            }
        }
    };
    let handle_drag_leave = move |event: web_sys::DragEvent| {
        if js::related_target_inside(&event) {
            return;
        }
        dragging.set(false);
    };
    let handle_drop = move |event: web_sys::DragEvent| {
        let Some(transfer) = event.data_transfer() else {
            return;
        };
        if !js::types_include(&transfer, "Files") {
            return;
        }
        event.prevent_default();
        dragging.set(false);
        if let Some(files) = transfer.files() {
            add_files(js::file_list_to_vec(&files));
        }
    };

    let open_image = move |attachment: ChatAttachment| {
        let images: Vec<ChatAttachment> = messages
            .get()
            .into_iter()
            .flat_map(|message| message.attachments)
            .filter(|item| item.kind == "image")
            .collect();
        let index = images
            .iter()
            .position(|item| item.id == attachment.id)
            .unwrap_or(0);
        lightbox.set(Some((images, index)));
    };

    let open_menu = move |chat: ChatSummary, event: web_sys::MouseEvent| {
        event.stop_propagation();
        if menu.get().map(|state| state.chat_id) == Some(chat.id.clone()) {
            menu.set(None);
            return;
        }
        let (right, top, bottom) = match event
            .current_target()
            .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        {
            Some(target) => {
                let rect = target.get_bounding_client_rect();
                let width = js::window()
                    .inner_width()
                    .ok()
                    .and_then(|value| value.as_f64())
                    .unwrap_or(0.0);
                let height = js::window()
                    .inner_height()
                    .ok()
                    .and_then(|value| value.as_f64())
                    .unwrap_or(0.0);
                (
                    (width - rect.right()).max(8.0),
                    rect.bottom() + 6.0,
                    height - rect.top() + 6.0,
                )
            }
            None => (8.0, 0.0, 0.0),
        };
        menu.set(Some(ChatMenuState {
            chat_id: chat.id,
            right,
            top,
            bottom,
        }));
    };

    let select_persona = move |id: String| {
        if let Some(chat) = active_id.get_untracked() {
            let bind_id = id.clone();
            leptos::task::spawn_local(async move {
                if let Err(cause) = api::bind_persona(&chat, &bind_id).await {
                    error.set(Some(cause));
                }
            });
            persona_picker.update(|data| {
                if let Some(data) = data {
                    data.active = data.choices.iter().find(|choice| choice.id == id).cloned();
                }
            });
        } else {
            persona_choice.set(Some(id));
        }
    };

    let send = move |raw: Option<String>| {
        let text = raw.unwrap_or_else(|| draft.get()).trim().to_owned();
        let initial_drafts = drafts.get();
        if (text.is_empty() && initial_drafts.is_empty()) || busy.get() {
            return;
        }
        leptos::task::spawn_local(async move {
            error.set(None);
            let mut chat_id = active_id.get_untracked();
            if chat_id.is_none() {
                let source = if text.is_empty() {
                    initial_drafts
                        .first()
                        .map(|draft| draft.file.name())
                        .unwrap_or_else(|| tr("Attachment"))
                } else {
                    text.clone()
                };
                let title = api::make_title(&source);
                let chosen = persona_choice.get_untracked().or_else(|| {
                    persona_picker
                        .get_untracked()
                        .and_then(|data| data.active.map(|persona| persona.id))
                });
                match api::create_chat(&title).await {
                    Ok(chat) => {
                        if let Some(persona) = chosen {
                            let _ = api::bind_persona(&chat.id, &persona).await;
                            let active = persona_picker.with_untracked(|data| {
                                data.as_ref().and_then(|data| {
                                    data.choices
                                        .iter()
                                        .find(|choice| choice.id == persona)
                                        .cloned()
                                })
                            });
                            persona_picker.update(|data| {
                                if let Some(data) = data {
                                    data.active = active;
                                }
                            });
                        }
                        active_ref.set_value(Some(chat.id.clone()));
                        chat_id = Some(chat.id.clone());
                        chats.update(|list| list.insert(0, chat.clone()));
                        messages.set(Vec::new());
                        navigate(&route::chat_path(&chat.id));
                    }
                    Err(cause) => {
                        error.set(Some(cause));
                        return;
                    }
                }
            }
            let Some(id) = chat_id else {
                return;
            };

            let mut uploaded: Vec<ChatAttachment> = Vec::new();
            if !initial_drafts.is_empty() {
                uploading.set(true);
                let files: Vec<web_sys::File> = initial_drafts
                    .iter()
                    .map(|draft| draft.file.clone())
                    .collect();
                let result = api::upload_attachments(&id, &files).await;
                uploading.set(false);
                match result {
                    Ok(list) => uploaded = list,
                    Err(cause) => {
                        error.set(Some(cause));
                        return;
                    }
                }
            }

            for item in &initial_drafts {
                let _ = web_sys::Url::revoke_object_url(&item.url);
            }
            drafts.set(Vec::new());
            draft.set(String::new());
            messages.update(|list| {
                list.push(ChatMessage {
                    role: "user".to_owned(),
                    text: text.clone(),
                    ts: js::now_millis(),
                    thinking: None,
                    thinking_seconds: None,
                    tools: Vec::new(),
                    attachments: uploaded.clone(),
                    error: None,
                })
            });
            chats.update(|list| {
                if let Some(item) = list.iter_mut().find(|item| item.id == id) {
                    item.working = true;
                    item.unread = false;
                }
            });
            pending_chat_id.set(Some(id.clone()));
            js::request_animation_frame(move || {
                if let Some(textarea) = textarea_ref.get() {
                    let _ = textarea.focus();
                }
            });

            let mut finished = false;
            let mut failure: Option<String> = None;
            let attachment_ids: Vec<String> = uploaded.iter().map(|item| item.id.clone()).collect();
            {
                let stream_id = id.clone();
                let result = api::stream_message(&id, &text, &attachment_ids, move |event| {
                    if active_ref.get_value().as_deref() != Some(stream_id.as_str()) {
                        return;
                    }
                    messages.update(|list| apply_stream_event(list, event));
                })
                .await;
                match result {
                    Ok(reason) => {
                        finished = true;
                        failure = reason;
                    }
                    Err(cause) => error.set(Some(cause)),
                }
            }
            pending_chat_id.update(|pending| {
                if pending.as_deref() == Some(id.as_str()) {
                    *pending = None;
                }
            });
            chats.update(|list| {
                if let Some(item) = list.iter_mut().find(|item| item.id == id) {
                    item.working = false;
                }
            });

            if finished {
                if active_ref.get_value().as_deref() == Some(id.as_str()) {
                    chats.update(|list| {
                        if let Some(item) = list.iter_mut().find(|item| item.id == id) {
                            item.unread = false;
                        }
                    });
                    let _ = api::mark_chat_read(&id).await;
                }
                if let Ok(list) = api::list_chats().await {
                    chats.set(list);
                }
                if active_ref.get_value().as_deref() == Some(id.as_str()) {
                    if let Ok(chat) = api::get_chat(&id).await {
                        if active_ref.get_value().as_deref() == Some(id.as_str()) {
                            // A turn that died before its history was saved has no message to show it.
                            let shown = chat.messages.iter().any(|message| message.error.is_some());
                            messages.set(chat.messages);
                            if let Some(reason) = failure.take() {
                                if !shown {
                                    error.set(Some(reason));
                                }
                            }
                        }
                    }
                }
            }
        });
    };

    let row = move |chat: ChatSummary| -> AnyView {
        let id = chat.id.clone();
        let active = active_id.get() == Some(id.clone());
        let menu_open = menu.get().map(|state| state.chat_id == id).unwrap_or(false);
        let is_dragging = dragged_chat_id.get().as_deref() == Some(id.as_str());
        let for_open = id.clone();
        let for_menu = chat.clone();
        let for_drag = chat.clone();
        view! {
            <ChatRow
                chat=chat
                active=active
                menu_open=menu_open
                dragging=is_dragging
                on_open=Callback::new(move |_| open_chat(for_open.clone()))
                on_menu=Callback::new(move |event| open_menu(for_menu.clone(), event))
                on_drag_start=Callback::new(move |event| start_chat_drag(event, for_drag.clone()))
                on_drag_end=Callback::new(move |_| end_chat_drag())
            />
        }
        .into_any()
    };

    let send_hero = send;
    let send_footer = send;

    let account_avatar = move || match profile.get() {
        Some(profile) => match profile.avatar_url {
            Some(url) => view! { <img src=url alt="" /> }.into_any(),
            None => view! { {tr("You").chars().next().unwrap_or(' ').to_string()} }.into_any(),
        },
        None => view! { {tr("You").chars().next().unwrap_or(' ').to_string()} }.into_any(),
    };

    view! {
        <IcarusDefs />
        {move || {
            profile
                .get()
                .and_then(|profile| profile.impersonating)
                .map(|impersonating| {
                    view! {
                        <ImpersonationBanner
                            impersonating=impersonating
                            on_stop=Callback::new(move |_| leave_impersonation())
                        />
                    }
                })
        }}
        {move || {
            match profile.get() {
                Some(profile) if profile.role == "guest" => {
                    view! { <GuestScreen with_banner=profile.impersonating.is_some() /> }.into_any()
                }
                _ => {
                    view! {
                        <div
                            class=move || {
                                let mut class = String::from("app");
                                if collapsed.get() {
                                    class.push_str(" nav-collapsed");
                                }
                                if drawer.get() {
                                    class.push_str(" drawer-open");
                                }
                                if profile.get().map(|profile| profile.impersonating.is_some()).unwrap_or(false)
                                {
                                    class.push_str(" with-banner");
                                }
                                class
                            }
                            id="app"
                        >
                            {move || {
                                drawer
                                    .get()
                                    .then(|| {
                                        view! {
                                            <div class="scrim" on:click=move |_| drawer.set(false)></div>
                                        }
                                    })
                            }}
                            <aside class="sidebar" id="sidebar" aria-label=move || tr("Sidebar")>
                                <div class="sidebar-head">
                                    <button
                                        class="brand"
                                        type="button"
                                        id="brandBtn"
                                        aria-label=move || tr("Icarus — new chat")
                                        on:click=move |_| {
                                            if is_chat.get() { new_chat() } else { back_to_chats() }
                                        }
                                    >
                                        <IcarusMark />
                                        <span class="brand-name">"Icarus"</span>
                                    </button>
                                    <button
                                        class="icon-btn"
                                        type="button"
                                        id="collapseBtn"
                                        aria-label=move || tr("Collapse sidebar")
                                        on:click=move |_| {
                                            if mobile.get() { drawer.set(false) } else { collapsed.set(true) }
                                        }
                                    >
                                        <ChevronLeftIcon />
                                    </button>
                                </div>

                                <button
                                    class="new-chat"
                                    type="button"
                                    id="newChatBtn"
                                    hidden=move || !is_chat.get()
                                    on:click=move |_| new_chat()
                                >
                                    <PlusIcon />
                                    {move || tr("New chat")}
                                </button>
                                <button
                                    class="new-chat admin-back"
                                    type="button"
                                    hidden=move || is_chat.get()
                                    on:click=move |_| back_to_chats()
                                >
                                    <ArrowLeftIcon />
                                    <span>{move || tr("Back to chats")}</span>
                                </button>

                                {move || {
                                    is_admin
                                        .get()
                                        .then(|| {
                                            view! {
                                                <AdminNav
                                                    admin=admin
                                                    role=profile.get().map(|profile| profile.role).unwrap_or_else(|| "guest".to_owned())
                                                    on_navigate=Callback::new(move |_| drawer.set(false))
                                                />
                                            }
                                        })
                                }}

                                <nav
                                    class="chat-nav admin-nav"
                                    id="settingsNav"
                                    aria-label=move || tr("Settings")
                                    hidden=move || !is_settings.get()
                                >
                                    {settings_sections()
                                        .into_iter()
                                        .map(|(key, label, soon)| {
                                            view! {
                                                <button
                                                    class=move || {
                                                        if settings_section.get() == key {
                                                            "admin-row active"
                                                        } else {
                                                            "admin-row"
                                                        }
                                                    }
                                                    type="button"
                                                    aria-current=move || {
                                                        (settings_section.get() == key).then_some("true")
                                                    }
                                                    on:click=move |_| {
                                                        navigate(route::settings_path(key));
                                                        if mobile.get() {
                                                            drawer.set(false);
                                                        }
                                                    }
                                                >
                                                    <RowText name=Signal::derive(label)/>
                                                    {soon
                                                        .then(|| {
                                                            view! {
                                                                <span class="menu-soon">{move || tr("soon")}</span>
                                                            }
                                                        })}
                                                </button>
                                            }
                                        })
                                        .collect_view()}
                                </nav>

                                <nav
                                    class="chat-nav admin-nav"
                                    id="providersNav"
                                    aria-label=move || tr("AI capabilities")
                                    hidden=move || !capabilities_open.get()
                                >
                                    <div class="chat-group-label">{move || tr("General")}</div>
                                    <button
                                        class=move || {
                                            if is_providers.get() { "admin-row active" } else { "admin-row" }
                                        }
                                        type="button"
                                        on:click=move |_| {
                                            navigate(PROVIDERS_PATH);
                                            if mobile.get() {
                                                drawer.set(false);
                                            }
                                        }
                                    >
                                        <RowText name=tr_signal("Providers")/>
                                    </button>
                                    {move || {
                                        (profile.get().map(|profile| profile.role == "admin")
                                            .unwrap_or(false))
                                            .then(|| {
                                                view! {
                                                    <button
                                                        class=move || {
                                                            if is_plugins.get() { "admin-row active" } else { "admin-row" }
                                                        }
                                                        type="button"
                                                        on:click=move |_| {
                                                            navigate(PLUGINS_PATH);
                                                            if mobile.get() {
                                                                drawer.set(false);
                                                            }
                                                        }
                                                    >
                                                        <RowText name=tr_signal("Plugins")/>
                                                    </button>
                                                }
                                            })
                                    }}
                                    {move || {
                                        let pages: Vec<_> = plugins
                                            .get()
                                            .into_iter()
                                            .filter(|plugin| plugin.enabled)
                                            .flat_map(|plugin| {
                                                plugin
                                                    .pages
                                                    .into_iter()
                                                    .map(move |page| (plugin.id.clone(), page))
                                            })
                                            .filter(|(_, page)| match page.min_access.as_str() {
                                                "admin" => profile
                                                    .get()
                                                    .map(|profile| profile.role == "admin")
                                                    .unwrap_or(false),
                                                "guest" => true,
                                                _ => signed_in.get(),
                                            })
                                            .collect();
                                        (!pages.is_empty())
                                            .then(|| {
                                                view! {
                                                    <div class="chat-group-label">{move || tr("Plugins")}</div>
                                                    {pages
                                                        .into_iter()
                                                        .map(|(plugin, page)| {
                                                            let active = plugin_page
                                                                .get()
                                                                .map(|(current_plugin, current_page)| {
                                                                    current_plugin == plugin
                                                                        && current_page == page.id
                                                                })
                                                                .unwrap_or(false);
                                                            let to = plugin_page_path(&plugin, &page.id);
                                                            let title = icarus_panel_plugins::page(&plugin, &page.id)
                                                                .map(|page| page.title.to_owned())
                                                                .unwrap_or_else(|| page.id.clone());
                                                            view! {
                                                                <button
                                                                    class=if active { "admin-row active" } else { "admin-row" }
                                                                    type="button"
                                                                    on:click=move |_| {
                                                                        navigate(&to);
                                                                        if mobile.get() {
                                                                            drawer.set(false);
                                                                        }
                                                                    }
                                                                >
                                                                    <RowText name=Signal::derive(move || tr(&title))/>
                                                                </button>
                                                            }
                                                        })
                                                        .collect_view()}
                                                }
                                            })
                                    }}
                                    {move || {
                                        (profile.get().map(|profile| profile.role == "admin")
                                            .unwrap_or(false))
                                            .then(|| {
                                                view! {
                                                    <div class="chat-group-label">{move || tr("Maintenance")}</div>
                                                    <button
                                                        class=move || {
                                                            if is_maintenance.get() { "admin-row active" } else { "admin-row" }
                                                        }
                                                        type="button"
                                                        on:click=move |_| {
                                                            navigate(MAINTENANCE_PATH);
                                                            if mobile.get() {
                                                                drawer.set(false);
                                                            }
                                                        }
                                                    >
                                                        <RowText name=tr_signal("Background jobs")/>
                                                    </button>
                                                }
                                            })
                                    }}
                                </nav>

                                <nav
                                    class="chat-nav"
                                    id="chatNav"
                                    aria-label=move || tr("Chat history")
                                    hidden=move || !is_chat.get()
                                >
                                    {move || {
                                        let _ = menu.get();
                                        let _ = dragged_chat_id.get();
                                        let _ = active_id.get();
                                        let show_pinned = !pinned_chats.get().is_empty()
                                            || dragged_chat_id.get().is_some();
                                        show_pinned
                                            .then(|| {
                                                let active = drop_target.get().as_deref() == Some("pinned");
                                                view! {
                                                    <section
                                                        class=if active { "chat-section drop-active" } else { "chat-section" }
                                                        on:dragover=move |event: web_sys::DragEvent| {
                                                            allow_chat_drop(event, "pinned".to_owned())
                                                        }
                                                        on:dragleave=move |event: web_sys::DragEvent| {
                                                            if !js::related_target_inside(&event) {
                                                                leave_chat_drop("pinned".to_owned())
                                                            }
                                                        }
                                                        on:drop=move |event: web_sys::DragEvent| {
                                                            drop_chat(event, "pinned".to_owned())
                                                        }
                                                    >
                                                        <SectionHeader
                                                            label=tr("Pinned")
                                                            collapsed=pinned_collapsed.get()
                                                            on_toggle=Callback::new(move |_| {
                                                                pinned_collapsed.update(|value| *value = !*value)
                                                            })
                                                            drop_active=active
                                                        />
                                                        {(!pinned_collapsed.get())
                                                            .then(|| {
                                                                pinned_chats
                                                                    .get()
                                                                    .into_iter()
                                                                    .map(row)
                                                                    .collect_view()
                                                            })}
                                                    </section>
                                                }
                                            })
                                    }}
                                    {move || {
                                        let _ = menu.get();
                                        let _ = dragged_chat_id.get();
                                        let _ = active_id.get();
                                        let _ = collapsed_folders.get();
                                        sorted_folders
                                            .get()
                                            .into_iter()
                                            .map(|folder| {
                                                let folder_chats: Vec<ChatSummary> = chats
                                                    .get()
                                                    .into_iter()
                                                    .filter(|chat| {
                                                        !chat.pinned
                                                            && chat.folder_id.as_ref() == Some(&folder.id)
                                                    })
                                                    .collect();
                                                let is_collapsed = collapsed_folders.get().contains(&folder.id);
                                                let active = drop_target.get().as_deref() == Some(folder.id.as_str());
                                                let folder_for_drop = folder.id.clone();
                                                let folder_for_leave = folder.id.clone();
                                                let folder_for_toggle = folder.id.clone();
                                                let folder_for_drag = folder.id.clone();
                                                view! {
                                                    <section
                                                        class=if active { "chat-section drop-active" } else { "chat-section" }
                                                        on:dragover=move |event: web_sys::DragEvent| {
                                                            allow_chat_drop(event, folder_for_drag.clone())
                                                        }
                                                        on:dragleave=move |event: web_sys::DragEvent| {
                                                            if !js::related_target_inside(&event) {
                                                                leave_chat_drop(folder_for_leave.clone())
                                                            }
                                                        }
                                                        on:drop=move |event: web_sys::DragEvent| {
                                                            drop_chat(event, folder_for_drop.clone())
                                                        }
                                                    >
                                                        <SectionHeader
                                                            label=folder.name.clone()
                                                            collapsed=is_collapsed
                                                            on_toggle=Callback::new(move |_| {
                                                                toggle_folder(folder_for_toggle.clone())
                                                            })
                                                            drop_active=active
                                                        />
                                                        {(!is_collapsed)
                                                            .then(|| {
                                                                if folder_chats.is_empty() {
                                                                    view! {
                                                                        <div class="folder-empty">
                                                                            {move || tr("The folder is empty")}
                                                                        </div>
                                                                    }
                                                                        .into_any()
                                                                } else {
                                                                    folder_chats
                                                                        .into_iter()
                                                                        .map(row)
                                                                        .collect_view()
                                                                        .into_any()
                                                                }
                                                            })}
                                                    </section>
                                                }
                                            })
                                            .collect_view()
                                    }}
                                    {move || {
                                        let _ = menu.get();
                                        let _ = dragged_chat_id.get();
                                        let _ = active_id.get();
                                        let show_recent = !recent_chats.get().is_empty()
                                            || dragged_chat_id.get().is_some();
                                        show_recent
                                            .then(|| {
                                                let active = drop_target.get().as_deref() == Some("recent");
                                                view! {
                                                    <section
                                                        class=if active { "chat-section drop-active" } else { "chat-section" }
                                                        on:dragover=move |event: web_sys::DragEvent| {
                                                            allow_chat_drop(event, "recent".to_owned())
                                                        }
                                                        on:dragleave=move |event: web_sys::DragEvent| {
                                                            if !js::related_target_inside(&event) {
                                                                leave_chat_drop("recent".to_owned())
                                                            }
                                                        }
                                                        on:drop=move |event: web_sys::DragEvent| {
                                                            drop_chat(event, "recent".to_owned())
                                                        }
                                                    >
                                                        <div
                                                            class=if active {
                                                                "chat-group-label drop-target"
                                                            } else {
                                                                "chat-group-label"
                                                            }
                                                        >
                                                            {move || tr("Recent")}
                                                        </div>
                                                        {recent_chats
                                                            .get()
                                                            .into_iter()
                                                            .map(row)
                                                            .collect_view()}
                                                    </section>
                                                }
                                            })
                                    }}
                                </nav>

                                <div class="sidebar-foot">
                                    <button
                                        class="account"
                                        type="button"
                                        id="profileBtn"
                                        aria-haspopup="menu"
                                        aria-expanded=move || profile_menu.get().to_string()
                                        aria-controls="profileMenu"
                                        on:click=move |event: web_sys::MouseEvent| {
                                            event.stop_propagation();
                                            profile_menu.update(|open| *open = !*open);
                                        }
                                    >
                                        <span class="avatar" aria-hidden="true">
                                            {move || account_avatar()}
                                        </span>
                                        <span class="account-text">
                                            <span class="account-name">{move || tr("You")}</span>
                                            <span class="account-meta">{move || tr("Local profile")}</span>
                                        </span>
                                        <ChevronUpIcon />
                                    </button>

                                    {move || {
                                        profile_menu
                                            .get()
                                            .then(|| {
                                                view! {
                                                    <div
                                                        class="profile-menu"
                                                        id="profileMenu"
                                                        role="menu"
                                                        aria-label=move || tr("Profile menu")
                                                    >
                                                        <div class="menu-head">
                                                            <span class="avatar" aria-hidden="true">
                                                                {move || account_avatar()}
                                                            </span>
                                                            <span class="menu-identity">
                                                                <span class="account-name">{move || tr("You")}</span>
                                                                <span class="account-meta">
                                                                    {move || tr("Local profile")}
                                                                </span>
                                                            </span>
                                                        </div>
                                                        <div class="menu-sep" role="separator"></div>
                                                        {move || {
                                                            profile
                                                                .get()
                                                                .map(|profile| profile.role == "admin")
                                                                .unwrap_or(false)
                                                                .then(|| {
                                                                    view! {
                                                                        <button
                                                                            class="menu-item"
                                                                            type="button"
                                                                            role="menuitem"
                                                                            on:click=move |_| enter_providers()
                                                                        >
                                                                            {move || tr("AI capabilities")}
                                                                        </button>
                                                                    }
                                                                })
                                                        }}
                                                        <button
                                                            class="menu-item"
                                                            type="button"
                                                            role="menuitem"
                                                            on:click=move |_| enter_admin()
                                                        >
                                                            {move || tr("Users and groups")}
                                                        </button>
                                                        <button
                                                            class="menu-item"
                                                            type="button"
                                                            role="menuitem"
                                                            on:click=move |_| enter_settings()
                                                        >
                                                            {move || tr("Settings")}
                                                        </button>
                                                    </div>
                                                }
                                            })
                                    }}
                                </div>
                            </aside>

                            <main class="main" id="main">
                                <button
                                    class="menu-btn"
                                    type="button"
                                    id="menuBtn"
                                    aria-label=move || tr("Open the chat list")
                                    aria-controls="sidebar"
                                    aria-expanded=move || {
                                        if mobile.get() {
                                            drawer.get().to_string()
                                        } else {
                                            (!collapsed.get()).to_string()
                                        }
                                    }
                                    on:click=move |_| {
                                        if mobile.get() {
                                            drawer.update(|open| *open = !*open);
                                        } else {
                                            collapsed.set(false);
                                        }
                                    }
                                >
                                    <MenuIcon />
                                </button>

                                {move || {
                                    is_admin
                                        .get()
                                        .then(|| {
                                            view! {
                                                <AdminDetail
                                                    admin=admin
                                                    role=profile
                                                        .get()
                                                        .map(|profile| profile.role)
                                                        .unwrap_or_else(|| "guest".to_owned())
                                                />
                                            }
                                        })
                                }}

                                {move || {
                                    is_providers
                                        .get()
                                        .then(|| {
                                            view! {
                                                <div class="admin" id="providersView">
                                                    <div class="admin-inner">
                                                        <Providers />
                                                    </div>
                                                </div>
                                            }
                                        })
                                }}

                                {move || {
                                    is_plugins
                                        .get()
                                        .then(|| {
                                            view! {
                                                <div class="admin" id="pluginsView">
                                                    <div class="admin-inner">
                                                        <PluginsScreen on_change=Callback::new(move |()| {
                                                            plugins_version.update(|value| *value += 1)
                                                        }) />
                                                    </div>
                                                </div>
                                            }
                                        })
                                }}

                                {move || {
                                    is_maintenance
                                        .get()
                                        .then(|| {
                                            view! {
                                                <div class="admin" id="maintenanceView">
                                                    <div class="admin-inner">
                                                        <Maintenance />
                                                    </div>
                                                </div>
                                            }
                                        })
                                }}

                                {move || {
                                    plugin_page
                                        .get()
                                        .and_then(|(plugin, page)| {
                                            icarus_panel_plugins::page(&plugin, &page).map(|page| (page.view)())
                                        })
                                        .map(|view| {
                                            view! {
                                                <div class="admin" id="pluginPageView">
                                                    <div class="admin-inner">{view}</div>
                                                </div>
                                            }
                                        })
                                }}

                                <div
                                    class="admin"
                                    id="settingsView"
                                    hidden=move || !is_settings.get()
                                >
                                    <div class="admin-inner">
                                        {move || {
                                            let section = settings_section.get();
                                            view! {
                                                <Settings
                                                    profile=Signal::derive(move || profile.get())
                                                    section=section
                                                    on_avatar_change=avatar_change
                                                    on_avatar_clear=avatar_clear
                                                    on_ui_language_change=ui_language
                                                />
                                            }
                                        }}
                                    </div>
                                </div>

                                <div
                                    class="workspace"
                                    id="workspace"
                                    hidden=move || !is_chat.get()
                                >
                                    <div
                                        class="chat-col"
                                        id="chatCol"
                                        on:dragover=move |event: web_sys::DragEvent| handle_drag_over(event)
                                        on:dragleave=move |event: web_sys::DragEvent| handle_drag_leave(event)
                                        on:drop=move |event: web_sys::DragEvent| handle_drop(event)
                                    >
                                        {move || {
                                            dragging
                                                .get()
                                                .then(|| {
                                                    view! {
                                                        <div class="drop-overlay" id="dropOverlay">
                                                            <div class="drop-overlay-inner">
                                                                <AttachIcon />
                                                                <span>{move || tr("Drop files to attach them")}</span>
                                                            </div>
                                                        </div>
                                                    }
                                                })
                                        }}
                                        <section
                                            class="thread"
                                            id="thread"
                                            aria-label=move || tr("Conversation")
                                            node_ref=thread_ref
                                        >
                                            <div class="thread-inner">
                                                {move || {
                                                    if welcome.get() {
                                                        view! {
                                                            <div class="welcome" id="welcome">
                                                                <div class="welcome-mark">
                                                                    <IcarusMark />
                                                                </div>
                                                                <h2>{move || tr("How can I help today?")}</h2>
                                                                <div class="hero-composer" id="heroComposer">
                                                                    <Composer
                                                                        value=Signal::derive(move || draft.get())
                                                                        disabled=Signal::derive(move || busy.get())
                                                                        attachments=Signal::derive(move || drafts.get())
                                                                        textarea_ref=textarea_ref
                                                                        on_change=Callback::new(move |value| draft.set(value))
                                                                        on_files=Callback::new(add_files)
                                                                        on_remove_attachment=Callback::new(remove_draft)
                                                                        on_send=Callback::new(move |_| (send_hero)(None))
                                                                        hero=true
                                                                    />
                                                                </div>
                                                                <div class="suggestions" id="suggestions">
                                                                    {suggestions()
                                                                        .into_iter()
                                                                        .enumerate()
                                                                        .map(|(index, (title, sub))| {
                                                                            let send = send_hero;
                                                                            view! {
                                                                                <button
                                                                                    class="suggestion"
                                                                                    type="button"
                                                                                    on:click=move |_| {
                                                                                        send(Some(title()));
                                                                                    }
                                                                                >
                                                                                    <span class="sug-num">
                                                                                        {format!("{:02}", index + 1)}
                                                                                    </span>
                                                                                    <span class="sug-title">{move || title()}</span>
                                                                                    <span class="sug-sub">{move || sub()}</span>
                                                                                </button>
                                                                            }
                                                                        })
                                                                        .collect_view()}
                                                                </div>
                                                                <PersonaPicker
                                                                    choices=Signal::derive(move || {
                                                                        persona_choices.get()
                                                                    })
                                                                    active=Signal::derive(move || {
                                                                        active_persona
                                                                            .get()
                                                                            .map(|persona| persona.id)
                                                                    })
                                                                    on_select=Callback::new(move |id| {
                                                                        select_persona(id)
                                                                    })
                                                                />
                                                            </div>
                                                        }
                                                            .into_any()
                                                    } else {
                                                        view! {
                                                            <div class="messages" id="messages">
                                                                <For
                                                                    each=move || 0..messages.get().len()
                                                                    key=|index| *index
                                                                    let:index
                                                                >
                                                                    <MessageView
                                                                        index=index
                                                                        messages=messages
                                                                        assistant_name=assistant_name
                                                                        on_image_click=Callback::new(move |attachment: ChatAttachment| {
                                                                            open_image(attachment)
                                                                        })
                                                                    />
                                                                </For>
                                                                <McpAuthCard chat=Signal::derive(move || {
                                                                    active_id.get().unwrap_or_default()
                                                                }) />
                                                            </div>
                                                            {move || {
                                                                typing
                                                                    .get()
                                                                    .then(|| {
                                                                        view! { <Typing assistant_name=assistant_name /> }
                                                                    })
                                                            }}
                                                        }
                                                            .into_any()
                                                    }
                                                }}
                                                // A failure is a message too: it stands in the feed, not under the composer.
                                                {move || {
                                                    error
                                                        .get()
                                                        .map(|message| {
                                                            view! {
                                                                <article class="msg assistant thread-error">
                                                                    <div class="msg-head">
                                                                        <span class="msg-avatar" aria-hidden="true">
                                                                            <IcarusMark />
                                                                        </span>
                                                                        <span class="msg-name">
                                                                            {move || assistant_name.get()}
                                                                        </span>
                                                                    </div>
                                                                    <div class="msg-error" role="alert">{message}</div>
                                                                </article>
                                                            }
                                                        })
                                                }}
                                            </div>
                                        </section>

                                        {move || {
                                            (!welcome.get())
                                                .then(|| {
                                                    view! {
                                                        <Composer
                                                            value=Signal::derive(move || draft.get())
                                                            disabled=Signal::derive(move || busy.get())
                                                            attachments=Signal::derive(move || drafts.get())
                                                            textarea_ref=textarea_ref
                                                            on_change=Callback::new(move |value| draft.set(value))
                                                            on_files=Callback::new(add_files)
                                                            on_remove_attachment=Callback::new(remove_draft)
                                                            on_send=Callback::new(move |_| (send_footer)(None))
                                                        />
                                                    }
                                                })
                                        }}
                                    </div>
                                </div>
                            </main>
                        </div>
                    }
                        .into_any()
                }
            }
        }}
        {move || {
            menu.get()
                .and_then(|state| {
                    chats
                        .get()
                        .into_iter()
                        .find(|chat| chat.id == state.chat_id)
                        .map(|chat| (state, chat))
                })
                .map(|(state, chat)| {
                    let chat_for_pin = chat.clone();
                    let chat_for_rename = chat.clone();
                    let chat_for_move = chat.clone();
                    let chat_for_create = chat.clone();
                    let chat_for_remove = chat.clone();
                    view! {
                        <div class="chat-menu-scrim" on:click=move |_| menu.set(None)></div>
                        <ChatMenu
                            chat=chat
                            folders=sorted_folders.get()
                            right=state.right
                            top=state.top
                            bottom=state.bottom
                            above=state.bottom < state.top
                            on_pin=Callback::new(move |_| toggle_pin(chat_for_pin.clone()))
                            on_rename=Callback::new(move |title| rename_chat(chat_for_rename.clone(), title))
                            on_move=Callback::new(move |folder| move_to_folder(chat_for_move.clone(), folder))
                            on_create_folder=Callback::new(move |name| {
                                create_chat_folder(chat_for_create.clone(), name)
                            })
                            on_remove_from_folder=Callback::new(move |_| remove_from_folder(chat_for_remove.clone()))
                        />
                    }
                        .into_any()
                })
        }}
        {move || {
            lightbox
                .get()
                .map(|(images, index)| {
                    let step_images = images.clone();
                    view! {
                        <Lightbox
                            images=images
                            index=index
                            on_close=Callback::new(move |_| lightbox.set(None))
                            on_step=Callback::new(move |step: isize| {
                                let length = step_images.len() as isize;
                                if length < 2 {
                                    return;
                                }
                                lightbox.update(|state| {
                                    if let Some((_, index)) = state {
                                        *index = ((*index as isize + step + length) % length) as usize;
                                    }
                                });
                            })
                        />
                    }
                })
        }}
    }
}

async fn futures_join<A, B>(
    left: impl std::future::Future<Output = A>,
    right: impl std::future::Future<Output = B>,
) -> (A, B) {
    (left.await, right.await)
}
