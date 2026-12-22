//! The dialling side: connects to a PC that shows a PIN, and redials when the connection drops.

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tracing::debug;

use super::config::SessionConfig;
use super::events::{emit, warning, Events, SessionEvent};
use super::media::run_media;
use super::pairing::{self, Paired, PinRefused};
use super::stop::StopSignal;

const MAX_RECONNECT_ATTEMPTS: u32 = 40;
/// Redials that fail on the PIN before giving up. One can be bad luck (the network dropped at that very moment);
/// more would only use up the wrong PINs the other PC allows.
const MAX_PIN_REFUSALS: u32 = 2;
const CONNECT_TIME: Duration = Duration::from_secs(6);

pub(super) async fn run(
    cfg: SessionConfig,
    addr: String,
    pin: String,
    events: &Events,
    stop: StopSignal,
) -> Result<String> {
    emit(events, SessionEvent::Connecting);
    let mut ever_connected = false;
    let mut attempt = 0u32;
    let mut refusals = 0u32;
    loop {
        let dialled = tokio::select! {
            r = dial(&cfg, &addr, &pin) => r,
            _ = stop.stopped() => return Ok("stopped".into()),
        };
        match dialled {
            Ok(paired) => {
                let end = run_media(&cfg, paired, events, &stop).await;
                if !end.should_reconnect(&cfg) {
                    return end.result;
                }
                ever_connected = true;
                (attempt, refusals) = (0, 0);
                warning(events, "Connection lost. Reconnecting...");
            }
            // The very first attempt reports its problem right away (wrong address, wrong PIN, ...).
            Err(e) if !ever_connected || !cfg.reconnect => return Err(e),
            Err(e) => {
                debug!("reconnect attempt failed: {e:#}");
                refusals = if e.is::<PinRefused>() { refusals + 1 } else { 0 };
                if refusals >= MAX_PIN_REFUSALS {
                    bail!("The other PC no longer accepts this PIN. Connect again with the PIN it shows now.");
                }
            }
        }
        attempt += 1;
        if attempt > MAX_RECONNECT_ATTEMPTS {
            bail!("Could not reconnect to {addr}. Start the connection again.");
        }
        emit(events, SessionEvent::Reconnecting { attempt });
        let delay = Duration::from_millis((attempt as u64 * 1000).min(5000));
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = stop.stopped() => return Ok("stopped".into()),
        }
    }
}

/// Connect to the other PC and pair with it.
async fn dial(cfg: &SessionConfig, addr: &str, pin: &str) -> Result<Paired> {
    pairing::check_audio_ready(cfg).await?;
    let stream = timeout(CONNECT_TIME, TcpStream::connect(addr))
        .await
        .map_err(|_| anyhow!("Could not reach {addr} (timed out). Check the address, and make sure the other PC is showing its PIN. If it is, its firewall is probably blocking the connection: on that PC, press \"Show PIN & wait\" again and allow the Windows permission prompt (or use Fix firewall)."))?
        .with_context(|| format!("Could not connect to {addr}"))?;
    let _ = stream.set_nodelay(true);
    pairing::dial(stream, pin, cfg).await
}
