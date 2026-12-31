//! AI titles: a rename tool and a cheap-model event handler.
//!
//! The engine still writes the placeholder from the first line of the prompt; this plugin refines
//! it once, on `turn.settled`, and never touches a title a person chose themselves.

use icarus_core::{Access, TITLE_LIMIT, title_of};
use icarus_plugin_api::{
    ABI, Call, Capability, Event, JsonSchema, Manifest, ModelRequest, Plugin, Result, Role,
    SettingDef, Tool, ToolOut, schema_of,
};

pub struct Titles;

const ATTACHMENT_NOTE: &str = "[icarus:attachments]";
const OLD_OPENAI_TITLE_LIMIT: usize = 120;
const MODEL_PROMPT_LIMIT: usize = 2000;

/// Titles the old service stored before a conversation had a name of its own, or when the model
/// could not name it. Non-ASCII words are escaped to keep the source English-only.
const LEGACY_PLACEHOLDERS: &[&str] = &[
    "New chat",
    "Media",
    "Attachment",
    "Recovered session",
    // Russian "New chat"
    "\u{041d}\u{043e}\u{0432}\u{044b}\u{0439} \u{0447}\u{0430}\u{0442}",
    // Russian "New conversation"
    "\u{041d}\u{043e}\u{0432}\u{044b}\u{0439} \u{0440}\u{0430}\u{0437}\u{0433}\u{043e}\u{0432}\u{043e}\u{0440}",
    // Russian "Conversation in Telegram"
    "\u{0420}\u{0430}\u{0437}\u{0433}\u{043e}\u{0432}\u{043e}\u{0440} \u{0432} Telegram",
    // Russian "Conversation through API"
    "\u{0420}\u{0430}\u{0437}\u{0433}\u{043e}\u{0432}\u{043e}\u{0440} \u{0447}\u{0435}\u{0440}\u{0435}\u{0437} API",
];

/// Greetings the legacy heuristic ignored when it took the first phrase of a message as the title.
const LEGACY_EMPTY_WORDS: &[&str] = &[
    // Russian greetings: privet, privetstvuyu, zdravstvuy, zdravstvuyte, khay, khello
    "\u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}",
    "\u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}\u{0441}\u{0442}\u{0432}\u{0443}\u{044e}",
    "\u{0437}\u{0434}\u{0440}\u{0430}\u{0432}\u{0441}\u{0442}\u{0432}\u{0443}\u{0439}",
    "\u{0437}\u{0434}\u{0440}\u{0430}\u{0432}\u{0441}\u{0442}\u{0432}\u{0443}\u{0439}\u{0442}\u{0435}",
    "\u{0445}\u{0430}\u{0439}",
    "\u{0445}\u{0435}\u{043b}\u{043b}\u{043e}",
    "hello",
    "hi",
    "hey",
    // Russian dobrýy, dobroe, den, vecher, utro, ikar, ikarus, slushay, smotri, nu, tak, a, i, ey
    "\u{0434}\u{043e}\u{0431}\u{0440}\u{044b}\u{0439}",
    "\u{0434}\u{043e}\u{0431}\u{0440}\u{043e}\u{0435}",
    "\u{0434}\u{0435}\u{043d}\u{044c}",
    "\u{0432}\u{0435}\u{0447}\u{0435}\u{0440}",
    "\u{0443}\u{0442}\u{0440}\u{043e}",
    "\u{0438}\u{043a}\u{0430}\u{0440}",
    "\u{0438}\u{043a}\u{0430}\u{0440}\u{0443}\u{0441}",
    "icarus",
    "\u{0441}\u{043b}\u{0443}\u{0448}\u{0430}\u{0439}",
    "\u{0441}\u{043c}\u{043e}\u{0442}\u{0440}\u{0438}",
    "\u{043d}\u{0443}",
    "\u{0442}\u{0430}\u{043a}",
    "\u{0430}",
    "\u{0438}",
    "\u{044d}\u{0439}",
];

/// The legacy fallback title (the old service's fallback when it could not make one).
const LEGACY_FALLBACK: &str = "\u{041d}\u{043e}\u{0432}\u{044b}\u{0439} \u{0440}\u{0430}\u{0437}\u{0433}\u{043e}\u{0432}\u{043e}\u{0440}";

/// The Russian word for a voice message, used in the legacy voice-message prefix.
const LEGACY_VOICE_WORD: &str =
    "\u{0433}\u{043e}\u{043b}\u{043e}\u{0441}\u{043e}\u{0432}\u{043e}\u{0435}";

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

const LIMIT: usize = TITLE_LIMIT;

/// The title prompt; the character budget is the sidebar's width.
fn title_prompt() -> String {
    format!(
        "Give the conversation a short title of two to four words, in the language of the \
         conversation. It has to fit a narrow sidebar: at most {LIMIT} characters, no quotes, no \
         trailing punctuation. Name what the conversation is about, not its first words. Answer \
         with the title only."
    )
}

#[derive(JsonSchema, serde::Deserialize)]
struct RenameArgs {
    /// The new name of the chat: short enough for the sidebar, no quotes, no trailing punctuation.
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
            Tool::write(
                "rename_chat",
                "Rename the current chat, only when the person asks for a new name",
            )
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
        if call.private || call.boolean("auto") == Some(false) {
            return Ok(());
        }
        let Some(chat) = call.objects.chat(*chat).await? else {
            return Ok(());
        };
        let history = call.objects.history(chat.id).await?;
        let Some(first) = history
            .iter()
            .find(|message| message.role == "user" && !human_text(&message.text).is_empty())
        else {
            return Ok(());
        };
        // Only an engine or legacy placeholder is ours to replace: a title a person chose is not.
        if let Some(current) = chat.title.as_deref()
            && !is_placeholder_title(current, &first.text)
        {
            return Ok(());
        }
        let text = human_text(&first.text);
        let prompt: String = legacy_without_voice_marker(text)
            .chars()
            .take(MODEL_PROMPT_LIMIT)
            .collect();
        let title = match call.model() {
            Ok(model) => {
                // Reasoning models count hidden thinking against max_tokens; a tiny cap leaves
                // no room for the title. The prompt and clean() already bound the answer.
                let request = ModelRequest::new(&prompt).system(title_prompt());
                match model.complete(Role::Cheap, request).await {
                    Ok(answer) => clean(&answer),
                    Err(_) => title_of(&prompt),
                }
            }
            Err(_) => title_of(&prompt),
        };
        if title.is_empty() {
            return Ok(());
        }
        call.objects.rename_chat(chat.id, &title).await?;
        Ok(())
    }
}

/// The person's text without the service attachment note the engine appends after it.
fn human_text(text: &str) -> &str {
    text.split(ATTACHMENT_NOTE).next().unwrap_or(text).trim()
}

/// Whether a stored title is one the engine or the legacy import wrote, not one a person chose.
fn is_placeholder_title(title: &str, first_text: &str) -> bool {
    let title = title.trim();
    if title.is_empty() {
        return true;
    }
    let text = human_text(first_text);
    if text.is_empty() {
        return false;
    }
    let lower = title.to_lowercase();
    if LEGACY_PLACEHOLDERS
        .iter()
        .any(|placeholder| placeholder.to_lowercase() == lower)
    {
        return true;
    }
    if title == title_of(text) {
        return true;
    }
    // The old OpenAI entry used the raw trimmed prompt cut to 120 characters.
    let old_openai: String = first_text
        .trim()
        .chars()
        .take(OLD_OPENAI_TITLE_LIMIT)
        .collect();
    if title == old_openai {
        return true;
    }
    let without_voice = legacy_without_voice_marker(text);
    let sources: Vec<&str> = if without_voice == text {
        vec![text]
    } else {
        vec![text, without_voice]
    };
    for source in sources {
        let legacy = legacy_title_from_text(source);
        if lower == legacy.to_lowercase() {
            return true;
        }
        if lower == legacy_cut_47(&legacy).to_lowercase() {
            return true;
        }
    }
    false
}

/// Drop the leading `[voice message ...]` marker the legacy service stripped before titling.
fn legacy_without_voice_marker(text: &str) -> &str {
    let trimmed = text.trim_start();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return text;
    };
    let Some((marker, after)) = rest.split_once(']') else {
        return text;
    };
    let marker = marker.to_lowercase();
    if marker.starts_with("voice") || marker.starts_with(LEGACY_VOICE_WORD) {
        after.trim_start()
    } else {
        text
    }
}

/// The old TypeScript `titleFromText`: the first meaningful phrase, at most six words and 48
/// characters. A short port keeps legacy imported titles recognizable as placeholders.
fn legacy_title_from_text(text: &str) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return LEGACY_FALLBACK.to_owned();
    }
    for raw in clean.split(['.', '!', '?', ';', '\n']) {
        let clause = raw
            .trim()
            .trim_start_matches(['-', '\u{2014}', '\u{2013}', ',', ':'])
            .trim();
        if clause.is_empty() || legacy_is_blank(clause) {
            continue;
        }
        let stripped = legacy_strip_lead_words(clause);
        if stripped.is_empty() || legacy_is_blank(&stripped) {
            continue;
        }
        let capped = legacy_cap(&stripped);
        let trimmed = capped
            .trim_end_matches(|character: char| {
                matches!(
                    character,
                    ',' | ';' | ':' | '.' | '-' | '\u{2014}' | '\u{2013}'
                )
            })
            .trim();
        let title = legacy_up_first(trimmed);
        return if title.is_empty() {
            LEGACY_FALLBACK.to_owned()
        } else {
            title
        };
    }
    let title = legacy_up_first(&legacy_cap(&clean));
    if title.is_empty() {
        LEGACY_FALLBACK.to_owned()
    } else {
        title
    }
}

fn legacy_cut_47(title: &str) -> String {
    if title.chars().count() < 47 {
        return title.to_owned();
    }
    let cut: String = title.chars().take(46).collect();
    format!("{}\u{2026}", cut.trim_end())
}

fn legacy_is_blank(phrase: &str) -> bool {
    let cleaned: String = phrase
        .to_lowercase()
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character.is_whitespace() {
                character
            } else {
                ' '
            }
        })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    words.is_empty() || words.iter().all(|word| LEGACY_EMPTY_WORDS.contains(word))
}

fn legacy_strip_lead_words(phrase: &str) -> String {
    let mut words: Vec<&str> = phrase.split_whitespace().collect();
    while let Some(first) = words.first() {
        let head: String = first
            .to_lowercase()
            .chars()
            .filter(|character| character.is_alphanumeric())
            .collect();
        if !LEGACY_EMPTY_WORDS.contains(&head.as_str()) {
            break;
        }
        words.remove(0);
    }
    words.join(" ")
}

fn legacy_cap(phrase: &str) -> String {
    let mut words: Vec<&str> = phrase.split_whitespace().take(6).collect();
    let mut text = words.join(" ");
    while text.chars().count() > 48 && words.len() > 1 {
        words.pop();
        text = words.join(" ");
    }
    text
}

fn legacy_up_first(text: &str) -> String {
    let mut characters = text.chars();
    let Some(first) = characters.next() else {
        return String::new();
    };
    first.to_uppercase().chain(characters).collect()
}

/// One short line, no quotes around it, cut to what the sidebar shows at a word boundary.
fn clean(title: &str) -> String {
    let text = title
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .trim_matches(|c: char| c == '"' || c == '\'' || c == '«' || c == '»');
    if text.chars().count() <= LIMIT {
        return text.to_owned();
    }
    // The ellipsis is part of the width, so the last character goes to it.
    let mut cut: String = text.chars().take(LIMIT - 1).collect();
    if let Some(space) = cut.rfind(' ') {
        cut.truncate(space);
    }
    let cut = cut.trim_end_matches(|c: char| c.is_whitespace() || ",.:;!?—-".contains(c));
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_one_short_line() {
        assert_eq!(clean("  «Deploying the app»\n extra"), "Deploying the app");
        assert_eq!(clean(""), "");
        assert_eq!(clean("Postgres and SQLite"), "Postgres and SQLite");
    }

    #[test]
    fn a_long_title_is_cut_between_words() {
        assert_eq!(
            clean("Deploying the app to a production cluster"),
            "Deploying the app to a…"
        );
        assert_eq!(
            clean(&"x".repeat(80)),
            format!("{}…", "x".repeat(LIMIT - 1))
        );
        let long = "Deploying the app: a long story about clusters";
        assert_eq!(clean(long), "Deploying the app: a long story…");
        assert!(clean(long).chars().count() <= LIMIT);
    }

    #[test]
    fn legacy_and_engine_placeholders_are_recognized() {
        let text = "Hello, Icarus! Help me figure out how to set up memory.";
        assert!(is_placeholder_title(&title_of(text), text));
        assert!(is_placeholder_title(
            "\u{0420}\u{0430}\u{0437}\u{0433}\u{043e}\u{0432}\u{043e}\u{0440} \u{0432} Telegram",
            text
        ));
        assert!(is_placeholder_title("Media", text));
        assert!(is_placeholder_title("Help me figure out how to", text));
        assert!(is_placeholder_title(
            &text
                .trim()
                .chars()
                .take(OLD_OPENAI_TITLE_LIMIT)
                .collect::<String>(),
            text
        ));
        assert!(is_placeholder_title("Recovered session", text));
        let voice = "[voice message, 12s] Which paint for the kitchen?";
        assert!(is_placeholder_title("Which paint for the kitchen", voice));
        assert_eq!(
            legacy_without_voice_marker(voice),
            "Which paint for the kitchen?"
        );
        assert_eq!(
            legacy_without_voice_marker("[I like your voice] keep this"),
            "[I like your voice] keep this"
        );
        let long = "x".repeat(60);
        let legacy = legacy_title_from_text(&long);
        assert!(legacy.chars().count() >= 47);
        assert!(is_placeholder_title(&legacy_cut_47(&legacy), &long));
    }

    #[test]
    fn manual_titles_and_attachment_only_messages_are_not_placeholders() {
        let text = "Q3 roadmap review and priorities for the quarter.";
        assert!(!is_placeholder_title("Q3 roadmap", text));
        let words = "I started learning Japanese every evening after work.";
        assert!(!is_placeholder_title("Japanese evenings", words));
        let attachment_only =
            "[icarus:attachments]\n- /sessions/uploads/id \u{2014} telegram-900-1.jpg";
        assert!(!is_placeholder_title("telegram-900-1.jpg", attachment_only));
        assert_eq!(human_text(attachment_only), "");
    }
}
