//! Who is waiting for a sign-in, and the flows the panel may be showing.
//!
//! A chat's MCP call creates a waiter and blocks on it. The panel polls the waiter to show the
//! card, starts the flow through `/oauth/start`, and the authorization callback either finishes
//! the waiter or the person cancels it. Nothing here reaches the model: it only ever sees the
//! tool result after the person decided.

use std::{
    collections::HashMap,
    future::Future,
    sync::Mutex,
    time::{Duration, Instant},
};

use tokio::sync::{Mutex as AsyncMutex, oneshot};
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
    generation: u64,
}

#[derive(Default)]
pub struct Auth {
    waiters: Mutex<HashMap<Uuid, Waiter>>,
    flows: Mutex<HashMap<String, PendingFlow>>,
    /// Bumped when a person signs out of a server; in-flight refreshes and callbacks compare it.
    generations: Mutex<HashMap<(Uuid, Uuid), u64>>,
    /// Serializes grant writes against sign-out, so a refresh started before sign-out cannot
    /// recreate the old grant after it was cleared.
    grants: AsyncMutex<()>,
}

impl Auth {
    pub fn generation(&self, user: Uuid, server: Uuid) -> u64 {
        self.generations
            .lock()
            .expect("the auth generations lock is not poisoned")
            .get(&(user, server))
            .copied()
            .unwrap_or(0)
    }

    fn bump_generation(&self, user: Uuid, server: Uuid) {
        let mut generations = self
            .generations
            .lock()
            .expect("the auth generations lock is not poisoned");
        *generations.entry((user, server)).or_insert(0) += 1;
    }

    /// Write a grant only if nobody signed out since `generation` was observed.
    pub async fn write_if_current<F>(
        &self,
        user: Uuid,
        server: Uuid,
        generation: Option<u64>,
        write: F,
    ) -> anyhow::Result<bool>
    where
        F: Future<Output = anyhow::Result<()>> + Send,
    {
        let _guard = self.grants.lock().await;
        if let Some(generation) = generation
            && self.generation(user, server) != generation
        {
            return Ok(false);
        }
        write.await?;
        Ok(true)
    }

    /// Clear a person's grant and fence off any authorization or refresh already in flight.
    pub async fn sign_out<F>(&self, user: Uuid, server: Uuid, remove: F) -> anyhow::Result<()>
    where
        F: Future<Output = anyhow::Result<()>> + Send,
    {
        let _guard = self.grants.lock().await;
        self.bump_generation(user, server);
        self.cancel_server(user, server);
        remove.await
    }

    fn cancel_server(&self, user: Uuid, server: Uuid) {
        let mut waiters = self
            .waiters
            .lock()
            .expect("the auth waiters lock is not poisoned");
        let ids: Vec<Uuid> = waiters
            .iter()
            .filter(|(_, waiter)| waiter.user == user && waiter.server == server)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some(mut waiter) = waiters.remove(&id)
                && let Some(sender) = waiter.sender.take()
            {
                let _ = sender.send(Outcome::Cancelled);
            }
        }
        let mut flows = self
            .flows
            .lock()
            .expect("the auth flows lock is not poisoned");
        flows.retain(|_, flow| !(flow.user == user && flow.server == server));
    }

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
        let generation = self.generation(user, server);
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
                    generation,
                },
            );
    }

    pub fn take_flow(&self, state: &str) -> Option<(oauth::Flow, Uuid, Uuid, Option<Uuid>, u64)> {
        let now = Instant::now();
        self.prune(now);
        self.flows
            .lock()
            .expect("the auth flows lock is not poisoned")
            .remove(state)
            .map(|flow| {
                (
                    flow.flow,
                    flow.user,
                    flow.server,
                    flow.wait,
                    flow.generation,
                )
            })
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
