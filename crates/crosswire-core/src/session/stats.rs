//! Twice a second: levels, rates and delays of every running stream, for the app and (the delays) for the peer.
//! Lip sync lives here too, because it compares those delays.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::audio::{Gauge, Meter};
use crate::jitter::Playout;
use crate::wire::{Message, Role, StreamKind};

use super::config::{Mutes, Tuning};
use super::events::{emit, DelayParts, Events, SessionEvent, StatsSnapshot};
use super::receive::Counters;

const TICK: Duration = Duration::from_millis(500);

/// Smallest lip-sync change worth making (smaller ones would only add clicks).
const LIP_SYNC_STEP_MS: f32 = 10.0;
/// Sound this far ahead of the picture is not noticed (broadcasting allows 45 ms, ITU-R BT.1359), while every
/// millisecond the microphone is held back is felt in a conversation. So this much is left as it is.
const LIP_SYNC_LEAD_MS: f32 = 40.0;
/// Most the received microphone is held back for lip sync.
const LIP_SYNC_MAX_MS: f32 = 120.0;

/// One running stream, as the statistics see it.
pub(super) struct Running {
    pub(super) kind: StreamKind,
    pub(super) role: Role,
    pub(super) counters: Arc<Counters>,
    pub(super) meter: Arc<Meter>,
    pub(super) playout: Arc<Mutex<Playout>>,
    /// Sent streams: from capture to encoded (WASAPI timestamps for sound, the camera's for video).
    pub(super) source_ms: Arc<Gauge>,
    /// Sent audio: the encoder's look-ahead, a fixed part of the delay.
    pub(super) fixed_ms: f32,
    /// Sent streams: `source_ms` misses a part that could not be measured.
    pub(super) source_partial: Arc<AtomicBool>,
    /// Received audio: delay of the output device.
    pub(super) output_ms: Arc<Gauge>,
    pub(super) encoder: Option<String>,
}

/// Readings that come from the connection rather than from a stream.
#[derive(Default)]
pub(super) struct PathDelays {
    /// Round trip to the peer (ICE keep-alives) in microseconds; 0 until measured.
    rtt_us: AtomicU32,
    /// Per stream kind (see [`Mutes::slot`]), what the peer last reported.
    peer: Mutex<[PeerDelay; 3]>,
}

/// What the peer last reported for one stream, in ms: how long its capture takes (a stream it sends), and the whole
/// delay (a stream it plays).
#[derive(Debug, Default, Clone, Copy)]
struct PeerDelay {
    capture_ms: Option<f32>,
    total_ms: Option<f32>,
    /// The peer could not measure all of its part.
    at_least: bool,
}

impl PathDelays {
    pub(super) fn set_round_trip(&self, rtt: Duration) {
        let us = rtt.as_micros().clamp(1, u32::MAX as u128) as u32;
        self.rtt_us.store(us, Ordering::Relaxed);
    }

    /// One way through the network: half the round trip.
    fn network_ms(&self) -> Option<f32> {
        let rtt = self.rtt_us.load(Ordering::Relaxed);
        (rtt > 0).then_some(rtt as f32 / 2000.0)
    }

    /// Each reading carries one of the two values; the other one is kept.
    pub(super) fn set_peer_delay(
        &self,
        kind: StreamKind,
        capture_ms: Option<f32>,
        total_ms: Option<f32>,
        at_least: bool,
    ) {
        let mut all = self.peer.lock().unwrap();
        let d = &mut all[Mutes::slot(kind)];
        d.capture_ms = capture_ms.or(d.capture_ms);
        d.total_ms = total_ms.or(d.total_ms);
        d.at_least = at_least;
    }

    fn peer_delay(&self, kind: StreamKind) -> PeerDelay {
        self.peer.lock().unwrap()[Mutes::slot(kind)]
    }
}

/// Runs until its task is aborted. `to_peer` is set when the peer understands [`Message::Latency`].
pub(super) async fn run(
    running: Vec<Running>,
    delays: Arc<PathDelays>,
    tuning: Arc<Tuning>,
    events: Events,
    to_peer: Option<mpsc::UnboundedSender<Message>>,
) {
    let mut tick = tokio::time::interval(TICK);
    // Bytes and packets of each stream at the previous tick.
    let mut last = vec![(0u64, 0u64); running.len()];
    let mut ticks = 0u64;
    loop {
        tick.tick().await;
        ticks += 1;
        // Received microphone and webcam delays, for lip sync below.
        let (mut mic_total, mut cam_total) = (None, None);
        for (r, last) in running.iter().zip(&mut last) {
            let s = snapshot(r, last, &delays, &tuning);
            if r.role == Role::Play {
                match r.kind {
                    StreamKind::Microphone => mic_total = s.delay_ms,
                    StreamKind::Camera => cam_total = s.delay_ms,
                    StreamKind::SystemAudio => {}
                }
            }
            // About once a second, tell the peer our side of each stream.
            if let Some(tx) = to_peer.as_ref().filter(|_| ticks.is_multiple_of(2)) {
                if let Some(m) = latency_message(&s) {
                    let _ = tx.send(m);
                }
            }
            emit(&events, SessionEvent::Stats(s));
        }
        if let Some(mic) = running
            .iter()
            .find(|r| r.role == Role::Play && r.kind == StreamKind::Microphone)
        {
            let on = tuning.lip_sync.load(Ordering::Relaxed);
            sync_lips(&mut mic.playout.lock().unwrap(), on, mic_total, cam_total);
        }
    }
}

fn snapshot(r: &Running, last: &mut (u64, u64), delays: &PathDelays, tuning: &Tuning) -> StatsSnapshot {
    let camera = r.kind == StreamKind::Camera;
    let bytes = r.counters.bytes.load(Ordering::Relaxed);
    let packets = r.counters.packets.load(Ordering::Relaxed);
    let (new_bytes, new_packets) = (bytes - last.0, packets - last.1);
    *last = (bytes, packets);
    let playout = {
        let mut p = r.playout.lock().unwrap();
        p.set_smooth(tuning.smooth.load(Ordering::Relaxed));
        p.stats()
    };
    let buffer_ms = match r.role {
        Role::Send => 0.0,
        // Video: measured arrival-to-display delay (there is no playout buffer).
        Role::Play if camera => r.counters.delay_ms.load(Ordering::Relaxed) as f32,
        Role::Play => playout.fill_ms,
    };
    let peer = delays.peer_delay(r.kind);
    let network_ms = delays.network_ms();
    let (delay_ms, delay) = match r.role {
        Role::Send => {
            let parts = DelayParts {
                sender_ms: r.source_ms.get().map(|ms| ms + r.fixed_ms),
                network_ms,
                partial: r.source_partial.load(Ordering::Relaxed),
                ..Default::default()
            };
            (peer.total_ms, parts)
        }
        Role::Play => {
            let output_ms = if camera { None } else { r.output_ms.get() };
            let parts = DelayParts {
                sender_ms: peer.capture_ms,
                network_ms,
                buffer_ms: Some(buffer_ms),
                output_ms,
                partial: peer.capture_ms.is_none()
                    || peer.at_least
                    || network_ms.is_none()
                    || (!camera && output_ms.is_none()),
            };
            let total = parts.sender_ms.unwrap_or(0.0)
                + parts.network_ms.unwrap_or(0.0)
                + buffer_ms
                + parts.output_ms.unwrap_or(0.0);
            ((packets > 0).then_some(total), parts)
        }
    };
    let per_second = |n: u64| n as f32 / TICK.as_secs_f32();
    StatsSnapshot {
        kind: r.kind,
        role: r.role,
        level: r.meter.take(),
        kbps: per_second(new_bytes) * 8.0 / 1000.0,
        packets,
        lost: r.counters.lost.load(Ordering::Relaxed),
        buffer_ms,
        underruns: playout.underruns,
        overruns: playout.overruns,
        fps: if camera { per_second(new_packets) } else { 0.0 },
        width: r.counters.width.load(Ordering::Relaxed),
        height: r.counters.height.load(Ordering::Relaxed),
        delay_ms,
        delay,
        encoder: r.encoder.clone(),
    }
}

/// Our side of a stream's delay, for the peer: the capture time of a stream we send, the whole delay of one we play.
fn latency_message(s: &StatsSnapshot) -> Option<Message> {
    let (capture_ms, total_ms) = match s.role {
        Role::Send => (s.delay.sender_ms, None),
        Role::Play => (None, s.delay_ms),
    };
    (capture_ms.is_some() || total_ms.is_some()).then_some(Message::Latency {
        kind: s.kind,
        capture_ms,
        total_ms,
        at_least: s.delay.partial,
    })
}

/// Hold the received microphone back until it matches the received webcam.
fn sync_lips(mic: &mut Playout, on: bool, mic_total: Option<f32>, cam_total: Option<f32>) {
    let current = mic.extra_delay_ms();
    let want = match (on, mic_total, cam_total) {
        (true, Some(mic), Some(cam)) => {
            let target = lip_sync_extra(mic, cam, current);
            // Move a third of the way each tick so one noisy reading does not jump.
            current + (target - current) / 3.0
        }
        _ => 0.0,
    };
    if (want - current).abs() >= LIP_SYNC_STEP_MS || (want == 0.0 && current != 0.0) {
        mic.set_extra_delay_ms(want);
    }
}

/// Extra microphone delay that keeps it from being noticeably ahead of the webcam. `mic_total` already includes
/// `current_extra`, so take that out first.
fn lip_sync_extra(mic_total: f32, cam_total: f32, current_extra: f32) -> f32 {
    (cam_total - LIP_SYNC_LEAD_MS - (mic_total - current_extra)).clamp(0.0, LIP_SYNC_MAX_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_readings_complete_each_other() {
        let delays = PathDelays::default();
        delays.set_peer_delay(StreamKind::Microphone, Some(12.0), None, false);
        delays.set_peer_delay(StreamKind::Microphone, None, Some(80.0), false);
        let d = delays.peer_delay(StreamKind::Microphone);
        assert_eq!((d.capture_ms, d.total_ms), (Some(12.0), Some(80.0)));
        assert!(delays.peer_delay(StreamKind::Camera).total_ms.is_none());
        assert_eq!(delays.network_ms(), None);
        delays.set_round_trip(Duration::from_millis(3));
        assert_eq!(delays.network_ms(), Some(1.5));
    }

    #[test]
    fn lip_sync_matches_the_webcam_within_limits() {
        // Mic 80 ms, webcam 200 ms: hold the mic back 80 ms, which leaves it 40 ms ahead.
        assert_eq!(lip_sync_extra(80.0, 200.0, 0.0), 80.0);
        // Already held back 80 ms (mic now reads 160 ms): stay there.
        assert_eq!(lip_sync_extra(160.0, 200.0, 80.0), 80.0);
        // A usual webcam on a good network is close enough by itself.
        assert_eq!(lip_sync_extra(30.0, 60.0, 0.0), 0.0);
        // Webcam faster than the mic: nothing to do (audio can't be sped up).
        assert_eq!(lip_sync_extra(150.0, 60.0, 0.0), 0.0);
        // Never more than the limit.
        assert_eq!(lip_sync_extra(0.0, 2_000.0, 0.0), LIP_SYNC_MAX_MS);
    }
}
