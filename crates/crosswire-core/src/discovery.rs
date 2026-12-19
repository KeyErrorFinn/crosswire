//! LAN discovery over mDNS / DNS-SD (no server involved).
//!
//! A listening device advertises `_crosswire._tcp.local.` with its pairing port and role.
//! Other devices browse for it and offer it in the UI. Discovery is a convenience only:
//! typing an IP address always works, which matters for NATed VM networks where multicast
//! doesn't cross (Hyper-V Default Switch, VirtualBox NAT, ...).

use std::collections::HashMap;
use std::net::IpAddr;

use anyhow::{anyhow, Result};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::Serialize;
use tracing::{debug, warn};

use crate::wire::{Role, StreamIntent, StreamKind};

pub const SERVICE_TYPE: &str = "_crosswire._tcp.local.";

#[derive(Debug, Clone, Serialize)]
pub struct PeerInfo {
    pub id: String,
    pub name: String,
    pub addrs: Vec<String>,
    pub port: u16,
    /// What the *advertising* device will do, per stream.
    pub streams: Vec<StreamIntent>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DiscoveryEvent {
    Found(PeerInfo),
    Lost { id: String },
}

pub struct Discovery {
    daemon: ServiceDaemon,
    advertised: Option<String>,
}

impl Discovery {
    pub fn new() -> Result<Self> {
        let daemon = ServiceDaemon::new().map_err(|e| anyhow!("mdns daemon: {e}"))?;
        Ok(Self {
            daemon,
            advertised: None,
        })
    }

    /// Advertise this device. `name` is shown to other devices.
    pub fn advertise(&mut self, name: &str, port: u16, streams: &[StreamIntent]) -> Result<()> {
        self.stop_advertising();
        let host = format!("{}.local.", sanitize_host(name));
        let props: HashMap<String, String> = [
            ("v".to_string(), "2".to_string()),
            ("streams".to_string(), encode_streams(streams)),
        ]
        .into();
        let ips: &[IpAddr] = &[];
        let info = ServiceInfo::new(SERVICE_TYPE, name, &host, ips, port, props)
            .map_err(|e| anyhow!("service info: {e}"))?
            .enable_addr_auto();
        let fullname = info.get_fullname().to_string();
        self.daemon.register(info).map_err(|e| anyhow!("mdns register: {e}"))?;
        self.advertised = Some(fullname);
        Ok(())
    }

    pub fn stop_advertising(&mut self) {
        if let Some(f) = self.advertised.take() {
            let _ = self.daemon.unregister(&f);
        }
    }

    /// Start browsing; `on_event` runs on a background thread until `Discovery` is dropped.
    pub fn browse<F>(&self, on_event: F) -> Result<()>
    where
        F: Fn(DiscoveryEvent) + Send + 'static,
    {
        let rx = self
            .daemon
            .browse(SERVICE_TYPE)
            .map_err(|e| anyhow!("mdns browse: {e}"))?;
        std::thread::Builder::new().name("mdns-browse".into()).spawn(move || {
            while let Ok(ev) = rx.recv() {
                match ev {
                    ServiceEvent::ServiceResolved(info) => {
                        let streams = decode_streams(info.get_property_val_str("streams").unwrap_or(""));
                        let mut addrs: Vec<String> =
                            info.get_addresses_v4().into_iter().map(|a| a.to_string()).collect();
                        addrs.sort();
                        let fullname = info.get_fullname().to_string();
                        let name = fullname
                            .strip_suffix(&format!(".{SERVICE_TYPE}"))
                            .unwrap_or(&fullname)
                            .to_string();
                        debug!("discovered {name} at {addrs:?}:{}", info.get_port());
                        on_event(DiscoveryEvent::Found(PeerInfo {
                            id: fullname,
                            name,
                            addrs,
                            port: info.get_port(),
                            streams,
                        }));
                    }
                    ServiceEvent::ServiceRemoved(_, fullname) => {
                        on_event(DiscoveryEvent::Lost { id: fullname });
                    }
                    ServiceEvent::SearchStopped(_) => break,
                    _ => {}
                }
            }
        })?;
        Ok(())
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.stop_advertising();
        if let Err(e) = self.daemon.shutdown() {
            warn!("mdns shutdown: {e}");
        }
    }
}

fn encode_streams(streams: &[StreamIntent]) -> String {
    streams
        .iter()
        .map(|i| {
            let k = match i.kind {
                StreamKind::SystemAudio => "system",
                StreamKind::Microphone => "mic",
                StreamKind::Camera => "camera",
            };
            let r = match i.role {
                Role::Send => "send",
                Role::Play => "play",
            };
            format!("{k}={r}")
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn decode_streams(s: &str) -> Vec<StreamIntent> {
    s.split(',')
        .filter_map(|part| {
            let (k, r) = part.split_once('=')?;
            let kind = match k {
                "system" => StreamKind::SystemAudio,
                "mic" => StreamKind::Microphone,
                "camera" => StreamKind::Camera,
                _ => return None,
            };
            let role = match r {
                "send" => Role::Send,
                "play" => Role::Play,
                _ => return None,
            };
            Some(StreamIntent { kind, role })
        })
        .collect()
}

fn sanitize_host(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' })
        .collect();
    if s.is_empty() {
        "device".into()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_roundtrip() {
        let v = vec![
            StreamIntent {
                kind: StreamKind::SystemAudio,
                role: Role::Play,
            },
            StreamIntent {
                kind: StreamKind::Microphone,
                role: Role::Send,
            },
        ];
        assert_eq!(encode_streams(&v), "system=play,mic=send");
        let back = decode_streams(&encode_streams(&v));
        assert_eq!(back.len(), 2);
        assert_eq!(back[1].kind, StreamKind::Microphone);
        assert!(decode_streams("garbage,x=y").is_empty());
    }
}
