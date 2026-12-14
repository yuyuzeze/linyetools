//! Per-component reference count. A model is in use while its count is above zero, so a download
//! cannot replace a file a recognizer still has open. Each catalog id is counted separately.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
pub struct ModelUsageRegistry {
    counts: Mutex<HashMap<String, usize>>,
}

impl ModelUsageRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn acquire(self: &Arc<Self>, model_id: &str) -> ModelLease {
        let key = model_id.to_ascii_lowercase();
        let mut counts = self.counts.lock().unwrap_or_else(|p| p.into_inner());
        *counts.entry(key.clone()).or_insert(0) += 1;
        ModelLease { registry: Arc::clone(self), id: key, released: AtomicBool::new(false) }
    }

    pub fn is_in_use(&self, model_id: &str) -> bool {
        let key = model_id.to_ascii_lowercase();
        self.counts.lock().unwrap_or_else(|p| p.into_inner()).get(&key).is_some_and(|n| *n > 0)
    }

    fn release(&self, model_id: &str) {
        let mut counts = self.counts.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(n) = counts.get_mut(model_id) {
            if *n <= 1 {
                counts.remove(model_id);
            } else {
                *n -= 1;
            }
        }
    }
}

/// Drops the lease exactly once. Dropping it twice is not possible; calling [`ModelLease::release`]
/// and then dropping the value still decrements only once.
pub struct ModelLease {
    registry: Arc<ModelUsageRegistry>,
    id: String,
    released: AtomicBool,
}

impl ModelLease {
    pub fn model_id(&self) -> &str {
        &self.id
    }

    pub fn release(self) {
        drop(self);
    }
}

impl Drop for ModelLease {
    fn drop(&mut self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            self.registry.release(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leases_are_independent_and_idempotent() {
        let registry = Arc::new(ModelUsageRegistry::new());
        let a = registry.acquire("parakeet-tdt_ctc-0.6b-ja");
        let b = registry.acquire("Parakeet-TDT_CTC-0.6b-ja");
        let vad = registry.acquire("silero-vad");
        assert!(registry.is_in_use("parakeet-tdt_ctc-0.6b-ja"));
        assert!(registry.is_in_use("silero-vad"));
        drop(a);
        assert!(registry.is_in_use("parakeet-tdt_ctc-0.6b-ja"));
        b.release();
        assert!(!registry.is_in_use("parakeet-tdt_ctc-0.6b-ja"));
        drop(vad);
        assert!(!registry.is_in_use("silero-vad"));
    }
}
