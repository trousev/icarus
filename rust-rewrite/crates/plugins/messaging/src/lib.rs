//! Send a message to a person in Telegram: the explicit "send this to me / to Vitya" request.
//!
//! The engine owns Telegram, identity and the shared-group privacy rule. This plugin only gives
//! the model one write tool and a stable rule explaining when to use it.

use icarus_plugin_api::{
    ABI, Access, Call, Capability, JsonSchema, Manifest, Plugin, PromptPart, Recipient, Result,
    Section, Tool, ToolOut, schema_of,
};

pub struct Messaging;

static MANIFEST: Manifest = Manifest {
    id: "messaging",
    name: "Messaging",
    version: "0.1.0",
    description: "Send a direct message to a person on Telegram.",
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
struct SendArgs {
    /// The recipient's exact display name (or a unique word from it), or "me" for the current person.
    recipient: String,
    /// The complete text to send.
    text: String,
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

async fn send_message(args: SendArgs, call: Call) -> Result<ToolOut> {
    if call.private {
        return Ok(ToolOut::error(
            "Sending messages is not allowed in a private conversation.",
        ));
    }
    let text = args.text.trim();
    if text.is_empty() {
        return Ok(ToolOut::error(
            "The message text is empty. Pass the complete text to send.",
        ));
    }
    let delivery = call.delivery()?;
    let recipients = delivery.recipients().await?;
    let recipient = match resolve(&recipients, &args.recipient) {
        Ok(recipient) => recipient,
        Err(reason) => return Ok(ToolOut::error(reason)),
    };
    match delivery.send(recipient.id, text).await {
        Ok(()) => Ok(ToolOut::text(format!(
            "Sent the message to {} on Telegram.",
            recipient.display_name
        ))),
        Err(error) => Ok(ToolOut::error(format!(
            "Could not send a Telegram message to {}: {error}",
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
                "Send a Telegram direct message to the current person or to a person who shares a group with them. Use only when the person actually asks to send, tell or deliver something, or explicitly instructs you to use this tool; questions, drafts, reminders and hypothetical mentions are not requests. Pass `recipient` as `me` for the current person or as the person's display name, and `text` as the complete message.",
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
                "This is a private conversation: sending Telegram messages is unavailable here. Do not call `send_telegram_message` or claim that anything was sent.",
            )];
        }
        vec![Section::rules(
            "Telegram direct messages",
            "Use `send_telegram_message` only when the person actually asks to send, tell or deliver a message or text to someone (including themselves), for example \"send this to me on Telegram\" or \"send this to Vitya\". Questions about whether to send, drafts, reminders for later, and hypothetical or test mentions without an explicit instruction to send are not requests: do not send in those cases. When the person explicitly instructs you to use `send_telegram_message` with a recipient and text, do it. Telegram is the only delivery channel offered here; if the person asks for another channel, say that only Telegram is available. Resolve \"this\" to a complete, self-contained message from the conversation and put the full text in `text`; do not send a bare pointer like \"see above\". For the current person pass `recipient: \"me\"`; otherwise pass the person's exact display name (or a unique word from it). If the request is ambiguous or more than one person matches, ask before sending. Report a send only after the tool succeeds; if the tool returns an error, tell the person what failed and do not claim it was sent.",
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
