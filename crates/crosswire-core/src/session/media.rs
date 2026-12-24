//! One connected phase of a session: starts the agreed streams and the tasks around them, drives the connection until
//! it ends, and says how it ended.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tracing::{debug, info};

use crate::audio::{Gauge, Meter};
use crate::jitter::Playout;
use crate::transport::PeerEvent;
use crate::wire::{Message, Role, StreamIntent, StreamKind, FEATURE_BITRATE, FEATURE_LATENCY};

use super::config::{SessionConfig, StreamConfig};
use super::control::{Control, SoundFlow, Switches};
use super::events::{emit, warning, Events, SessionEvent};
use super::pairing::{Ctrl, Paired};
use super::receive::{self, Counters, Rx};
use super::send::{self, RateControl};
use super::stats::{self, PathDelays, Running};
use super::stop::StopSignal;

/// Encoded frames waiting for the network; more are dropped.
const FRAME_QUEUE: usize = 128;
/// How long the control channel gets to say goodbye.
const CONTROL_END: Duration = Duration::from_secs(2);

/// How a media phase ended, so the caller can decide whether to reconnect.
pub(super) struct MediaEnd {
    pub(super) result: Result<String>,
    /// The user pressed Stop on this device.
    user_stopped: bool,
    /// The other side said goodbye on purpose.
    peer_said_bye: bool,
    /// Something on this device failed; coming back would fail the same way.
    pub(super) fatal: bool,
}

impl MediaEnd {
    pub(super) fn should_reconnect(&self, cfg: &SessionConfig) -> bool {
        cfg.reconnect && !self.user_stopped && !self.peer_said_bye && !self.fatal
    }
}

/// Where the capture, playback and video threads report trouble.
#[derive(Clone)]
pub(super) struct Problems {
    pub(super) events: Events,
    stop: StopSignal,
    fatal: Arc<AtomicBool>,
}

impl Problems {
    /// A handler for problems the stream survives.
    pub(super) fn on_warning(&self) -> impl Fn(String) + Send + 'static {
        let events = self.events.clone();
        move |message| warning(&events, message)
    }

    /// A handler for a failure that ends the session. `label` goes in front of the message.
    pub(super) fn on_failure(&self, label: &'static str) -> impl FnOnce(anyhow::Error) + Send + 'static {
        let this = self.clone();
        move |e| {
            let message = format!("{label}{e:#}");
            emit(&this.events, SessionEvent::Error { message });
            this.fatal.store(true, Ordering::SeqCst);
            this.stop.stop();
        }
    }
}

/// What a stream is started with.
pub(super) struct StreamSetup<'a> {
    pub(super) cfg: &'a SessionConfig,
    pub(super) stream: &'a StreamConfig,
    /// Position among the agreed streams (the m-line).
    pub(super) index: usize,
    pub(super) problems: &'a Problems,
    /// Encoded frames for the peer, with the stream they belong to.
    pub(super) frames: &'a mpsc::Sender<(usize, Vec<u8>)>,
    /// Asks the peer for a keyframe of a received video stream.
    pub(super) request_keyframe: &'a mpsc::UnboundedSender<usize>,
    /// Set to make our video encoder emit a keyframe (peer joined / asked / packet dropped).
    pub(super) keyframe: Arc<AtomicBool>,
    /// What the network can carry for video in bits/s (0 = no reading yet).
    pub(super) allowed_bps: &'a Arc<AtomicU32>,
}

impl StreamSetup<'_> {
    /// Readings for a stream that is about to start.
    pub(super) fn running(&self) -> Running {
        Running {
            kind: self.stream.kind,
            role: self.stream.role,
            counters: Arc::new(Counters::default()),
            meter: Arc::new(Meter::default()),
            playout: Arc::new(Mutex::new(Playout::new(self.cfg.playout))),
            source_ms: Arc::new(Gauge::default()),
            fixed_ms: 0.0,
            source_partial: Arc::new(AtomicBool::new(false)),
            output_ms: Arc::new(Gauge::default()),
            encoder: None,
        }
    }
}

/// A capture or playback thread; dropping it stops and joins the thread.
pub(super) type Guard = Box<dyn Any + Send>;

/// A stream that runs.
pub(super) struct Started {
    pub(super) running: Running,
    /// Where its packets go (played streams).
    pub(super) rx: Option<Rx>,
    pub(super) guard: Option<Guard>,
}

/// Run the media of a paired connection until either side ends it or it drops.
pub(super) async fn run_media(cfg: &SessionConfig, paired: Paired, events: &Events, outer: &StopSignal) -> MediaEnd {
    emit(events, paired.negotiating_event(cfg));
    // This phase has its own stop signal; the user's Stop is forwarded into it. That way we can tell "the user
    // stopped" from "the connection ended" and reconnect only in the second case.
    let (stop, _link) = outer.child();
    let problems = Problems {
        events: events.clone(),
        stop: stop.clone(),
        fatal: Arc::default(),
    };
    let peer_bye = Arc::new(AtomicBool::new(false));
    let result = run_streams(cfg, paired, &problems, stop, peer_bye.clone()).await;
    MediaEnd {
        result: result.map(|()| "session ended".to_string()),
        user_stopped: outer.is_stopped(),
        peer_said_bye: peer_bye.load(Ordering::SeqCst),
        fatal: problems.fatal.load(Ordering::SeqCst),
    }
}

async fn run_streams(
    cfg: &SessionConfig,
    paired: Paired,
    problems: &Problems,
    stop: StopSignal,
    peer_bye: Arc<AtomicBool>,
) -> Result<()> {
    let Paired {
        mut ctrl,
        mut rtc,
        active,
        peer,
    } = paired;
    let events = &problems.events;
    // Kept until the end: the connection closes when every sender of frames is gone.
    let (frames_tx, mut frames_rx) = mpsc::channel(FRAME_QUEUE);
    let (peer_events_tx, peer_events) = mpsc::unbounded_channel();
    let request_keyframe = rtc.keyframe_requester();
    let allowed_bps = Arc::new(AtomicU32::new(0));
    let keyframes: Vec<Arc<AtomicBool>> = active.iter().map(|_| Arc::new(AtomicBool::new(true))).collect();

    let start = |(index, intent): (usize, &StreamIntent)| {
        let stream = cfg
            .stream_for(intent.kind)
            .ok_or_else(|| anyhow!("internal: no config for {:?}", intent.kind))?;
        start_stream(StreamSetup {
            cfg,
            stream,
            index,
            problems,
            frames: &frames_tx,
            request_keyframe: &request_keyframe,
            keyframe: keyframes[index].clone(),
            allowed_bps: &allowed_bps,
        })
    };
    let started: Result<Vec<Started>> = active.iter().enumerate().map(start).collect();
    let started = match started {
        Ok(s) => s,
        Err(e) => {
            // Coming back would fail the same way, so tell the peer not to wait for us.
            problems.fatal.store(true, Ordering::SeqCst);
            let _ = timeout(CONTROL_END, say_bye(&mut ctrl)).await;
            return Err(e);
        }
    };
    let (mut running, mut receivers, mut guards) = (Vec::new(), Vec::new(), Vec::new());
    for s in started {
        receivers.push(s.rx.map(|rx| (rx, s.running.counters.clone())));
        guards.extend(s.guard);
        running.push(s.running);
    }

    let delays = Arc::new(PathDelays::default());
    // Messages for the peer from the statistics (sent by the control task, which owns the channel).
    let (to_peer, outgoing) = mpsc::unbounded_channel::<Message>();
    let has_sound = |role| {
        active
            .iter()
            .any(|i| i.kind == StreamKind::SystemAudio && i.role == role)
    };
    let control = Control::new(
        ctrl,
        cfg,
        &peer,
        SoundFlow {
            sends: has_sound(Role::Send),
            plays: has_sound(Role::Play),
        },
        Switches {
            stop: stop.clone(),
            peer_bye,
            delays: delays.clone(),
        },
        events.clone(),
    );
    let mut control = tokio::spawn(control.run(outgoing));

    // An older app would end the session on a message it does not know, so readings go only to those that do.
    let phone_rate = peer.has(FEATURE_BITRATE).then(|| to_peer.clone());
    let to_peer = peer.has(FEATURE_LATENCY).then_some(to_peer);
    let stats = tokio::spawn(stats::run(
        running,
        delays.clone(),
        cfg.tuning.clone(),
        events.clone(),
        to_peer,
    ));

    // The sent webcam (if any) follows the loss the peer reports.
    let sent_video = active
        .iter()
        .position(|i| i.kind == StreamKind::Camera && i.role == Role::Send);
    let rate = sent_video.and_then(|index| {
        let video = cfg.stream_for(StreamKind::Camera)?.video;
        Some((index, RateControl::new(video.bitrate_bps)))
    });
    let dispatch = Dispatch {
        peer_name: peer.name,
        events: events.clone(),
        stop: stop.clone(),
        receivers,
        keyframes,
        delays,
        rate,
        allowed_bps,
        phone_rate,
    };
    let dispatch = tokio::spawn(dispatch.run(peer_events));

    let result = rtc.run(&mut frames_rx, &peer_events_tx, &mut stop.subscribe()).await;

    stop.stop();
    if timeout(CONTROL_END, &mut control).await.is_err() {
        control.abort(); // the peer no longer reads what we send
    }
    stats.abort();
    dispatch.abort();
    // Joins the threads, which can take a moment (a device that is being closed).
    let _ = tokio::task::spawn_blocking(move || drop(guards)).await;
    result
}

fn start_stream(s: StreamSetup) -> Result<Started> {
    match (s.stream.role, s.stream.kind) {
        (Role::Send, StreamKind::Camera) => send::start_camera(s),
        (Role::Play, StreamKind::Camera) => receive::start_video(s),
        (Role::Send, _) => send::start_audio(s),
        (Role::Play, _) => receive::start_audio(s),
    }
}

async fn say_bye(ctrl: &mut Ctrl) {
    let _ = ctrl.send(&Message::Bye).await;
    ctrl.shutdown().await;
}

/// Hands on what the connection reports: its state, incoming packets, and readings.
struct Dispatch {
    peer_name: String,
    events: Events,
    stop: StopSignal,
    /// Per stream; `None` for the ones we send.
    receivers: Vec<Option<(Rx, Arc<Counters>)>>,
    keyframes: Vec<Arc<AtomicBool>>,
    delays: Arc<PathDelays>,
    /// The sent video stream and its bitrate control.
    rate: Option<(usize, RateControl)>,
    allowed_bps: Arc<AtomicU32>,
    /// To a phone that goes by our bitrate for its camera.
    phone_rate: Option<mpsc::UnboundedSender<Message>>,
}

impl Dispatch {
    async fn run(mut self, mut peer_events: mpsc::UnboundedReceiver<PeerEvent>) {
        while let Some(ev) = peer_events.recv().await {
            self.on_event(ev);
        }
    }

    fn on_event(&mut self, ev: PeerEvent) {
        match ev {
            PeerEvent::Connected => {
                info!("media connected to {}", self.peer_name);
                // Frames sent before the connection came up were dropped: start video with a keyframe.
                for k in &self.keyframes {
                    k.store(true, Ordering::Relaxed);
                }
                let peer = self.peer_name.clone();
                emit(&self.events, SessionEvent::Streaming { peer });
            }
            PeerEvent::Disconnected => {
                warning(&self.events, "Connection to peer lost");
                self.stop.stop();
            }
            PeerEvent::Packet(p) => {
                if let Some(Some((rx, counters))) = self.receivers.get_mut(p.stream) {
                    rx.on_packet(&p, counters);
                }
            }
            PeerEvent::KeyframeRequest { stream } => {
                if let Some(k) = self.keyframes.get(stream) {
                    k.store(true, Ordering::Relaxed);
                }
            }
            PeerEvent::PhoneRate(bps) => {
                debug!("the phone may send {} kbit/s", bps / 1000);
                if let Some(to_phone) = &self.phone_rate {
                    let kind = StreamKind::Camera;
                    let _ = to_phone.send(Message::Bitrate { kind, bps });
                }
            }
            PeerEvent::RoundTrip(rtt) => self.delays.set_round_trip(rtt),
            PeerEvent::SendLoss { stream, fraction } => {
                if let Some((_, rate)) = self.rate.as_mut().filter(|(index, _)| *index == stream) {
                    let bps = rate.on_loss(fraction, Instant::now());
                    self.allowed_bps.store(bps, Ordering::Relaxed);
                }
            }
        }
    }
}
