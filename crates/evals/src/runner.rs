//! One case: the conversation, the model loop and the tool calls, recorded step by step.

use icarus_plugin_api::{Event, Settings};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    dataset::Case,
    provider::Model,
    surface::Surface,
    world::{DeliveryRecord, PluginCall, World},
};

#[derive(Clone, Debug, Serialize)]
pub struct CallView {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Step {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<CallView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Per-turn volatile context the plugin added to this user message, as the bridge does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
}

impl Step {
    fn user(content: &str, context: Option<String>) -> Self {
        Self {
            role: "user".to_owned(),
            content: content.to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            tool_name: None,
            context,
            is_error: false,
        }
    }

    fn assistant(content: &str, tool_calls: Vec<CallView>) -> Self {
        Self {
            role: "assistant".to_owned(),
            content: content.to_owned(),
            tool_calls,
            tool_call_id: None,
            tool_name: None,
            context: None,
            is_error: false,
        }
    }

    fn tool(name: &str, call_id: &str, content: String, is_error: bool) -> Self {
        Self {
            role: "tool".to_owned(),
            content,
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.to_owned()),
            tool_name: Some(name.to_owned()),
            context: None,
            is_error,
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Serialize)]
pub struct CaseRun {
    pub system: String,
    pub steps: Vec<Step>,
    /// The chat title after the plugin's event handlers, when the case had a chat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Completions the plugin asked the engine for, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_calls: Vec<PluginCall>,
    /// The person's folder names after the plugin's tools, when the case has any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    /// The current chat's folder name after the plugin's tools.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_folder: Option<String>,
    /// Successful Telegram direct messages the plugin sent during the case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliveries: Vec<DeliveryRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub async fn run(
    surface: &Surface,
    model: &Model,
    case: &Case,
    world: &World,
    system: &str,
    settings: &Settings,
    max_steps: usize,
) -> CaseRun {
    let mut steps = Vec::new();
    let mut messages = vec![json!({"role": "system", "content": system})];
    let mut error = None;

    'conversation: for message in &case.messages {
        if message.role == "assistant" {
            steps.push(Step::assistant(&message.content, Vec::new()));
            messages.push(json!({"role": "assistant", "content": message.content}));
            continue;
        }

        let context = surface.context(settings, world).await;
        let sent = match &context {
            Some(context) => format!(
                "{}\n\n<icarus-context>\n{context}\n</icarus-context>",
                message.content
            ),
            None => message.content.clone(),
        };
        steps.push(Step::user(&message.content, context));
        messages.push(json!({"role": "user", "content": sent}));

        let mut finished = false;
        for _ in 0..max_steps {
            // Collections can grow during the turn (get_tools probes an MCP server), so the
            // tool definitions are rebuilt before every model step.
            let tools = if case.tools {
                surface.openai_tools(settings, world, world.private()).await
            } else {
                Vec::new()
            };
            let answer = match model.chat(&messages, &tools).await {
                Ok(answer) => answer,
                Err(error) => {
                    return CaseRun {
                        system: system.to_owned(),
                        steps,
                        title: None,
                        plugin_calls: Vec::new(),
                        folders: world.folder_names(),
                        chat_folder: world.chat_folder(),
                        deliveries: world.deliveries(),
                        error: Some(format!("{error:#}")),
                    };
                }
            };
            let content = answer["content"].as_str().unwrap_or_default().to_owned();
            let calls = calls_of(&answer);
            if calls.is_empty() {
                steps.push(Step::assistant(&content, Vec::new()));
                messages.push(json!({"role": "assistant", "content": content}));
                finished = true;
                break;
            }

            steps.push(Step::assistant(&content, calls.clone()));
            messages.push(assistant_message(&content, &calls));
            for call in &calls {
                let (text, is_error) = match surface
                    .call_tool(&call.name, &call.arguments, settings, world)
                    .await
                {
                    Ok(result) => result,
                    Err(error) => (format!("{error:#}"), true),
                };
                steps.push(Step::tool(&call.name, &call.id, text.clone(), is_error));
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call.id,
                    "content": text,
                }));
            }
        }
        if !finished {
            error = Some(format!(
                "the model did not finish the case after {max_steps} turns"
            ));
            break 'conversation;
        }
    }

    // The turn is saved and settled: the same point where the service hands `turn.settled` to
    // every plugin that declared `Events`, titles and memory among them.
    if error.is_none() {
        world.save(&steps);
        if let Some(chat) = world.chat()
            && let Err(failure) = surface
                .emit(&Event::TurnSettled { chat: chat.id }, settings, world)
                .await
        {
            error = Some(format!("the plugin's turn.settled handler: {failure:#}"));
        }
    }

    CaseRun {
        system: system.to_owned(),
        steps,
        title: world.title(),
        plugin_calls: world.plugin_calls(),
        folders: world.folder_names(),
        chat_folder: world.chat_folder(),
        deliveries: world.deliveries(),
        error,
    }
}

fn calls_of(message: &Value) -> Vec<CallView> {
    message["tool_calls"]
        .as_array()
        .map(|calls| {
            calls
                .iter()
                .enumerate()
                .filter_map(|(index, call)| {
                    let name = call["function"]["name"].as_str()?.to_owned();
                    let id = call["id"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("call_{index}"));
                    let arguments = match &call["function"]["arguments"] {
                        Value::String(text) => text.clone(),
                        Value::Null => "{}".to_owned(),
                        other => other.to_string(),
                    };
                    Some(CallView {
                        id,
                        name,
                        arguments,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn assistant_message(content: &str, calls: &[CallView]) -> Value {
    json!({
        "role": "assistant",
        "content": content,
        "tool_calls": calls
            .iter()
            .map(|call| json!({
                "id": call.id,
                "type": "function",
                "function": {"name": call.name, "arguments": call.arguments},
            }))
            .collect::<Vec<_>>(),
    })
}

/// The transcript as the judge reads it: the prompt, then every message and tool call.
pub fn render(run: &CaseRun) -> String {
    let mut lines = vec![
        "[system prompt]".to_owned(),
        run.system.trim().to_owned(),
        String::new(),
    ];
    for step in &run.steps {
        match step.role.as_str() {
            "user" => {
                lines.push("[user]".to_owned());
                lines.push(step.content.clone());
                if let Some(context) = &step.context {
                    lines.push("[volatile context]".to_owned());
                    lines.push(context.clone());
                }
            }
            "assistant" => {
                lines.push("[assistant]".to_owned());
                lines.push(step.content.clone());
                for call in &step.tool_calls {
                    lines.push(format!("[tool call] {}({})", call.name, call.arguments));
                }
            }
            "tool" => {
                lines.push(format!(
                    "[tool result{}{}]",
                    step.tool_name
                        .as_deref()
                        .map(|name| format!(" {name}"))
                        .unwrap_or_default(),
                    if step.is_error { ", error" } else { "" },
                ));
                lines.push(step.content.clone());
            }
            other => {
                lines.push(format!("[{other}]"));
                lines.push(step.content.clone());
            }
        }
        lines.push(String::new());
    }
    if let Some(title) = &run.title {
        lines.push("[chat title]".to_owned());
        lines.push(title.clone());
        lines.push(String::new());
    }
    for delivery in &run.deliveries {
        lines.push("[sent Telegram message]".to_owned());
        lines.push(format!("to: {}", delivery.to));
        if !delivery.text.is_empty() {
            lines.push(delivery.text.clone());
        }
        for file in &delivery.files {
            lines.push(format!("file: {}", file.path));
            if let Some(caption) = &file.caption {
                lines.push(format!("caption: {caption}"));
            }
        }
        lines.push(String::new());
    }
    for call in &run.plugin_calls {
        lines.push(format!(
            "[a completion the plugin asked for: {}]",
            call.role
        ));
        if let Some(system) = &call.system {
            lines.push(format!("[its system prompt] {system}"));
        }
        lines.push(format!("[its prompt] {}", call.prompt));
        lines.push(format!("[its answer] {}", call.answer));
        lines.push(String::new());
    }
    if !run.folders.is_empty() || run.chat_folder.is_some() {
        lines.push("[folders]".to_owned());
        lines.push(serde_json::to_string(&run.folders).unwrap_or_else(|_| "[]".to_owned()));
        lines.push(String::new());
        lines.push(format!(
            "[chat folder] {}",
            run.chat_folder.as_deref().unwrap_or("none")
        ));
        lines.push(String::new());
    }
    if let Some(error) = &run.error {
        lines.push(format!("[harness error] {error}"));
    }
    lines.join("\n").trim_end().to_owned()
}
