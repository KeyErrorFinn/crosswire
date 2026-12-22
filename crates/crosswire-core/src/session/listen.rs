//! The waiting side: shows a PIN (or QR code), lets in whoever proves it, and waits again when the connection drops.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::{debug, warn};

use crate::discovery::Discovery;
use crate::phone;
use crate::transport::local_ipv4_addrs;
use crate::wire::generate_pin;

use super::config::SessionConfig;
use super::events::{emit, warning, Events, SessionEvent};
use super::media::{run_media, MediaEnd};
use super::pairing::{self, AttemptLimit, LockedOut, PairFailure, Paired, MAX_PIN_FAILURES};
use super::stop::StopSignal;

/// How long one connection may take to pair.
const HANDSHAKE_TIME: Duration = Duration::from_secs(15);
/// Connections being paired at once; more are turned away, so a flood of them cannot use up memory.
const MAX_HANDSHAKES: usize = 32;

/// Wait for peers until the user stops, a session ends for good, or too many wrong PINs came in.
pub(super) async fn run(cfg: SessionConfig, events: &Events, stop: StopSignal, phone_mode: bool) -> Result<String> {
    pairing::check_audio_ready(&cfg).await?;
    let mut door = Door::open(cfg, phone_mode).await?;
    // A connection that proved the PIN/code while another session was still running. It replaces that session.
    let mut replacement: Option<Paired> = None;
    loop {
        let paired = match replacement.take() {
            Some(p) => p,
            None => tokio::select! {
                p = door.wait_for_peer(events) => p?,
                _ = stop.stopped() => return Ok("stopped".into()),
            },
        };

        // The media phase gets its own stop signal so a newer connection can replace it.
        let (media_stop, _link) = stop.child();
        let cfg = door.cfg.clone();
        let media = run_media(&cfg, paired, events, &media_stop);
        tokio::pin!(media);
        let end = loop {
            tokio::select! {
                end = &mut media => break end,
                (remote, result) = door.next_result() => match result {
                    Ok(p) if replacement.is_none() => {
                        // The peer is back (e.g. a phone that lost Wi-Fi) before we noticed the old
                        // connection was dead: the new one wins.
                        warning(events, format!("{remote} connected again; replacing the previous connection."));
                        replacement = Some(p);
                        media_stop.stop();
                    }
                    Ok(_) => {}
                    // The running session is not at fault: it goes on, but nobody else gets in.
                    Err(f) => door.report_failure(events, remote, f),
                },
            }
        };
        if stop.is_stopped() {
            return end.result;
        }
        if replacement.is_some() {
            door.handshakes = JoinSet::new(); // dropping the old set ends what is still in it
            continue;
        }
        // Handshakes that are under way go on: one may be the peer, back before we noticed that it was gone.
        if !door.keep_waiting(&end) {
            return end.result;
        }
        warning(
            events,
            if phone_mode {
                "The phone disconnected. Waiting for it to connect again (same code)."
            } else {
                "Connection lost. Waiting for the other PC to reconnect (same PIN)."
            },
        );
    }
}

/// The listening socket, the PIN or code that opens it, and the connections being checked against it.
///
/// Every incoming connection is handled in its own task, so one that stalls (a half-open connection from a phone
/// that lost Wi-Fi, a port scanner) cannot keep the real peer waiting.
struct Door {
    cfg: SessionConfig,
    phone_mode: bool,
    listener: TcpListener,
    port: u16,
    /// The PIN, or the long pairing code of a phone.
    secret: String,
    addrs: Vec<String>,
    attempts: Arc<AttemptLimit>,
    handshakes: JoinSet<(SocketAddr, std::result::Result<Paired, PairFailure>)>,
}

impl Door {
    async fn open(cfg: SessionConfig, phone_mode: bool) -> Result<Self> {
        let listener = match TcpListener::bind(("0.0.0.0", cfg.port)).await {
            Ok(l) => l,
            Err(e) => {
                warn!("port {} unavailable ({e}), using a random port", cfg.port);
                TcpListener::bind(("0.0.0.0", 0)).await?
            }
        };
        let port = listener.local_addr()?.port();
        let secret = match (&cfg.pin, phone_mode) {
            (Some(p), true) => phone::normalize_code(p),
            (Some(p), false) => p.clone(),
            (None, true) => phone::new_code(),
            (None, false) => generate_pin(),
        };
        let addrs = local_ipv4_addrs(cfg.allow_loopback)
            .iter()
            .map(|a| a.to_string())
            .collect();
        Ok(Self {
            cfg,
            phone_mode,
            listener,
            port,
            secret,
            addrs,
            attempts: Arc::default(),
            handshakes: JoinSet::new(),
        })
    }

    /// Show the PIN or QR code, advertise on the network, and return the first peer that pairs.
    async fn wait_for_peer(&mut self, events: &Events) -> Result<Paired> {
        emit(events, self.waiting_event());
        // One peer at a time: dropping this at the end stops advertising while the media runs.
        let _advert = (!self.phone_mode).then(|| self.advertise());
        loop {
            if self.attempts.locked() {
                return Err(LockedOut { phone: self.phone_mode }.into());
            }
            match self.next_result().await {
                (_, Ok(paired)) => {
                    self.handshakes = JoinSet::new();
                    return Ok(paired);
                }
                (remote, Err(f)) => self.report_failure(events, remote, f),
            }
        }
    }

    fn waiting_event(&self) -> SessionEvent {
        if !self.phone_mode {
            return SessionEvent::Listening {
                port: self.port,
                pin: self.secret.clone(),
                addrs: self.addrs.clone(),
            };
        }
        let url = phone::pairing_url(&self.addrs, self.port, &self.secret, &self.cfg.name);
        SessionEvent::PhoneListening {
            port: self.port,
            code: phone::display_code(&self.secret),
            addrs: self.addrs.clone(),
            qr_svg: phone::qr_svg(&url).unwrap_or_default(),
            url,
        }
    }

    fn advertise(&self) -> Option<Discovery> {
        let mut d = Discovery::new().ok()?;
        if let Err(e) = d.advertise(&self.cfg.name, self.port, &self.cfg.intents()) {
            warn!("mDNS advertise failed: {e:#}");
        }
        Some(d)
    }

    /// Let connections in and return the next one that finished pairing, or failed to. Safe to use in `select!`.
    async fn next_result(&mut self) -> (SocketAddr, std::result::Result<Paired, PairFailure>) {
        loop {
            tokio::select! {
                r = self.listener.accept() => match r {
                    Ok((stream, remote)) => self.start_handshake(stream, remote),
                    Err(e) => {
                        // A peer that hangs up before it is accepted shows up here; the listener itself is fine.
                        debug!("accept: {e}");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                },
                Some(done) = self.handshakes.join_next(), if !self.handshakes.is_empty() => {
                    if let Ok(done) = done {
                        return done;
                    }
                }
            }
        }
    }

    fn start_handshake(&mut self, stream: TcpStream, remote: SocketAddr) {
        if self.attempts.locked() || self.handshakes.len() >= MAX_HANDSHAKES {
            debug!("turned away {remote}");
            return;
        }
        debug!("incoming connection from {remote}");
        let _ = stream.set_nodelay(true);
        let (cfg, secret, phone_mode, attempts) = (
            self.cfg.clone(),
            self.secret.clone(),
            self.phone_mode,
            self.attempts.clone(),
        );
        self.handshakes.spawn(async move {
            let attempt = pairing::accept(stream, remote.ip(), &secret, phone_mode, &cfg, &attempts);
            let result = match timeout(HANDSHAKE_TIME, attempt).await {
                Ok(r) => r,
                Err(_) => Err(PairFailure::Other(anyhow!("timed out"))),
            };
            (remote, result)
        });
    }

    /// Tell the user about a failed pairing attempt.
    fn report_failure(&self, events: &Events, remote: SocketAddr, f: PairFailure) {
        let secret = if self.phone_mode { "pairing code" } else { "PIN" };
        let message = match f {
            PairFailure::WrongPin { count } if count >= MAX_PIN_FAILURES => format!(
                "Wrong {secret} from {remote} ({count}/{MAX_PIN_FAILURES}). No new connection is let in until you stop and start again."
            ),
            PairFailure::WrongPin { count } => {
                format!("Wrong {secret} from {remote} ({count}/{MAX_PIN_FAILURES})")
            }
            PairFailure::LockedOut => return, // said when the limit was reached
            PairFailure::Rejected(m) => format!("Rejected {remote}: {m}"),
            PairFailure::Other(e) => format!("Pairing with {remote} failed: {e:#}"),
        };
        warning(events, message);
    }

    /// A phone that says goodbye just left; the PC keeps waiting for it (or another phone) with the same code until
    /// the user presses Stop. Between PCs a goodbye ends the session.
    fn keep_waiting(&self, end: &MediaEnd) -> bool {
        if self.phone_mode {
            self.cfg.reconnect && !end.fatal
        } else {
            end.should_reconnect(&self.cfg)
        }
    }
}
