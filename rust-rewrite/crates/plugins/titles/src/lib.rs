//! AI titles: a rename tool and a cheap-model event handler.
//!
//! The engine still writes the placeholder from the first line of the prompt; this plugin refines
//! it once, on `turn.settled`, and never touches a title a person chose themselves.

use icarus_core::{Access, title_of};
use icarus_plugin_api::{
    ABI, Call, Capability, Event, JsonSchema, Manifest, ModelRequest, Plugin, Result, Role,
    SettingDef, Tool, ToolOut, schema_of,
};

pub struct Titles;

static MANIFEST: Manifest = Manifest {
    id: "titles",
    name: "AI titles",
    version: "0.1.0",
    description: "Names a conversation from its first exchange.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Tools,
        Capability::Objects,
        Capability::Events,
        Capability::Settings,
        Capability::Model,
    ],
};

const SYSTEM: &str = "Give the conversation a title of three to six words, in the language of the \
conversation. No quotes, no trailing punctuation. Answer with the title only.";

const LIMIT: usize = 60;

#[derive(JsonSchema, serde::Deserialize)]
struct RenameArgs {
    /// The new name of the chat.
    title: String,
}

#[icarus_plugin_api::async_trait]
impl Plugin for Titles {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn settings(&self) -> Vec<SettingDef> {
        vec![SettingDef::boolean(
            "auto",
            "Name new chats automatically",
            true,
        )]
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::new("rename_chat", "Name the current chat from what it is about")
                .min_access(Access::User)
                .schema(schema_of::<RenameArgs>())
                .handle(|args: RenameArgs, call: Call| async move {
                    let title = clean(&args.title);
                    if title.is_empty() {
                        return Ok(ToolOut::error("an empty title names nothing"));
                    }
                    call.objects.rename_chat(call.chat_id()?, &title).await?;
                    Ok(ToolOut::text(format!("The chat is now called “{title}”.")))
                }),
        ]
    }

    async fn event(&self, event: &Event, call: &Call) -> Result<()> {
        let Event::TurnSettled { chat } = event else {
            return Ok(());
        };
        if call.boolean("auto") == Some(false) {
            return Ok(());
        }
        let Some(chat) = call.objects.chat(*chat).await? else {
            return Ok(());
        };
        let history = call.objects.history(chat.id).await?;
        let Some(first) = history.iter().find(|message| message.role == "user") else {
            return Ok(());
        };
        // Only the engine's placeholder is ours to replace: a title a person chose is not.
        if chat.title.as_deref() != Some(title_of(&first.text).as_str()) {
            return Ok(());
        }
        let title = match call.model() {
            Ok(model) => {
                let request = ModelRequest::new(&first.text).system(SYSTEM).max_tokens(32);
                clean(&model.complete(Role::Cheap, request).await?)
            }
            Err(_) => title_of(&first.text),
        };
        if title.is_empty() {
            return Ok(());
        }
        call.objects.rename_chat(chat.id, &title).await?;
        Ok(())
    }
}

/// One line, no quotes around it, short enough for the sidebar.
fn clean(title: &str) -> String {
    let text = title
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .trim_matches(|c: char| c == '"' || c == '\'' || c == '«' || c == '»');
    text.chars()
        .take(LIMIT)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_one_short_line() {
        assert_eq!(clean("  «Deploying the app»\n extra"), "Deploying the app");
        assert_eq!(clean(""), "");
        assert_eq!(clean(&"x".repeat(80)).chars().count(), 60);
    }
}
