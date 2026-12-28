//! The folder context menu: rename in place, or delete with a confirmation that says how many
//! chats move back to the inbox.

use icarus_core::ChatFolder;
use leptos::prelude::*;

use crate::i18n::{tr, trn, trp};
use crate::icons::{PencilIcon, TrashIcon};

#[component]
pub fn FolderMenu(
    folder: ChatFolder,
    right: f64,
    top: f64,
    bottom: f64,
    above: bool,
    on_rename: Callback<String>,
    on_delete: Callback<()>,
) -> impl IntoView {
    let mode = RwSignal::new("menu");
    let name = RwSignal::new(folder.name.clone());
    let folder_name = folder.name.clone();
    let item_count = folder.item_count.max(0) as usize;
    let rename_input = NodeRef::<leptos::html::Input>::new();
    let anchor = if above {
        format!("right: {right}px; bottom: {bottom}px;")
    } else {
        format!("right: {right}px; top: {top}px;")
    };
    let style = format!("{anchor} max-width: calc(100vw - {}px);", right + 8.0);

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

    let submit = Callback::new(move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let clean = name.get_untracked().trim().to_owned();
        if clean.is_empty() {
            return;
        }
        on_rename.run(clean);
    });

    view! {
        <div class="chat-menu" role="menu" style=style>
            {move || match mode.get() {
                "rename" => view! {
                    <form class="chat-rename" on:submit=move |event| submit.run(event)>
                        <input
                            node_ref=rename_input
                            type="text"
                            prop:value=move || name.get()
                            maxlength="64"
                            aria-label=move || tr("New folder name")
                            on:input=move |event| name.set(event_target_value(&event))
                        />
                        <button type="submit">{move || tr("Save")}</button>
                    </form>
                }
                    .into_any(),
                "delete" => {
                    let label = folder_name.clone();
                    view! {
                        <div class="folder-confirm">
                            <p class="folder-confirm-text">
                                {trp("Delete the folder “{name}”?", &[("name", label.as_str())])}
                            </p>
                            <p class="folder-confirm-note">
                                {trn(
                                    "{count} chat will return to the inbox.",
                                    "{count} chats will return to the inbox.",
                                    item_count,
                                )}
                            </p>
                            <div class="folder-confirm-actions">
                                <button
                                    class="folder-confirm-btn"
                                    type="button"
                                    on:click=move |_| mode.set("menu")
                                >
                                    {move || tr("Cancel")}
                                </button>
                                <button
                                    class="folder-confirm-btn is-danger"
                                    type="button"
                                    on:click=move |_| on_delete.run(())
                                >
                                    {move || tr("Delete")}
                                </button>
                            </div>
                        </div>
                    }
                        .into_any()
                }
                _ => view! {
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
                        on:click=move |_| mode.set("delete")
                    >
                        <TrashIcon />
                        <span class="chat-menu-label">{move || tr("Delete folder")}</span>
                    </button>
                }
                    .into_any(),
            }}
        </div>
    }
}
