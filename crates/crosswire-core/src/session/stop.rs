//! The "stop" switch of a session. Once thrown it stays thrown, and waiting for it sees a throw that happened
//! before the wait began, so a Stop pressed at an awkward moment is never lost.

use std::sync::Arc;

use tokio::sync::watch;
use tokio::task::JoinHandle;

#[derive(Debug, Clone)]
pub(super) struct StopSignal(Arc<watch::Sender<bool>>);

impl StopSignal {
    pub(super) fn new() -> Self {
        Self(Arc::new(watch::channel(false).0))
    }

    pub(super) fn stop(&self) {
        // Not `send`: that one drops the value when nobody listens yet.
        self.0.send_replace(true);
    }

    pub(super) fn is_stopped(&self) -> bool {
        *self.0.borrow()
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<bool> {
        self.0.subscribe()
    }

    /// Returns once the switch is thrown (at once if it already is). Safe to use in `select!`.
    pub(super) async fn stopped(&self) {
        let mut rx = self.0.subscribe();
        // The sender lives in `self`, so this cannot fail.
        let _ = rx.wait_for(|stopped| *stopped).await;
    }

    /// A switch of its own that is also thrown when this one is, for as long as the returned link lives.
    pub(super) fn child(&self) -> (StopSignal, Link) {
        let (outer, inner) = (self.clone(), StopSignal::new());
        let target = inner.clone();
        let task = tokio::spawn(async move {
            outer.stopped().await;
            target.stop();
        });
        (inner, Link(task))
    }
}

/// Keeps a child switch connected to its parent; see [`StopSignal::child`].
pub(super) struct Link(JoinHandle<()>);

impl Drop for Link {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    #[tokio::test]
    async fn a_stop_before_the_wait_is_not_lost() {
        let s = StopSignal::new();
        s.stop();
        assert!(s.is_stopped());
        timeout(Duration::from_secs(1), s.stopped()).await.expect("stopped");
    }

    #[tokio::test]
    async fn a_child_follows_its_parent_but_not_the_other_way_round() {
        let parent = StopSignal::new();
        let (child, _link) = parent.child();
        child.stop();
        assert!(!parent.is_stopped());
        let (second, _link) = parent.child();
        parent.stop();
        timeout(Duration::from_secs(1), second.stopped())
            .await
            .expect("follows");
    }
}
