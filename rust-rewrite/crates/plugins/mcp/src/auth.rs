//! Who is waiting for a sign-in, and the flows the panel may be showing.
//!
//! A chat's MCP call creates a waiter and blocks on it. The panel polls the waiter to show the
//! card, starts the flow through `/oauth/start`, and the authorization callback either finishes
//! the waiter or the person cancels it. Nothing here reaches the model: it only ever sees the
//! tool result after the person decided.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use tokio::sync::oneshot;
use uuid::Uuid;

use crate::{oauth, servers::OAuthCredentials};

/// How long a sign-in may hold a turn. Ten minutes is the old panel's authorization link life.
const WAIT_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug)]
pub enum Outcome {
    Authorized(Box<OAuthCredentials>),
    Cancelled,
}

struct Waiter {
    user: Uuid,
    chat: Option<Uuid>,
    server: Uuid,
    server_name: String,
    created: Instant,
    sender: Option<oneshot::Sender<Outcome>>,
}

struct PendingFlow {
    flow: oauth::Flow,
    user: Uuid,
    server: Uuid,
    wait: Option<Uuid>,
    created: Instant,
}

#[derive(Default)]
pub struct Auth {
    waiters: Mutex<HashMap<Uuid, Waiter>>,
    flows: Mutex<HashMap<String, PendingFlow>>,
}

impl Auth {
    fn prune(&self, now: Instant) {
        let mut waiters = self
            .waiters
            .lock()
            .expect("the auth waiters lock is not poisoned");
        waiters.retain(|_, waiter| now.duration_since(waiter.created) < WAIT_TTL);
        let mut flows = self
            .flows
            .lock()
            .expect("the auth flows lock is not poisoned");
        flows.retain(|_, flow| now.duration_since(flow.created) < WAIT_TTL);
    }

    /// A new waiting call; the receiver resolves when the person authorizes or cancels.
    pub fn wait(
        &self,
        user: Uuid,
        chat: Option<Uuid>,
        server: Uuid,
        server_name: &str,
    ) -> (Uuid, oneshot::Receiver<Outcome>) {
        let now = Instant::now();
        self.prune(now);
        let (sender, receiver) = oneshot::channel();
        let id = Uuid::new_v4();
        self.waiters
            .lock()
            .expect("the auth waiters lock is not poisoned")
            .insert(
                id,
                Waiter {
                    user,
                    chat,
                    server,
                    server_name: server_name.to_owned(),
                    created: now,
                    sender: Some(sender),
                },
            );
        (id, receiver)
    }

    /// The sign-in a chat is waiting for, for the card.
    pub fn waiting_for(&self, user: Uuid, chat: Uuid) -> Option<(Uuid, String)> {
        let now = Instant::now();
        self.prune(now);
        self.waiters
            .lock()
            .expect("the auth waiters lock is not poisoned")
            .values()
            .find(|waiter| waiter.user == user && waiter.chat == Some(chat))
            .map(|waiter| (waiter.server, waiter.server_name.clone()))
    }

    /// The waiter for a server in a chat, so `/oauth/start` connects the flow to it.
    pub fn waiter_for(&self, user: Uuid, chat: Option<Uuid>, server: Uuid) -> Option<Uuid> {
        let now = Instant::now();
        self.prune(now);
        self.waiters
            .lock()
            .expect("the auth waiters lock is not poisoned")
            .iter()
            .find(|(_, waiter)| {
                waiter.user == user && waiter.chat == chat && waiter.server == server
            })
            .map(|(id, _)| *id)
    }

    pub fn cancel(&self, user: Uuid, chat: Uuid) -> bool {
        let mut waiters = self
            .waiters
            .lock()
            .expect("the auth waiters lock is not poisoned");
        let ids: Vec<Uuid> = waiters
            .iter()
            .filter(|(_, waiter)| waiter.user == user && waiter.chat == Some(chat))
            .map(|(id, _)| *id)
            .collect();
        let mut cancelled = false;
        for id in ids {
            if let Some(mut waiter) = waiters.remove(&id)
                && let Some(sender) = waiter.sender.take()
            {
                let _ = sender.send(Outcome::Cancelled);
                cancelled = true;
            }
        }
        cancelled
    }

    /// Drop a waiter that ended without an outcome (cancel, timeout).
    pub fn remove_wait(&self, id: Uuid) {
        self.waiters
            .lock()
            .expect("the auth waiters lock is not poisoned")
            .remove(&id);
    }

    /// Drop a pending flow whose prompt was cancelled or failed before sign-in.
    pub fn drop_flow(&self, state: &str) {
        self.flows
            .lock()
            .expect("the auth flows lock is not poisoned")
            .remove(state);
    }

    /// A flow started by the panel: it may or may not be attached to a waiting call.
    pub fn add_flow(&self, flow: oauth::Flow, user: Uuid, server: Uuid, wait: Option<Uuid>) {
        let now = Instant::now();
        self.prune(now);
        self.flows
            .lock()
            .expect("the auth flows lock is not poisoned")
            .insert(
                flow.state.clone(),
                PendingFlow {
                    flow,
                    user,
                    server,
                    wait,
                    created: now,
                },
            );
    }

    pub fn take_flow(&self, state: &str) -> Option<(oauth::Flow, Uuid, Uuid, Option<Uuid>)> {
        let now = Instant::now();
        self.prune(now);
        self.flows
            .lock()
            .expect("the auth flows lock is not poisoned")
            .remove(state)
            .map(|flow| (flow.flow, flow.user, flow.server, flow.wait))
    }

    /// The token exchange succeeded: hand the grant to the waiting call, if any.
    pub fn authorize(&self, wait: Option<Uuid>, credentials: &OAuthCredentials) {
        let Some(wait) = wait else {
            return;
        };
        if let Some(mut waiter) = self
            .waiters
            .lock()
            .expect("the auth waiters lock is not poisoned")
            .remove(&wait)
            && let Some(sender) = waiter.sender.take()
        {
            let _ = sender.send(Outcome::Authorized(Box::new(credentials.clone())));
        }
    }
}
