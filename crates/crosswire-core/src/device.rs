//! The device a running stream uses, changeable while it runs.
//!
//! Capture, render and camera threads read the slot when they open their device and watch its
//! generation while running; when it changes they close the device and open the new one, without
//! touching the connection. If the new device will not open they go back to the last one that
//! worked (see [`DeviceSlot::revert`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Default)]
pub struct DeviceSlot {
    /// `None`: the Windows default device (followed when it changes).
    id: Mutex<Option<String>>,
    generation: AtomicU64,
}

impl DeviceSlot {
    pub fn new(id: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            id: Mutex::new(id),
            generation: AtomicU64::new(0),
        })
    }

    /// The chosen device and the generation it belongs to.
    pub fn get(&self) -> (Option<String>, u64) {
        let id = self.id.lock().unwrap();
        (id.clone(), self.generation.load(Ordering::SeqCst))
    }

    /// Changes whenever another device is chosen.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Choose another device (no effect if it is the one already chosen).
    pub fn set(&self, id: Option<String>) {
        let mut cur = self.id.lock().unwrap();
        if *cur != id {
            *cur = id;
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Go back to `id` after the device chosen in generation `failed` would not open, unless
    /// something else has been chosen since.
    pub fn revert(&self, failed: u64, id: Option<String>) {
        let mut cur = self.id.lock().unwrap();
        if self.generation.load(Ordering::SeqCst) == failed {
            *cur = id;
            self.generation.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_changes_the_generation_only_for_a_new_device() {
        let s = DeviceSlot::new(Some("a".into()));
        let (_, g0) = s.get();
        s.set(Some("a".into()));
        assert_eq!(s.generation(), g0);
        s.set(Some("b".into()));
        assert_eq!(s.get(), (Some("b".into()), g0 + 1));
    }

    #[test]
    fn revert_does_not_undo_a_later_choice() {
        let s = DeviceSlot::new(Some("a".into()));
        s.set(Some("bad".into()));
        let (_, failed) = s.get();
        s.set(Some("c".into()));
        s.revert(failed, Some("a".into()));
        assert_eq!(s.get().0.as_deref(), Some("c"));
        let (_, failed) = s.get();
        s.revert(failed, Some("a".into()));
        assert_eq!(s.get().0.as_deref(), Some("a"));
    }
}
