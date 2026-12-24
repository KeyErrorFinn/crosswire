//! WebRTC transport (str0m, sans-IO) driven over plain UDP sockets.
//!
//! LAN-only by design: no STUN, no TURN. Every local IPv4 address gets its own UDP socket and a
//! host candidate, the SDP carries those candidates, and ICE connectivity checks pick a working
//! pair. Offers/answers are exchanged by the caller (see `wire`/`session`).

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::media::{Direction, Frequency, KeyframeRequestKind, MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive, Transmit};
use str0m::rtp::{Extension, ExtensionMap};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::codec::FRAME_SAMPLES;
use crate::phone_rate::PhoneRate;

/// An encoded audio packet received from the peer.
#[derive(Debug, Clone)]
pub struct RxPacket {
    /// Index of the stream (m-line) this packet belongs to.
    pub stream: usize,
    pub data: Arc<[u8]>,
    /// RTP media time in 48 kHz samples.
    pub media_time: u64,
    pub contiguous: bool,
}

#[derive(Debug)]
pub enum PeerEvent {
    /// ICE + DTLS established; media can flow.
    Connected,
    Disconnected,
    Packet(RxPacket),
    /// The peer asked for a fresh keyframe on this (sending) video stream.
    KeyframeRequest {
        stream: usize,
    },
    /// Round trip to the peer, measured about once a second (ICE keep-alives on the pair in use).
    RoundTrip(Duration),
    /// Share of the packets of a stream we send that the peer reported lost, about once a second.
    SendLoss {
        stream: usize,
        fraction: f32,
    },
    /// What the phone may send its video with, in bit/s (see [`RtcPeer::watch_phone_rate`]).
    PhoneRate(u32),
}

/// The RTP header extensions to use: str0m's standard ones without "video-orientation". With that one, a phone may
/// leave its pictures lying on their side and only note which way is up, which nothing here reads.
fn extensions() -> ExtensionMap {
    let mut map = ExtensionMap::empty();
    for (id, extension) in ExtensionMap::standard().iter() {
        if *extension != Extension::VideoOrientation {
            map.set(id, extension.clone());
        }
    }
    map
}

/// Local IPv4 addresses worth offering as ICE host candidates.
pub fn local_ipv4_addrs(allow_loopback: bool) -> Vec<IpAddr> {
    let mut out = Vec::new();
    if let Ok(ifs) = if_addrs::get_if_addrs() {
        for i in ifs {
            if let IpAddr::V4(v4) = i.ip() {
                if v4.is_loopback() && !allow_loopback {
                    continue;
                }
                if v4.is_link_local() || v4.is_unspecified() {
                    continue;
                }
                out.push(IpAddr::V4(v4));
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Per-stream (per m-line) sending state.
#[derive(Default)]
struct Slot {
    mid: Option<Mid>,
    pt: Option<Pt>,
    kind: Option<MediaKind>,
    /// Audio: RTP time of the next packet in 48 kHz samples.
    rtp_samples: u64,
    /// Video: wall-clock start, RTP time is derived from it (90 kHz).
    started: Option<Instant>,
}

/// A packet from the network.
struct Datagram {
    /// The socket it came to.
    socket: usize,
    source: SocketAddr,
    arrived: Instant,
    data: Vec<u8>,
}

pub struct RtcPeer {
    rtc: Rtc,
    sockets: Vec<Arc<UdpSocket>>,
    local_addrs: Vec<SocketAddr>,
    net_rx: mpsc::Receiver<Datagram>,
    recv_tasks: Vec<JoinHandle<()>>,
    /// One slot per stream, in m-line order.
    slots: Vec<Slot>,
    /// Answerer only: how many `MediaAdded` events have been mapped to slots so far.
    mapped: usize,
    connected: bool,
    pending: Option<SdpPendingOffer>,
    tx_queue: VecDeque<Transmit>,
    ev_queue: VecDeque<Event>,
    /// Stream indexes (receiving video) for which the owner wants the sender to emit a keyframe.
    pli_rx: Option<mpsc::UnboundedReceiver<usize>>,
    phone_rate: Option<PhoneRate>,
}

impl Drop for RtcPeer {
    fn drop(&mut self) {
        for t in &self.recv_tasks {
            t.abort();
        }
    }
}

impl RtcPeer {
    pub async fn new(allow_loopback: bool) -> Result<Self> {
        let ips = local_ipv4_addrs(allow_loopback);
        anyhow::ensure!(!ips.is_empty(), "no usable network interface found");

        let mut rtc = Rtc::builder()
            .clear_codecs()
            // With RED: a phone puts each packet of its microphone into the next one again, which covers losses.
            .enable_opus(true, true)
            .enable_h264(true)
            .set_reordering_size_audio(4)
            // Packets hardly ever overtake each other on a local network, so a missing one is lost. Waiting for four
            // more would take 40 ms, and the microphone's buffer would have to grow to cover that.
            .set_reordering_timeout_audio(Some(Duration::from_millis(15)))
            .set_reordering_size_video(16)
            // Round trip and loss readings for the delay readout and the video bitrate.
            .set_stats_interval(Some(Duration::from_secs(1)))
            .set_extension_map(extensions())
            .build(Instant::now());

        let (net_tx, net_rx) = mpsc::channel(512);
        let mut sockets = Vec::new();
        let mut local_addrs = Vec::new();
        let mut recv_tasks = Vec::new();
        for ip in ips {
            let sock = match UdpSocket::bind(SocketAddr::new(ip, 0)).await {
                Ok(s) => Arc::new(s),
                Err(e) => {
                    warn!("skip interface {ip}: {e}");
                    continue;
                }
            };
            // Room for a keyframe while this program is busy: Windows keeps only 64 KB otherwise and drops the rest.
            if let Err(e) = crate::net::set_receive_buffer(&*sock, 1 << 20) {
                debug!("receive buffer of {ip}: {e}");
            }
            let addr = sock.local_addr()?;
            let cand = Candidate::host(addr, "udp").map_err(|e| anyhow!("candidate {addr}: {e}"))?;
            rtc.add_local_candidate(cand);
            let idx = sockets.len();
            let (s2, tx2) = (sock.clone(), net_tx.clone());
            recv_tasks.push(tokio::spawn(async move {
                let mut buf = vec![0u8; 2048];
                loop {
                    match s2.recv_from(&mut buf).await {
                        Ok((n, source)) => {
                            let datagram = Datagram {
                                socket: idx,
                                source,
                                arrived: Instant::now(),
                                data: buf[..n].to_vec(),
                            };
                            if tx2.send(datagram).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            // Windows reports ICMP port-unreachable as a recv error; ignore it.
                            debug!("udp recv error on {addr}: {e}");
                            if matches!(e.kind(), std::io::ErrorKind::ConnectionReset) {
                                continue;
                            }
                            break;
                        }
                    }
                }
            }));
            sockets.push(sock);
            local_addrs.push(addr);
        }
        anyhow::ensure!(!sockets.is_empty(), "could not bind any UDP socket");
        info!("ICE host candidates: {local_addrs:?}");

        Ok(Self {
            rtc,
            sockets,
            local_addrs,
            net_rx,
            recv_tasks,
            slots: Vec::new(),
            mapped: 0,
            connected: false,
            pending: None,
            tx_queue: VecDeque::new(),
            ev_queue: VecDeque::new(),
            pli_rx: None,
            phone_rate: None,
        })
    }

    pub fn local_addrs(&self) -> &[SocketAddr] {
        &self.local_addrs
    }

    /// Create the SDP offer with one m-line per entry of `streams` (media kind and direction from
    /// *our* point of view). Stream index = position in the slice.
    pub fn create_offer(&mut self, streams: &[(MediaKind, Direction)]) -> Result<String> {
        anyhow::ensure!(!streams.is_empty(), "no streams to offer");
        let mut api = self.rtc.sdp_api();
        let mids: Vec<Mid> = streams
            .iter()
            .map(|(k, d)| api.add_media(*k, *d, None, None, None))
            .collect();
        let (offer, pending) = api.apply().ok_or_else(|| anyhow!("no SDP changes to offer"))?;
        self.slots = mids
            .into_iter()
            .zip(streams)
            .map(|(m, (k, _))| Slot {
                mid: Some(m),
                kind: Some(*k),
                ..Default::default()
            })
            .collect();
        self.pending = Some(pending);
        Ok(offer.to_sdp_string())
    }

    /// `streams` is the number of m-lines the offer is expected to carry; they are mapped to
    /// stream indices in the order the engine announces them.
    pub fn accept_offer(&mut self, sdp: &str, streams: usize) -> Result<String> {
        self.slots = (0..streams).map(|_| Slot::default()).collect();
        self.mapped = 0;
        let offer = SdpOffer::from_sdp_string(sdp).map_err(|e| anyhow!("bad offer: {e}"))?;
        let answer = self
            .rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| anyhow!("accept offer: {e}"))?;
        Ok(answer.to_sdp_string())
    }

    /// Work out what the phone that made this offer may send its video with ([`PeerEvent::PhoneRate`]).
    pub fn watch_phone_rate(&mut self, offer: &str) {
        self.phone_rate = Some(PhoneRate::for_offer(offer, Instant::now()));
    }

    pub fn accept_answer(&mut self, sdp: &str) -> Result<()> {
        let answer = SdpAnswer::from_sdp_string(sdp).map_err(|e| anyhow!("bad answer: {e}"))?;
        let pending = self.pending.take().context("no pending offer")?;
        self.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| anyhow!("accept answer: {e}"))?;
        Ok(())
    }

    /// Drain `poll_output` into the internal queues and return the next timeout.
    fn poll_all(&mut self) -> Result<Instant> {
        loop {
            match self.rtc.poll_output().map_err(|e| anyhow!("rtc poll: {e}"))? {
                Output::Timeout(t) => return Ok(t),
                Output::Transmit(t) => self.tx_queue.push_back(t),
                Output::Event(e) => self.ev_queue.push_back(e),
            }
        }
    }

    async fn flush_transmits(&mut self) {
        while let Some(t) = self.tx_queue.pop_front() {
            let idx = self.local_addrs.iter().position(|a| *a == t.source).unwrap_or(0);
            if let Err(e) = self.sockets[idx].send_to(&t.contents, t.destination).await {
                debug!("udp send to {} failed: {e}", t.destination);
            }
        }
    }

    fn write_packet(&mut self, stream: usize, data: &[u8]) -> Result<()> {
        let Some(slot) = self.slots.get_mut(stream) else {
            return Ok(());
        };
        let Some(mid) = slot.mid else { return Ok(()) };
        let Some(writer) = self.rtc.writer(mid) else {
            return Ok(());
        };
        let pt = match slot.pt {
            Some(pt) => pt,
            None => {
                let pt = writer
                    .payload_params()
                    .next()
                    .map(|p| p.pt())
                    .ok_or_else(|| anyhow!("no negotiated codec for stream {stream}"))?;
                slot.pt = Some(pt);
                pt
            }
        };
        let now = Instant::now();
        let t = if slot.kind == Some(MediaKind::Video) {
            let start = *slot.started.get_or_insert(now);
            let ticks = now.duration_since(start).as_micros() as u64 * 9 / 100; // 90 kHz
            MediaTime::new(ticks, Frequency::NINETY_KHZ)
        } else {
            let t = MediaTime::new(slot.rtp_samples, Frequency::FORTY_EIGHT_KHZ);
            slot.rtp_samples += FRAME_SAMPLES as u64;
            t
        };
        writer
            .write(pt, now, t, data.to_vec())
            .map_err(|e| anyhow!("rtc write: {e}"))?;
        Ok(())
    }

    /// A handle for asking the remote sender of a (received) video stream for a fresh keyframe.
    /// Send the stream index; the request goes out as an RTCP PLI.
    pub fn keyframe_requester(&mut self) -> mpsc::UnboundedSender<usize> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.pli_rx = Some(rx);
        tx
    }

    fn send_pli(&mut self, stream: usize) {
        let Some(mid) = self.slots.get(stream).and_then(|s| s.mid) else {
            return;
        };
        if let Some(mut w) = self.rtc.writer(mid) {
            if let Err(e) = w.request_keyframe(None, KeyframeRequestKind::Pli) {
                debug!("keyframe request for stream {stream}: {e}");
            }
        }
    }

    /// Stream index for a media id (None if unknown).
    fn slot_of(&self, mid: Mid) -> Option<usize> {
        self.slots.iter().position(|s| s.mid == Some(mid))
    }

    /// Drive the connection until it drops or `stop` flips to true.
    ///
    /// `frames` carries `(stream index, encoded frame)` to send (an Opus packet per 10 ms for audio,
    /// an Annex-B access unit for video);
    /// `events` receives connection events and incoming packets.
    pub async fn run(
        &mut self,
        frames: &mut mpsc::Receiver<(usize, Vec<u8>)>,
        events: &mpsc::UnboundedSender<PeerEvent>,
        stop: &mut watch::Receiver<bool>,
    ) -> Result<()> {
        enum Wake {
            Timeout,
            Net(Datagram),
            Frame(usize, Vec<u8>),
            Pli(usize),
            Stop,
            Closed,
        }

        loop {
            let deadline = self.poll_all()?;
            self.flush_transmits().await;
            while let Some(ev) = self.ev_queue.pop_front() {
                match ev {
                    Event::Connected => {
                        self.connected = true;
                        let _ = events.send(PeerEvent::Connected);
                    }
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                        let _ = events.send(PeerEvent::Disconnected);
                        return Ok(());
                    }
                    Event::MediaAdded(m) => {
                        // Offerer: slots already carry their mids. Answerer: map in announce order.
                        if self.slot_of(m.mid).is_none() {
                            if let Some(slot) = self.slots.get_mut(self.mapped) {
                                slot.mid = Some(m.mid);
                                slot.kind = Some(m.kind);
                            }
                            self.mapped += 1;
                        }
                    }
                    Event::KeyframeRequest(req) => {
                        if let Some(stream) = self.slot_of(req.mid) {
                            let _ = events.send(PeerEvent::KeyframeRequest { stream });
                        }
                    }
                    Event::PeerStats(ps) => {
                        let rtt = ps
                            .selected_candidate_pair
                            .and_then(|p| p.current_round_trip_time)
                            .or(ps.rtt);
                        if let Some(rtt) = rtt {
                            let _ = events.send(PeerEvent::RoundTrip(rtt));
                        }
                    }
                    Event::MediaEgressStats(es) => {
                        if let (Some(stream), Some(fraction)) = (self.slot_of(es.mid), es.loss) {
                            let _ = events.send(PeerEvent::SendLoss { stream, fraction });
                        }
                    }
                    Event::MediaData(d) => {
                        let Some(stream) = self.slot_of(d.mid) else { continue };
                        let _ = events.send(PeerEvent::Packet(RxPacket {
                            stream,
                            data: d.data.clone(),
                            media_time: d.time.numer(),
                            contiguous: d.contiguous,
                        }));
                    }
                    _ => {}
                }
            }

            let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
            let wake = tokio::select! {
                _ = sleep => Wake::Timeout,
                r = self.net_rx.recv() => match r {
                    Some(d) => Wake::Net(d),
                    None => Wake::Closed,
                },
                f = frames.recv() => match f {
                    Some((i, f)) => Wake::Frame(i, f),
                    None => Wake::Closed,
                },
                p = async {
                    match self.pli_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => match p {
                    Some(i) => Wake::Pli(i),
                    None => { self.pli_rx = None; Wake::Timeout }
                },
                // Also ready for a stop that came before this point.
                _ = stop.wait_for(|s| *s) => Wake::Stop,
            };

            match wake {
                Wake::Timeout => {
                    self.rtc
                        .handle_input(Input::Timeout(Instant::now()))
                        .map_err(|e| anyhow!("rtc timeout: {e}"))?;
                }
                Wake::Net(d) => {
                    if let Some(rate) = &mut self.phone_rate {
                        if let Some(bps) = rate.on_packet(d.arrived, &d.data) {
                            let _ = events.send(PeerEvent::PhoneRate(bps));
                        }
                    }
                    let destination = self.local_addrs[d.socket];
                    let Ok(contents) = d.data.as_slice().try_into() else {
                        continue;
                    };
                    let input = Input::Receive(
                        Instant::now(),
                        Receive {
                            proto: Protocol::Udp,
                            source: d.source,
                            destination,
                            contents,
                        },
                    );
                    if let Err(e) = self.rtc.handle_input(input) {
                        debug!("rtc rejected packet: {e}");
                    }
                }
                Wake::Frame(i, f) => {
                    if self.connected {
                        self.write_packet(i, &f)?;
                    }
                }
                Wake::Pli(i) => self.send_pli(i),
                Wake::Stop => {
                    self.rtc.disconnect();
                    // Let the final packets (DTLS close alerts, RTCP BYE) out.
                    let _ = self.poll_all();
                    self.flush_transmits().await;
                    return Ok(());
                }
                Wake::Closed => return Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Two peers, two streams in opposite directions over one connection:
    /// stream 0 flows A -> B, stream 1 flows B -> A.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_streams_opposite_directions() {
        let mut a = RtcPeer::new(true).await.unwrap();
        let mut b = RtcPeer::new(true).await.unwrap();

        let offer = a
            .create_offer(&[
                (MediaKind::Audio, Direction::SendOnly),
                (MediaKind::Audio, Direction::RecvOnly),
            ])
            .unwrap();
        let answer = b.accept_offer(&offer, 2).unwrap();
        a.accept_answer(&answer).unwrap();

        let (stop_tx, stop_rx) = watch::channel(false);
        let (a_tx, mut a_rx) = mpsc::channel::<(usize, Vec<u8>)>(64);
        let (b_tx, mut b_rx) = mpsc::channel::<(usize, Vec<u8>)>(64);
        let (a_ev_tx, mut a_ev) = mpsc::unbounded_channel();
        let (b_ev_tx, mut b_ev) = mpsc::unbounded_channel();
        let (mut sa, mut sb) = (stop_rx.clone(), stop_rx.clone());
        let ta = tokio::spawn(async move {
            let r = a.run(&mut a_rx, &a_ev_tx, &mut sa).await;
            (a, r)
        });
        let tb = tokio::spawn(async move {
            let r = b.run(&mut b_rx, &b_ev_tx, &mut sb).await;
            (b, r)
        });

        // Wait for both to connect, keeping any packets that arrive meanwhile.
        let mut a_pk = Vec::new();
        let mut b_pk = Vec::new();
        let (mut a_ok, mut b_ok) = (false, false);
        for _ in 0..100 {
            while let Ok(ev) = a_ev.try_recv() {
                match ev {
                    PeerEvent::Connected => a_ok = true,
                    PeerEvent::Packet(p) => a_pk.push(p),
                    _ => {}
                }
            }
            while let Ok(ev) = b_ev.try_recv() {
                match ev {
                    PeerEvent::Connected => b_ok = true,
                    PeerEvent::Packet(p) => b_pk.push(p),
                    _ => {}
                }
            }
            if a_ok && b_ok {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(a_ok && b_ok, "peers failed to connect (a={a_ok}, b={b_ok})");

        for i in 0u8..100 {
            a_tx.send((0, vec![i; 40])).await.unwrap(); // A -> B on stream 0
            b_tx.send((1, vec![i; 30])).await.unwrap(); // B -> A on stream 1
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Round-trip and loss readings arrive among the packets; skip them.
        while let Ok(ev) = a_ev.try_recv() {
            if let PeerEvent::Packet(p) = ev {
                a_pk.push(p);
            }
        }
        while let Ok(ev) = b_ev.try_recv() {
            if let PeerEvent::Packet(p) = ev {
                b_pk.push(p);
            }
        }

        // B must see only stream 0 (40-byte payloads), A only stream 1 (30-byte payloads).
        assert!(b_pk.len() >= 95, "B got only {} packets", b_pk.len());
        assert!(a_pk.len() >= 95, "A got only {} packets", a_pk.len());
        assert!(
            b_pk.iter().all(|p| p.stream == 0 && p.data.len() == 40),
            "B saw a foreign stream"
        );
        assert!(
            a_pk.iter().all(|p| p.stream == 1 && p.data.len() == 30),
            "A saw a foreign stream"
        );
        assert!(
            b_pk.windows(2).all(|w| w[1].media_time > w[0].media_time),
            "B: time not increasing"
        );

        stop_tx.send(true).unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), ta).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), tb).await;
    }
}
