//! The control channel while the media runs: goodbyes, delay readings, the test sound, installers and photos.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::wire::{Message, FEATURE_TEST_SOUND, FEATURE_UPDATE};

use super::config::{Actions, SessionConfig};
use super::events::{emit, warning, Events, SessionEvent};
use super::pairing::{Ctrl, PeerHello};
use super::stats::PathDelays;
use super::stop::StopSignal;
use super::transfer::{send_installer, IncomingPhoto, IncomingUpdate};

/// How long to listen for the peer's goodbye after ours.
const GOODBYE_TIME: Duration = Duration::from_millis(500);

pub(super) struct Control {
    ctrl: Ctrl,
    events: Events,
    stop: StopSignal,
    delays: Arc<PathDelays>,
    actions: Arc<Actions>,
    /// End without a goodbye (see `SessionHandle::abort`).
    crash: Arc<AtomicBool>,
    /// Set when the peer said goodbye.
    peer_bye: Arc<AtomicBool>,
    /// Our installer, for a peer that asks for it.
    update_file: Option<PathBuf>,
    update: IncomingUpdate,
    /// Only phones send photos, and only encrypted; others are ignored.
    photo: Option<IncomingPhoto>,
    peer_has_test_sound: bool,
    peer_has_update: bool,
    sends_sound: bool,
    plays_sound: bool,
}

/// Which way the PC sound flows in this session.
#[derive(Clone, Copy)]
pub(super) struct SoundFlow {
    pub(super) sends: bool,
    pub(super) plays: bool,
}

/// The shared switches of one media phase.
pub(super) struct Switches {
    pub(super) stop: StopSignal,
    pub(super) peer_bye: Arc<AtomicBool>,
    pub(super) delays: Arc<PathDelays>,
}

impl Control {
    pub(super) fn new(
        ctrl: Ctrl,
        cfg: &SessionConfig,
        peer: &PeerHello,
        sound: SoundFlow,
        switches: Switches,
        events: Events,
    ) -> Self {
        Self {
            photo: (matches!(ctrl, Ctrl::Ws(_)) && ctrl.is_encrypted()).then(IncomingPhoto::default),
            ctrl,
            events,
            stop: switches.stop,
            delays: switches.delays,
            actions: cfg.actions.clone(),
            crash: cfg.crash.clone(),
            peer_bye: switches.peer_bye,
            update_file: cfg.update_file.clone(),
            update: IncomingUpdate::new(cfg.update_dir.clone(), peer.version.as_deref()),
            peer_has_test_sound: peer.has(FEATURE_TEST_SOUND),
            peer_has_update: peer.has(FEATURE_UPDATE),
            sends_sound: sound.sends,
            plays_sound: sound.plays,
        }
    }

    /// Runs until the session stops, whichever side ends it. `outgoing` are messages from other tasks.
    pub(super) async fn run(mut self, mut outgoing: mpsc::UnboundedReceiver<Message>) {
        let stop = self.stop.clone();
        let actions = self.actions.clone();
        loop {
            let step = tokio::select! {
                _ = stop.stopped() => return self.say_goodbye().await,
                m = self.ctrl.recv() => match m {
                    Ok(Message::Bye) => {
                        self.peer_bye.store(true, Ordering::SeqCst);
                        break;
                    }
                    Ok(m) => self.on_message(m).await,
                    Err(e) => Err(e.into()),
                },
                Some(m) = outgoing.recv() => self.ctrl.send(&m).await,
                _ = actions.notify.notified() => self.on_user_request().await,
            };
            if step.is_err() {
                break; // the connection is gone
            }
        }
        stop.stop();
    }

    async fn on_message(&mut self, m: Message) -> Result<()> {
        match m {
            Message::TestSound if self.sends_sound => self.actions.chime.store(true, Ordering::Relaxed),
            Message::UpdateRequest => {
                if let Some(path) = self.update_file.clone() {
                    return send_installer(&mut self.ctrl, path).await;
                }
            }
            Message::UpdateChunk { offset, total, data } => match self.update.piece(offset, total, &data) {
                Ok(Some(received)) => emit(&self.events, SessionEvent::UpdateProgress { received, total }),
                Ok(None) => {}
                Err(_) => warning(&self.events, "The update from the other PC arrived damaged. Try again."),
            },
            Message::UpdateEnd { sha256 } => match self.update.finish(&sha256).await {
                Some(Ok(path)) => {
                    let version = self.update.version().to_string();
                    emit(&self.events, SessionEvent::UpdateReady { path, version });
                }
                Some(Err(e)) => warning(&self.events, format!("The update could not be saved: {e:#}")),
                None => {}
            },
            Message::PhotoChunk { index, count, data } => {
                let photo = self.photo.as_mut().and_then(|p| p.piece(index, count, &data));
                if let Some(jpeg) = photo {
                    emit(&self.events, SessionEvent::Photo { jpeg });
                }
            }
            Message::Latency {
                kind,
                capture_ms,
                total_ms,
                at_least,
            } => self.delays.set_peer_delay(kind, capture_ms, total_ms, at_least),
            _ => {}
        }
        Ok(())
    }

    /// The user pressed "test sound" or asked for the peer's installer.
    async fn on_user_request(&mut self) -> Result<()> {
        if self.actions.chime_from_peer.swap(false, Ordering::SeqCst) {
            if self.sends_sound {
                self.actions.chime.store(true, Ordering::Relaxed);
            } else if self.plays_sound && self.peer_has_test_sound {
                self.ctrl.send(&Message::TestSound).await?;
            } else if self.plays_sound {
                warning(
                    &self.events,
                    "The other side's Crosswire is too old to send a test sound.",
                );
            }
        }
        if self.actions.update.swap(false, Ordering::SeqCst) && self.peer_has_update && !self.update.is_expected() {
            self.update.expect();
            self.ctrl.send(&Message::UpdateRequest).await?;
        }
        Ok(())
    }

    /// Say goodbye, and find out whether the peer did too. The session may have ended because the peer is leaving, and
    /// its goodbye can still be on the way (or here, unread: `select!` picks among ready branches at random). Without
    /// this, a Stop on the other side could be taken for a dropped connection that this side waits to reconnect.
    async fn say_goodbye(&mut self) {
        if !self.crash.load(Ordering::SeqCst) {
            let _ = self.ctrl.send(&Message::Bye).await;
            let until = tokio::time::Instant::now() + GOODBYE_TIME;
            while let Ok(Ok(m)) = tokio::time::timeout_at(until, self.ctrl.recv()).await {
                if matches!(m, Message::Bye) {
                    self.peer_bye.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }
        self.ctrl.shutdown().await;
    }
}
