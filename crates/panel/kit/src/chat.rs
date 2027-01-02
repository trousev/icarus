//! The pieces of the chat screen: the sidebar rows, the composer, the feed and the overlays.

use std::rc::Rc;

use icarus_core::{
    ChatAttachment, ChatFolder, ChatMessage, ChatSummary, ChatTool, CommandInfo, QueuedMessage,
};
use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

use crate::alive::Alive;
use crate::chat_api::{self, PersonaChoice, StreamEvent};
use crate::credential::CredentialCard;
use crate::i18n::{format_bytes, format_time, tr, trn, trp};
use crate::icons::{
    AgentIcon, ArchiveIcon, AttachIcon, CheckIcon, ChevronDownIcon, ChevronLeftIcon,
    ChevronRightIcon, DotsIcon, DownloadIcon, FileIcon, FolderIcon, FolderMinusIcon, LockIcon,
    MicIcon, PencilIcon, PinIcon, PlusIcon, ReasonIcon, RestoreIcon, SendIcon, SpinnerIcon,
    StopIcon, XIcon,
};
use crate::logo::IcarusMark;
use crate::markdown;
use crate::mcp_auth::McpAuthCard;
use serde::Deserialize;

/// The icon of an object whose plugin did not set one: the design's artifact page.
const OBJECT_ICON: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M14 2.5H7a2 2 0 0 0-2 2v15a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V7.5z"></path><path d="M14 2.5v5h5"></path><path d="M8.5 13h7"></path><path d="M8.5 17h5"></path></svg>"#;

#[derive(Clone)]
pub struct DraftAttachment {
    pub file: web_sys::File,
    pub url: String,
}

#[component]
pub fn ChatRow(
    chat: ChatSummary,
    #[prop(into)] active: Signal<bool>,
    menu_open: bool,
    dragging: bool,
    on_open: Callback<()>,
    on_menu: Callback<web_sys::MouseEvent>,
    on_drag_start: Callback<web_sys::DragEvent>,
    on_drag_end: Callback<()>,
) -> impl IntoView {
    let id = chat.id.clone();
    let title = chat.title.clone();
    let is_chat = chat.kind == "chat";
    let icon = chat.icon.clone();
    let working = chat.working;
    let unread = chat.unread;
    let row_class = format!(
        "chat-row{}{}",
        if menu_open { " menu-open" } else { "" },
        if dragging { " dragging" } else { "" }
    );
    let archived = chat.archived;
    let private = chat.private;
    view! {
        <div class=row_class data-chat-id=id>
            <button
                class=move || match (active.get(), is_chat) {
                    (true, true) => "chat-item active",
                    (true, false) => "chat-item active is-object",
                    (false, true) => "chat-item",
                    (false, false) => "chat-item is-object",
                }
                type="button"
                draggable=if archived { "false" } else { "true" }
                aria-current=move || active.get().then_some("page")
                on:click=move |_| on_open.run(())
                on:dragstart=move |event: web_sys::DragEvent| {
                    if !archived {
                        on_drag_start.run(event)
                    }
                }
                on:dragend=move |_| on_drag_end.run(())
            >
                {is_chat
                    .then(|| {
                        view! {
                            <span class="chat-lead" aria-hidden="true">
                                <span class=move || {
                                    let dot = if working {
                                        " is-working"
                                    } else if unread && !active.get() {
                                        " is-unread"
                                    } else {
                                        ""
                                    };
                                    format!("chat-dot{dot}")
                                }></span>
                            </span>
                        }
                    })}
                {(!is_chat)
                    .then(|| {
                        view! {
                            <span
                                class="chat-lead is-object"
                                aria-hidden="true"
                                inner_html=icon
                                    .clone()
                                    .unwrap_or_else(|| OBJECT_ICON.to_owned())
                            ></span>
                        }
                    })}
                <span class="chat-name od-truncate">{title.clone()}</span>
                {private
                    .then(|| {
                        view! {
                            <span
                                class="chat-private"
                                role="img"
                                aria-label=move || tr("Private chat")
                                title=move || tr("Private chat")
                            >
                                <LockIcon />
                            </span>
                        }
                    })}
                {chat
                    .channel
                    .as_deref()
                    .filter(|channel| *channel != "web")
                    .map(|channel| {
                        let label = match channel {
                            "telegram" => "TG",
                            "api" => "API",
                            other => other,
                        };
                        view! {
                            <span class="chat-channel" title=channel.to_owned()>
                                {label.to_owned()}
                            </span>
                        }
                    })}
            </button>
            <button
                class="chat-more"
                type="button"
                aria-label=move || trp("Item actions: {name}", &[("name", &title)])
                aria-haspopup="menu"
                aria-expanded=menu_open.to_string()
                on:click=move |event: web_sys::MouseEvent| {
                    event.stop_propagation();
                    on_menu.run(event);
                }
            >
                <DotsIcon />
            </button>
        </div>
    }
}

#[component]
pub fn ChatMenu(
    chat: ChatSummary,
    folders: Vec<ChatFolder>,
    right: f64,
    top: f64,
    bottom: f64,
    above: bool,
    on_pin: Callback<()>,
    on_rename: Callback<String>,
    on_move: Callback<ChatFolder>,
    on_create_folder: Callback<String>,
    on_remove_from_folder: Callback<()>,
    on_archive: Callback<()>,
) -> impl IntoView {
    let submenu = RwSignal::new(false);
    let mode = RwSignal::new("menu");
    let title = RwSignal::new(chat.title.clone());
    let folder_name = RwSignal::new(String::new());
    let pinned = chat.pinned;
    let archived = chat.archived;
    let in_folder = chat.folder_id.is_some();
    let current_folder = chat.folder_id.clone();
    let rename_input = NodeRef::<leptos::html::Input>::new();
    let folder_input = NodeRef::<leptos::html::Input>::new();

    // The menu hangs off the trigger's right edge, so it grows leftwards; the cap keeps a wide
    // row — the folder name field — from pushing it off the window's left edge.
    let anchor = if above {
        format!("right: {right}px; bottom: {bottom}px;")
    } else {
        format!("right: {right}px; top: {top}px;")
    };
    let style = format!("{anchor} max-width: calc(100vw - {}px);", right + 8.0);

    let submit_rename = Callback::new(move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        on_rename.run(title.get());
    });
    let submit_folder = Callback::new(move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let name = folder_name.get().trim().to_owned();
        if !name.is_empty() {
            on_create_folder.run(name);
        }
    });

    // The rename field takes the focus as soon as it appears.
    Effect::new(move |_| {
        if mode.get() != "rename" {
            return;
        }
        let input = rename_input;
        crate::js::request_animation_frame(move || {
            if let Some(input) = input.get() {
                let _ = input.focus();
            }
        });
    });
    Effect::new(move |_| {
        if mode.get() != "create" {
            return;
        }
        let input = folder_input;
        crate::js::request_animation_frame(move || {
            if let Some(input) = input.get() {
                let _ = input.focus();
            }
        });
    });

    view! {
        <div class="chat-menu" role="menu" style=style>
            {move || {
                if mode.get() == "rename" {
                    return view! {
                        <form class="chat-rename" on:submit=move |event| submit_rename.run(event)>
                            <input
                                node_ref=rename_input
                                type="text"
                                prop:value=move || title.get()
                                maxlength="80"
                                aria-label=move || tr("New title")
                                on:input=move |event| title.set(event_target_value(&event))
                            />
                            <button type="submit">{move || tr("Save")}</button>
                        </form>
                    }
                        .into_any();
                }
                let current_folder = current_folder.clone();
                let folders = folders.clone();
                let in_folder = in_folder;
                view! {
                    <button
                        class="chat-menu-item"
                        type="button"
                        role="menuitem"
                        autofocus="true"
                        on:click=move |_| mode.set("rename")
                    >
                        <PencilIcon />
                        <span class="chat-menu-label">{move || tr("Rename")}</span>
                    </button>
                    <button
                        class="chat-menu-item"
                        type="button"
                        role="menuitem"
                        on:click=move |_| on_pin.run(())
                    >
                        <PinIcon />
                        <span class="chat-menu-label">
                            {move || if pinned { tr("Unpin") } else { tr("Pin") }}
                        </span>
                    </button>
                    <button
                        class="chat-menu-item has-sub"
                        type="button"
                        role="menuitem"
                        aria-haspopup="true"
                        aria-expanded=move || submenu.get().to_string()
                        on:click=move |_| {
                            submenu.update(|open| *open = !*open);
                            mode.set("menu");
                        }
                    >
                        <FolderIcon />
                        <span class="chat-menu-label">{move || tr("Move to a folder")}</span>
                        <span class="chat-menu-caret" aria-hidden="true">
                            <ChevronRightIcon />
                        </span>
                    </button>
                    {move || {
                        let current_folder = current_folder.clone();
                        let folders = folders.clone();
                        submenu.get().then(|| {
                            if mode.get() == "create" {
                                view! {
                                    <div class="chat-menu-sub">
                                        <form class="folder-create" on:submit=move |event| submit_folder.run(event)>
                                            <input
                                                node_ref=folder_input
                                                type="text"
                                                prop:value=move || folder_name.get()
                                                placeholder=move || tr("Folder name")
                                                maxlength="60"
                                                aria-label=move || tr("New folder name")
                                                on:input=move |event| {
                                                    folder_name.set(event_target_value(&event))
                                                }
                                            />
                                            <button type="submit">{move || tr("Create")}</button>
                                        </form>
                                    </div>
                                }
                                    .into_any()
                            } else {
                                let folders_for_sep = !folders.is_empty();
                                view! {
                                    <div class="chat-menu-sub">
                                        {folders
                                            .into_iter()
                                            .map(|folder| {
                                                let current = current_folder.as_ref() == Some(&folder.id);
                                                let folder_for_click = folder.clone();
                                                let class = if current {
                                                    "chat-sub-item current"
                                                } else {
                                                    "chat-sub-item"
                                                };
                                                view! {
                                                    <button
                                                        class=class
                                                        type="button"
                                                        role="menuitem"
                                                        aria-current=current.then_some("true")
                                                        on:click=move |_| on_move.run(folder_for_click.clone())
                                                    >
                                                        <span class="chat-sub-icon" aria-hidden="true">
                                                            <FolderIcon />
                                                        </span>
                                                        <span class="chat-sub-name">{folder.name.clone()}</span>
                                                        {current
                                                            .then(|| {
                                                                view! {
                                                                    <span
                                                                        class="chat-sub-check"
                                                                        aria-hidden="true"
                                                                    >
                                                                        <CheckIcon />
                                                                    </span>
                                                                }
                                                            })}
                                                    </button>
                                                }
                                            })
                                            .collect_view()}
                                        {folders_for_sep
                                            .then(|| view! { <div class="chat-sub-sep"></div> })}
                                        <button
                                            class="chat-sub-item create"
                                            type="button"
                                            role="menuitem"
                                            on:click=move |_| mode.set("create")
                                        >
                                            <span class="chat-sub-icon" aria-hidden="true">
                                                <PlusIcon />
                                            </span>
                                            <span class="chat-sub-name">
                                                {move || tr("Create a new one…")}
                                            </span>
                                        </button>
                                    </div>
                                }
                                    .into_any()
                            }
                        })
                    }}
                    {in_folder
                        .then(|| {
                            view! {
                                <button
                                    class="chat-menu-item"
                                    type="button"
                                    role="menuitem"
                                    on:click=move |_| on_remove_from_folder.run(())
                                >
                                    <FolderMinusIcon />
                                    <span class="chat-menu-label">
                                        {move || tr("Remove from the folder")}
                                    </span>
                                </button>
                            }
                        })}
                    <button
                        class="chat-menu-item"
                        type="button"
                        role="menuitem"
                        on:click=move |_| on_archive.run(())
                    >
                        {if archived { view! { <RestoreIcon /> }.into_any() } else { view! { <ArchiveIcon /> }.into_any() }}
                        <span class="chat-menu-label">
                            {move || {
                                if archived {
                                    tr("Restore from archive")
                                } else {
                                    tr("Move to archive")
                                }
                            }}
                        </span>
                    </button>
                }
                    .into_any()
            }}
        </div>
    }
}

fn command_query(value: &str) -> Option<String> {
    let rest = value.strip_prefix('/')?;
    if !rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some(rest.to_ascii_lowercase())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VoicePhase {
    Idle,
    Requesting,
    Recording,
    Transcribing,
}

fn append_transcript(current: &str, text: &str) -> String {
    let trimmed = current.trim_end();
    if trimmed.is_empty() {
        text.to_owned()
    } else if trimmed.chars().last().is_some_and(char::is_whitespace) {
        format!("{trimmed}{text}")
    } else {
        format!("{trimmed} {text}")
    }
}

fn voice_start_message(error: crate::voice::StartError) -> String {
    match error {
        crate::voice::StartError::Unsupported => {
            tr("Voice input is not supported in this browser.")
        }
        crate::voice::StartError::PermissionDenied => tr("Microphone access was denied."),
        crate::voice::StartError::NotFound => tr("No microphone was found."),
        crate::voice::StartError::Failed(reason) => trp(
            "Could not start recording: {reason}",
            &[("reason", &reason)],
        ),
    }
}

fn voice_transcribe_message(error: &crate::http::HttpError) -> String {
    match error.status {
        403 => tr("Voice input is not available for your access level."),
        412 => tr("Voice input is not configured: choose a transcription model in Settings."),
        413 => tr("The recording is too long."),
        _ => trp(
            "Could not transcribe the recording: {reason}",
            &[("reason", &error.message)],
        ),
    }
}

fn format_elapsed(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[component]
pub fn Composer(
    value: Signal<String>,
    disabled: Signal<bool>,
    attachments: Signal<Vec<DraftAttachment>>,
    textarea_ref: NodeRef<leptos::html::Textarea>,
    queue: Signal<Vec<QueuedMessage>>,
    working: Signal<bool>,
    stopping: Signal<bool>,
    notice: Signal<Option<String>>,
    on_change: Callback<String>,
    on_files: Callback<Vec<web_sys::File>>,
    on_remove_attachment: Callback<usize>,
    on_send: Callback<()>,
    on_stop: Callback<()>,
    on_remove_queue: Callback<String>,
    on_send_now: Callback<String>,
    #[prop(optional)] hero: bool,
    #[prop(optional)] private: Option<Signal<bool>>,
) -> impl IntoView {
    let private = private.unwrap_or_else(|| Signal::derive(|| false));
    let file_input = NodeRef::<leptos::html::Input>::new();
    let recorder = crate::voice::VoiceRecorder::new();
    let voice = RwSignal::new(VoicePhase::Idle);
    let voice_elapsed = RwSignal::new(0u32);
    let voice_notice = RwSignal::new(Option::<String>::None);
    let alive = Alive::new();
    let cleanup = recorder.cleanup_token();
    {
        let alive = alive.clone();
        on_cleanup(move || {
            alive.dispose();
            cleanup.cancel();
        });
    }
    let finish_recording: Rc<dyn Fn()> = {
        let alive = alive.clone();
        Rc::new(move || {
            if !alive.is_alive() || voice.get_untracked() != VoicePhase::Recording {
                return;
            }
            voice.set(VoicePhase::Transcribing);
            voice_notice.set(None);
            let alive = alive.clone();
            recorder.stop(move |result| {
                if !alive.is_alive() {
                    return;
                }
                let blob = match result {
                    Ok(blob) => blob,
                    Err(reason) => {
                        voice.set(VoicePhase::Idle);
                        voice_elapsed.set(0);
                        voice_notice.set(Some(trp(
                            "Could not record audio: {reason}",
                            &[("reason", &reason)],
                        )));
                        return;
                    }
                };
                let filename = crate::voice::filename_for(&blob.type_());
                let alive = alive.clone();
                leptos::task::spawn_local(async move {
                    let result = chat_api::transcribe(&blob, &filename).await;
                    if !alive.is_alive() {
                        return;
                    }
                    voice_elapsed.set(0);
                    match result {
                        Ok(text) if text.trim().is_empty() => {
                            voice.set(VoicePhase::Idle);
                            voice_notice.set(Some(tr("No speech was recognized. Try again.")));
                        }
                        Ok(text) => {
                            let current = value.get_untracked();
                            let combined = append_transcript(&current, text.trim());
                            on_change.run(combined);
                            voice.set(VoicePhase::Idle);
                            voice_notice.set(None);
                            if let Some(textarea) = textarea_ref.get() {
                                let _ = textarea.focus();
                            }
                        }
                        Err(error) => {
                            voice.set(VoicePhase::Idle);
                            voice_notice.set(Some(voice_transcribe_message(&error)));
                        }
                    }
                });
            });
        })
    };
    let toggle_voice = {
        let alive = alive.clone();
        let finish_recording = finish_recording.clone();
        move || match voice.get_untracked() {
            VoicePhase::Recording => finish_recording(),
            VoicePhase::Idle => {
                voice.set(VoicePhase::Requesting);
                voice_notice.set(None);
                voice_elapsed.set(0);
                let alive = alive.clone();
                let finish_recording = finish_recording.clone();
                leptos::task::spawn_local(async move {
                    let result = recorder.start().await;
                    if !alive.is_alive() {
                        if result.is_ok() {
                            recorder.cancel();
                        }
                        return;
                    }
                    match result {
                        Ok(_) => {
                            voice.set(VoicePhase::Recording);
                            voice_elapsed.set(0);
                            let error_alive = alive.clone();
                            recorder.on_error(move |reason| {
                                if !error_alive.is_alive()
                                    || voice.get_untracked() != VoicePhase::Recording
                                {
                                    return;
                                }
                                voice.set(VoicePhase::Idle);
                                voice_elapsed.set(0);
                                voice_notice.set(Some(trp(
                                    "Could not record audio: {reason}",
                                    &[("reason", &reason)],
                                )));
                            });
                            let alive = alive.clone();
                            leptos::task::spawn_local(async move {
                                loop {
                                    gloo_timers::future::TimeoutFuture::new(1000).await;
                                    if !alive.is_alive()
                                        || voice.get_untracked() != VoicePhase::Recording
                                    {
                                        break;
                                    }
                                    let next = voice_elapsed.get_untracked() + 1;
                                    voice_elapsed.set(next);
                                    if next >= crate::voice::MAX_SECONDS {
                                        finish_recording();
                                        break;
                                    }
                                }
                            });
                        }
                        Err(error) => {
                            voice.set(VoicePhase::Idle);
                            voice_notice.set(Some(voice_start_message(error)));
                        }
                    }
                });
            }
            _ => {}
        }
    };
    let cancel_voice = Callback::new(move |_| {
        recorder.cancel();
        voice.set(VoicePhase::Idle);
        voice_elapsed.set(0);
        voice_notice.set(None);
    });
    let voice_label = Signal::derive(move || match voice.get() {
        VoicePhase::Idle => tr("Voice input"),
        VoicePhase::Requesting => tr("Starting voice input…"),
        VoicePhase::Recording => tr("Stop recording"),
        VoicePhase::Transcribing => tr("Transcribing…"),
    });
    let class = Signal::derive(move || {
        let mut class = if hero {
            "composer hero".to_owned()
        } else {
            "composer".to_owned()
        };
        if private.get() {
            class.push_str(" is-private");
        }
        class
    });
    let empty =
        Signal::derive(move || value.get().trim().is_empty() && attachments.get().is_empty());
    let commands = RwSignal::new(Vec::<CommandInfo>::new());
    let commands_loaded = RwSignal::new(false);
    let commands_loading = RwSignal::new(false);
    let commands_error = RwSignal::new(false);
    let active = RwSignal::new(0usize);
    let dismissed = RwSignal::new(false);
    let query = Memo::new(move |_| command_query(&value.get()));
    let open = Memo::new(move |_| query.get().is_some() && !dismissed.get());
    let filtered = Memo::new(move |_| {
        let Some(query) = query.get() else {
            return Vec::new();
        };
        commands
            .get()
            .into_iter()
            .filter(|command| command.name.to_ascii_lowercase().starts_with(&query))
            .collect::<Vec<_>>()
    });

    Effect::new(move |_| {
        if query.get().is_none() {
            if commands_error.get_untracked() {
                commands_error.set(false);
                commands_loaded.set(false);
            }
            return;
        }
        if commands_loaded.get_untracked() || commands_loading.get_untracked() {
            return;
        }
        commands_loading.set(true);
        leptos::task::spawn_local(async move {
            let result = chat_api::list_commands().await;
            commands_loading.set(false);
            commands_loaded.set(true);
            match result {
                Ok(list) => {
                    commands_error.set(false);
                    commands.set(list);
                }
                Err(_) => commands_error.set(true),
            }
        });
    });

    Effect::new(move |_| {
        let _ = active.get();
        if !open.get() {
            return;
        }
        let list = filtered.get_untracked();
        if list.is_empty() {
            return;
        }
        let index = active.get_untracked().min(list.len() - 1);
        crate::js::scroll_into_view(&format!("command-option-{}", list[index].name));
    });

    let choose_command = Callback::new(move |name: String| {
        dismissed.set(false);
        active.set(0);
        on_change.run(format!("/{name} "));
        if let Some(textarea) = textarea_ref.get() {
            let _ = textarea.focus();
        }
    });

    view! {
        <footer class=move || class.get() id="composer">
            <div class="composer-inner">
                {move || {
                    private
                        .get()
                        .then(|| {
                            view! {
                                <div class="composer-private">
                                    <LockIcon />
                                    <span>{move || tr("Private chat")}</span>
                                </div>
                            }
                        })
                }}
                {move || {
                    notice
                        .get()
                        .map(|text| {
                            view! {
                                <div class="composer-notice" role="status" aria-live="polite">
                                    {text}
                                </div>
                            }
                        })
                }}
                {move || {
                    voice_notice
                        .get()
                        .map(|text| {
                            view! {
                                <div class="composer-notice is-error" role="status" aria-live="polite">
                                    {text}
                                </div>
                            }
                        })
                }}
                {move || {
                    let phase = voice.get();
                    if phase != VoicePhase::Recording && phase != VoicePhase::Transcribing {
                        return None;
                    }
                    Some(view! {
                        <div class="voice-status" role="status" aria-live="polite">
                            <span class="voice-dot" aria-hidden="true"></span>
                            <span class="voice-status-text">
                                {if phase == VoicePhase::Recording {
                                    format!(
                                        "{} {}",
                                        tr("Recording…"),
                                        format_elapsed(voice_elapsed.get()),
                                    )
                                } else {
                                    tr("Transcribing…")
                                }}
                            </span>
                            {(phase == VoicePhase::Recording)
                                .then(|| {
                                    view! {
                                        <button
                                            class="voice-cancel"
                                            type="button"
                                            aria-label=move || tr("Cancel recording")
                                            title=move || tr("Cancel recording")
                                            on:click=move |_| cancel_voice.run(())
                                        >
                                            <XIcon />
                                        </button>
                                    }
                                })}
                        </div>
                    })
                }}
                {move || {
                    let items = queue.get();
                    (!items.is_empty())
                        .then(|| {
                            let count = items.len();
                            view! {
                                <div class="composer-queue">
                                    <div class="composer-queue-head">
                                        {move || {
                                            trn(
                                                "{count} queued message",
                                                "{count} queued messages",
                                                count,
                                            )
                                        }}
                                    </div>
                                    <div class="composer-queue-list" role="list">
                                        {items
                                            .into_iter()
                                            .enumerate()
                                            .map(|(index, item)| {
                                                let id = item.id.clone();
                                                let preview = queue_preview(&item);
                                                let preview_title = preview.clone();
                                                let preview_send = preview.clone();
                                                let preview_remove = preview.clone();
                                                let id_send = id.clone();
                                                let id_remove = id;
                                                view! {
                                                    <div class="composer-queue-row" role="listitem">
                                                        <span class="composer-queue-pos" aria-hidden="true">
                                                            {index + 1}
                                                        </span>
                                                        <span
                                                            class="composer-queue-text od-truncate"
                                                            title=preview_title.clone()
                                                        >
                                                            {preview_title.clone()}
                                                        </span>
                                                        <button
                                                            class="queue-now"
                                                            type="button"
                                                            disabled=move || stopping.get()
                                                            aria-label=move || {
                                                                trp(
                                                                    "Stop and send now: {preview}",
                                                                    &[("preview", &preview_send)],
                                                                )
                                                            }
                                                            title=move || {
                                                                tr("Stop the reply and send this message now")
                                                            }
                                                            on:click=move |_| {
                                                                on_send_now.run(id_send.clone())
                                                            }
                                                        >
                                                            {move || tr("Send now")}
                                                        </button>
                                                        <button
                                                            class="queue-remove"
                                                            type="button"
                                                            disabled=move || stopping.get()
                                                            aria-label=move || {
                                                                trp(
                                                                    "Remove queued message: {preview}",
                                                                    &[("preview", &preview_remove)],
                                                                )
                                                            }
                                                            title=move || tr("Remove from queue")
                                                            on:click=move |_| {
                                                                on_remove_queue.run(id_remove.clone())
                                                            }
                                                        >
                                                            <XIcon />
                                                        </button>
                                                    </div>
                                                }
                                            })
                                            .collect_view()}
                                    </div>
                                </div>
                            }
                        })
                }}
                {move || {
                    let list = attachments.get();
                    (!list.is_empty())
                        .then(|| {
                            view! {
                                <div class="composer-attach" id="composerAttach">
                                    {list
                                        .into_iter()
                                        .enumerate()
                                        .map(|(index, draft)| {
                                            view! {
                                                <DraftTile
                                                    draft=draft
                                                    on_remove=Callback::new(move |_| on_remove_attachment.run(index))
                                                />
                                            }
                                        })
                                        .collect_view()}
                                </div>
                            }
                        })
                }}
                {move || {
                    if !open.get() {
                        return None;
                    }
                    let list = filtered.get();
                    let loading = commands_loading.get();
                    let failed = commands_error.get();
                    let index = active.get().min(list.len().saturating_sub(1));
                    Some(view! {
                        <div
                            class="command-palette"
                            id="commandPalette"
                            role="listbox"
                            aria-label=move || tr("Commands")
                        >
                            {if list.is_empty() {
                                view! {
                                    <div class="command-empty">
                                        {if loading {
                                            tr("Loading commands…")
                                        } else if failed {
                                            tr("Could not load commands")
                                        } else {
                                            tr("No matching commands")
                                        }}
                                    </div>
                                }
                                    .into_any()
                            } else {
                                list.into_iter()
                                    .enumerate()
                                    .map(|(position, command)| {
                                        let selected = position == index;
                                        let name = command.name.clone();
                                        let id = format!("command-option-{}", command.name);
                                        let source = command.source.clone();
                                        let hint = command.argument_hint.clone();
                                        let chosen = command.name.clone();
                                        view! {
                                            <button
                                                type="button"
                                                id=id
                                                class=if selected { "command-row is-active" } else { "command-row" }
                                                role="option"
                                                aria-selected=selected.to_string()
                                                on:mousedown=move |event: web_sys::MouseEvent| event.prevent_default()
                                                on:click=move |_| choose_command.run(chosen.clone())
                                            >
                                                <code class="command-name">{format!("/{name}")}</code>
                                                {hint
                                                    .map(|hint| {
                                                        view! { <span class="command-argument">{hint}</span> }
                                                    })}
                                                <span class="command-desc">{command.description}</span>
                                                {(!source.is_empty() && source != "builtin")
                                                    .then(|| {
                                                        view! { <em class="command-source">{source}</em> }
                                                    })}
                                            </button>
                                        }
                                    })
                                    .collect_view()
                                    .into_any()
                            }}
                        </div>
                    })
                }}
                <label class="sr-only" for="prompt">
                    {move || tr("Message")}
                </label>
                <div class="composer-box">
                    <button
                        class="attach-btn"
                        type="button"
                        aria-label=move || tr("Attach a file")
                        title=move || tr("Attach a file")
                        disabled=move || disabled.get()
                        on:click=move |_| {
                            if let Some(input) = file_input.get() {
                                input.click();
                            }
                        }
                    >
                        <AttachIcon />
                    </button>
                    <textarea
                        node_ref=textarea_ref
                        id="prompt"
                        rows="1"
                        placeholder=move || {
                            if private.get() {
                                tr("Write a private message…")
                            } else if working.get() {
                                tr("Write a message — it will be queued")
                            } else {
                                tr("Write a message… Shift + Enter for a new line")
                            }
                        }
                        autocomplete="off"
                        role="combobox"
                        aria-autocomplete="list"
                        aria-controls="commandPalette"
                        aria-expanded=move || open.get().to_string()
                        aria-activedescendant=move || {
                            let list = filtered.get();
                            if open.get() && !list.is_empty() {
                                let index = active.get().min(list.len().saturating_sub(1));
                                format!("command-option-{}", list[index].name)
                            } else {
                                String::new()
                            }
                        }
                        prop:value=move || value.get()
                        on:input=move |event| {
                            dismissed.set(false);
                            active.set(0);
                            on_change.run(event_target_value(&event));
                        }
                        on:blur=move |_| dismissed.set(true)
                        on:keydown=move |event: web_sys::KeyboardEvent| {
                            let key = event.key();
                            if open.get_untracked() {
                                let list = filtered.get_untracked();
                                if key == "ArrowDown" && !list.is_empty() {
                                    event.prevent_default();
                                    active.update(|index| *index = (*index + 1) % list.len());
                                    return;
                                }
                                if key == "ArrowUp" && !list.is_empty() {
                                    event.prevent_default();
                                    let length = list.len();
                                    active.update(|index| *index = (*index + length - 1) % length);
                                    return;
                                }
                                if key == "Tab" && !list.is_empty() {
                                    event.prevent_default();
                                    let index = active.get_untracked().min(list.len() - 1);
                                    choose_command.run(list[index].name.clone());
                                    return;
                                }
                                if key == "Escape" {
                                    event.prevent_default();
                                    dismissed.set(true);
                                    return;
                                }
                                if key == "Enter" && !event.shift_key() && !event.is_composing() && !list.is_empty() {
                                    let index = active.get_untracked().min(list.len() - 1);
                                    let row = &list[index];
                                    let typed = value.get_untracked().trim().to_owned();
                                    if !typed.eq_ignore_ascii_case(&format!("/{}", row.name)) {
                                        event.prevent_default();
                                        choose_command.run(row.name.clone());
                                        return;
                                    }
                                    dismissed.set(true);
                                }
                            }
                            if key == "Enter" && !event.shift_key() && !event.is_composing() {
                                event.prevent_default();
                                if voice.get_untracked() == VoicePhase::Idle {
                                    on_send.run(());
                                }
                            }
                        }
                    ></textarea>
                    <button
                        class=move || {
                            if voice.get() == VoicePhase::Recording {
                                "voice-btn is-recording"
                            } else {
                                "voice-btn"
                            }
                        }
                        type="button"
                        aria-label=move || voice_label.get()
                        title=move || voice_label.get()
                        disabled=move || {
                            matches!(voice.get(), VoicePhase::Requesting | VoicePhase::Transcribing)
                                || (disabled.get() && voice.get() != VoicePhase::Recording)
                        }
                        on:click=move |_| toggle_voice()
                    >
                        {move || match voice.get() {
                            VoicePhase::Recording => view! { <StopIcon /> }.into_any(),
                            VoicePhase::Requesting | VoicePhase::Transcribing => {
                                view! {
                                    <span class="voice-spin">
                                        <SpinnerIcon />
                                    </span>
                                }
                                    .into_any()
                            }
                            VoicePhase::Idle => view! { <MicIcon /> }.into_any(),
                        }}
                    </button>
                    {move || {
                        working
                            .get()
                            .then(|| {
                                view! {
                                    <button
                                        class="stop-btn"
                                        type="button"
                                        aria-label=move || {
                                            if stopping.get() {
                                                tr("Stopping…")
                                            } else {
                                                tr("Stop reply")
                                            }
                                        }
                                        title=move || {
                                            if stopping.get() {
                                                tr("Stopping…")
                                            } else {
                                                tr("Stop reply")
                                            }
                                        }
                                        disabled=move || stopping.get()
                                        on:click=move |_| on_stop.run(())
                                    >
                                        {move || {
                                            if stopping.get() {
                                                view! { <SpinnerIcon /> }.into_any()
                                            } else {
                                                view! { <StopIcon /> }.into_any()
                                            }
                                        }}
                                    </button>
                                }
                            })
                    }}
                    <button
                        class="send-btn"
                        type="button"
                        id="sendBtn"
                        aria-label=move || tr("Send message")
                        disabled=move || {
                            disabled.get() || empty.get() || voice.get() != VoicePhase::Idle
                        }
                        on:click=move |_| on_send.run(())
                    >
                        <SendIcon />
                    </button>
                </div>
                <input
                    node_ref=file_input
                    type="file"
                    multiple="true"
                    hidden="true"
                    on:change=move |event: web_sys::Event| {
                        let input: web_sys::HtmlInputElement = event_target(&event);
                        if let Some(files) = input.files() {
                            let mut list = Vec::new();
                            for index in 0..files.length() {
                                if let Some(file) = files.get(index) {
                                    list.push(file);
                                }
                            }
                            on_files.run(list);
                        }
                        input.set_value("");
                    }
                />
            </div>
        </footer>
    }
}

/// One line of a queued message: its text, or the count of attachment-only messages.
fn queue_preview(item: &QueuedMessage) -> String {
    let text = item.text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        trn(
            "{count} attachment",
            "{count} attachments",
            item.attachment_ids.len(),
        )
    } else {
        text
    }
}

#[component]
pub fn DraftTile(draft: DraftAttachment, on_remove: Callback<()>) -> impl IntoView {
    let image = draft.file.type_().starts_with("image/");
    let name = draft.file.name();
    let size = draft.file.size() as i64;
    let class = if image {
        "attach-tile"
    } else {
        "attach-tile attach-tile-file"
    };
    view! {
        <div class=class>
            {if image {
                view! {
                    <img class="attach-tile-img" src=draft.url.clone() alt=name.clone() />
                }
                    .into_any()
            } else {
                view! {
                    <span class="attach-tile-file-ic" aria-hidden="true">
                        <FileIcon />
                    </span>
                    <span class="attach-tile-file-name">{name.clone()}</span>
                    <span class="attach-tile-file-size">{format_bytes(size)}</span>
                }
                    .into_any()
            }}
            <button
                class="attach-tile-remove"
                type="button"
                aria-label=move || tr("Remove attachment")
                on:click=move |_| on_remove.run(())
            >
                <XIcon />
            </button>
        </div>
    }
}

/// The identity of one rendered message: a new chat generation or a changed role/timestamp
/// mounts a fresh component instead of reusing one whose captured props belong to another chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct MessageKey {
    generation: u64,
    index: usize,
    role: u8,
    ts: i64,
}

fn message_role_key(role: &str) -> u8 {
    match role {
        "user" => 1,
        "assistant" => 2,
        "divider" => 3,
        "command" => 4,
        _ => 0,
    }
}

fn details_is_open(event: &web_sys::Event) -> bool {
    event
        .target()
        .and_then(|target| target.dyn_into::<web_sys::HtmlDetailsElement>().ok())
        .is_some_and(|details| details.open())
}

fn scroll_thread_to_bottom(thread: NodeRef<leptos::html::Section>, remaining: u8) {
    crate::js::request_animation_frame(move || {
        let Some(section) = thread.get_untracked() else {
            return;
        };
        let height = section.scroll_height();
        section.set_scroll_top(height);
        if remaining <= 1 {
            return;
        }
        crate::js::request_animation_frame(move || {
            let Some(section) = thread.get_untracked() else {
                return;
            };
            let next = section.scroll_height();
            if next != height {
                scroll_thread_to_bottom(thread, remaining - 1);
            } else {
                section.set_scroll_top(next);
            }
        });
    });
}

#[component]
pub fn MessageView(
    index: usize,
    messages: RwSignal<Vec<ChatMessage>>,
    /// The name of the persona the chat speaks with; "Icarus" when there is none.
    #[prop(into)]
    assistant_name: Signal<String>,
    /// A turn is streaming in this chat: the last message changes on every delta, so its
    /// markdown must not fill the render cache with every partial answer.
    #[prop(into)]
    streaming: Signal<bool>,
    on_image_click: Callback<ChatAttachment>,
    on_local_image_click: Callback<(String, String)>,
) -> impl IntoView {
    let message = messages.with(|list| list.get(index).cloned());
    let Some(message) = message else {
        return ().into_any();
    };
    if message.role == "divider" {
        return view! {
            <div class="thread-divider" role="separator">
                <span>{tr("Context cleared")}</span>
            </div>
        }
        .into_any();
    }
    if message.role == "command" {
        let title = message.command.clone().unwrap_or_default();
        let failed = message.error.is_some();
        let body = Signal::derive(move || {
            messages.with(|list| {
                list.get(index)
                    .map(|message| message.text.clone())
                    .unwrap_or_default()
            })
        });
        return view! {
            <article class=if failed { "command-chip is-error" } else { "command-chip" }>
                <div class="command-chip-head">{title}</div>
                <div class="command-chip-body markdown" inner_html=move || markdown::render(&body.get())></div>
            </article>
        }
        .into_any();
    }
    let user = message.role == "user";
    let ts = message.ts;
    let text = Signal::derive(move || {
        messages.with(|list| {
            list.get(index)
                .map(|message| message.text.clone())
                .unwrap_or_default()
        })
    });
    let thinking = Signal::derive(move || {
        messages.with(|list| list.get(index).and_then(|message| message.thinking.clone()))
    });
    let seconds = Signal::derive(move || {
        messages.with(|list| list.get(index).and_then(|message| message.thinking_seconds))
    });
    let tools = Signal::derive(move || {
        messages.with(|list| {
            list.get(index)
                .map(|message| message.tools.clone())
                .unwrap_or_default()
        })
    });
    let attachments = Signal::derive(move || {
        messages.with(|list| {
            list.get(index)
                .map(|message| message.attachments.clone())
                .unwrap_or_default()
        })
    });
    let stopped = Signal::derive(move || {
        messages.with(|list| {
            list.get(index)
                .map(|message| message.stopped)
                .unwrap_or(false)
        })
    });
    // Only the presence of thinking or tools may mount the group; tool updates must not
    // recreate it and close the details the person already opened.
    let has_tool_activity = Memo::new(move |_| {
        messages.with(|list| {
            list.get(index)
                .is_some_and(|message| message.thinking.is_some() || !message.tools.is_empty())
        })
    });
    let article = if user { "msg user" } else { "msg assistant" };
    view! {
        <article class=move || {
            if user {
                article.to_owned()
            } else if stopped.get() {
                "msg assistant is-stopped".to_owned()
            } else {
                article.to_owned()
            }
        }>
            <div class="msg-head">
                {(!user)
                    .then(|| {
                        view! {
                            <span class="msg-avatar" aria-hidden="true">
                                <IcarusMark />
                            </span>
                        }
                    })}
                <span class="msg-name">
                    {move || if user { tr("You") } else { assistant_name.get() }}
                </span>
                <span class="msg-time">{format_time(ts)}</span>
            </div>
            {move || {
                let list = attachments.get();
                (!list.is_empty())
                    .then(|| {
                        view! { <MessageAttachments attachments=list on_image_click=on_image_click /> }
                    })
            }}
            {move || {
                (!user && has_tool_activity.get())
                    .then(|| {
                        view! {
                            <ToolGroup thinking=thinking thinking_seconds=seconds tools=tools />
                        }
                    })
            }}
            {move || {
                let value = text.get();
                (!value.is_empty())
                    .then(|| {
                        if user {
                            view! { <div class="msg-body">{value.clone()}</div> }.into_any()
                        } else {
                            view! {
                                <Markdown
                                    text=text
                                    cache=Signal::derive(move || {
                                        !(streaming.get()
                                            && messages.with(|list| list.len() == index + 1))
                                    })
                                    on_local_image_click=on_local_image_click
                                />
                            }
                                .into_any()
                        }
                    })
            }}
            {move || {
                stopped
                    .get()
                    .then(|| view! { <div class="msg-stopped">{tr("Stopped")}</div> })
            }}
            {move || {
                messages
                    .with(|list| list.get(index).and_then(|message| message.error.clone()))
                    .map(|error| view! { <div class="msg-error" role="alert">{error}</div> })
            }}
        </article>
    }
    .into_any()
}

fn markdown_labels() -> markdown::Labels {
    markdown::Labels {
        download: tr("Download {name}"),
        open_image: tr("Open image: {name}"),
        unavailable: tr("Unavailable"),
        active_file: tr("Active file — download only"),
    }
}

fn closest_class(mut node: Option<web_sys::Node>, class: &str) -> Option<web_sys::Element> {
    while let Some(current) = node {
        node = current.parent_node();
        if let Ok(element) = current.dyn_into::<web_sys::Element>() {
            if element
                .class_name()
                .split_whitespace()
                .any(|name| name == class)
            {
                return Some(element);
            }
        }
    }
    None
}

#[component]
pub fn Markdown(
    text: Signal<String>,
    /// Whether the rendered HTML may be reused from the render cache; partial streaming
    /// answers pass `false` so every delta does not evict stable messages.
    #[prop(optional)]
    cache: Option<Signal<bool>>,
    #[prop(optional)] on_local_image_click: Option<Callback<(String, String)>>,
) -> impl IntoView {
    let root = NodeRef::<leptos::html::Div>::new();
    let interactive = on_local_image_click.is_some();
    let click = on_local_image_click.unwrap_or_else(|| Callback::new(|_| {}));
    let cache = cache.unwrap_or_else(|| Signal::derive(|| true));
    Effect::new(move |_| {
        let labels = markdown_labels();
        let source = text.get();
        let html = if cache.get_untracked() {
            markdown::render_with(&source, &labels)
        } else {
            markdown::render_without_cache(&source, &labels)
        };
        let _ = crate::i18n::current();
        let Some(root) = root.get_untracked() else {
            return;
        };
        root.set_inner_html(&html);
        let labels = serde_json::json!({
            "lang": crate::i18n::current(),
            "unavailable": tr("Unavailable"),
            "activeFile": tr("Active file — download only"),
            "units": [tr("B"), tr("KB"), tr("MB"), tr("GB")],
        });
        crate::js::decorate_local_files(&root, &labels);
        if !interactive {
            crate::js::make_local_images_static(&root);
        }
    });
    view! {
        <div
            node_ref=root
            class="msg-body markdown"
            on:click=move |event: web_sys::MouseEvent| {
                let target = event.target().and_then(|target| target.dyn_into::<web_sys::Node>().ok());
                let Some(button) = closest_class(target, "msg-md-image") else {
                    return;
                };
                let path = button.get_attribute("data-path").unwrap_or_default();
                let name = button.get_attribute("data-name").unwrap_or_default();
                if !path.is_empty() {
                    click.run((path, name));
                }
            }
        ></div>
    }
}

#[component]
pub fn MessageAttachments(
    attachments: Vec<ChatAttachment>,
    on_image_click: Callback<ChatAttachment>,
) -> impl IntoView {
    view! {
        <div class="msg-attachments">
            {attachments
                .into_iter()
                .map(|attachment| {
                    view! { <MessageTile attachment=attachment on_image_click=on_image_click /> }
                })
                .collect_view()}
        </div>
    }
}

#[component]
pub fn MessageTile(
    attachment: ChatAttachment,
    on_image_click: Callback<ChatAttachment>,
) -> impl IntoView {
    let name = attachment.name.clone();
    let label_name = name.clone();
    let download = view! {
        <a
            class="msg-tile-download"
            href=attachment.url.clone()
            download=name.clone()
            aria-label=move || trp("Download {name}", &[("name", &label_name)])
            title=move || tr("Download")
            on:click=move |event| event.stop_propagation()
            on:keydown=move |event| event.stop_propagation()
        >
            <DownloadIcon />
        </a>
    };
    if attachment.kind == "image" {
        let for_click = attachment.clone();
        let for_key = attachment.clone();
        let name_for_label = name.clone();
        let name_for_alt = name.clone();
        let url = attachment.url.clone();
        let download = download;
        return view! {
            <div
                class="msg-tile msg-tile-image"
                role="button"
                tabindex="0"
                aria-label=move || trp("Open image: {name}", &[("name", &name_for_label)])
                on:click=move |_| on_image_click.run(for_click.clone())
                on:keydown=move |event: web_sys::KeyboardEvent| {
                    if event.key() == "Enter" || event.key() == " " {
                        event.prevent_default();
                        on_image_click.run(for_key.clone());
                    }
                }
            >
                <img class="msg-tile-img" src=url alt=name_for_alt loading="lazy" />
                {download}
            </div>
        }
        .into_any();
    }
    let size = attachment.size;
    view! {
        <div class="msg-tile msg-tile-file">
            <span class="msg-tile-file-ic" aria-hidden="true">
                <FileIcon />
            </span>
            <span class="msg-tile-file-name">{name.clone()}</span>
            <span class="msg-tile-file-size">{format_bytes(size)}</span>
            {download}
        </div>
    }
    .into_any()
}

#[component]
pub fn Lightbox(
    images: Vec<ChatAttachment>,
    index: usize,
    on_close: Callback<()>,
    on_step: Callback<isize>,
) -> impl IntoView {
    let Some(image) = images.get(index).cloned() else {
        return ().into_any();
    };
    let count = images.len();
    let many = count > 1;
    let stage = view! {
        <div class="lightbox-stage" inner_html=move || {
            let image = images.get(index).cloned().unwrap_or_else(|| image.clone());
            format!(
                "<img class=\"lightbox-img is-pop\" src=\"{}\" alt=\"{}\"><figcaption class=\"lightbox-caption\">{}</figcaption>",
                escape(&image.url),
                escape(&image.name),
                escape(&image.name)
            )
        }></div>
    };
    view! {
        <div
            class="lightbox"
            id="lightbox"
            role="dialog"
            aria-modal="true"
            aria-label=move || tr("Image viewer")
            on:click=move |event: web_sys::MouseEvent| {
                let same = match (event.target(), event.current_target()) {
                    (Some(target), Some(current)) => {
                        wasm_bindgen::JsValue::from(target) == wasm_bindgen::JsValue::from(current)
                    }
                    _ => false,
                };
                if same {
                    on_close.run(());
                }
            }
        >
            <button
                class="lightbox-btn lightbox-close"
                type="button"
                aria-label=move || tr("Close the viewer")
                title=move || tr("Close")
                autofocus="true"
                on:click=move |_| on_close.run(())
            >
                <XIcon />
            </button>
            {many
                .then(|| {
                    view! {
                        <button
                            class="lightbox-btn lightbox-nav lightbox-prev"
                            type="button"
                            aria-label=move || tr("Previous image")
                            on:click=move |_| on_step.run(-1)
                        >
                            <ChevronLeftIcon />
                        </button>
                    }
                })}
            {stage}
            {many
                .then(|| {
                    view! {
                        <button
                            class="lightbox-btn lightbox-nav lightbox-next"
                            type="button"
                            aria-label=move || tr("Next image")
                            on:click=move |_| on_step.run(1)
                        >
                            <ChevronRightIcon />
                        </button>
                    }
                })}
            <div class="lightbox-counter" aria-live="polite">
                {format!("{} / {}", index + 1, count)}
            </div>
        </div>
    }
    .into_any()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[component]
pub fn ToolGroup(
    thinking: Signal<Option<String>>,
    thinking_seconds: Signal<Option<u32>>,
    tools: Signal<Vec<ChatTool>>,
) -> impl IntoView {
    let entries = move || {
        let mut entries = Vec::new();
        if let Some(thinking) = thinking.get() {
            entries.push(ChatTool {
                id: "thinking".to_owned(),
                name: "thinking".to_owned(),
                arg: thinking_seconds
                    .get()
                    .map(|seconds| trp("{count}s", &[("count", &seconds.to_string())]))
                    .unwrap_or_default(),
                status: "ok".to_owned(),
                result: Some(thinking),
                error: None,
                details: None,
            });
        }
        entries.extend(tools.get());
        entries
    };
    let open = RwSignal::new(false);
    view! {
        <details class="tool-group" on:toggle=move |event: web_sys::Event| open.set(details_is_open(&event))>
            <summary class="tool-group-head">
                <span class="tool-group-ic">
                    <ReasonIcon />
                </span>
                <span class="tool-group-title">
                    {move || {
                        let running = tools.get().iter().any(|tool| tool.status == "running");
                        if running { tr("Thinking…") } else { tr("Thinking") }
                    }}
                </span>
                {move || {
                    let count = tools.get().len();
                    (count > 0)
                        .then(|| {
                            view! {
                                <span class="tool-group-count">
                                    {trn("{count} tool", "{count} tools", count)}
                                </span>
                            }
                        })
                }}
                <span class="tool-group-chev">
                    <ChevronDownIcon />
                </span>
            </summary>
            <div class="tool-group-list">
                {move || {
                    open.get().then(|| {
                        entries().into_iter().map(|tool| view! { <ToolRow tool=tool /> }).collect_view()
                    })
                }}
            </div>
        </details>
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubagentInfo {
    #[serde(default)]
    agent: String,
    #[serde(default)]
    task: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    activity: Option<String>,
    #[serde(default)]
    actions: Vec<String>,
    #[serde(default)]
    actions_total: Option<usize>,
    #[serde(default)]
    ms: Option<u64>,
    #[serde(default)]
    output: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct SubagentDetails {
    #[serde(default)]
    subagents: Vec<SubagentInfo>,
    #[serde(default)]
    error: Option<String>,
}

fn subagent_details(tool: &ChatTool) -> Option<SubagentDetails> {
    let details = tool.details.as_ref()?;
    if details.get("subagents").is_none() && details.get("error").is_none() {
        return None;
    }
    Some(serde_json::from_value(details.clone()).unwrap_or_default())
}

fn subagent_status_word(status: &str) -> String {
    match status {
        "queued" => tr("queued"),
        "running" => tr("running"),
        "ok" => tr("done"),
        "error" => tr("error"),
        "aborted" => tr("stopped"),
        "skipped" => tr("skipped"),
        other => other.to_owned(),
    }
}

fn subagent_seconds(ms: u64) -> String {
    let seconds = ms as f64 / 1000.0;
    let text = if seconds < 10.0 {
        format!("{seconds:.1}")
    } else {
        format!("{seconds:.0}")
    };
    trp("{count}s", &[("count", &text)])
}

fn subagent_summary(children: &[SubagentInfo]) -> String {
    let total = children.len();
    let done = children.iter().filter(|child| child.status == "ok").count();
    let running = children
        .iter()
        .filter(|child| child.status == "running")
        .count();
    let queued = children
        .iter()
        .filter(|child| child.status == "queued")
        .count();
    let failed = children
        .iter()
        .filter(|child| child.status == "error" || child.status == "aborted")
        .count();
    let mut parts = vec![trp(
        "{done} of {total}",
        &[("done", &done.to_string()), ("total", &total.to_string())],
    )];
    if running > 0 {
        parts.push(trp("{count} running", &[("count", &running.to_string())]));
    }
    if queued > 0 {
        parts.push(trp("{count} queued", &[("count", &queued.to_string())]));
    }
    if failed > 0 {
        parts.push(trp(
            "{count} without a result",
            &[("count", &failed.to_string())],
        ));
    }
    parts.join(" · ")
}

fn action_tool(action: &str, id: String, status: &str) -> ChatTool {
    let trimmed = action.trim();
    let (name, arg) = match trimmed.split_once(": ") {
        Some((name, arg)) => (name.trim(), arg.trim()),
        None => (trimmed, ""),
    };
    ChatTool {
        id,
        name: name.to_owned(),
        arg: arg.to_owned(),
        status: status.to_owned(),
        result: None,
        error: None,
        details: None,
    }
}

#[component]
fn SubagentRow(child: SubagentInfo) -> AnyView {
    let status = if child.status.is_empty() {
        "queued".to_owned()
    } else {
        child.status.clone()
    };
    let running = status == "running";
    let failed = status == "error" || status == "aborted";
    let has_detail = !child.actions.is_empty() || child.output.is_some() || child.error.is_some();
    let class = if failed {
        "tool-call is-error is-agent"
    } else if running {
        "tool-call is-agent"
    } else {
        "tool-call is-ok is-agent"
    };
    let agent = if child.agent.is_empty() {
        tr("agent")
    } else {
        child.agent.clone()
    };
    let task = child.task.split_whitespace().collect::<Vec<_>>().join(" ");
    let status_word = subagent_status_word(&status);
    let meta = {
        let mut parts = vec![status_word.clone()];
        if let Some(ms) = child.ms {
            parts.push(subagent_seconds(ms));
        }
        if running {
            if let Some(activity) = child
                .activity
                .as_deref()
                .filter(|text| !text.trim().is_empty())
            {
                parts.push(activity.to_owned());
            }
        }
        parts.join(" · ")
    };
    let actions = child.actions.clone();
    let actions_len = actions.len();
    let actions_total = child.actions_total.unwrap_or(actions_len);
    let actions_head = (actions_total > actions_len).then(|| {
        trp(
            "Actions: {total} · last {shown}",
            &[
                ("total", &actions_total.to_string()),
                ("shown", &actions_len.to_string()),
            ],
        )
    });
    let action_rows = actions
        .iter()
        .enumerate()
        .map(|(index, action)| {
            let action_status = if running && index + 1 == actions_len {
                "running"
            } else {
                "ok"
            };
            action_tool(action, format!("subagent-action-{index}"), action_status)
        })
        .collect::<Vec<_>>();
    let error = child.error.clone();
    let output = child.output.clone();
    let status_label = subagent_status_word(&status);
    let open = RwSignal::new(false);
    view! {
        <details class=class on:toggle=move |event: web_sys::Event| open.set(details_is_open(&event))>
            <summary>
                <span
                    class=if failed {
                        "tool-call-ic is-agent is-error"
                    } else if running {
                        "tool-call-ic is-agent is-running"
                    } else {
                        "tool-call-ic is-agent"
                    }
                    aria-label=status_label
                >
                    {failed
                        .then(|| view! { <XIcon /> })}
                    {running
                        .then(|| view! { <SpinnerIcon /> })}
                    {(!failed && !running)
                        .then(|| view! { <AgentIcon /> })}
                </span>
                <span class="tool-call-name">{agent}</span>
                <span class="tool-call-arg">{task}</span>
                <span class="subagent-state">{meta}</span>
                {has_detail
                    .then(|| {
                        view! {
                            <span class="tool-call-chev">
                                <ChevronDownIcon />
                            </span>
                        }
                    })}
            </summary>
            {move || {
                if !has_detail || !open.get() {
                    return None;
                }
                Some(
                    view! {
                        <div class="tool-call-agent-body">
                            {error
                                .clone()
                                .map(|text| {
                                    view! {
                                        <div class="tool-call-agent-text subagent-error">{text}</div>
                                    }
                                })}
                            {output
                                .clone()
                                .map(|text| {
                                    view! { <div class="tool-call-agent-text">{text}</div> }
                                })}
                            {actions_head
                                .clone()
                                .map(|text| {
                                    view! { <div class="subagent-actions-head">{text}</div> }
                                })}
                            {(!action_rows.is_empty())
                                .then(|| {
                                    view! {
                                        <div class="tool-sub">
                                            {action_rows
                                                .iter()
                                                .cloned()
                                                .map(|action| view! { <ToolRow tool=action /> })
                                                .collect_view()}
                                        </div>
                                    }
                                })}
                        </div>
                    }
                    .into_any(),
                )
            }}
        </details>
    }
    .into_any()
}

#[component]
pub fn ToolRow(tool: ChatTool) -> AnyView {
    let subagents = subagent_details(&tool);
    let is_subagent = tool.name == "subagent" || subagents.is_some();
    let children = subagents
        .as_ref()
        .map(|details| details.subagents.clone())
        .unwrap_or_default();
    let children_running = children
        .iter()
        .any(|child| child.status == "running" || child.status == "queued");
    let running = tool.status == "running" || (is_subagent && children_running);
    let failed = tool.status == "error"
        || tool.error.is_some()
        || subagents
            .as_ref()
            .is_some_and(|details| details.error.is_some() && details.subagents.is_empty());
    let has_detail = if is_subagent {
        !children.is_empty()
            || tool.result.is_some()
            || tool.error.is_some()
            || subagents
                .as_ref()
                .and_then(|details| details.error.as_deref())
                .is_some()
    } else {
        tool.result.is_some() || tool.error.is_some()
    };
    let class = if failed {
        if is_subagent {
            "tool-call is-error is-agent"
        } else {
            "tool-call is-error"
        }
    } else if running {
        if is_subagent {
            "tool-call is-agent"
        } else {
            "tool-call"
        }
    } else if is_subagent {
        "tool-call is-ok is-agent"
    } else {
        "tool-call is-ok"
    };
    let detail = tool
        .result
        .clone()
        .or(tool.error.clone())
        .unwrap_or_default();
    let name = tool.name.clone();
    let arg = if is_subagent && !children.is_empty() {
        subagent_summary(&children)
    } else {
        tool.arg.clone()
    };
    let subagent_error = subagents
        .as_ref()
        .and_then(|details| details.error.clone())
        .or_else(|| tool.error.clone());
    let show_subagent = is_subagent;
    let subagent_text = show_subagent
        .then(|| {
            subagent_error.or_else(|| {
                if children.is_empty() {
                    Some(detail.clone()).filter(|text| !text.trim().is_empty())
                } else {
                    None
                }
            })
        })
        .flatten();
    let generic_detail = (!show_subagent)
        .then(|| Some(detail.clone()).filter(|text| !text.trim().is_empty()))
        .flatten();
    let subagent_children = children.clone();
    let open = RwSignal::new(false);
    view! {
        <details class=class on:toggle=move |event: web_sys::Event| open.set(details_is_open(&event))>
            <summary>
                {if show_subagent {
                    if failed {
                        view! {
                            <span class="tool-call-ic is-agent is-error" aria-label=move || tr("Failed")>
                                <XIcon />
                            </span>
                        }
                            .into_any()
                    } else if running {
                        view! {
                            <span class="tool-call-ic is-agent is-running" aria-label=move || tr("Running")>
                                <SpinnerIcon />
                            </span>
                        }
                            .into_any()
                    } else {
                        view! {
                            <span class="tool-call-ic is-agent" aria-label=move || tr("Finished")>
                                <AgentIcon />
                            </span>
                        }
                            .into_any()
                    }
                } else if failed {
                    view! {
                        <span class="tool-call-ic is-error" aria-label=move || tr("Failed")>
                            <XIcon />
                        </span>
                    }
                        .into_any()
                } else if running {
                    view! {
                        <span class="tool-call-ic is-running" aria-label=move || tr("Running")>
                            <SpinnerIcon />
                        </span>
                    }
                        .into_any()
                } else {
                    ().into_any()
                }}
                <span class="tool-call-name">{name}</span>
                <span class="tool-call-arg">{arg}</span>
                {has_detail
                    .then(|| {
                        view! {
                            <span class="tool-call-chev">
                                <ChevronDownIcon />
                            </span>
                        }
                    })}
            </summary>
            {move || {
                if !has_detail || !open.get() {
                    return None;
                }
                if show_subagent {
                    return Some(
                        view! {
                            <div class="tool-call-agent-body">
                                {subagent_text
                                    .clone()
                                    .map(|text| {
                                        view! { <div class="tool-call-agent-text">{text}</div> }
                                    })}
                                {(!subagent_children.is_empty())
                                    .then(|| {
                                        view! {
                                            <div class="tool-sub">
                                                {subagent_children
                                                    .iter()
                                                    .cloned()
                                                    .map(|child| view! { <SubagentRow child=child /> })
                                                    .collect_view()}
                                            </div>
                                        }
                                    })}
                            </div>
                        }
                        .into_any(),
                    );
                }
                generic_detail
                    .clone()
                    .map(|text| view! { <div class="tool-call-body">{text}</div> }.into_any())
            }}
        </details>
    }
    .into_any()
}

/// The voice a new chat speaks with: shown only when there is a choice.
#[component]
pub fn PersonaPicker(
    choices: Signal<Vec<PersonaChoice>>,
    active: Signal<Option<String>>,
    on_select: Callback<String>,
) -> impl IntoView {
    view! {
        <div class="persona-picker" id="personaPicker" hidden=move || choices.get().len() < 2>
            <span class="persona-picker-label">{move || tr("Speak with")}</span>
            <div class="persona-chips">
                <For each=move || choices.get() key=|choice| choice.id.clone() let:choice>
                    {
                        let id = choice.id.clone();
                        let initial = choice
                            .name
                            .trim()
                            .chars()
                            .next()
                            .map(|letter| letter.to_uppercase().to_string())
                            .unwrap_or_else(|| "?".to_owned());
                        let name = choice.name.clone();
                        let picked = id.clone();
                        let is_active = Signal::derive(move || {
                            active.get().as_deref() == Some(id.as_str())
                        });
                        view! {
                            <button
                                class=move || {
                                    if is_active.get() {
                                        "persona-chip is-active"
                                    } else {
                                        "persona-chip"
                                    }
                                }
                                type="button"
                                aria-pressed=move || is_active.get().to_string()
                                on:click=move |_| on_select.run(picked.clone())
                            >
                                <span class="persona-chip-dot" aria-hidden="true">
                                    {initial}
                                </span>
                                <span class="persona-chip-name">{name}</span>
                            </button>
                        }
                    }
                </For>
            </div>
        </div>
    }
}

#[component]
pub fn Typing(#[prop(into)] assistant_name: Signal<String>) -> impl IntoView {
    view! {
        <div class="typing" id="typing" role="status" aria-live="polite">
            <span class="msg-avatar" aria-hidden="true">
                <IcarusMark />
            </span>
            <span class="typing-label">
                {move || trp("{name} is typing", &[("name", &assistant_name.get())])}
            </span>
            <span class="dots" aria-hidden="true">
                <i></i>
                <i></i>
                <i></i>
            </span>
        </div>
    }
}

/// The stream does not arrive as one text: thinking and tool calls are folded
/// into one assistant message. The text accumulated before tool_start is a comment
/// on the tool, so it moves into thinking.
pub fn apply_stream_event(messages: &mut Vec<ChatMessage>, event: StreamEvent) {
    if messages.last().map(|message| message.role.as_str()) != Some("assistant") {
        messages.push(crate::chat_api::assistant_message());
    }
    let Some(message) = messages.last_mut() else {
        return;
    };
    match event {
        StreamEvent::Delta { text } => message.text.push_str(&text),
        StreamEvent::ThinkingDelta { text } => {
            message.thinking = Some(match message.thinking.take() {
                Some(thinking) => thinking + &text,
                None => text,
            });
        }
        StreamEvent::ToolStart { id, name, arg } => {
            let thinking = [
                message.thinking.take(),
                Some(std::mem::take(&mut message.text)),
            ]
            .into_iter()
            .flatten()
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
            message.thinking = if thinking.is_empty() {
                None
            } else {
                Some(thinking)
            };
            message.tools.push(ChatTool {
                id,
                name,
                arg,
                status: "running".to_owned(),
                result: None,
                error: None,
                details: None,
            });
        }
        StreamEvent::ToolUpdate {
            id,
            result,
            details,
        } => {
            if let Some(tool) = message.tools.iter_mut().find(|tool| tool.id == id) {
                if let Some(result) = result {
                    tool.result = Some(result);
                }
                if let Some(details) = details {
                    tool.details = Some(details);
                }
            }
        }
        StreamEvent::ToolEnd {
            id,
            result,
            is_error,
            details,
        } => {
            if let Some(tool) = message.tools.iter_mut().find(|tool| tool.id == id) {
                tool.status = if is_error { "error" } else { "ok" }.to_owned();
                tool.result = if is_error { None } else { Some(result) };
                tool.error = if is_error { Some(tr("error")) } else { None };
                if let Some(details) = details {
                    tool.details = Some(details);
                }
            }
        }
        StreamEvent::Stopped => message.stopped = true,
        StreamEvent::Done | StreamEvent::Error { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::apply_stream_event;
    use crate::chat_api::StreamEvent;
    use icarus_core::{ChatMessage, ChatTool};

    fn assistant() -> ChatMessage {
        ChatMessage {
            role: "assistant".to_owned(),
            text: String::new(),
            ts: 0,
            thinking: None,
            thinking_seconds: None,
            tools: Vec::new(),
            attachments: Vec::new(),
            error: None,
            command: None,
            stopped: false,
        }
    }

    #[test]
    fn a_stopped_event_marks_the_partial_answer() {
        let mut messages = vec![assistant()];
        apply_stream_event(
            &mut messages,
            StreamEvent::Delta {
                text: "half".to_owned(),
            },
        );
        apply_stream_event(&mut messages, StreamEvent::Stopped);
        assert_eq!(messages[0].text, "half");
        assert!(messages[0].stopped);
    }

    #[test]
    fn deltas_are_appended() {
        let mut messages = vec![assistant()];
        apply_stream_event(
            &mut messages,
            StreamEvent::Delta {
                text: "a".to_owned(),
            },
        );
        apply_stream_event(
            &mut messages,
            StreamEvent::Delta {
                text: "b".to_owned(),
            },
        );
        assert_eq!(messages[0].text, "ab");
    }

    #[test]
    fn thinking_deltas_accumulate() {
        let mut messages = vec![assistant()];
        apply_stream_event(
            &mut messages,
            StreamEvent::ThinkingDelta {
                text: "hmm".to_owned(),
            },
        );
        assert_eq!(messages[0].thinking.as_deref(), Some("hmm"));
    }

    #[test]
    fn text_before_a_tool_becomes_thinking() {
        let mut messages = vec![assistant()];
        apply_stream_event(
            &mut messages,
            StreamEvent::Delta {
                text: "looking".to_owned(),
            },
        );
        apply_stream_event(
            &mut messages,
            StreamEvent::ToolStart {
                id: "1".to_owned(),
                name: "bash".to_owned(),
                arg: "ls".to_owned(),
            },
        );
        assert_eq!(messages[0].text, "");
        assert_eq!(messages[0].thinking.as_deref(), Some("looking"));
        assert_eq!(messages[0].tools.len(), 1);
        assert_eq!(messages[0].tools[0].status, "running");
    }

    #[test]
    fn a_tool_end_marks_the_result() {
        let mut messages = vec![assistant()];
        messages[0].tools.push(ChatTool {
            id: "1".to_owned(),
            name: "bash".to_owned(),
            arg: "ls".to_owned(),
            status: "running".to_owned(),
            result: None,
            error: None,
            details: None,
        });
        apply_stream_event(
            &mut messages,
            StreamEvent::ToolEnd {
                id: "1".to_owned(),
                result: "ok".to_owned(),
                is_error: false,
                details: None,
            },
        );
        assert_eq!(messages[0].tools[0].status, "ok");
        assert_eq!(messages[0].tools[0].result.as_deref(), Some("ok"));

        apply_stream_event(
            &mut messages,
            StreamEvent::ToolEnd {
                id: "1".to_owned(),
                result: "boom".to_owned(),
                is_error: true,
                details: None,
            },
        );
        assert_eq!(messages[0].tools[0].status, "error");
        assert!(messages[0].tools[0].error.is_some());
        assert!(messages[0].tools[0].result.is_none());
    }

    #[test]
    fn live_subagent_updates_replace_the_trace_snapshot() {
        let mut messages = vec![assistant()];
        apply_stream_event(
            &mut messages,
            StreamEvent::ToolStart {
                id: "sub".to_owned(),
                name: "subagent".to_owned(),
                arg: "tasks".to_owned(),
            },
        );
        apply_stream_event(
            &mut messages,
            StreamEvent::ToolUpdate {
                id: "sub".to_owned(),
                result: None,
                details: Some(serde_json::json!({
                    "subagents": [
                        {"index": 0, "agent": "scout", "task": "read", "status": "running", "activity": "read: a.txt"}
                    ]
                })),
            },
        );
        let details = super::subagent_details(&messages[0].tools[0]).unwrap();
        assert_eq!(details.subagents.len(), 1);
        assert_eq!(details.subagents[0].status, "running");
        assert_eq!(
            details.subagents[0].activity.as_deref(),
            Some("read: a.txt")
        );

        apply_stream_event(
            &mut messages,
            StreamEvent::ToolUpdate {
                id: "sub".to_owned(),
                result: None,
                details: Some(serde_json::json!({
                    "subagents": [
                        {"index": 0, "agent": "scout", "task": "read", "status": "ok", "output": "done", "ms": 1200}
                    ]
                })),
            },
        );
        let details = super::subagent_details(&messages[0].tools[0]).unwrap();
        assert_eq!(details.subagents[0].status, "ok");
        assert_eq!(details.subagents[0].output.as_deref(), Some("done"));
        assert_eq!(details.subagents[0].ms, Some(1200));
    }

    #[test]
    fn subagent_summary_counts_statuses_and_parses_details() {
        let details: super::SubagentDetails = serde_json::from_value(serde_json::json!({
            "subagents": [
                {"agent": "scout", "task": "a", "status": "ok"},
                {"agent": "checker", "task": "b", "status": "running"},
                {"agent": "worker", "task": "c", "status": "queued"},
                {"agent": "worker", "task": "d", "status": "error", "error": "boom"}
            ],
            "total": 4
        }))
        .unwrap();
        assert_eq!(details.subagents.len(), 4);
        let summary = super::subagent_summary(&details.subagents);
        assert!(summary.contains("1"), "{summary}");
        assert!(summary.contains("4"), "{summary}");
    }
}

fn chat_images(messages: &[ChatMessage]) -> Vec<ChatAttachment> {
    let mut images = Vec::new();
    for message in messages {
        for attachment in &message.attachments {
            if attachment.kind == "image" {
                images.push(attachment.clone());
            }
        }
        if message.role == "user" {
            continue;
        }
        for (target, alt) in markdown::local_images(&message.text) {
            let name = if alt.trim().is_empty() {
                markdown::file_name_of(&target)
            } else {
                alt.trim().to_owned()
            };
            images.push(ChatAttachment {
                id: format!("local:{target}"),
                kind: "image".to_owned(),
                name,
                size: 0,
                mime: String::new(),
                url: format!(
                    "/api/chat/image?path={}",
                    markdown::percent_encode(target.as_bytes())
                ),
            });
        }
    }
    images
}

/// One conversation, rendered whole: the feed, the composer, the persona picker and the stream.
///
/// The main screen and a plugin's own page mount this same component. `side` only narrows the
/// column — the interface, the state and the transport are one implementation.
/// The per-chat signals the live follow loop updates.
#[derive(Clone, Copy)]
struct ChatSignals {
    messages: RwSignal<Vec<ChatMessage>>,
    queue: RwSignal<Vec<QueuedMessage>>,
    stopping: RwSignal<bool>,
    pending_chat_id: RwSignal<Option<String>>,
    is_private: RwSignal<bool>,
    feed_generation: RwSignal<u64>,
    loaded_chat: RwSignal<Option<String>>,
    loading: RwSignal<bool>,
}

/// Fetch the chat's state and follow its live turn until the chat is idle. A turn that ends
/// starts the next queued message, so the loop picks the new turn up instead of stopping early.
async fn follow_chat(
    id: String,
    alive: Alive,
    active_ref: RwSignal<Option<String>>,
    signals: ChatSignals,
    on_changed: Callback<()>,
) -> Result<(), String> {
    let ChatSignals {
        messages,
        queue,
        stopping,
        pending_chat_id,
        is_private,
        feed_generation,
        loaded_chat,
        loading,
    } = signals;
    loop {
        if !alive.is_alive() || active_ref.get_untracked().as_deref() != Some(id.as_str()) {
            return Ok(());
        }
        let detail = chat_api::get_chat(&id).await?;
        if !alive.is_alive() || active_ref.get_untracked().as_deref() != Some(id.as_str()) {
            return Ok(());
        }
        let switched = loaded_chat.with_untracked(|loaded| loaded.as_deref() != Some(id.as_str()));
        if switched {
            loaded_chat.set(Some(id.clone()));
            feed_generation.update(|value| *value += 1);
        }
        loading.set(false);
        messages.set(detail.messages);
        queue.set(detail.queue);
        stopping.set(detail.stopping);
        is_private.set(detail.private);
        if detail.working {
            pending_chat_id.set(Some(id.clone()));
            let stream_alive = alive.clone();
            let current = id.clone();
            let result = chat_api::stream_events(&id, move |event| {
                if !stream_alive.is_alive()
                    || active_ref.get_untracked().as_deref() != Some(current.as_str())
                {
                    return;
                }
                messages.update(|list| apply_stream_event(list, event));
            })
            .await;
            if !alive.is_alive() || active_ref.get_untracked().as_deref() != Some(id.as_str()) {
                return Ok(());
            }
            if let Err(cause) = result {
                pending_chat_id.update(|pending| {
                    if pending.as_deref() == Some(id.as_str()) {
                        *pending = None;
                    }
                });
                return Err(cause);
            }
            continue;
        }
        pending_chat_id.update(|pending| {
            if pending.as_deref() == Some(id.as_str()) {
                *pending = None;
            }
        });
        let _ = chat_api::mark_chat_read(&id).await;
        on_changed.run(());
        return Ok(());
    }
}

#[component]
pub fn Conversation(
    /// The conversation to show; `None` is the "new chat" screen.
    chat_id: Signal<Option<String>>,
    /// A chat was created, a turn settled or a title changed: the panel refreshes its lists.
    on_changed: Callback<()>,
    /// The id of a chat the composer just created: the main screen opens it; a side column
    /// already knows its chat and passes nothing.
    #[prop(optional)]
    on_created: Option<Callback<String>>,
    /// A narrow column beside an object instead of the main screen.
    #[prop(optional)]
    side: bool,
    /// A viewer reads the history but cannot write: the composer is hidden.
    #[prop(optional)]
    read_only: Option<Signal<bool>>,
    /// The new-chat screen was opened to start a private conversation.
    #[prop(optional)]
    private_new: Option<Signal<bool>>,
    /// Whether the conversation is currently shown; a hidden composer has no layout to
    /// measure, so its height is computed again once it becomes visible.
    #[prop(optional)]
    visible: Option<Signal<bool>>,
    /// Bumped by the bulletin when a turn starts in some chat: if it is the open chat and this
    /// view is not already streaming it, the view reloads and joins the live turn.
    #[prop(optional)]
    wake: Option<Signal<Option<(u32, String)>>>,
) -> impl IntoView {
    let read_only = read_only.unwrap_or_else(|| Signal::derive(|| false));
    let private_new = private_new.unwrap_or_else(|| Signal::derive(|| false));
    let visible = visible.unwrap_or_else(|| Signal::derive(|| true));
    let wake = wake.unwrap_or_else(|| Signal::derive(|| None));
    let is_private = RwSignal::new(false);
    let private_signal = Signal::derive(move || is_private.get());
    let messages = RwSignal::new(Vec::<ChatMessage>::new());
    let feed_generation = RwSignal::new(0u64);
    let loaded_chat = RwSignal::new(None::<String>);
    let loading = RwSignal::new(false);
    let load_failed = RwSignal::new(false);
    let draft = RwSignal::new(String::new());
    let drafts = RwSignal::new(Vec::<DraftAttachment>::new());
    let pending_chat_id = RwSignal::new(None::<String>);
    let queue = RwSignal::new(Vec::<QueuedMessage>::new());
    let stopping = RwSignal::new(false);
    let requesting = RwSignal::new(false);
    let notice = RwSignal::new(None::<String>);
    let uploading = RwSignal::new(false);
    let persona_picker = RwSignal::new(None::<chat_api::PersonaPicker>);
    let persona_choice = RwSignal::new(None::<String>);
    let error = RwSignal::new(None::<String>);
    let dragging = RwSignal::new(false);
    let lightbox = RwSignal::new(None::<(Vec<ChatAttachment>, usize)>);
    let thread_ref = NodeRef::<leptos::html::Section>::new();
    let textarea_ref = NodeRef::<leptos::html::Textarea>::new();
    let active_ref = RwSignal::new(None::<String>);
    let load_ref = RwSignal::new(0u64);
    let wake_ref = RwSignal::new(0u32);
    let following = RwSignal::new(false);
    // The conversation may unmount while a request or a turn is still running.
    let alive = Alive::new();
    {
        let alive = alive.clone();
        on_cleanup(move || alive.dispose());
    }

    let welcome = Memo::new(move |_| messages.get().is_empty() && !load_failed.get());
    let blocked = Memo::new(move |_| uploading.get() || requesting.get());
    let typing = Memo::new(move |_| {
        pending_chat_id.get().is_some() && pending_chat_id.get() == chat_id.get()
    });
    let working = Memo::new(move |_| {
        pending_chat_id.get().is_some() && pending_chat_id.get() == chat_id.get()
    });
    let active_persona = Memo::new(move |_| {
        let data = persona_picker.get();
        if chat_id.get().is_none() {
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

    // The URL (or the owner of a side column) names the open chat; a chat created by the
    // composer is already in memory, so it marks itself open before asking to navigate and
    // this effect leaves its stream alone.
    let alive_load = alive.clone();
    Effect::new(move |_| {
        let Some(id) = chat_id.get() else {
            active_ref.set(None);
            loaded_chat.set(None);
            loading.set(false);
            load_failed.set(false);
            load_ref.update(|value| *value += 1);
            messages.set(Vec::new());
            draft.set(String::new());
            drafts.set(Vec::new());
            queue.set(Vec::new());
            stopping.set(false);
            pending_chat_id.set(None);
            requesting.set(false);
            uploading.set(false);
            notice.set(None);
            error.set(None);
            is_private.set(private_new.get());
            following.set(false);
            return;
        };
        if active_ref.get_untracked().as_deref() == Some(id.as_str()) {
            return;
        }
        active_ref.set(Some(id.clone()));
        is_private.set(false);
        loading.set(true);
        load_failed.set(false);
        loaded_chat.set(None);
        messages.set(Vec::new());
        let request = load_ref.get_untracked() + 1;
        load_ref.set(request);
        pending_chat_id.set(None);
        queue.set(Vec::new());
        stopping.set(false);
        requesting.set(false);
        uploading.set(false);
        notice.set(None);
        error.set(None);
        let alive = alive_load.clone();
        following.set(true);
        leptos::task::spawn_local(async move {
            match follow_chat(
                id.clone(),
                alive.clone(),
                active_ref,
                ChatSignals {
                    messages,
                    queue,
                    stopping,
                    pending_chat_id,
                    is_private,
                    feed_generation,
                    loaded_chat,
                    loading,
                },
                on_changed,
            )
            .await
            {
                Ok(()) => {}
                Err(cause) => {
                    if alive.is_alive()
                        && load_ref.get_untracked() == request
                        && active_ref.get_untracked().as_deref() == Some(id.as_str())
                    {
                        loading.set(false);
                        load_failed.set(true);
                        error.set(Some(cause));
                    }
                }
            }
            if alive.is_alive() {
                following.set(false);
            }
        });
    });

    // A turn started in the open chat from another tab or channel: follow it from the start,
    // as if the chat had just been opened while working.
    let alive_wake = alive.clone();
    Effect::new(move |_| {
        let Some((tick, id)) = wake.get() else {
            return;
        };
        if wake_ref.get_untracked() == tick {
            return;
        }
        wake_ref.set(tick);
        if chat_id.get_untracked().as_deref() != Some(id.as_str())
            || active_ref.get_untracked().as_deref() != Some(id.as_str())
            || following.get_untracked()
            || pending_chat_id.get_untracked().is_some()
        {
            return;
        }
        let request = load_ref.get_untracked() + 1;
        load_ref.set(request);
        let alive = alive_wake.clone();
        following.set(true);
        leptos::task::spawn_local(async move {
            match follow_chat(
                id.clone(),
                alive.clone(),
                active_ref,
                ChatSignals {
                    messages,
                    queue,
                    stopping,
                    pending_chat_id,
                    is_private,
                    feed_generation,
                    loaded_chat,
                    loading,
                },
                on_changed,
            )
            .await
            {
                Ok(()) => {}
                Err(cause) => {
                    if alive.is_alive()
                        && load_ref.get_untracked() == request
                        && active_ref.get_untracked().as_deref() == Some(id.as_str())
                    {
                        loading.set(false);
                        error.set(Some(cause));
                    }
                }
            }
            if alive.is_alive() {
                following.set(false);
            }
        });
    });

    // The persona picker belongs to the chat: the plugin resolves its default and remembers the
    // chosen one. A switched-off plugin answers 404, and the chat keeps the product's own name.
    let alive_persona = alive.clone();
    Effect::new(move |_| {
        let chat = chat_id.get();
        persona_choice.set(None);
        let alive = alive_persona.clone();
        leptos::task::spawn_local(async move {
            let picker = chat_api::persona_picker(chat.as_deref()).await;
            if !alive.is_alive() {
                return;
            }
            match picker {
                Ok(picker) => persona_picker.set(Some(picker)),
                Err(_) => persona_picker.set(None),
            }
        });
    });

    // The composer grows with its text, up to eight lines.
    Effect::new(move |_| {
        let _ = draft.get();
        let _ = chat_id.get();
        let _ = visible.get();
        if let Some(textarea) = textarea_ref.get() {
            if textarea.client_width() == 0 {
                return;
            }
            let style = web_sys::HtmlElement::style(&textarea);
            let _ = style.set_property("height", "auto");
            let height = textarea.scroll_height().min(168);
            let _ = style.set_property("height", &format!("{height}px"));
        }
    });

    // The feed follows the last message. `content-visibility: auto` materialises messages
    // near the viewport a few frames later, so keep pinning to the bottom until the height
    // stops changing instead of stopping after one estimated layout.
    Effect::new(move |_| {
        let _ = chat_id.get();
        let _ = messages.get();
        let _ = pending_chat_id.get();
        scroll_thread_to_bottom(thread_ref, 8);
    });

    // The image viewer owns the keyboard while it is open.
    let alive_lightbox = alive.clone();
    Effect::new(move |_| {
        if lightbox.get().is_none() {
            return;
        }
        let key_alive = alive_lightbox.clone();
        let key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(
            move |event: web_sys::KeyboardEvent| {
                if !key_alive.is_alive() {
                    return;
                }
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
        let document = crate::js::document();
        let _ = document.add_event_listener_with_callback("keydown", key.as_ref().unchecked_ref());
        key.forget();
    });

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
        if read_only.get_untracked() {
            return;
        }
        if let Some(transfer) = event.data_transfer() {
            if crate::js::types_include(&transfer, "Files") {
                event.prevent_default();
                dragging.set(true);
            }
        }
    };
    let handle_drag_leave = move |event: web_sys::DragEvent| {
        if crate::js::related_target_inside(&event) {
            return;
        }
        dragging.set(false);
    };
    let handle_drop = move |event: web_sys::DragEvent| {
        if read_only.get_untracked() {
            return;
        }
        let Some(transfer) = event.data_transfer() else {
            return;
        };
        if !crate::js::types_include(&transfer, "Files") {
            return;
        };
        event.prevent_default();
        dragging.set(false);
        if let Some(files) = transfer.files() {
            add_files(crate::js::file_list_to_vec(&files));
        }
    };

    let open_image = move |attachment: ChatAttachment| {
        let images = chat_images(&messages.get_untracked());
        let index = images
            .iter()
            .position(|item| item.id == attachment.id)
            .unwrap_or(0);
        lightbox.set(Some((images, index)));
    };
    let open_local_image = move |path: String, _name: String| {
        let images = chat_images(&messages.get_untracked());
        let id = format!("local:{path}");
        let index = images.iter().position(|item| item.id == id).unwrap_or(0);
        lightbox.set(Some((images, index)));
    };

    let alive_select = alive.clone();
    let select_persona = Callback::new(move |id: String| {
        if let Some(chat) = chat_id.get_untracked() {
            let bind_id = id.clone();
            let alive = alive_select.clone();
            leptos::task::spawn_local(async move {
                if let Err(cause) = chat_api::bind_persona(&chat, &bind_id).await {
                    if alive.is_alive() {
                        error.set(Some(cause));
                    }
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
    });

    let alive_send = alive.clone();
    let send = Callback::new(move |raw: Option<String>| {
        if read_only.get_untracked() {
            return;
        }
        let text = raw
            .unwrap_or_else(|| draft.get_untracked())
            .trim()
            .to_owned();
        let initial_drafts = drafts.get_untracked();
        let slash = text.starts_with('/') && initial_drafts.is_empty();
        if !slash && (blocked.get_untracked() || stopping.get_untracked()) {
            return;
        }
        if text.is_empty() && initial_drafts.is_empty() {
            return;
        }
        let origin_active = active_ref.get_untracked();
        requesting.set(true);
        notice.set(None);
        let alive = alive_send.clone();
        leptos::task::spawn_local(async move {
            if !alive.is_alive() || active_ref.get_untracked() != origin_active {
                return;
            }
            error.set(None);
            if slash {
                let existing = chat_id.get_untracked();
                match chat_api::run_command(existing.as_deref(), &text).await {
                    Ok(response) if response.handled => {
                        if !alive.is_alive() {
                            return;
                        }
                        if active_ref.get_untracked().as_deref() == existing.as_deref() {
                            draft.set(String::new());
                            let ts = crate::js::now_millis();
                            if response.cleared {
                                messages.update(|list| {
                                    list.push(ChatMessage {
                                        role: "divider".to_owned(),
                                        text: "clear".to_owned(),
                                        ts,
                                        thinking: None,
                                        thinking_seconds: None,
                                        tools: Vec::new(),
                                        attachments: Vec::new(),
                                        error: None,
                                        command: None,
                                        stopped: false,
                                    })
                                });
                            } else {
                                let name = text
                                    .split_whitespace()
                                    .next()
                                    .unwrap_or("/command")
                                    .to_owned();
                                let failed = response.failed;
                                messages.update(|list| {
                                    list.push(ChatMessage {
                                        role: "command".to_owned(),
                                        text: response.text.clone(),
                                        ts,
                                        thinking: None,
                                        thinking_seconds: None,
                                        tools: Vec::new(),
                                        attachments: Vec::new(),
                                        error: failed.then(String::new),
                                        command: Some(name),
                                        stopped: false,
                                    })
                                });
                            }
                            if let Some(textarea) = textarea_ref.get() {
                                let _ = textarea.focus();
                            }
                            on_changed.run(());
                        }
                        requesting.set(false);
                        return;
                    }
                    Ok(_) => {}
                    Err(cause) => {
                        if alive.is_alive() {
                            error.set(Some(cause));
                        }
                        requesting.set(false);
                        return;
                    }
                }
            }
            let mut chat = chat_id.get_untracked();
            if chat.is_none() {
                let source = if text.is_empty() {
                    initial_drafts
                        .first()
                        .map(|draft| draft.file.name())
                        .unwrap_or_else(|| tr("Attachment"))
                } else {
                    text.clone()
                };
                let title = chat_api::make_title(&source);
                let chosen = persona_choice.get_untracked().or_else(|| {
                    persona_picker
                        .get_untracked()
                        .and_then(|data| data.active.map(|persona| persona.id))
                });
                let created = chat_api::create_chat(&title, is_private.get_untracked()).await;
                if !alive.is_alive() || active_ref.get_untracked() != origin_active {
                    return;
                }
                match created {
                    Ok(created) => {
                        if let Some(persona) = chosen {
                            let _ = chat_api::bind_persona(&created.id, &persona).await;
                            if !alive.is_alive() || active_ref.get_untracked() != origin_active {
                                return;
                            }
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
                        active_ref.set(Some(created.id.clone()));
                        loaded_chat.set(Some(created.id.clone()));
                        loading.set(false);
                        feed_generation.update(|value| *value += 1);
                        chat = Some(created.id.clone());
                        messages.set(Vec::new());
                        if let Some(on_created) = on_created {
                            on_created.run(created.id.clone());
                        }
                        on_changed.run(());
                    }
                    Err(cause) => {
                        if active_ref.get_untracked() == origin_active {
                            requesting.set(false);
                            error.set(Some(cause));
                        }
                        return;
                    }
                }
            }
            let Some(id) = chat else {
                if active_ref.get_untracked() == origin_active {
                    requesting.set(false);
                }
                return;
            };

            let mut uploaded: Vec<ChatAttachment> = Vec::new();
            if !initial_drafts.is_empty() {
                uploading.set(true);
                let files: Vec<web_sys::File> = initial_drafts
                    .iter()
                    .map(|draft| draft.file.clone())
                    .collect();
                let result = chat_api::upload_attachments(&id, &files).await;
                if !alive.is_alive() || active_ref.get_untracked().as_deref() != Some(id.as_str()) {
                    return;
                }
                uploading.set(false);
                match result {
                    Ok(list) => uploaded = list,
                    Err(cause) => {
                        if active_ref.get_untracked().as_deref() == Some(id.as_str()) {
                            requesting.set(false);
                            error.set(Some(cause));
                        }
                        return;
                    }
                }
            }
            if !alive.is_alive() || active_ref.get_untracked().as_deref() != Some(id.as_str()) {
                return;
            }

            for item in &initial_drafts {
                let _ = web_sys::Url::revoke_object_url(&item.url);
            }
            drafts.set(Vec::new());
            draft.set(String::new());
            let optimistic_ts = crate::js::now_millis();
            messages.update(|list| {
                list.push(ChatMessage {
                    role: "user".to_owned(),
                    text: text.clone(),
                    ts: optimistic_ts,
                    thinking: None,
                    thinking_seconds: None,
                    tools: Vec::new(),
                    attachments: uploaded.clone(),
                    error: None,
                    command: None,
                    stopped: false,
                })
            });
            let had_active = pending_chat_id.get_untracked().as_deref() == Some(id.as_str());
            pending_chat_id.set(Some(id.clone()));
            on_changed.run(());
            crate::js::request_animation_frame(move || {
                if let Some(textarea) = textarea_ref.get() {
                    let _ = textarea.focus();
                }
            });

            let attachment_ids: Vec<String> = uploaded.iter().map(|item| item.id.clone()).collect();
            let streamed = std::rc::Rc::new(std::cell::Cell::new(false));
            let streamed_open = streamed.clone();
            let result = {
                let stream_id = id.clone();
                let stream_alive = alive.clone();
                let open_id = id.clone();
                let open_alive = alive.clone();
                chat_api::send_message(
                    &id,
                    &text,
                    &attachment_ids,
                    None,
                    move || {
                        if open_alive.is_alive()
                            && active_ref.get_untracked().as_deref() == Some(open_id.as_str())
                        {
                            requesting.set(false);
                        }
                        streamed_open.set(true);
                    },
                    move |event| {
                        if !stream_alive.is_alive()
                            || active_ref.get_untracked().as_deref() != Some(stream_id.as_str())
                        {
                            return;
                        }
                        messages.update(|list| apply_stream_event(list, event));
                    },
                )
                .await
            };
            if !alive.is_alive() || active_ref.get_untracked().as_deref() != Some(id.as_str()) {
                return;
            }
            match result {
                Ok(chat_api::SendOutcome::Queued(state)) => {
                    requesting.set(false);
                    messages.update(|list| {
                        if list.last().is_some_and(|message| {
                            message.role == "user" && message.ts == optimistic_ts
                        }) {
                            list.pop();
                        }
                    });
                    queue.set(state.queue);
                    stopping.set(state.stopping);
                    if !state.working && !had_active {
                        pending_chat_id.update(|pending| {
                            if pending.as_deref() == Some(id.as_str()) {
                                *pending = None;
                            }
                        });
                    }
                    if state.working && !had_active {
                        let follow_alive = alive.clone();
                        let follow_id = id.clone();
                        leptos::task::spawn_local(async move {
                            let _ = follow_chat(
                                follow_id,
                                follow_alive,
                                active_ref,
                                ChatSignals {
                                    messages,
                                    queue,
                                    stopping,
                                    pending_chat_id,
                                    is_private,
                                    feed_generation,
                                    loaded_chat,
                                    loading,
                                },
                                on_changed,
                            )
                            .await;
                        });
                    }
                    on_changed.run(());
                }
                Ok(chat_api::SendOutcome::Stream(failure)) => {
                    requesting.set(false);
                    let followed = follow_chat(
                        id.clone(),
                        alive.clone(),
                        active_ref,
                        ChatSignals {
                            messages,
                            queue,
                            stopping,
                            pending_chat_id,
                            is_private,
                            feed_generation,
                            loaded_chat,
                            loading,
                        },
                        on_changed,
                    )
                    .await;
                    if !alive.is_alive() {
                        return;
                    }
                    match followed {
                        Err(cause) => {
                            if active_ref.get_untracked().as_deref() == Some(id.as_str()) {
                                loading.set(false);
                                error.set(Some(cause));
                            }
                            on_changed.run(());
                        }
                        Ok(()) => {
                            if let Some(reason) = failure {
                                if active_ref.get_untracked().as_deref() == Some(id.as_str()) {
                                    let shown = messages
                                        .get_untracked()
                                        .iter()
                                        .any(|message| message.error.is_some());
                                    if !shown {
                                        error.set(Some(reason));
                                    }
                                }
                            }
                        }
                    }
                }
                Err(cause) => {
                    requesting.set(false);
                    if !streamed.get() {
                        messages.update(|list| {
                            if list.last().is_some_and(|message| {
                                message.role == "user" && message.ts == optimistic_ts
                            }) {
                                list.pop();
                            }
                        });
                        if !had_active {
                            pending_chat_id.update(|pending| {
                                if pending.as_deref() == Some(id.as_str()) {
                                    *pending = None;
                                }
                            });
                        }
                        if draft.get_untracked().is_empty() && !text.is_empty() {
                            draft.set(text.clone());
                        }
                    }
                    error.set(Some(cause));
                    on_changed.run(());
                }
            }
        });
    });

    let alive_stop = alive.clone();
    let stop = Callback::new(move |_: ()| {
        if stopping.get_untracked() {
            return;
        }
        let Some(id) = chat_id
            .get_untracked()
            .or_else(|| active_ref.get_untracked())
        else {
            return;
        };
        let alive = alive_stop.clone();
        stopping.set(true);
        notice.set(None);
        leptos::task::spawn_local(async move {
            let result = chat_api::stop_chat(&id).await;
            if !alive.is_alive() || active_ref.get_untracked().as_deref() != Some(id.as_str()) {
                return;
            }
            match result {
                Ok(outcome) => {
                    queue.set(outcome.state.queue);
                    stopping.set(outcome.state.stopping);
                    let base = if outcome.stopped {
                        tr("Reply stopped")
                    } else if outcome.dropped > 0 {
                        tr("Queue cleared")
                    } else {
                        tr("Nothing to stop")
                    };
                    let message = if outcome.dropped > 0 {
                        format!(
                            "{} · {}",
                            base,
                            trn(
                                "{count} queued message removed",
                                "{count} queued messages removed",
                                outcome.dropped,
                            )
                        )
                    } else {
                        base
                    };
                    notice.set(Some(message));
                    let active = pending_chat_id.get_untracked().as_deref() == Some(id.as_str());
                    if outcome.state.working && !active {
                        let follow_alive = alive.clone();
                        let follow_id = id.clone();
                        leptos::task::spawn_local(async move {
                            let _ = follow_chat(
                                follow_id,
                                follow_alive,
                                active_ref,
                                ChatSignals {
                                    messages,
                                    queue,
                                    stopping,
                                    pending_chat_id,
                                    is_private,
                                    feed_generation,
                                    loaded_chat,
                                    loading,
                                },
                                on_changed,
                            )
                            .await;
                        });
                    }
                    on_changed.run(());
                }
                Err(cause) => {
                    stopping.set(false);
                    notice.set(Some(format!(
                        "{}: {}",
                        tr("Could not stop the reply"),
                        cause
                    )));
                }
            }
        });
    });

    let alive_remove = alive.clone();
    let remove_queue = Callback::new(move |item_id: String| {
        let Some(id) = chat_id
            .get_untracked()
            .or_else(|| active_ref.get_untracked())
        else {
            return;
        };
        let alive = alive_remove.clone();
        leptos::task::spawn_local(async move {
            match chat_api::remove_queued(&id, &item_id).await {
                Ok(state) => {
                    if !alive.is_alive()
                        || active_ref.get_untracked().as_deref() != Some(id.as_str())
                    {
                        return;
                    }
                    queue.set(state.queue);
                    stopping.set(state.stopping);
                }
                Err(cause) => {
                    if alive.is_alive()
                        && active_ref.get_untracked().as_deref() == Some(id.as_str())
                    {
                        notice.set(Some(cause));
                    }
                }
            }
        });
    });

    let alive_now = alive.clone();
    let send_now = Callback::new(move |item_id: String| {
        let Some(id) = chat_id
            .get_untracked()
            .or_else(|| active_ref.get_untracked())
        else {
            return;
        };
        let alive = alive_now.clone();
        notice.set(None);
        leptos::task::spawn_local(async move {
            match chat_api::send_queued_now(&id, &item_id).await {
                Ok(state) => {
                    if !alive.is_alive()
                        || active_ref.get_untracked().as_deref() != Some(id.as_str())
                    {
                        return;
                    }
                    queue.set(state.queue);
                    stopping.set(state.stopping);
                    let active = pending_chat_id.get_untracked().as_deref() == Some(id.as_str());
                    if !active {
                        let follow_alive = alive.clone();
                        let follow_id = id.clone();
                        leptos::task::spawn_local(async move {
                            let _ = follow_chat(
                                follow_id,
                                follow_alive,
                                active_ref,
                                ChatSignals {
                                    messages,
                                    queue,
                                    stopping,
                                    pending_chat_id,
                                    is_private,
                                    feed_generation,
                                    loaded_chat,
                                    loading,
                                },
                                on_changed,
                            )
                            .await;
                        });
                    }
                    on_changed.run(());
                }
                Err(cause) => {
                    if alive.is_alive()
                        && active_ref.get_untracked().as_deref() == Some(id.as_str())
                    {
                        notice.set(Some(cause));
                    }
                }
            }
        });
    });

    let send_hero = send;
    let send_footer = send;

    let class = if side {
        "chat-col discuss-col"
    } else {
        "chat-col"
    };

    view! {
        <div
            class=class
            id=if side { "discussChat" } else { "chatCol" }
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
            {move || {
                is_private
                    .get()
                    .then(|| {
                        view! {
                            <div class="private-bar" role="status">
                                <div class="private-bar-inner">
                                    <LockIcon />
                                    <span class="private-bar-title">
                                        {move || tr("Private chat")}
                                    </span>
                                    <span class="private-bar-note">
                                        {move || tr("Files and memory are read-only")}
                                    </span>
                                </div>
                            </div>
                        }
                    })
            }}
            <section
                class="thread"
                id=if side { "discussThread" } else { "thread" }
                aria-label=move || tr("Conversation")
                node_ref=thread_ref
            >
                <div class="thread-inner">
                    {move || {
                        if loading.get() {
                            view! {
                                <div class="chat-skeleton" role="status" aria-live="polite">
                                    <span class="sr-only">{move || tr("Loading…")}</span>
                                    <div class="chat-skeleton-row">
                                        <span class="chat-skeleton-avatar" aria-hidden="true"></span>
                                        <div class="chat-skeleton-lines">
                                            <span class="chat-skeleton-line is-name"></span>
                                            <span class="chat-skeleton-line"></span>
                                            <span class="chat-skeleton-line is-short"></span>
                                        </div>
                                    </div>
                                    <div class="chat-skeleton-row is-user">
                                        <div class="chat-skeleton-lines is-user">
                                            <span class="chat-skeleton-line"></span>
                                            <span class="chat-skeleton-line is-short"></span>
                                        </div>
                                    </div>
                                    <div class="chat-skeleton-row">
                                        <span class="chat-skeleton-avatar" aria-hidden="true"></span>
                                        <div class="chat-skeleton-lines">
                                            <span class="chat-skeleton-line is-name"></span>
                                            <span class="chat-skeleton-line"></span>
                                            <span class="chat-skeleton-line"></span>
                                            <span class="chat-skeleton-line is-short"></span>
                                        </div>
                                    </div>
                                </div>
                            }
                                .into_any()
                        } else if welcome.get() {
                            view! {
                                <div class="welcome" id="welcome">
                                    <div class="welcome-mark">
                                        <IcarusMark />
                                    </div>
                                    <h2>{move || tr("How can I help today?")}</h2>
                                    {move || {
                                        (!read_only.get())
                                            .then(|| {
                                                view! {
                                                    <div class="hero-composer" id="heroComposer">
                                                        <Composer
                                                            value=Signal::derive(move || draft.get())
                                                            disabled=Signal::derive(move || blocked.get())
                                                            attachments=Signal::derive(move || drafts.get())
                                                            textarea_ref=textarea_ref
                                                            queue=Signal::derive(Vec::new)
                                                            working=Signal::derive(|| false)
                                                            stopping=Signal::derive(|| false)
                                                            notice=Signal::derive(|| None)
                                                            on_change=Callback::new(move |value| draft.set(value))
                                                            on_files=Callback::new(add_files)
                                                            on_remove_attachment=Callback::new(remove_draft)
                                                            on_send=Callback::new(move |_| send_hero.run(None))
                                                            on_stop=Callback::new(|_| {})
                                                            on_remove_queue=Callback::new(|_| {})
                                                            on_send_now=Callback::new(|_| {})
                                                            private=private_signal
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
                                                                            send.run(Some(title()));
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
                                                        choices=Signal::derive(move || persona_choices.get())
                                                        active=Signal::derive(move || {
                                                            active_persona.get().map(|persona| persona.id)
                                                        })
                                                        on_select=Callback::new(move |id| select_persona.run(id))
                                                    />
                                                }
                                            })
                                    }}
                                </div>
                            }
                                .into_any()
                        } else {
                            view! {
                                <div class="messages" id="messages">
                                    <For
                                        each=move || {
                                            let generation = feed_generation.get();
                                            messages.with(|list| {
                                                list.iter()
                                                    .enumerate()
                                                    .map(|(index, message)| MessageKey {
                                                        generation,
                                                        index,
                                                        role: message_role_key(&message.role),
                                                        ts: message.ts,
                                                    })
                                                    .collect::<Vec<_>>()
                                            })
                                        }
                                        key=|message_key| *message_key
                                        let:key
                                    >
                                        <MessageView
                                            index=key.index
                                            messages=messages
                                            assistant_name=assistant_name
                                            streaming=Signal::derive(move || typing.get())
                                            on_image_click=Callback::new(move |attachment: ChatAttachment| {
                                                open_image(attachment)
                                            })
                                            on_local_image_click=Callback::new(move |(path, name): (String, String)| {
                                                open_local_image(path, name)
                                            })
                                        />
                                    </For>
                                </div>
                                {(!side)
                                    .then(|| {
                                        view! {
                                            <McpAuthCard
                                                chat=Signal::derive(move || {
                                                    chat_id.get().unwrap_or_default()
                                                })
                                                active=Signal::derive(move || working.get())
                                            />
                                            <CredentialCard
                                                chat=Signal::derive(move || {
                                                    chat_id.get().unwrap_or_default()
                                                })
                                                active=Signal::derive(move || working.get())
                                            />
                                        }
                                    })}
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
                (!loading.get() && !load_failed.get() && !welcome.get() && !read_only.get())
                    .then(|| {
                        view! {
                            <Composer
                                value=Signal::derive(move || draft.get())
                                disabled=Signal::derive(move || blocked.get() || stopping.get())
                                attachments=Signal::derive(move || drafts.get())
                                textarea_ref=textarea_ref
                                queue=Signal::derive(move || queue.get())
                                working=Signal::derive(move || working.get())
                                stopping=Signal::derive(move || stopping.get())
                                notice=Signal::derive(move || notice.get())
                                on_change=Callback::new(move |value| draft.set(value))
                                on_files=Callback::new(add_files)
                                on_remove_attachment=Callback::new(remove_draft)
                                on_send=Callback::new(move |_| send_footer.run(None))
                                on_stop=stop
                                on_remove_queue=remove_queue
                                on_send_now=send_now
                                private=private_signal
                            />
                        }
                    })
            }}
        </div>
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
                                        *index = ((*index as isize + step + length) % length)
                                            as usize;
                                    }
                                });
                            })
                        />
                    }
                })
        }}
    }
}

/// What a new chat offers when there is nothing to say yet.
type Suggestion = (fn() -> String, fn() -> String);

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

#[cfg(test)]
mod voice_tests {
    use super::append_transcript;

    #[test]
    fn a_transcript_is_appended_without_losing_the_draft() {
        assert_eq!(append_transcript("", "hello"), "hello");
        assert_eq!(append_transcript("  ", "hello"), "hello");
        assert_eq!(append_transcript("draft", "hello"), "draft hello");
        assert_eq!(append_transcript("draft ", "hello"), "draft hello");
        assert_eq!(append_transcript("draft\n", "hello"), "draft hello");
    }
}

#[cfg(test)]
mod command_tests {
    use super::command_query;

    #[test]
    fn palette_opens_only_for_a_single_slash_token() {
        assert_eq!(command_query("/"), Some(String::new()));
        assert_eq!(command_query("/com"), Some("com".to_owned()));
        assert_eq!(command_query("/compact "), None);
        assert_eq!(command_query("/compact keep dates"), None);
        assert_eq!(command_query("hello /compact"), None);
        assert_eq!(command_query("/etc/hosts"), None);
    }
}
