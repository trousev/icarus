//! The pieces of the chat screen: the sidebar rows, the composer, the feed and the overlays.

use icarus_core::{ChatAttachment, ChatFolder, ChatMessage, ChatSummary, ChatTool, Impersonation};
use leptos::prelude::*;

use crate::api::{PersonaChoice, StreamEvent};
use crate::i18n::{format_bytes, format_time, tr, trn, trp};
use crate::icons::{
    AttachIcon, CheckIcon, ChevronDownIcon, ChevronLeftIcon, ChevronRightIcon, DotsIcon,
    DownloadIcon, FileIcon, FolderIcon, FolderMinusIcon, PencilIcon, PinIcon, PlusIcon, ReasonIcon,
    SendIcon, SpinnerIcon, XIcon,
};
use crate::logo::IcarusMark;
use crate::markdown;

#[derive(Clone)]
pub struct DraftAttachment {
    pub file: web_sys::File,
    pub url: String,
}

#[component]
pub fn ImpersonationBanner(impersonating: Impersonation, on_stop: Callback<()>) -> impl IntoView {
    let login = impersonating.login;
    view! {
        <div class="impersonation-banner" role="status">
            <span>{move || trp("You're impersonating {name}", &[("name", &login)])}</span>
            <button type="button" on:click=move |_| on_stop.run(())>
                {move || tr("Stop impersonating")}
            </button>
        </div>
    }
}

#[component]
pub fn GuestScreen(with_banner: bool) -> impl IntoView {
    let class = if with_banner {
        "guest with-banner"
    } else {
        "guest"
    };
    view! {
        <div class=class>
            <div class="guest-inner">
                <span class="guest-mark" aria-hidden="true">
                    <IcarusMark />
                </span>
                <h1>{move || tr("No access yet")}</h1>
                <p>
                    {move || {
                        tr(
                            "Sorry, you have not been given access yet — but one day you certainly will be.",
                        )
                    }}
                </p>
            </div>
        </div>
    }
}

#[component]
pub fn ChatRow(
    chat: ChatSummary,
    active: bool,
    menu_open: bool,
    dragging: bool,
    on_open: Callback<()>,
    on_menu: Callback<web_sys::MouseEvent>,
    on_drag_start: Callback<web_sys::DragEvent>,
    on_drag_end: Callback<()>,
) -> impl IntoView {
    let id = chat.id.clone();
    let title = chat.title.clone();
    let dot = if chat.working {
        " is-working"
    } else if chat.unread && !active {
        " is-unread"
    } else {
        ""
    };
    let row_class = format!(
        "chat-row{}{}",
        if menu_open { " menu-open" } else { "" },
        if dragging { " dragging" } else { "" }
    );
    let item_class = if active {
        "chat-item active"
    } else {
        "chat-item"
    };
    view! {
        <div class=row_class data-chat-id=id>
            <button
                class=item_class
                type="button"
                draggable="true"
                aria-current=active.then_some("page")
                on:click=move |_| on_open.run(())
                on:dragstart=move |event: web_sys::DragEvent| on_drag_start.run(event)
                on:dragend=move |_| on_drag_end.run(())
            >
                <span class="chat-lead" aria-hidden="true">
                    <span class=format!("chat-dot{dot}")></span>
                </span>
                <span class="chat-name od-truncate">{title.clone()}</span>
            </button>
            <button
                class="chat-more"
                type="button"
                aria-label=move || trp("Chat actions: {name}", &[("name", &title)])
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
) -> impl IntoView {
    let submenu = RwSignal::new(false);
    let mode = RwSignal::new("menu");
    let title = RwSignal::new(chat.title.clone());
    let folder_name = RwSignal::new(String::new());
    let pinned = chat.pinned;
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
                }
                    .into_any()
            }}
        </div>
    }
}

#[component]
pub fn Composer(
    value: Signal<String>,
    disabled: Signal<bool>,
    attachments: Signal<Vec<DraftAttachment>>,
    textarea_ref: NodeRef<leptos::html::Textarea>,
    on_change: Callback<String>,
    on_files: Callback<Vec<web_sys::File>>,
    on_remove_attachment: Callback<usize>,
    on_send: Callback<()>,
    #[prop(optional)] hero: bool,
) -> impl IntoView {
    let file_input = NodeRef::<leptos::html::Input>::new();
    let class = if hero { "composer hero" } else { "composer" };
    let empty =
        Signal::derive(move || value.get().trim().is_empty() && attachments.get().is_empty());
    view! {
        <footer class=class id="composer">
            <div class="composer-inner">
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
                        placeholder=move || tr("Write a message… Shift + Enter for a new line")
                        autocomplete="off"
                        prop:value=move || value.get()
                        on:input=move |event| on_change.run(event_target_value(&event))
                        on:keydown=move |event: web_sys::KeyboardEvent| {
                            if event.key() == "Enter" && !event.shift_key() && !event.is_composing() {
                                event.prevent_default();
                                on_send.run(());
                            }
                        }
                    ></textarea>
                    <button
                        class="send-btn"
                        type="button"
                        id="sendBtn"
                        aria-label=move || tr("Send message")
                        disabled=move || disabled.get() || empty.get()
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

#[component]
pub fn MessageView(
    index: usize,
    messages: RwSignal<Vec<ChatMessage>>,
    /// The name of the persona the chat speaks with; "Icarus" when there is none.
    #[prop(into)]
    assistant_name: Signal<String>,
    on_image_click: Callback<ChatAttachment>,
) -> impl IntoView {
    let message = messages.with(|list| list.get(index).cloned());
    let Some(message) = message else {
        return ().into_any();
    };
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
    let article = if user { "msg user" } else { "msg assistant" };
    view! {
        <article class=article>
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
                (!user && (thinking.get().is_some() || !tools.get().is_empty()))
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
                            view! { <Markdown text=text /> }.into_any()
                        }
                    })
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

#[component]
pub fn Markdown(text: Signal<String>) -> impl IntoView {
    view! {
        <div class="msg-body markdown" inner_html=move || markdown::render(&text.get())></div>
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
            });
        }
        entries.extend(tools.get());
        entries
    };
    view! {
        <details class="tool-group">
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
                    entries().into_iter().map(|tool| view! { <ToolRow tool=tool /> }).collect_view()
                }}
            </div>
        </details>
    }
}

#[component]
pub fn ToolRow(tool: ChatTool) -> impl IntoView {
    let running = tool.status == "running";
    let failed = tool.status == "error" || tool.error.is_some();
    let has_detail = tool.result.is_some() || tool.error.is_some();
    let class = if failed {
        "tool-call is-error"
    } else if running {
        "tool-call"
    } else {
        "tool-call is-ok"
    };
    let detail = tool
        .result
        .clone()
        .or(tool.error.clone())
        .unwrap_or_default();
    let name = tool.name.clone();
    let arg = tool.arg.clone();
    view! {
        <details class=class>
            <summary>
                {failed
                    .then(|| {
                        view! {
                            <span class="tool-call-ic is-error" aria-label=move || tr("Failed")>
                                <XIcon />
                            </span>
                        }
                    })}
                {running
                    .then(|| {
                        view! {
                            <span class="tool-call-ic is-running" aria-label=move || tr("Running")>
                                <SpinnerIcon />
                            </span>
                        }
                    })}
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
            {has_detail.then(|| view! { <div class="tool-call-body">{detail}</div> })}
        </details>
    }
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
        messages.push(crate::api::assistant_message());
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
            });
        }
        StreamEvent::ToolEnd {
            id,
            result,
            is_error,
        } => {
            if let Some(tool) = message.tools.iter_mut().find(|tool| tool.id == id) {
                tool.status = if is_error { "error" } else { "ok" }.to_owned();
                tool.result = if is_error { None } else { Some(result) };
                tool.error = if is_error { Some(tr("error")) } else { None };
            }
        }
        StreamEvent::Done | StreamEvent::Error { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::apply_stream_event;
    use crate::api::StreamEvent;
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
        }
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
        });
        apply_stream_event(
            &mut messages,
            StreamEvent::ToolEnd {
                id: "1".to_owned(),
                result: "ok".to_owned(),
                is_error: false,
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
            },
        );
        assert_eq!(messages[0].tools[0].status, "error");
        assert!(messages[0].tools[0].error.is_some());
        assert!(messages[0].tools[0].result.is_none());
    }
}
