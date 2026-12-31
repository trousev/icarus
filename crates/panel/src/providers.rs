// The providers screen: the AI capabilities section of the panel. A provider is an address
// pi may talk to; its key is stored sealed and never comes back to the panel — only the last
// four characters do.

use icarus_core::{ModelRoleSummary, ProviderModel, ProviderSummary};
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

/// A role of the installation: what pi talks to, the model behind one-shot calls, the one that
/// turns text into vectors or the one that turns voice into text.
#[derive(Clone, Copy)]
struct RoleDef {
    key: &'static str,
    title: fn() -> String,
    description: fn() -> String,
    /// A vector or voice model does not think, so its row has no effort to choose.
    thinking: bool,
    /// One-shot calls answer under a small token cap, where hidden reasoning can leave the
    /// visible answer empty. The effort stays editable, with a warning when it is not `off`.
    one_shot: bool,
}

const ROLES: [RoleDef; 4] = [
    RoleDef {
        key: "main",
        title: || tr("Default model"),
        description: || tr("The main model that answers in a chat."),
        thinking: true,
        one_shot: false,
    },
    RoleDef {
        key: "cheap",
        title: || tr("One-shot classifier"),
        description: || {
            tr("A fast model for one-shot service tasks like titles, extraction and classification.")
        },
        thinking: true,
        one_shot: true,
    },
    RoleDef {
        key: "embedding",
        title: || tr("Embedding model"),
        description: || tr("The model that turns text into vectors for memory and search."),
        thinking: false,
        one_shot: false,
    },
    RoleDef {
        key: "transcription",
        title: || tr("Transcription model"),
        description: || tr("The model that turns voice messages into text."),
        thinking: false,
        one_shot: false,
    },
];

/// The thinking effort of a role; the key is what the service stores and hands to pi.
#[derive(Clone, Copy)]
struct Effort {
    key: &'static str,
    label: fn() -> String,
}

const EFFORTS: [Effort; 5] = [
    Effort {
        key: "off",
        label: || tr("Off"),
    },
    Effort {
        key: "low",
        label: || tr("Low"),
    },
    Effort {
        key: "medium",
        label: || tr("Medium"),
    },
    Effort {
        key: "high",
        label: || tr("High"),
    },
    Effort {
        key: "max",
        label: || tr("Max"),
    },
];

#[derive(Clone, Debug)]
struct RoleChange {
    role: String,
    provider_slug: String,
    model: String,
    effort: String,
}

#[derive(Clone, PartialEq)]
struct ModelChoice {
    provider_slug: String,
    provider_name: String,
    model: ProviderModel,
}

/// What the role needs a model to be; a chat role takes chat models, an embedding role takes
/// embedding ones.
fn role_kind(role: &str) -> &'static str {
    match role {
        "embedding" => "embedding",
        "transcription" => "transcription",
        _ => "chat",
    }
}

fn model_choices(providers: &[ProviderSummary]) -> Vec<ModelChoice> {
    let mut choices = Vec::new();
    for provider in providers {
        for model in &provider.models {
            choices.push(ModelChoice {
                provider_slug: provider.slug.clone(),
                provider_name: provider.name.clone(),
                model: model.clone(),
            });
        }
    }
    choices
}

fn model_value(provider: &str, model: &str) -> String {
    format!("{provider}::{model}")
}

/// What a model does, as the provider's catalog told the service. The token is technical, not
/// translated: it is what the provider calls the model.
fn model_type(model: &ProviderModel) -> &'static str {
    match model.kind.as_str() {
        "embedding" => "embedding",
        "image" => "text2image",
        "video" => "video",
        "speech" => "speech",
        "transcription" => "transcription",
        "other" => "rerank",
        _ => "text",
    }
}

/// `$0.2 / $2.5`: input and output per million tokens. A provider that lists no price has none to
/// show.
fn price_text(model: &ProviderModel) -> Option<String> {
    Some(format!(
        "${} / ${}",
        money(model.input?),
        money(model.output?)
    ))
}

/// A price without the zeros a human does not need: `0.2`, `2.5`, `0.005`, `15`.
fn money(value: f64) -> String {
    let text = if value < 0.1 {
        format!("{value:.3}")
    } else {
        format!("{value:.2}")
    };
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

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
    available: Vec<ProviderModel>,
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
        models: provider
            .models
            .iter()
            .map(|model| model.id.clone())
            .collect(),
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

/// Every word of the query has to be somewhere in the model — in its id or in its type. `meta
/// llama` finds `meta-systems/LLama-0.5-text`, `embedding` finds the embedding models.
fn model_matches(model: &ProviderModel, query: &str) -> bool {
    let id = model.id.to_lowercase();
    let kind = model_type(model);
    query
        .split_whitespace()
        .all(|word| id.contains(word) || kind.contains(word))
}

fn visible_models(draft: &Draft) -> Vec<ProviderModel> {
    let query = draft.query.trim().to_lowercase();
    draft
        .available
        .iter()
        .filter(|model| model_matches(model, &query))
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
                        if !available.iter().any(|model| model.id == chosen) {
                            available.push(ProviderModel {
                                id: chosen,
                                kind: "chat".to_owned(),
                                input: None,
                                output: None,
                            });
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
/// or key, and the row is drawn again with the new values.
fn row_key(provider: &ProviderSummary) -> (String, String, String, Option<String>) {
    (
        provider.slug.clone(),
        provider.name.clone(),
        provider
            .models
            .iter()
            .map(|model| model.id.clone())
            .collect::<Vec<_>>()
            .join("\u{1f}"),
        provider.key_hint.clone(),
    )
}

async fn reload(
    providers: RwSignal<Option<Vec<ProviderSummary>>>,
    roles: RwSignal<Option<Vec<ModelRoleSummary>>>,
    error: RwSignal<Option<String>>,
) {
    let mut failure = None;
    match api::list_providers().await {
        Ok(list) => providers.set(Some(list)),
        Err(cause) => failure = Some(cause),
    }
    match api::list_model_roles().await {
        Ok(list) => roles.set(Some(list)),
        Err(cause) => failure = Some(cause),
    }
    error.set(failure);
}

#[component]
pub fn Providers() -> impl IntoView {
    let providers = RwSignal::new(None::<Vec<ProviderSummary>>);
    let roles = RwSignal::new(None::<Vec<ModelRoleSummary>>);
    let error = RwSignal::new(None::<String>);
    let draft = RwSignal::new(None::<Draft>);
    let busy = RwSignal::new(false);

    leptos::task::spawn_local(reload(providers, roles, error));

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
                    reload(providers, roles, error).await;
                }
                Err(cause) => error.set(Some(cause)),
            }
            busy.set(false);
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
                    reload(providers, roles, error).await;
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    };

    let save_role = Callback::new(move |change: RoleChange| {
        leptos::task::spawn_local(async move {
            match api::set_model_role(
                &change.role,
                &change.provider_slug,
                &change.model,
                &change.effort,
            )
            .await
            {
                Ok(list) => {
                    roles.set(Some(list));
                    error.set(None);
                }
                Err(cause) => error.set(Some(cause)),
            }
        });
    });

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
                        "Connect one or more providers: the API address, the key and the models. Their models become available to pi and to the agent's roles.",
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
                                        let name_delete = provider.name.clone();
                                        let models: Vec<String> = provider
                                            .models
                                            .iter()
                                            .map(|model| model.id.clone())
                                            .collect();
                                        let key_hint = provider.key_hint.clone();
                                        let slug = provider.slug.clone();
                                        let edit = {
                                            let provider = provider.clone();
                                            move |_| {
                                                draft.set(Some(draft_for(&provider)));
                                                load_models(draft);
                                            }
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
                                                        <span class="provider-name">{name_text}</span>
                                                        <span class="provider-meta">
                                                            {move || meta_text(&models, &key_hint)}
                                                        </span>
                                                    </span>
                                                </button>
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

        <div class="roles-block">
            <div class="settings-row-head">
                <div class="settings-row-title">{move || tr("Roles")}</div>
                <div class="settings-row-desc">
                    {move || {
                        tr(
                            "Assign models from the connected providers to the agent's system roles.",
                        )
                    }}
                </div>
            </div>
            {ROLES
                .iter()
                .copied()
                .map(|def| {
                    view! {
                        <RoleRow
                            def=def
                            providers=providers
                            roles=roles
                            on_change=save_role
                        />
                    }
                })
                .collect_view()}
            {move || {
                let has_models = providers
                    .get()
                    .unwrap_or_default()
                    .iter()
                    .any(|provider| !provider.models.is_empty());
                (!has_models)
                    .then(|| {
                        view! {
                            <div class="role-note">
                                {move || tr("Add a provider and choose its models first.")}
                            </div>
                        }
                    })
            }}
        </div>
    }
}

/// One system role: a model from the connected providers and the effort to think with.
#[component]
fn RoleRow(
    def: RoleDef,
    providers: RwSignal<Option<Vec<ProviderSummary>>>,
    roles: RwSignal<Option<Vec<ModelRoleSummary>>>,
    on_change: Callback<RoleChange>,
) -> impl IntoView {
    let current = Memo::new(move |_| {
        roles
            .get()
            .unwrap_or_default()
            .into_iter()
            .find(|role| role.role == def.key)
            .unwrap_or(ModelRoleSummary {
                role: def.key.to_owned(),
                provider_slug: None,
                model: None,
                effort: "off".to_owned(),
            })
    });
    let choices = Memo::new(move |_| model_choices(&providers.get().unwrap_or_default()));
    let selected = Memo::new(move |_| {
        let role = current.get();
        match (role.provider_slug, role.model) {
            (Some(provider), Some(model)) => model_value(&provider, &model),
            _ => String::new(),
        }
    });
    let groups = move || {
        let mut groups: Vec<(String, String, Vec<ModelChoice>)> = Vec::new();
        for choice in choices.get() {
            match groups
                .iter_mut()
                .find(|(slug, _, _)| slug == &choice.provider_slug)
            {
                Some((_, _, items)) => items.push(choice),
                None => groups.push((
                    choice.provider_slug.clone(),
                    choice.provider_name.clone(),
                    vec![choice],
                )),
            }
        }
        groups
    };

    let model_ref = NodeRef::<leptos::html::Select>::new();
    let effort_ref = NodeRef::<leptos::html::Select>::new();
    // The options have to exist before the value is applied: a select ignores a value that is
    // set while it is still empty.
    Effect::new(move |_| {
        if let Some(select) = model_ref.get() {
            select.set_value(&selected.get());
        }
    });
    Effect::new(move |_| {
        if let Some(select) = effort_ref.get() {
            select.set_value(&current.get().effort);
        }
    });

    let on_model = {
        move |event| {
            let value = event_target_value(&event);
            let (provider_slug, model): (String, String) = value
                .split_once("::")
                .map(|(provider, model)| (provider.to_owned(), model.to_owned()))
                .unwrap_or_default();
            on_change.run(RoleChange {
                role: def.key.to_owned(),
                provider_slug,
                model,
                effort: current.get().effort,
            });
        }
    };
    let on_effort = move |event| {
        let effort = event_target_value(&event);
        let role = current.get();
        match (role.provider_slug, role.model) {
            (Some(provider_slug), Some(model)) => on_change.run(RoleChange {
                role: def.key.to_owned(),
                provider_slug,
                model,
                effort,
            }),
            // Without a model there is nothing to save yet: keep the effort on screen.
            _ => roles.update(|list| {
                if let Some(row) = list
                    .as_mut()
                    .and_then(|list| list.iter_mut().find(|row| row.role == def.key))
                {
                    row.effort = effort;
                }
            }),
        }
    };

    view! {
        <div class="role-row">
            <div class="role-info">
                <div class="role-title">{move || (def.title)()}</div>
                <div class="role-desc">{move || (def.description)()}</div>
            </div>
            <div class="role-controls">
                <div class="select-wrap role-select role-model">
                    <select
                        node_ref=model_ref
                        class="select"
                        disabled=move || choices.get().is_empty()
                        aria-label=move || {
                            trp("{role}: model", &[("role", &(def.title)())])
                        }
                        on:change=on_model
                    >
                        <option value="">
                            {move || {
                                if choices.get().is_empty() {
                                    tr("No models available")
                                } else {
                                    tr("Choose a model")
                                }
                            }}
                        </option>
                        {move || {
                            groups()
                                .into_iter()
                                .map(|(_slug, name, items)| {
                                    view! {
                                        <optgroup label=name>
                                            {items
                                                .into_iter()
                                                .map(|choice| {
                                                    let required = role_kind(def.key);
                                                    let disabled = choice.model.kind != required;
                                                    let label = if disabled {
                                                        format!(
                                                            "{} · {}",
                                                            choice.model.id,
                                                            model_type(&choice.model),
                                                        )
                                                    } else {
                                                        choice.model.id.clone()
                                                    };
                                                    view! {
                                                        <option
                                                            value=model_value(
                                                                &choice.provider_slug,
                                                                &choice.model.id,
                                                            )
                                                            disabled=disabled
                                                        >{label}</option>
                                                    }
                                                })
                                                .collect_view()}
                                        </optgroup>
                                    }
                                })
                                .collect_view()
                        }}
                    </select>
                    <span class="select-chevron" aria-hidden="true">
                        <ChevronDownIcon />
                    </span>
                </div>
                {def.thinking
                    .then(|| {
                        view! {
                            <div class="select-wrap role-select role-effort">
                                <select
                                    node_ref=effort_ref
                                    class="select"
                                    aria-label=move || {
                                        trp("{role}: thinking effort", &[("role", &(def.title)())])
                                    }
                                    on:change=on_effort
                                >
                                    {EFFORTS
                                        .iter()
                                        .map(|effort| {
                                            view! {
                                                <option value=effort.key>{move || (effort.label)()}</option>
                                            }
                                        })
                                        .collect_view()}
                                </select>
                                <span class="select-chevron" aria-hidden="true">
                                    <ChevronDownIcon />
                                </span>
                            </div>
                        }
                    })}
            </div>
            {move || {
                (def.one_shot && current.get().effort != "off")
                    .then(|| {
                        view! {
                            <div class="role-warning" role="status">
                                {move || {
                                    tr(
                                        "Recommended: Off. Reasoning tokens share the answer limit and can leave one-shot replies empty.",
                                    )
                                }}
                            </div>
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
                if !current.models.contains(&model.id) {
                    current.models.push(model.id);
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
            if !current.available.iter().any(|offered| offered.id == model) {
                current.available.push(ProviderModel {
                    id: model,
                    kind: "chat".to_owned(),
                    input: None,
                    output: None,
                });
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
                                key=|model| model.id.clone()
                                children=move |model| {
                                    let id = model.id.clone();
                                    let kind = model_type(&model);
                                    let price = price_text(&model);
                                    let selected = {
                                        let id = id.clone();
                                        move || {
                                            draft
                                                .get()
                                                .map(|current| current.models.contains(&id))
                                                .unwrap_or(false)
                                        }
                                    };
                                    let selected_class = selected.clone();
                                    let selected_aria = selected.clone();
                                    let selected_check = selected;
                                    let toggle_model = {
                                        let id = id.clone();
                                        move |_| toggle(id.clone())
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
                                            title=id.clone()
                                            aria-checked=move || selected_aria().to_string()
                                            on:click=toggle_model
                                        >
                                            <span class="model-check" aria-hidden="true">
                                                {move || {
                                                    selected_check().then(|| view! { <CheckIcon /> })
                                                }}
                                            </span>
                                            <span class="model-body">
                                                <span class="model-line">
                                                    <span class="model-name">{id.clone()}</span>
                                                    {price
                                                        .map(|text| {
                                                            view! { <span class="model-price">{text}</span> }
                                                        })}
                                                </span>
                                                <span class="model-tags">
                                                    <span class="model-type">{kind}</span>
                                                </span>
                                            </span>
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

#[cfg(test)]
mod tests {
    use super::{model_matches, model_type, price_text};
    use icarus_core::ProviderModel;

    fn model(kind: &str, input: Option<f64>, output: Option<f64>) -> ProviderModel {
        ProviderModel {
            id: "a-model".to_owned(),
            kind: kind.to_owned(),
            input,
            output,
        }
    }

    fn priced(input: Option<f64>, output: Option<f64>) -> ProviderModel {
        model("chat", input, output)
    }

    #[test]
    fn a_model_type_comes_from_the_catalog() {
        assert_eq!(model_type(&model("chat", None, None)), "text");
        assert_eq!(model_type(&model("embedding", None, None)), "embedding");
        assert_eq!(model_type(&model("image", None, None)), "text2image");
        assert_eq!(model_type(&model("video", None, None)), "video");
        assert_eq!(model_type(&model("speech", None, None)), "speech");
        assert_eq!(
            model_type(&model("transcription", None, None)),
            "transcription"
        );
        assert_eq!(model_type(&model("other", None, None)), "rerank");
    }

    #[test]
    fn a_query_is_every_word_anywhere() {
        let mut scout = model("chat", None, None);
        scout.id = "meta-systems/LLama-0.5-text".to_owned();
        assert!(model_matches(&scout, ""));
        assert!(model_matches(&scout, "meta llama"));
        assert!(model_matches(&scout, "  llama  "));
        assert!(!model_matches(&scout, "meta nope"));

        let embed = model("embedding", None, None);
        assert!(model_matches(&embed, "embedding"));
        assert!(!model_matches(&embed, "meta"));
    }

    #[test]
    fn a_price_is_input_then_output_per_million() {
        assert_eq!(
            price_text(&priced(Some(0.2), Some(2.5))),
            Some("$0.2 / $2.5".to_owned())
        );
        assert_eq!(
            price_text(&priced(Some(0.005), Some(0.06))),
            Some("$0.005 / $0.06".to_owned())
        );
        assert_eq!(
            price_text(&priced(Some(0.0), Some(0.0))),
            Some("$0 / $0".to_owned())
        );
        assert_eq!(
            price_text(&priced(Some(15.0), Some(75.0))),
            Some("$15 / $75".to_owned())
        );
        assert_eq!(price_text(&priced(None, Some(1.0))), None);
        assert_eq!(price_text(&priced(None, None)), None);
    }
}
