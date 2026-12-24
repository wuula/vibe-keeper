use std::{
    collections::VecDeque,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use super::NotificationActivation;

const CAPACITY: usize = 256;
const TTL: Duration = Duration::from_secs(24 * 60 * 60);
#[derive(Default)]
struct Registry(VecDeque<(String, Instant, NotificationActivation)>);
impl Registry {
    fn insert(&mut self, callback: NotificationActivation, now: Instant) -> String {
        self.0
            .retain(|(_, created, _)| now.saturating_duration_since(*created) < TTL);
        if self.0.len() >= CAPACITY {
            self.0.pop_front();
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.0.push_back((id.clone(), now, callback));
        id
    }
    fn take(&mut self, id: &str, now: Instant) -> Option<NotificationActivation> {
        self.0
            .retain(|(_, created, _)| now.saturating_duration_since(*created) < TTL);
        let index = self.0.iter().position(|(key, _, _)| key == id)?;
        self.0.remove(index).map(|(_, _, callback)| callback)
    }
}
fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}
pub(super) fn register(callback: NotificationActivation) -> String {
    registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(callback, Instant::now())
}
pub(super) fn discard(id: &str) {
    let _ = registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take(id, Instant::now());
}
pub(super) fn activate(id: &str) {
    let callback = registry()
        .lock()
        .ok()
        .and_then(|mut entries| entries.take(id, Instant::now()));
    // Never call application code while holding the registry lock or unwind through native code.
    if let Some(callback) = callback {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callbacks_are_single_use_bounded_and_expire() {
        let mut registry = Registry::default();
        let now = Instant::now();
        let first = registry.insert(Box::new(|| {}), now);
        for _ in 0..CAPACITY {
            registry.insert(Box::new(|| {}), now);
        }
        assert!(registry.take(&first, now).is_none());
        assert_eq!(registry.0.len(), CAPACITY);
        let current = registry.insert(Box::new(|| {}), now);
        assert!(registry.take("unknown", now).is_none());
        assert!(registry.take(&current, now).is_some());
        assert!(registry.take(&current, now).is_none());
        let expired = registry.insert(Box::new(|| {}), now);
        assert!(registry.take(&expired, now + TTL).is_none());
        assert!(registry.0.is_empty());
    }
}
