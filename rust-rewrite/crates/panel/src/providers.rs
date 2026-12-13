// The providers screen: the AI capabilities section of the panel. A provider is an address
// pi may talk to; its key is stored sealed and never comes back to the panel — only the last
// four characters do.

use icarus_core::ProviderSummary;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::api;
use crate::i18n::{tr, trn, trp};
use crate::icons::{CheckIcon, ChevronDownIcon, PlusIcon, SearchIcon, XIcon};
use crate::parts::{tr_signal, BlockTitle, SettingRow};

#[derive(Clone, Copy)]
struct Template {
    key: &'static str,
    label: fn() -> String,
    url: &'static str,
}

const OPENAI: Template = Template {
    key: "openai",
    label: || "OpenAI".to_owned(),
    url: "https://api.openai.com/v1",
};

/// Any OpenAI-compatible host.
const CUSTOM: Template = Template {
    key: "custom",
    label: || tr("Custom URL…"),
    url: "",
};

/// The providers the panel knows, with the address each of them listens on.
const TEMPLATES: [Template; 8] = [
    OPENAI,
    Template {
        key: "anthropic",
        label: || "Anthropic".to_owned(),
        url: "https://api.anthropic.com",
    },
    Template {
        key: "google",
        label: || "Google Gemini".to_owned(),
        url: "https://generativelanguage.googleapis.com",
    },
    Template {
        key: "mistral",
        label: || "Mistral".to_owned(),
        url: "https://api.mistral.ai/v1",
    },
    Template {
        key: "openrouter",
        label: || "OpenRouter".to_owned(),
        url: "https://openrouter.ai/api/v1",
    },
    Template {
        key: "deepseek",
        label: || "DeepSeek".to_owned(),
        url: "https://api.deepseek.com",
    },
    Template {
        key: "deepinfra",
        label: || "DeepInfra".to_owned(),
        url: "https://api.deepinfra.com/v1/openai",
    },
    CUSTOM,
];

#[derive(Clone)]
struct Draft {
    /// The provider being edited; `None` while adding one.
    slug: Option<String>,
    kind: String,
    url: String,
    key: String,
    /// Chosen model ids.
    models: Vec<String>,
    /// Everything the picker offers: the models the provider listed plus the chosen ones.
    available: Vec<String>,
    custom_model: String,
    query: String,
    /// A model list is on its way from the provider.
    loading: bool,
    /// Why the provider did not give its models.
    error: Option<String>,
    /// The key the list on screen came from: a key that changed is worth asking about again.
    loaded_key: String,
    /// Counts the requests: an answer to a request the form has moved past is dropped.
    request: u64,
}

fn template_for(kind: &str) -> Template {
    TEMPLATES
        .iter()
        .copied()
        .find(|template| template.key == kind)
        .unwrap_or(CUSTOM)
}

fn host_name(url: &str) -> String {
    match web_sys::Url::new(url) {
        Ok(parsed) if !parsed.host().is_empty() => parsed.host(),
        _ => tr("Custom provider"),
    }
}

fn url_valid(url: &str) -> bool {
    // `/^https?:\/\/\S+\.\S+/`: a dot inside the first run of non-space characters.
    let trimmed = url.trim();
    let rest = match trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
    {
        Some(rest) => rest,
        None => return false,
    };
    for (index, character) in rest.char_indices() {
        if character.is_whitespace() {
            return false;
        }
        if character == '.' {
            if index == 0 {
                return false;
            }
            return rest[index + 1..]
                .chars()
                .next()
                .is_some_and(|next| !next.is_whitespace());
        }
    }
    false
}

fn new_draft() -> Draft {
    Draft {
        slug: None,
        kind: OPENAI.key.to_owned(),
        url: OPENAI.url.to_owned(),
        key: String::new(),
        models: Vec::new(),
        available: Vec::new(),
        custom_model: String::new(),
        query: String::new(),
        loading: false,
        error: None,
        loaded_key: String::new(),
        request: 0,
    }
}

fn draft_for(provider: &ProviderSummary) -> Draft {
    Draft {
        slug: Some(provider.slug.clone()),
        kind: provider.kind.clone(),
        url: provider.url.clone(),
        key: String::new(),
        models: provider.models.clone(),
        available: provider.models.clone(),
        custom_model: String::new(),
        query: String::new(),
        loading: false,
        error: None,
        loaded_key: String::new(),
        request: 0,
    }
}

fn can_save(draft: &Draft) -> bool {
    if !url_valid(&draft.url) || draft.models.is_empty() {
        return false;
    }
    !draft.key.trim().is_empty() || draft.slug.is_some()
}

fn status_of(draft: &Draft) -> String {
    if !url_valid(&draft.url) {
        return tr("Set the API address.");
    }
    if draft.models.is_empty() {
        return tr("Choose at least one model.");
    }
    if draft.key.trim().is_empty() && draft.slug.is_none() {
        return tr("Paste the key to store it.");
    }
    tr("Ready to save.")
}

fn visible_models(draft: &Draft) -> Vec<String> {
    let query = draft.query.trim().to_lowercase();
    draft
        .available
        .iter()
        .filter(|model| query.is_empty() || model.to_lowercase().contains(&query))
        .cloned()
        .collect()
}

/// Ask the provider for its models: the key that was typed, or — with an empty field — the stored
/// one of the provider being edited. There is no catalog in the panel: until the answer is here,
/// there is nothing to pick from.
fn load_models(draft: RwSignal<Option<Draft>>) {
    let Some(current) = draft.get() else {
        return;
    };
    let key = current.key.trim().to_owned();
    if key.is_empty() && current.slug.is_none() {
        return;
    }
    let query = api::ProviderModels {
        kind: current.kind.clone(),
        url: current.url.trim().to_owned(),
        key: key.clone(),
        slug: current.slug.clone(),
    };
    let request = current.request + 1;
    draft.update(|slot| {
        if let Some(current) = slot {
            current.request = request;
            current.loading = true;
            current.error = None;
            current.loaded_key = key.clone();
        }
    });
    leptos::task::spawn_local(async move {
        let result = api::list_provider_models(&query).await;
        draft.update(|slot| {
            let Some(current) = slot else {
                return;
            };
            if current.request != request {
                // The form moved on while the answer was on its way: it is about a key or a
                // provider that is no longer on screen.
                return;
            }
            current.loading = false;
            match result {
                Ok(models) => {
                    // A chosen model stays in the list even when the provider no longer offers
                    // it: the choice belongs to the human, not to the catalog.
                    let mut available = models;
                    for chosen in current.models.clone() {
                        if !available.contains(&chosen) {
                            available.push(chosen);
                        }
                    }
                    current.available = available;
                }
                Err(cause) => current.error = Some(cause),
            }
        });
    });
}

/// Whether the browser put the character in by pasting: a pasted key needs no Enter.
fn inserted_by_paste(event: &web_sys::Event) -> bool {
    event
        .clone()
        .dyn_into::<web_sys::InputEvent>()
        .is_ok_and(|event| event.input_type().contains("Paste"))
}

fn meta_text(models: &[String], key_hint: &Option<String>) -> String {
    let models = if models.is_empty() {
        tr("no models")
    } else {
        models.join(", ")
    };
    let key = match key_hint {
        Some(hint) => format!("•••• {hint}"),
        None => tr("no key"),
    };
    format!("{models} · {key}")
}

fn model_count_text(draft: RwSignal<Option<Draft>>) -> String {
    let count = draft.get().map(|current| current.models.len()).unwrap_or(0);
    if count == 0 {
        tr("No models chosen")
    } else {
        trn("{count} model", "{count} models", count)
    }
}

/// The rows are keyed by their whole content: a reload can change a provider's name, models
/// or "in use" state, and the row is drawn again with the new values.
fn row_key(provider: &ProviderSummary) -> (String, bool, String, String, Option<String>) {
    (
        provider.slug.clone(),
        provider.active,
        provider.name.clone(),
        provider.models.join("\u{1f}"),
        provider
            .roles
            .iter()
            .find(|role| role.role == "cheap")
            .map(|role| role.model.clone()),
    )
}

async fn reload(
    providers: RwSignal<Option<Vec<ProviderSummary>>>,
    error: RwSignal<Option<String>>,
) {
    match api::list_providers().await {
        Ok(list) => {
            providers.set(Some(list));
            error.set(None);
        }
        Err(cause) => error.set(Some(cause)),
    }
}

#[component]
pub fn Providers() -> impl IntoView {
    let providers = RwSignal::new(None::<Vec<ProviderSummary>>);
    let error = RwSignal::new(None::<String>);
    let draft = RwSignal::new(None::<Draft>);
    let busy = RwSignal::new(false);

    leptos::task::spawn_local(reload(providers, error));

    // The editor is rebuilt only when it opens or closes; typing inside it updates the
    // individual bindings instead of replacing the whole form.
    let editor_open = Memo::new(move |_| draft.get().is_some());
    let list_state = Memo::new(move |_| providers.get().map(|list| list.is_empty()));
    // The URL field follows the kind: it is shown for a custom host and for every edit.
    let show_url = Memo::new(move |_| {
        draft
            .get()
            .map(|current| current.kind == "custom" || current.slug.is_some())
            .unwrap_or(false)
    });

    let select_ref = NodeRef::<leptos::html::Select>::new();

    // The options have to exist before the value is applied: a select ignores a value that is
    // set while it is still empty, and attributes are built before children.
    Effect::new(move |_| {
        let kind = draft.get().map(|current| current.kind).unwrap_or_default();
        if let Some(select) = select_ref.get() {
            select.set_value(&kind);
        }
    });

    let save = move || {
        let Some(current) = draft.get() else {
            return;
        };
        let name = if current.kind == "custom" {
            host_name(&current.url)
        } else {
            (template_for(&current.kind).label)()
        };
        let key = current.key.trim().to_owned();
        let url = current.url.trim().to_owned();
        busy.set(true);
        leptos::task::spawn_local(async move {
            let result = match current.slug {
                None => {
                    let input = api::ProviderInput {
                        kind: current.kind,
                        name,
                        url,
                        key,
                        models: current.models,
                    };
                    api::create_provider(&input).await.map(|_| ())
                }
                Some(slug) => {
                    let changes = api::ProviderChanges {
                        kind: Some(current.kind),
                        name: Some(name),
                        url: Some(url),
                        models: Some(current.models),
                        key: if key.is_empty() { None } else { Some(key) },
                    };
                    api::update_provider(&slug, &changes).await.map(|_| ())
                }
            };
            match result {
                Ok(()) => {
                    draft.set(None);
                    error.set(None);
                    reload(providers, error).await;
                }
                Err(cause) => error.set(Some(cause)),
            }
            busy.set(false);
        });
    };

    let activate = move |slug: String| {
        leptos::task::spawn_local(async move {
            match api::activate_provider(&slug).await {
                Ok(_) => {
                    error.set(None);
                    reload(providers, error).await;
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let set_cheap = move |slug: String, model: String| {
        leptos::task::spawn_local(async move {
            match api::set_provider_role(&slug, "cheap", &model).await {
                Ok(list) => {
                    providers.set(Some(list));
                    error.set(None);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let remove = move |slug: String| {
        leptos::task::spawn_local(async move {
            match api::delete_provider(&slug).await {
                Ok(()) => {
                    if draft.get().and_then(|current| current.slug).as_deref()
                        == Some(slug.as_str())
                    {
                        draft.set(None);
                    }
                    error.set(None);
                    reload(providers, error).await;
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let change_kind = move |kind: String| {
        let template = template_for(&kind);
        draft.update(|slot| {
            let Some(current) = slot else {
                return;
            };
            current.kind = kind.clone();
            current.url = template.url.to_owned();
            current.key = String::new();
            current.models = Vec::new();
            current.available = Vec::new();
            current.custom_model = String::new();
            current.error = None;
            current.loading = false;
            current.loaded_key = String::new();
            current.request += 1;
        });
    };

    view! {
        <p class="admin-kicker">{move || tr("AI capabilities")}</p>
        <div class="cap-head">
            <h2 class="cap-title">{move || tr("Providers")}</h2>
            <p class="cap-desc">
                {move || {
                    tr(
                        "Connect one or more providers: the API address, the key and the models. pi talks to the provider in use.",
                    )
                }}
            </p>
        </div>

        {move || {
            error
                .get()
                .map(|message| {
                    view! {
                        <p class="provider-status is-error" role="alert">
                            {message}
                        </p>
                    }
                })
        }}

        {move || {
            editor_open
                .get()
                .then(|| {
                    view! {
                        <div class="provider-editor">
                            <BlockTitle title=Signal::derive(move || {
                                let adding = draft
                                    .get()
                                    .map(|current| current.slug.is_none())
                                    .unwrap_or(true);
                                if adding {
                                    tr("New provider")
                                } else {
                                    tr("Edit the provider")
                                }
                            })/>

                            <SettingRow
                                title=tr_signal("API address")
                                description=tr_signal("Pick a known provider or type your own URL.")
                            >
                                <div class="select-wrap">
                                    <select
                                        node_ref=select_ref
                                        aria-label=move || tr("Provider")
                                        on:change=move |event| change_kind(event_target_value(&event))
                                    >
                                        {TEMPLATES
                                            .iter()
                                            .copied()
                                            .map(|template| {
                                                view! {
                                                    <option value=template.key>
                                                        {move || (template.label)()}
                                                    </option>
                                                }
                                            })
                                            .collect_view()}
                                    </select>
                                    <span class="select-chevron" aria-hidden="true">
                                        <ChevronDownIcon />
                                    </span>
                                </div>
                                {move || {
                                    show_url
                                        .get()
                                        .then(|| {
                                            view! {
                                                <label class="field">
                                                    <span class="field-prefix">{"URL"}</span>
                                                    <input
                                                        type="url"
                                                        prop:value=move || {
                                                            draft
                                                                .get()
                                                                .map(|current| current.url)
                                                                .unwrap_or_default()
                                                        }
                                                        placeholder="https://api.example.com/v1"
                                                        autocomplete="off"
                                                        spellcheck="false"
                                                        on:input=move |event| {
                                                            draft
                                                                .update(|slot| {
                                                                    if let Some(current) = slot {
                                                                        current.url = event_target_value(&event);
                                                                    }
                                                                })
                                                        }
                                                    />
                                                </label>
                                            }
                                        })
                                }}
                            </SettingRow>

                            <SettingRow
                                title=tr_signal("API key")
                                description=Signal::derive(move || {
                                    let adding = draft
                                        .get()
                                        .map(|current| current.slug.is_none())
                                        .unwrap_or(true);
                                    if adding {
                                        tr("The key is stored sealed in the database.")
                                    } else {
                                        tr("The key is stored: type a new one to replace it.")
                                    }
                                })
                            >
                                <label class="field">
                                    <input
                                        type="password"
                                        prop:value=move || {
                                            draft
                                                .get()
                                                .map(|current| current.key)
                                                .unwrap_or_default()
                                        }
                                        placeholder=move || tr("Paste the key")
                                        autocomplete="off"
                                        spellcheck="false"
                                        on:input=move |event| {
                                            let pasted = inserted_by_paste(&event);
                                            draft
                                                .update(|slot| {
                                                    if let Some(current) = slot {
                                                        current.key = event_target_value(&event);
                                                        // The list on screen is about the old key.
                                                        current.request += 1;
                                                        current.loading = false;
                                                        current.error = None;
                                                    }
                                                });
                                            if pasted {
                                                load_models(draft);
                                            }
                                        }
                                        on:keydown=move |event| {
                                            if event.key() == "Enter" {
                                                event.prevent_default();
                                                load_models(draft);
                                            }
                                        }
                                        on:blur=move |_| {
                                            let changed = draft
                                                .get()
                                                .map(|current| current.key.trim() != current.loaded_key)
                                                .unwrap_or(false);
                                            if changed {
                                                load_models(draft);
                                            }
                                        }
                                    />
                                </label>
                            </SettingRow>

                            <SettingRow
                                title=tr_signal("Models")
                                description=tr_signal("Choose the models pi may use.")
                            >
                                <ModelPicker draft=draft />
                            </SettingRow>

                            <p class="provider-status">
                                {move || {
                                    draft.get().map(|current| status_of(&current)).unwrap_or_default()
                                }}
                            </p>

                            <div class="provider-actions">
                                <button
                                    class="btn-primary"
                                    type="button"
                                    disabled=move || {
                                        busy.get()
                                            || !draft.get().map(|current| can_save(&current)).unwrap_or(false)
                                    }
                                    on:click=move |_| save()
                                >
                                    {move || tr("Save")}
                                </button>
                                <button
                                    class="btn-ghost"
                                    type="button"
                                    on:click=move |_| draft.set(None)
                                >
                                    {move || tr("Cancel")}
                                </button>
                            </div>
                        </div>
                    }
                })
        }}

        <div class="providers-block">
            <BlockTitle title=tr_signal("Connected providers")/>
            {move || {
                match list_state.get() {
                    None => ().into_any(),
                    Some(true) => {
                        view! {
                            <div class="provider-empty">{move || tr("No providers yet.")}</div>
                        }
                            .into_any()
                    }
                    Some(false) => {
                        view! {
                            <div class="member-list">
                                <For
                                    each=move || providers.get().unwrap_or_default()
                                    key=row_key
                                    children=move |provider| {
                                        let name_text = provider.name.clone();
                                        let name_edit = provider.name.clone();
                                        let name_use = provider.name.clone();
                                        let name_delete = provider.name.clone();
                                        let models = provider.models.clone();
                                        let key_hint = provider.key_hint.clone();
                                        let active = provider.active;
                                        let cheap = provider
                                            .roles
                                            .iter()
                                            .find(|role| role.role == "cheap")
                                            .map(|role| role.model.clone())
                                            .unwrap_or_default();
                                        let cheap_slug = provider.slug.clone();
                                        let cheap_setter = set_cheap;
                                        let cheap_models = provider.models.clone();
                                        let slug = provider.slug.clone();
                                        let edit = {
                                            let provider = provider.clone();
                                            move |_| {
                                                draft.set(Some(draft_for(&provider)));
                                                load_models(draft);
                                            }
                                        };
                                        let use_now = {
                                            let slug = slug.clone();
                                            move |_| activate(slug.clone())
                                        };
                                        let delete = {
                                            let slug = slug.clone();
                                            move |_| remove(slug.clone())
                                        };
                                        view! {
                                            <div class="member-row provider-row">
                                                <button
                                                    class="member-row-link provider-row-link"
                                                    type="button"
                                                    aria-label=move || {
                                                        trp("Edit {name}", &[("name", &name_edit)])
                                                    }
                                                    on:click=edit
                                                >
                                                    <span class="provider-info">
                                                        <span class="provider-name">
                                                            {name_text}
                                                            {active
                                                                .then(|| {
                                                                    view! {
                                                                        <span class="provider-badge">
                                                                            {move || tr("in use")}
                                                                        </span>
                                                                    }
                                                                })}
                                                        </span>
                                                        <span class="provider-meta">
                                                            {move || meta_text(&models, &key_hint)}
                                                        </span>
                                                    </span>
                                                </button>
                                                {(!active)
                                                    .then(|| {
                                                        view! {
                                                            <button
                                                                class="member-remove"
                                                                type="button"
                                                                aria-label=move || {
                                                                    trp("Use {name} for chats", &[("name", &name_use)])
                                                                }
                                                                on:click=use_now
                                                            >
                                                                <CheckIcon />
                                                            </button>
                                                        }
                                                    })}
                                                <span class="provider-meta">
                                                    {move || tr("One-shots:")}
                                                </span>
                                                <div class="select-wrap provider-cheap">
                                                    <select
                                                        class="select"
                                                        on:change=move |event| {
                                                            cheap_setter(
                                                                cheap_slug.clone(),
                                                                event_target_value(&event),
                                                            )
                                                        }
                                                    >
                                                        <option value="" selected=cheap.is_empty()>
                                                            {move || tr("Same as chats")}
                                                        </option>
                                                        {cheap_models
                                                            .iter()
                                                            .map(|model| {
                                                                let model_id = model.clone();
                                                                let model_text = model.clone();
                                                                let selected = model == &cheap;
                                                                view! {
                                                                    <option value=model_id.clone() selected=selected>
                                                                        {model_text}
                                                                    </option>
                                                                }
                                                            })
                                                            .collect_view()}
                                                    </select>
                                                </div>
                                                <button
                                                    class="member-remove"
                                                    type="button"
                                                    aria-label=move || {
                                                        trp("Delete {name}", &[("name", &name_delete)])
                                                    }
                                                    on:click=delete
                                                >
                                                    <XIcon />
                                                </button>
                                            </div>
                                        }
                                    }
                                />
                            </div>
                        }
                            .into_any()
                    }
                }
            }}
            {move || {
                (!editor_open.get())
                    .then(|| {
                        view! {
                            <button
                                class="provider-add"
                                type="button"
                                on:click=move |_| draft.set(Some(new_draft()))
                            >
                                <PlusIcon />
                                <span>{move || tr("Add provider")}</span>
                            </button>
                        }
                    })
            }}
        </div>
    }
}

#[component]
fn ModelPicker(draft: RwSignal<Option<Draft>>) -> impl IntoView {
    let visible = move || {
        draft
            .get()
            .map(|current| visible_models(&current))
            .unwrap_or_default()
    };
    let custom_kind = Memo::new(move |_| {
        draft
            .get()
            .map(|current| current.kind == "custom")
            .unwrap_or(false)
    });

    let toggle = move |model: String| {
        draft.update(|slot| {
            let Some(current) = slot else {
                return;
            };
            if let Some(index) = current.models.iter().position(|known| known == &model) {
                current.models.remove(index);
            } else {
                current.models.push(model.clone());
            }
        });
    };

    let select_all = move || {
        let chosen = draft
            .get()
            .map(|current| visible_models(&current))
            .unwrap_or_default();
        draft.update(|slot| {
            let Some(current) = slot else {
                return;
            };
            for model in chosen {
                if !current.models.contains(&model) {
                    current.models.push(model);
                }
            }
        });
    };

    let clear = move || {
        draft.update(|slot| {
            if let Some(current) = slot {
                current.models.clear();
            }
        });
    };

    let add_custom = move || {
        draft.update(|slot| {
            let Some(current) = slot else {
                return;
            };
            let model = current.custom_model.trim().to_owned();
            if model.is_empty() {
                return;
            }
            if !current.models.contains(&model) {
                current.models.push(model.clone());
            }
            if !current.available.contains(&model) {
                current.available.push(model);
            }
            current.custom_model.clear();
        });
    };

    view! {
        <div class="model-picker">
            <div class="model-search">
                <span class="combo-search-icon" aria-hidden="true">
                    <SearchIcon />
                </span>
                <input
                    class="model-search-input"
                    type="text"
                    prop:value=move || draft.get().map(|current| current.query).unwrap_or_default()
                    placeholder=move || tr("Search a model…")
                    autocomplete="off"
                    spellcheck="false"
                    on:input=move |event| {
                        draft
                            .update(|slot| {
                                if let Some(current) = slot {
                                    current.query = event_target_value(&event);
                                }
                            })
                    }
                />
            </div>
            <div class="model-bar">
                <span class="model-count">{move || model_count_text(draft)}</span>
                <div class="model-bulk">
                    <button
                        class="model-bulk-btn"
                        type="button"
                        disabled=move || visible().is_empty()
                        on:click=move |_| select_all()
                    >
                        {move || tr("Select all")}
                    </button>
                    <button
                        class="model-bulk-btn"
                        type="button"
                        disabled=move || {
                            draft.get().map(|current| current.models.is_empty()).unwrap_or(true)
                        }
                        on:click=move |_| clear()
                    >
                        {move || tr("Clear")}
                    </button>
                </div>
            </div>
            {move || {
                draft
                    .get()
                    .and_then(|current| current.error)
                    .map(|message| {
                        view! {
                            <p class="provider-status is-error" role="alert">
                                {message}
                            </p>
                        }
                    })
            }}
            <div class=move || {
                if visible().is_empty() {
                    "model-list is-empty"
                } else {
                    "model-list"
                }
            }>
                {move || {
                    if visible().is_empty() {
                        let empty = move || {
                            let Some(current) = draft.get() else {
                                return String::new();
                            };
                            if current.loading {
                                return tr("Loading the models…");
                            }
                            if current.key.trim().is_empty() && current.slug.is_none() {
                                return tr("Paste the key: the models come from the provider.");
                            }
                            if current.available.is_empty() {
                                return tr("Press Enter to load the models.");
                            }
                            tr("Nothing found.")
                        };
                        view! {
                            <div class="model-empty">{empty}</div>
                        }
                            .into_any()
                    } else {
                        view! {
                            <For
                                each=visible
                                key=|model| model.clone()
                                children=move |model| {
                                    let selected = {
                                        let model = model.clone();
                                        move || {
                                            draft
                                                .get()
                                                .map(|current| current.models.contains(&model))
                                                .unwrap_or(false)
                                        }
                                    };
                                    let selected_class = selected.clone();
                                    let selected_aria = selected.clone();
                                    let selected_check = selected;
                                    let toggle_model = {
                                        let model = model.clone();
                                        move |_| toggle(model.clone())
                                    };
                                    view! {
                                        <button
                                            class=move || {
                                                if selected_class() {
                                                    "model-option is-selected"
                                                } else {
                                                    "model-option"
                                                }
                                            }
                                            type="button"
                                            role="checkbox"
                                            aria-checked=move || selected_aria().to_string()
                                            on:click=toggle_model
                                        >
                                            <span class="model-check" aria-hidden="true">
                                                {move || {
                                                    selected_check().then(|| view! { <CheckIcon /> })
                                                }}
                                            </span>
                                            <span class="model-name">{model.clone()}</span>
                                        </button>
                                    }
                                }
                            />
                        }
                            .into_any()
                    }
                }}
            </div>
            {move || {
                custom_kind
                    .get()
                    .then(|| {
                        view! {
                            <div class="model-add">
                                <label class="field">
                                    <span class="field-prefix">{"ID"}</span>
                                    <input
                                        type="text"
                                        prop:value=move || {
                                            draft
                                                .get()
                                                .map(|current| current.custom_model)
                                                .unwrap_or_default()
                                        }
                                        placeholder=move || tr("model id, like llama-3.1-70b")
                                        autocomplete="off"
                                        spellcheck="false"
                                        on:input=move |event| {
                                            draft
                                                .update(|slot| {
                                                    if let Some(current) = slot {
                                                        current.custom_model = event_target_value(&event);
                                                    }
                                                })
                                        }
                                    />
                                </label>
                                <button
                                    class="btn-ghost"
                                    type="button"
                                    disabled=move || {
                                        draft
                                            .get()
                                            .map(|current| current.custom_model.trim().is_empty())
                                            .unwrap_or(true)
                                    }
                                    on:click=move |_| add_custom()
                                >
                                    {move || tr("Add")}
                                </button>
                            </div>
                        }
                    })
            }}
        </div>
    }
}
