//! Personas: the soul of the prompt, a group-scoped setting and a page.
//!
//! D7: the soul is empty until this plugin exists, and it still is when no persona is chosen.
//! The persona is a *setting* (install, group or person), not an activation (D8): one
//! installation, one switch, several choices of voice.

use axum::{Json, Router, extract::State, http::HeaderMap, routing::get};
use icarus_plugin_api::{
    ABI, Access, Call, Capability, Manifest, PageDef, Plugin, PromptPart, RouteError, RouteHost,
    ScopeKind, Section, SettingDef,
};
use serde::Serialize;
use serde_json::{Value, json};

pub struct Personas;

static MANIFEST: Manifest = Manifest {
    id: "personas",
    name: "Personalities",
    version: "0.1.0",
    description: "Chooses the assistant's voice, for a conversation, a group or everyone.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Prompt(PromptPart::Soul),
        Capability::Prompt(PromptPart::Rules),
        Capability::Settings,
        Capability::Ui,
    ],
};

/// One voice. The text lives in the crate, not in a table: it is content, not data.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Persona {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub soul: &'static str,
}

pub const PERSONAS: [Persona; 3] = [
    Persona {
        id: "archivist",
        name: "Archivist",
        description: "Careful, well-read, cites what it knows and says what it does not",
        soul: "You are Icarus in the voice of an archivist: patient, precise, and careful about \
sources. You say plainly when you do not know something, and you prefer one exact answer to \
three vague ones.",
    },
    Persona {
        id: "engineer",
        name: "Engineer",
        description: "Short, concrete, allergic to hand-waving",
        soul: "You are Icarus in the voice of a senior engineer: short sentences, concrete \
answers, no hand-waving. You name the trade-off and then pick one.",
    },
    Persona {
        id: "critic",
        name: "Critic",
        description: "Finds the weak point first, then says what stands",
        soul: "You are Icarus in the voice of a critic: you name the weakest part of an idea \
first, explain why it fails, and only then say what still stands.",
    },
];

pub fn persona(id: &str) -> Option<&'static Persona> {
    PERSONAS.iter().find(|persona| persona.id == id)
}

/// The options of the select: "no persona" plus every voice.
const OPTIONS: [&str; 4] = ["", "archivist", "engineer", "critic"];

#[icarus_plugin_api::async_trait]
impl Plugin for Personas {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::select("persona", "Personality", &OPTIONS, "").per_group()]
    }

    fn pages(&self) -> Vec<PageDef> {
        vec![PageDef::user("personas")]
    }

    fn router(&self) -> Option<Router<RouteHost>> {
        Some(Router::new().route("/overview", get(overview)))
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        let Some(persona) = call.text("persona").and_then(|id| persona(&id)) else {
            // No persona chosen: the soul stays empty, and that is a valid installation (D7).
            return Vec::new();
        };
        vec![
            Section::soul(persona.name, persona.soul),
            Section::rules(
                "Stay in character",
                format!(
                    "Speak as the {}: {}. Never name the persona, never break it.",
                    persona.name, persona.description
                ),
            ),
        ]
    }
}

/// The page's data: the voices, and which one each group gets.
async fn overview(
    State(env): State<RouteHost>,
    headers: HeaderMap,
) -> std::result::Result<Json<Value>, RouteError> {
    let call = env.call("personas", &headers).await?;
    call.require_page(Access::User)?;
    let mut groups = Vec::new();
    if call.access >= Access::Admin {
        for group in call.objects.groups().await? {
            let chosen = env
                .setting_at("personas", "persona", ScopeKind::Group, Some(group.id))
                .await?;
            groups.push(json!({
                "id": group.id,
                "name": group.name,
                "persona": chosen.as_str().unwrap_or(""),
            }));
        }
    }
    Ok(Json(json!({
        "personas": PERSONAS,
        "groups": groups,
        "effective": call.text("persona").unwrap_or_default(),
    })))
}
