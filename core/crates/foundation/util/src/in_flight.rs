/// Per-key ownership shared by download requests and private staging files.
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// Tracks claimed keys with a mutex and notifies subscribers when an owner drops.
#[derive(Default)]
pub struct InFlight(Mutex<HashMap<String, watch::Sender<()>>>);

pub struct Claim<'a> {
    registry: &'a InFlight,
    key: String,
}

impl InFlight {
    /// Report whether a writer currently owns this key.
    pub fn contains(&self, key: &str) -> bool {
        self.0.lock().expect("in-flight mutex poisoned").contains_key(key)
    }

    /// Claim a free key or subscribe to the exact owner that won the race.
    pub fn claim(&self, key: &str) -> Result<Claim<'_>, watch::Receiver<()>> {
        let mut owners = self.0.lock().expect("in-flight mutex poisoned");
        if let Some(owner) = owners.get(key) {
            return Err(owner.subscribe());
        }
        let (sender, _) = watch::channel(());
        owners.insert(key.to_owned(), sender);
        Ok(Claim { registry: self, key: key.to_owned() })
    }
}

impl Claim<'_> {
    /// Return the exact key registered by this claim.
    pub fn key(&self) -> &str {
        &self.key
    }
}

impl Drop for Claim<'_> {
    /// Removing the sender wakes subscribers on success, error or cancellation.
    fn drop(&mut self) {
        let sender = self.registry.0.lock().expect("in-flight mutex poisoned").remove(&self.key);
        drop(sender);
    }
}
