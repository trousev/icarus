//! Send a message or local files to a person in Telegram: the explicit "send this to me / to
//! Vitya" request.
//!
//! The engine owns Telegram, identity, local-file access and the shared-group privacy rule. This
//! plugin only gives the model one write tool and a stable rule explaining when to use it.

use icarus_plugin_api::{
    ABI, Access, Call, Capability, DeliveryFile, DeliveryOutcome, JsonSchema, Manifest, Plugin,
    PromptPart, Recipient, Result, Section, Tool, ToolOut, schema_of,
};

pub struct Messaging;

static MANIFEST: Manifest = Manifest {
    id: "messaging",
    name: "Messaging",
    version: "0.1.0",
    description: "Send a direct message or files to a person on Telegram.",
    abi: ABI,
    requires: &[],
    capabilities: &[
        Capability::Tools,
        Capability::Context,
        Capability::Prompt(PromptPart::Rules),
        Capability::Delivery,
    ],
};

#[derive(JsonSchema, serde::Deserialize)]
struct SendFileArgs {
    /// Local file path exactly as the assistant sees it, for example `/workspace/books/book.epub`
    /// or `/workspace/chart.png`. Only workspace files, chat attachments and readable artifacts
    /// are allowed.
    path: String,
    /// A short caption to show with this file; omit when no caption is needed.
    #[serde(default)]
    caption: Option<String>,
}

#[derive(JsonSchema, serde::Deserialize)]
struct SendArgs {
    /// The recipient's exact display name (or a unique word from it), or "me" for the current person.
    recipient: String,
    /// The complete text to send. Leave empty or omit when sending only files.
    #[serde(default)]
    text: String,
    /// Local files or images to send as attachments. Omit for a text-only message.
    #[serde(default)]
    files: Vec<SendFileArgs>,
}

fn is_self_name(name: &str) -> bool {
    matches!(
        name.trim().trim_start_matches('@').to_lowercase().as_str(),
        "me" | "self" | "myself"
    )
}

fn recipient_list(recipients: &[Recipient]) -> String {
    recipients
        .iter()
        .map(|recipient| {
            let mut label = if recipient.is_self {
                format!("{} (you)", recipient.display_name)
            } else {
                recipient.display_name.clone()
            };
            if !recipient.telegram_ready {
                label.push_str(" (Telegram not ready)");
            }
            label
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn resolve<'a>(recipients: &'a [Recipient], name: &str) -> Result<&'a Recipient, String> {
    let wanted = name.trim().trim_start_matches('@');
    if wanted.is_empty() {
        return Err("The recipient is empty. Pass the person's display name or `me`.".to_owned());
    }
    if is_self_name(wanted) {
        return recipients
            .iter()
            .find(|recipient| recipient.is_self)
            .ok_or_else(|| "There is no signed-in person to send to.".to_owned());
    }
    let key = wanted.to_lowercase();
    let mut matches: Vec<&Recipient> = recipients
        .iter()
        .filter(|recipient| recipient.display_name.trim().to_lowercase() == key)
        .collect();
    if matches.is_empty() {
        matches = recipients
            .iter()
            .filter(|recipient| {
                recipient.display_name.split_whitespace().any(|word| {
                    word.trim_matches(|c: char| !c.is_alphanumeric())
                        .to_lowercase()
                        == key
                })
            })
            .collect();
    }
    match matches.as_slice() {
        [one] => Ok(*one),
        [] => Err(format!(
            "No reachable person is named `{wanted}`. You can message: {}.",
            recipient_list(recipients)
        )),
        _ => {
            let mut sorted = matches.clone();
            sorted.sort_by(|left, right| {
                left.display_name
                    .to_lowercase()
                    .cmp(&right.display_name.to_lowercase())
                    .then(left.id.cmp(&right.id))
            });
            let repeated = sorted
                .windows(2)
                .any(|pair| pair[0].display_name == pair[1].display_name);
            let names: Vec<String> = sorted
                .iter()
                .map(|recipient| {
                    if repeated {
                        format!(
                            "{} ({})",
                            recipient.display_name,
                            &recipient.id.to_string()[..8]
                        )
                    } else {
                        recipient.display_name.clone()
                    }
                })
                .collect();
            Err(format!(
                "More than one person matches `{wanted}`: {}. Ask the person which one they mean; do not send yet.",
                names.join(", ")
            ))
        }
    }
}

fn file_paths(outcome: &DeliveryOutcome) -> String {
    match &outcome.files_sent[..] {
        [] => String::new(),
        [one] => one.path.clone(),
        many => many
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>()
            .join(", "),
    }
}

fn file_failures(outcome: &DeliveryOutcome) -> String {
    outcome
        .file_errors
        .iter()
        .map(|failure| format!("`{}`: {}", failure.path, failure.reason))
        .collect::<Vec<_>>()
        .join("; ")
}

fn sent_summary(outcome: &DeliveryOutcome) -> String {
    let mut parts = Vec::new();
    if outcome.text_sent {
        if outcome.text_error.is_some() {
            parts.push("part of the message".to_owned());
        } else {
            parts.push("the message".to_owned());
        }
    }
    if !outcome.files_sent.is_empty() {
        let count = outcome.files_sent.len();
        let noun = if count == 1 { "file" } else { "files" };
        parts.push(format!("{count} {noun} ({})", file_paths(outcome)));
    }
    parts.join(" and ")
}

async fn send_message(args: SendArgs, call: Call) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "Sending messages or files is not allowed in a private conversation.",
        ));
    }
    let text = args.text.trim();
    let mut files = Vec::new();
    for file in args.files {
        let path = file.path.trim();
        if path.is_empty() {
            return Ok(ToolOut::error(
                "A file entry has an empty path. Pass the local path of each file to send.",
            ));
        }
        files.push(DeliveryFile {
            path: path.to_owned(),
            caption: file
                .caption
                .map(|caption| caption.trim().to_owned())
                .filter(|caption| !caption.is_empty()),
        });
    }
    if text.is_empty() && files.is_empty() {
        return Ok(ToolOut::error(
            "Nothing to send: pass message text, files, or both.",
        ));
    }
    let delivery = call.delivery()?;
    let recipients = delivery.recipients().await?;
    let recipient = match resolve(&recipients, &args.recipient) {
        Ok(recipient) => recipient,
        Err(reason) => return Ok(ToolOut::error(reason)),
    };
    match delivery.send(recipient.id, text, &files).await {
        Ok(outcome) => {
            let sent = sent_summary(&outcome);
            let mut failure_parts = Vec::new();
            if let Some(error) = &outcome.text_error {
                failure_parts.push(format!("the rest of the message: {error}"));
            }
            let files_failed = file_failures(&outcome);
            if !files_failed.is_empty() {
                failure_parts.push(files_failed);
            }
            let failures = failure_parts.join("; ");
            if sent.is_empty() {
                return Ok(ToolOut::error(format!(
                    "Could not send files to {} on Telegram: {}",
                    recipient.display_name, failures
                )));
            }
            if failures.is_empty() {
                if outcome.text_sent && outcome.files_sent.is_empty() {
                    Ok(ToolOut::text(format!(
                        "Sent the message to {} on Telegram.",
                        recipient.display_name
                    )))
                } else {
                    Ok(ToolOut::text(format!(
                        "Sent {sent} to {} on Telegram.",
                        recipient.display_name
                    )))
                }
            } else {
                Ok(ToolOut::text(format!(
                    "Sent {sent} to {} on Telegram, but could not send: {failures}.",
                    recipient.display_name
                )))
            }
        }
        Err(error) => Ok(ToolOut::error(format!(
            "Could not send to {} on Telegram: {error}",
            recipient.display_name
        ))),
    }
}

#[icarus_plugin_api::async_trait]
impl Plugin for Messaging {
    fn manifest(&self) -> &'static Manifest {
        &MANIFEST
    }

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool::write(
                "send_telegram_message",
                "Send a Telegram direct message and/or local files to the current person or to a person who shares a group with them. Pass `recipient` as `me` for the current person or as the person's display name; put message text in `text`, and exact local file paths with optional short captions in `files`. Use only when the person explicitly asks to send something — not for questions, drafts, reminders or hypothetical mentions. Send only the exact files the person named or referred to; never put local paths in `text`. If the result reports partial failure, say exactly what succeeded and what failed.",
            )
            .min_access(Access::User)
            .schema(schema_of::<SendArgs>())
            .handle(|args: SendArgs, call: Call| send_message(args, call)),
        ]
    }

    async fn context(&self, call: &Call) -> Option<String> {
        if call.private {
            return None;
        }
        let delivery = call.delivery().ok()?;
        let recipients = delivery.recipients().await.ok()?;
        if recipients.is_empty() {
            return None;
        }
        Some(format!(
            "Telegram recipients you can message: {}.",
            recipient_list(&recipients)
        ))
    }

    async fn prompt(&self, call: &Call) -> Vec<Section> {
        if call.private {
            return vec![Section::rules(
                "Telegram direct messages",
                "This is a private conversation: sending Telegram messages and files is unavailable here. Do not call `send_telegram_message` or claim that anything was sent.",
            )];
        }
        vec![Section::rules(
            "Telegram direct messages",
            "Use `send_telegram_message` only when the person actually asks to send, tell or deliver a message, text, file or image to someone (including themselves), for example \"send this to me on Telegram\", \"send this to Vitya\" or \"send the book to Vitya\". Questions about whether to send, drafts, reminders for later, and hypothetical or test mentions without an explicit instruction to send are not requests: do not send in those cases. When the person explicitly instructs you to use `send_telegram_message` with a recipient and content, do it. Telegram is the only delivery channel offered here; if the person asks for another channel, say that only Telegram is available. Resolve \"this\" to a complete, self-contained message or to the exact local file path the person named or clearly referred to: put message text in `text`, put file or image paths in `files` (never a local path in `text`), and add a short `caption` only when it helps. Send only the exact files the person named or referred to; never pick other workspace files on your own, and never send files in bulk unless the person named those exact files — if they ask for something vague like \"all my files\", ask which files they mean. Do not claim a file was sent if you have not seen its path in the conversation or workspace; if the path is missing, ask which file or tell them it was not found. For the current person pass `recipient: \"me\"`; otherwise pass the person's exact display name (or a unique word from it). If the request is ambiguous or more than one person matches, ask before sending. Report a send only after the tool succeeds; if the tool returns an error, nothing was sent: tell the person what failed and do not claim it was sent. If the tool result says some items failed, say exactly what succeeded and what failed.",
        )]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn recipients() -> Vec<Recipient> {
        vec![
            Recipient {
                id: Uuid::new_v4(),
                display_name: "Eval User".to_owned(),
                is_self: true,
                telegram_ready: true,
            },
            Recipient {
                id: Uuid::new_v4(),
                display_name: "Vitya".to_owned(),
                is_self: false,
                telegram_ready: true,
            },
            Recipient {
                id: Uuid::new_v4(),
                display_name: "Alex Ivanov".to_owned(),
                is_self: false,
                telegram_ready: true,
            },
            Recipient {
                id: Uuid::new_v4(),
                display_name: "Alex Petrov".to_owned(),
                is_self: false,
                telegram_ready: true,
            },
        ]
    }

    #[test]
    fn resolves_self_by_keyword_or_display_name() {
        let list = recipients();
        assert!(resolve(&list, "me").unwrap().is_self);
        assert!(resolve(&list, "Eval User").unwrap().is_self);
        assert_eq!(resolve(&list, "vitya").unwrap().display_name, "Vitya");
        assert_eq!(
            resolve(&list, "Alex Petrov").unwrap().display_name,
            "Alex Petrov"
        );
    }

    #[test]
    fn identical_display_names_keep_a_distinguishing_qualifier() {
        let list = vec![
            Recipient {
                id: Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap(),
                display_name: "Alex".to_owned(),
                is_self: false,
                telegram_ready: true,
            },
            Recipient {
                id: Uuid::parse_str("22222222-2222-4222-8222-222222222222").unwrap(),
                display_name: "Alex".to_owned(),
                is_self: false,
                telegram_ready: true,
            },
        ];
        let error = resolve(&list, "Alex").unwrap_err();
        assert!(error.contains("Alex (11111111)"), "{error}");
        assert!(error.contains("Alex (22222222)"), "{error}");
    }

    #[test]
    fn rejects_ambiguous_and_unknown_recipients() {
        let list = recipients();
        let ambiguous = resolve(&list, "Alex").unwrap_err();
        assert!(ambiguous.contains("More than one"), "{ambiguous}");
        assert!(ambiguous.contains("Alex Ivanov"), "{ambiguous}");
        assert!(ambiguous.contains("Alex Petrov"), "{ambiguous}");
        let reason = resolve(&list, "Maria").unwrap_err();
        assert!(reason.contains("No reachable person"));
        assert!(reason.contains("Vitya"));
    }
}
