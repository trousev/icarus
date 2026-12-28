//! What happened, in plugin terms. The host runs the handlers after the turn, in dependency
//! order, in a spawned task; a failure is logged and never fails the turn.

use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// A turn finished and the answer is saved: auto-titles and memory extraction live here.
    TurnSettled {
        chat: Uuid,
    },
    ChatCreated {
        chat: Uuid,
    },
    ChatTitled {
        chat: Uuid,
        title: String,
    },
    PersonCreated {
        user: Uuid,
    },
    /// The installation's `embedding` (or another) model role changed. A plugin that stores
    /// vectors uses this to reindex what the old model produced.
    ModelRoleChanged {
        role: String,
        provider: String,
        model: String,
    },
}

impl Event {
    /// The name the panel and the log use (`turn.settled`).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::TurnSettled { .. } => "turn.settled",
            Self::ChatCreated { .. } => "chat.created",
            Self::ChatTitled { .. } => "chat.titled",
            Self::PersonCreated { .. } => "person.created",
            Self::ModelRoleChanged { .. } => "model_role.changed",
        }
    }

    /// The chat the event is about, when there is one.
    pub fn chat(&self) -> Option<Uuid> {
        match self {
            Self::TurnSettled { chat }
            | Self::ChatCreated { chat }
            | Self::ChatTitled { chat, .. } => Some(*chat),
            Self::PersonCreated { .. } | Self::ModelRoleChanged { .. } => None,
        }
    }
}
