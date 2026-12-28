//! Slash commands a plugin adds to the chat. The engine owns parsing, palette, permissions and
//! rendering; the plugin owns only the command's answer.

use std::{future::Future, pin::Pin, sync::Arc};

use icarus_core::Access;

use crate::{Call, Result};

/// What a command answers in the feed. An error is a chip with a polite failure, not a crash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOut {
    pub text: String,
    pub failed: bool,
}

impl CommandOut {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            failed: false,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            failed: true,
        }
    }
}

type Handler = Arc<
    dyn Fn(String, Call) -> Pin<Box<dyn Future<Output = Result<CommandOut>> + Send>> + Send + Sync,
>;

/// One slash command. The name is global (without the slash); arguments are the rest of the line.
pub struct Command {
    pub name: &'static str,
    pub description: &'static str,
    pub argument_hint: Option<&'static str>,
    pub min_access: Access,
    handler: Option<Handler>,
}

impl Command {
    pub fn new(name: &'static str, description: &'static str) -> Self {
        Self {
            name,
            description,
            argument_hint: None,
            min_access: Access::User,
            handler: None,
        }
    }

    pub fn argument_hint(mut self, hint: &'static str) -> Self {
        self.argument_hint = Some(hint);
        self
    }

    /// The command is neither offered nor callable below this level.
    pub fn min_access(mut self, access: Access) -> Self {
        self.min_access = access;
        self
    }

    /// The handler: the raw argument text after the command name, already trimmed.
    pub fn handle<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(String, Call) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<CommandOut>> + Send + 'static,
    {
        let handler = Arc::new(handler);
        self.handler = Some(Arc::new(move |args: String, call: Call| {
            let handler = handler.clone();
            Box::pin(async move { handler(args, call).await })
        }));
        self
    }

    pub async fn call(&self, args: String, call: Call) -> Result<CommandOut> {
        let Some(handler) = self.handler.clone() else {
            anyhow::bail!("the command `{}` has no handler", self.name);
        };
        handler(args, call).await
    }

    pub fn has_handler(&self) -> bool {
        self.handler.is_some()
    }
}
