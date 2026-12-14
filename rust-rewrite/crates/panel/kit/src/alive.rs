//! A lifetime flag for async work: a task that outlives its component must not touch the
//! component's signals after Leptos has disposed them.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// Shared with every task the component starts; [`dispose`](Self::dispose) runs on cleanup.
#[derive(Clone)]
pub struct Alive(Arc<AtomicBool>);

impl Alive {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }

    pub fn is_alive(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub fn dispose(&self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl Default for Alive {
    fn default() -> Self {
        Self::new()
    }
}
