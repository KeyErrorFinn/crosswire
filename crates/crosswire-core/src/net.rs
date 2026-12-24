//! Local network helpers: a quick network check before connecting (ping), the hardware address of a
//! peer on the same network (ARP) and Wake-on-LAN.
//!
//! The ping uses Windows' ICMP echo ([V] `IcmpSendEcho`, iphlpapi), so the other PC must let pings in.
//! The installer adds a firewall rule for that (pings from the local subnet only). Nothing here talks to
//! the other PC's Crosswire, so nothing is accepted from it before pairing.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use windows::Win32::NetworkManagement::IpHelper::{
    GetBestInterface, GetIfEntry2, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho, SendARP, ICMP_ECHO_REPLY,
    IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211, IP_SUCCESS, MIB_IF_ROW2,
};
use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF};

/// Pings sent by [`check`].
pub const PINGS: u32 = 30;
const PING_GAP: Duration = Duration::from_millis(100);
const PING_TIMEOUT_MS: u32 = 1000;

/// Result of a network check.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NetCheck {
    pub sent: u32,
    pub received: u32,
    /// Average round trip, ms.
    pub rtt_ms: Option<f32>,
    /// Average change between one round trip and the next, ms.
    pub jitter_ms: Option<f32>,
    /// Lost pings, percent.
    pub loss_pct: f32,
    /// How this PC reaches the other one: "wifi", "ethernet" or "other".
    pub link: String,
    /// "good", "fair", "poor" or "no_answer".
    pub verdict: String,
    /// One plain sentence for the person.
    pub summary: String,
}

/// Ping `ip` [`PINGS`] times (about three seconds) and judge the result. Blocking.
pub fn check(ip: Ipv4Addr) -> Result<NetCheck> {
    let rtts = ping(ip, PINGS)?;
    Ok(judge(PINGS, &rtts, link_kind(ip)))
}

/// How many bytes Windows keeps for a socket until the program reads them.
pub(crate) fn set_receive_buffer(socket: &impl AsRawSocket, bytes: i32) -> Result<()> {
    let socket = SOCKET(socket.as_raw_socket() as usize);
    // SAFETY: the socket outlives the call, and the option takes an int.
    match unsafe { setsockopt(socket, SOL_SOCKET, SO_RCVBUF, Some(&bytes.to_ne_bytes())) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error().into()),
    }
}

/// Round trips of the pings that came back, ms, in order.
fn ping(ip: Ipv4Addr, count: u32) -> Result<Vec<u32>> {
    let dest = u32::from_ne_bytes(ip.octets());
    let data = [0x43u8; 32];
    let mut reply = [0u8; size_of::<ICMP_ECHO_REPLY>() + 32 + 64];
    let mut rtts = Vec::new();
    // SAFETY: the handle is closed below; the request and reply buffers outlive each call and their sizes
    // are passed with them.
    unsafe {
        let h = IcmpCreateFile().context("ICMP")?;
        for i in 0..count {
            let started = Instant::now();
            let n = IcmpSendEcho(
                h,
                dest,
                data.as_ptr().cast(),
                data.len() as u16,
                None,
                reply.as_mut_ptr().cast(),
                reply.len() as u32,
                PING_TIMEOUT_MS,
            );
            if n > 0 {
                let r = std::ptr::read_unaligned(reply.as_ptr().cast::<ICMP_ECHO_REPLY>());
                if r.Status == IP_SUCCESS {
                    rtts.push(r.RoundTripTime);
                }
            }
            if i + 1 < count {
                std::thread::sleep(PING_GAP.saturating_sub(started.elapsed()));
            }
        }
        let _ = IcmpCloseHandle(h);
    }
    Ok(rtts)
}

/// Which kind of adapter this PC uses to reach `ip`.
fn link_kind(ip: Ipv4Addr) -> &'static str {
    let mut index = 0u32;
    // SAFETY: plain out-parameters.
    unsafe {
        if GetBestInterface(u32::from_ne_bytes(ip.octets()), &mut index) != 0 {
            return "other";
        }
        let mut row = MIB_IF_ROW2 {
            InterfaceIndex: index,
            ..Default::default()
        };
        if GetIfEntry2(&mut row).is_err() {
            return "other";
        }
        match row.Type {
            IF_TYPE_IEEE80211 => "wifi",
            IF_TYPE_ETHERNET_CSMACD => "ethernet",
            _ => "other",
        }
    }
}

/// Turn round trips into numbers and a plain verdict.
fn judge(sent: u32, rtts: &[u32], link: &str) -> NetCheck {
    let received = rtts.len() as u32;
    let loss_pct = if sent == 0 {
        0.0
    } else {
        (sent - received.min(sent)) as f32 * 100.0 / sent as f32
    };
    let rtt_ms = (!rtts.is_empty()).then(|| rtts.iter().sum::<u32>() as f32 / received as f32);
    let jitter_ms = (rtts.len() >= 2).then(|| {
        let d: u32 = rtts.windows(2).map(|w| w[0].abs_diff(w[1])).sum();
        d as f32 / (rtts.len() - 1) as f32
    });
    let (verdict, mut summary) = match (rtt_ms, jitter_ms.unwrap_or(0.0)) {
        (None, _) => (
            "no_answer",
            "The other PC did not answer. It may be off or asleep, on another network, or running an older Crosswire \
             that does not let the check through its firewall."
                .to_string(),
        ),
        (Some(rtt), jitter) if loss_pct >= 5.0 || rtt > 60.0 || jitter > 20.0 => (
            "poor",
            format!(
                "Poor: {} The sound will break up or need a long delay.",
                problem(loss_pct, rtt, jitter)
            ),
        ),
        (Some(rtt), jitter) if loss_pct > 0.0 || rtt > 15.0 || jitter > 5.0 => (
            "fair",
            format!(
                "Fair: {} Expect a little more delay than on a quiet network.",
                problem(loss_pct, rtt, jitter)
            ),
        ),
        (Some(_), _) => ("good", "Good: quick and steady, fine for sound and video.".to_string()),
    };
    if link == "wifi" && verdict != "good" && verdict != "no_answer" {
        summary.push_str(" This PC is on Wi-Fi; a network cable usually helps most.");
    }
    NetCheck {
        sent,
        received,
        rtt_ms,
        jitter_ms,
        loss_pct,
        link: link.to_string(),
        verdict: verdict.to_string(),
        summary,
    }
}

/// The worst thing about a result, in words.
fn problem(loss_pct: f32, rtt: f32, jitter: f32) -> String {
    if loss_pct > 0.0 {
        format!("{loss_pct:.0}% of the test packets were lost.")
    } else if jitter > 5.0 {
        format!("the delay varies by about {jitter:.0} ms.")
    } else {
        format!("a round trip takes {rtt:.0} ms.")
    }
}

/// The hardware (MAC) address of a PC on this network, from Windows' ARP cache (it asks the network if
/// needed). Blocking; `None` when the PC is not on this network segment (or is this PC).
pub fn mac_of(ip: Ipv4Addr) -> Option<[u8; 6]> {
    let mut mac = [0u8; 8];
    let mut len = mac.len() as u32;
    // SAFETY: the buffer holds `len` bytes.
    let r = unsafe { SendARP(u32::from_ne_bytes(ip.octets()), 0, mac.as_mut_ptr().cast(), &mut len) };
    if r != 0 || len != 6 || mac[..6].iter().all(|b| *b == 0) {
        return None;
    }
    let mut out = [0u8; 6];
    out.copy_from_slice(&mac[..6]);
    Some(out)
}

/// "AA-BB-CC-DD-EE-FF".
pub fn format_mac(mac: &[u8; 6]) -> String {
    mac.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join("-")
}

/// Accepts "AA-BB-CC-DD-EE-FF" or "aa:bb:cc:dd:ee:ff".
pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let parts: Vec<&str> = s.trim().split(['-', ':']).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (m, p) in mac.iter_mut().zip(parts) {
        if p.len() != 2 {
            return None;
        }
        *m = u8::from_str_radix(p, 16).ok()?;
    }
    Some(mac)
}

/// A Wake-on-LAN "magic packet": six 0xFF bytes, then the MAC address sixteen times.
pub fn magic_packet(mac: &[u8; 6]) -> [u8; 102] {
    let mut p = [0xFFu8; 102];
    for i in 0..16 {
        p[6 + i * 6..12 + i * 6].copy_from_slice(mac);
    }
    p
}

/// Send Wake-on-LAN packets for `mac` to every local network (and the general broadcast address), to
/// UDP ports 9 and 7. The other PC must have Wake-on-LAN turned on in its settings.
pub fn wake(mac: &[u8; 6]) -> Result<()> {
    let packet = magic_packet(mac);
    let mut targets = vec![Ipv4Addr::BROADCAST];
    if let Ok(ifs) = if_addrs::get_if_addrs() {
        for i in ifs {
            if let if_addrs::IfAddr::V4(v4) = i.addr {
                if let Some(b) = v4.broadcast {
                    if !v4.ip.is_loopback() && !targets.contains(&b) {
                        targets.push(b);
                    }
                }
            }
        }
    }
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))?;
    sock.set_broadcast(true)?;
    let mut sent = 0;
    for _ in 0..3 {
        for t in &targets {
            for port in [9, 7] {
                if sock.send_to(&packet, SocketAddrV4::new(*t, port)).is_ok() {
                    sent += 1;
                }
            }
        }
    }
    if sent == 0 {
        bail!("no network to send the wake-up on");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magic_packet_layout() {
        let mac = [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB];
        let p = magic_packet(&mac);
        assert!(p[..6].iter().all(|b| *b == 0xFF));
        for i in 0..16 {
            assert_eq!(&p[6 + i * 6..12 + i * 6], &mac);
        }
    }

    #[test]
    fn mac_text_round_trips() {
        let mac = [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB];
        assert_eq!(format_mac(&mac), "01-23-45-67-89-AB");
        assert_eq!(parse_mac("01-23-45-67-89-AB"), Some(mac));
        assert_eq!(parse_mac("01:23:45:67:89:ab"), Some(mac));
        assert_eq!(parse_mac("01-23-45-67-89"), None);
        assert_eq!(parse_mac("01-23-45-67-89-ZZ"), None);
    }

    #[test]
    fn verdicts() {
        let good = judge(30, &[1; 30], "ethernet");
        assert_eq!(good.verdict, "good");
        assert_eq!(good.loss_pct, 0.0);
        let fair = judge(30, &[3; 29], "ethernet");
        assert_eq!(fair.verdict, "fair");
        assert!(
            fair.summary.contains("3% of the test packets were lost"),
            "{}",
            fair.summary
        );
        let jumpy: Vec<u32> = (0..30).map(|i| if i % 2 == 0 { 2 } else { 40 }).collect();
        let poor = judge(30, &jumpy, "wifi");
        assert_eq!(poor.verdict, "poor");
        assert!(poor.summary.contains("Wi-Fi"), "{}", poor.summary);
        assert_eq!(judge(30, &[], "wifi").verdict, "no_answer");
    }

    #[test]
    fn ping_this_pc() {
        // Loopback always answers.
        let rtts = ping(Ipv4Addr::LOCALHOST, 3).unwrap();
        assert_eq!(rtts.len(), 3);
    }
}
