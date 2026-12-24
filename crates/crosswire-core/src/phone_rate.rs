//! How much video a phone may send, worked out on the PC from its packets as they arrive.
//!
//! WebRTC's own estimate, which the phone's browser engine would go by, gives way to all other traffic: it takes any
//! growing delay as a sign that it sends too much. With a download that keeps a router's queue full, it goes down to a
//! few kbit/s and stays there, though the network has room for the picture.
//!
//! This one finds out whose queue it is. When packets start to wait, the phone sends less for a moment. If the queue
//! then empties, it was the phone's own: it goes on a little below what got through. If the queue stays, somebody else
//! fills it, giving way would not make anything faster, and the phone goes back to what it sent before.
//!
//! It reads the headers of the RTP packets, which are not encrypted: the sequence numbers show losses, and the time of
//! sending (the "abs-send-time" extension) shows how long each packet was under way, compared with the quickest one.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tracing::debug;

const SEND_TIME_URI: &str = "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time";

/// Readings are collected in slots this long; decisions are made at the end of each.
const SLOT: Duration = Duration::from_millis(50);
const SLOT_S: f64 = 0.05;
/// How many slots are kept (3 s).
const SLOTS: usize = 60;
/// The quickest packet of this long stands for an empty network (twice as long at most). The clocks of the phone and
/// the PC drift apart by a few ms in that time.
const QUICKEST_FOR: Duration = Duration::from_secs(30);

/// One stream of numbered packets from the phone (sound, video, or video sent again).
struct Flow {
    ssrc: u32,
    highest: u16,
}

#[derive(Default, Clone, Copy)]
struct Slot {
    /// The quickest packet, in seconds (only differences mean anything).
    delay: Option<f64>,
    video_bytes: u32,
    expected: u32,
    received: u32,
}

/// What the network did lately.
struct Reading<'a> {
    /// How long even the quickest packets waited, in seconds.
    queue: f64,
    /// It gets shorter by itself, as after one large frame.
    draining: bool,
    /// Video that arrives, in bit/s: just now (while packets wait, that is what the network carries), and usually.
    arrived: f64,
    usual: f64,
    slots: &'a VecDeque<Slot>,
}

impl Reading<'_> {
    /// Share of the packets lost over `seconds`, up to `ago` seconds ago.
    fn loss(&self, ago: f64, seconds: f64) -> f64 {
        let (expected, received) = self.packets(ago, seconds);
        1.0 - received as f64 / expected.max(1) as f64
    }

    fn packets(&self, ago: f64, seconds: f64) -> (u32, u32) {
        let count = |s: f64| (s / SLOT_S).round() as usize;
        let (mut expected, mut received) = (0, 0);
        for s in self.slots.iter().skip(count(ago)).take(count(seconds)) {
            expected += s.expected;
            received += s.received;
        }
        (expected, received.min(expected))
    }

    /// What was lost all through the last one and a half seconds: a short gap (a phone that looks for other networks
    /// for a moment) does not count, nor do a few lost packets by themselves.
    fn steady_loss(&self) -> f64 {
        let part = |ago: f64| {
            let (expected, received) = self.packets(ago, 0.5);
            let few = expected - received < 5;
            if few {
                0.0
            } else {
                self.loss(ago, 0.5)
            }
        };
        part(0.0).min(part(0.5)).min(part(1.0))
    }
}

pub(crate) struct PhoneRate {
    send_time_id: Option<u8>,
    /// RTP payload types of the video.
    video: Vec<u8>,
    flows: Vec<Flow>,
    start: Option<Instant>,
    /// The last time of sending: as in the packet, and in seconds without its wrapping around every 64 s.
    sent: Option<(u32, f64)>,
    slots: VecDeque<Slot>,
    slot: Slot,
    slot_start: Instant,
    quickest: [Option<f64>; 2],
    quickest_since: Instant,
    control: Control,
}

impl PhoneRate {
    /// For the video that an offer announces.
    pub(crate) fn for_offer(sdp: &str, now: Instant) -> Self {
        let (mut send_time_id, mut video) = (None, Vec::new());
        for line in sdp.lines() {
            if let Some(rest) = line.strip_prefix("m=video ") {
                // "m=video <port> <protocol> <payload type> ..."
                video = rest.split_whitespace().skip(2).filter_map(|t| t.parse().ok()).collect();
            } else if let Some((id, uri)) = line.strip_prefix("a=extmap:").and_then(|r| r.split_once(' ')) {
                if uri.trim() == SEND_TIME_URI {
                    // "3" or "3/sendonly"
                    send_time_id = id.split('/').next().and_then(|n| n.parse().ok());
                }
            }
        }
        Self {
            send_time_id,
            video,
            flows: Vec::new(),
            start: None,
            sent: None,
            slots: VecDeque::with_capacity(SLOTS + 1),
            slot: Slot::default(),
            slot_start: now,
            quickest: [None; 2],
            quickest_since: now,
            control: Control::new(),
        }
    }

    /// Take a packet as it came from the network. Returns what the phone may send from now on, in bit/s, when that
    /// changed enough to tell the phone.
    pub(crate) fn on_packet(&mut self, arrived: Instant, packet: &[u8]) -> Option<u32> {
        let header = Header::read(packet, self.send_time_id)?;
        let mut changed = None;
        if arrived.saturating_duration_since(self.slot_start) > SLOT * SLOTS as u32 {
            // Nothing for seconds: what was before says nothing about now.
            self.slots.clear();
            self.slot = Slot::default();
            self.slot_start = arrived;
        }
        while arrived.saturating_duration_since(self.slot_start) >= SLOT {
            self.slot_start += SLOT;
            changed = self.end_slot().or(changed);
        }
        self.count(&header);
        if self.video.contains(&header.payload_type) {
            self.slot.video_bytes += packet.len() as u32;
        }
        if let Some(sent) = header.send_time {
            let sent = self.unwrap_send_time(sent);
            let start = *self.start.get_or_insert(arrived);
            let delay = arrived.saturating_duration_since(start).as_secs_f64() - sent;
            let least = |a: Option<f64>| Some(a.map_or(delay, |a| a.min(delay)));
            self.slot.delay = least(self.slot.delay);
            if arrived.saturating_duration_since(self.quickest_since) >= QUICKEST_FOR {
                self.quickest = [None, self.quickest[0]];
                self.quickest_since = arrived;
            }
            self.quickest[0] = least(self.quickest[0]);
        }
        changed
    }

    /// Follow the sequence numbers of each stream.
    fn count(&mut self, h: &Header) {
        self.slot.received += 1;
        let Some(flow) = self.flows.iter_mut().find(|f| f.ssrc == h.ssrc) else {
            // A phone has three of them. The limit is for packets that only look like RTP.
            if self.flows.len() < 8 {
                self.flows.push(Flow {
                    ssrc: h.ssrc,
                    highest: h.sequence,
                });
            }
            self.slot.expected += 1;
            return;
        };
        match h.sequence.wrapping_sub(flow.highest) {
            ahead @ 1..=1000 => {
                self.slot.expected += ahead as u32;
                flow.highest = h.sequence;
            }
            // Overtaken by a later one, which counted it as expected.
            back if back > u16::MAX - 1000 => {}
            _ => {
                self.slot.expected += 1;
                flow.highest = h.sequence;
            }
        }
    }

    /// The time in the packet is a 24-bit number of 1/2^18 s.
    fn unwrap_send_time(&mut self, raw: u32) -> f64 {
        let time = match self.sent {
            // Sign-extended: packets that are sent again or overtaken can be a little older.
            Some((last, time)) => time + (((raw.wrapping_sub(last) << 8) as i32) >> 8) as f64 / (1 << 18) as f64,
            None => 0.0,
        };
        self.sent = Some((raw, time));
        time
    }

    fn end_slot(&mut self) -> Option<u32> {
        self.slots.push_front(std::mem::take(&mut self.slot));
        self.slots.truncate(SLOTS);
        // The first moments say little.
        if self.slots.len() < 10 {
            return None;
        }
        let reading = Self::reading(&self.slots, &self.quickest);
        self.control.step(&reading)
    }

    fn reading<'a>(slots: &'a VecDeque<Slot>, quickest: &[Option<f64>]) -> Reading<'a> {
        let recent = |n: usize| slots.iter().take(n);
        let least = |mut a: f64, b: Option<f64>| {
            a = b.map_or(a, |b| a.min(b));
            a
        };
        let now = recent(4).fold(f64::INFINITY, |a, s| least(a, s.delay));
        let ever = quickest.iter().fold(f64::INFINITY, |a, d| least(a, *d));
        let waits = |s: &Slot| s.delay.map(|d| d - ever);
        let longest = recent(4).filter_map(waits).fold(0.0, f64::max);
        let bits = |n: usize| {
            let bytes: u32 = recent(n).map(|s| s.video_bytes).sum();
            bytes as f64 * 8.0 / (n as f64 * SLOT_S)
        };
        Reading {
            queue: if now.is_finite() { (now - ever).max(0.0) } else { 0.0 },
            draining: recent(4).find_map(waits).is_some_and(|w| w < longest * 0.85),
            arrived: bits(4),
            usual: bits(20),
            slots,
        }
    }
}

/// What is needed of an RTP packet's header.
struct Header {
    payload_type: u8,
    sequence: u16,
    ssrc: u32,
    send_time: Option<u32>,
}

impl Header {
    fn read(p: &[u8], send_time_id: Option<u8>) -> Option<Self> {
        let (first, second) = (*p.first()?, *p.get(1)?);
        let payload_type = second & 0x7f;
        // Version 2, and not one of the numbers that RTCP uses on the same port (RFC 5761).
        if first >> 6 != 2 || (64..96).contains(&payload_type) || p.len() < 12 {
            return None;
        }
        let u16_at = |i: usize| Some(u16::from_be_bytes([*p.get(i)?, *p.get(i + 1)?]));
        let mut header = Self {
            payload_type,
            sequence: u16_at(2)?,
            ssrc: u32::from_be_bytes(p[8..12].try_into().ok()?),
            send_time: None,
        };
        if first & 0x10 != 0 {
            let at = 12 + 4 * (first & 0x0f) as usize;
            let (profile, words) = (u16_at(at)?, u16_at(at + 2)? as usize);
            let extensions = p.get(at + 4..at + 4 + 4 * words)?;
            header.send_time = send_time_id.and_then(|id| find_extension(extensions, profile, id));
        }
        Some(header)
    }
}

/// The three bytes of extension `id` (RFC 8285, both forms).
fn find_extension(mut data: &[u8], profile: u16, id: u8) -> Option<u32> {
    let short = profile == 0xBEDE;
    while let Some((&first, rest)) = data.split_first() {
        if first == 0 {
            data = rest; // padding
            continue;
        }
        let (this, len, rest) = if short {
            (first >> 4, (first & 0x0f) as usize + 1, rest)
        } else {
            let (&len, rest) = rest.split_first()?;
            (first, len as usize, rest)
        };
        let value = rest.get(..len)?;
        if this == id {
            return (len == 3).then(|| u32::from_be_bytes([0, value[0], value[1], value[2]]));
        }
        data = &rest[len..];
    }
    None
}

/// The phone sends less for a moment to find out whether a queue (or losses) are its own doing.
struct Trial {
    /// Time since the phone was last told to send less.
    age: f64,
    /// What it sent before, and what got through of that.
    before: f64,
    carried: f64,
    /// The trouble: the queue at its longest, and the losses that led to this.
    queue: f64,
    loss: f64,
    /// How long the queue has been gone again.
    gone: f64,
    /// How often it went down further because a lot still got lost.
    cuts: u32,
    ceiling: Option<Ceiling>,
}

/// Trouble that did not go away when the phone sent less.
#[derive(Clone, Copy)]
struct Others {
    queue: f64,
    /// What is lost however little the phone sends.
    loss: f64,
    /// Until this is looked at again.
    left: f64,
    /// How long that was put off this time.
    pause: f64,
    /// How long the network has been free again.
    calm: f64,
    /// Since this was found, or since the phone last gave way to losses, and whether it did.
    since: f64,
    lossy: bool,
}

/// Decides the rate, once per slot. All times in seconds, all rates in bit/s.
struct Control {
    rate: f64,
    /// The rate the phone was told.
    told: f64,
    trial: Option<Trial>,
    others: Option<Others>,
    ceiling: Option<Ceiling>,
}

/// What the network carried when it was last full because of the phone.
#[derive(Clone, Copy)]
struct Ceiling {
    rate: f64,
    /// For how long to stay below that, and how long that was at first.
    hold: f64,
    held: f64,
}

impl Control {
    const MOST: f64 = 10_000_000.0;
    const LEAST: f64 = 150_000.0;
    /// Next to somebody else's traffic, this is enough for a good picture and leaves them more.
    const MOST_AMONG_OTHERS: f64 = 4_000_000.0;
    const LEAST_AMONG_OTHERS: f64 = 500_000.0;
    /// Packets that wait this long or losses this high are trouble.
    const QUEUE: f64 = 0.045;
    const LOSS: f64 = 0.08;
    /// What a trial sends of what got through. The phone's own queue then empties at the rest of the speed.
    const TRIAL: f64 = 0.7;
    /// Until the phone follows, and that shows here.
    const REACTION: f64 = 0.35;
    /// Shortest and longest time before others' trouble is looked at again.
    const PAUSE: (f64, f64) = (15.0, 120.0);

    fn new() -> Self {
        Self {
            rate: Self::MOST,
            told: Self::MOST,
            trial: None,
            others: None,
            ceiling: None,
        }
    }

    fn step(&mut self, r: &Reading) -> Option<u32> {
        match self.trial.take() {
            Some(trial) => self.judge(trial, r),
            None => self.watch(r),
        }
        self.rate = self.rate.clamp(Self::LEAST, Self::MOST);
        let first = self.told == Self::MOST && self.rate < Self::MOST;
        if first || (self.rate / self.told - 1.0).abs() > 0.08 || (self.rate == Self::MOST && self.told < Self::MOST) {
            self.told = self.rate;
            return Some(self.rate as u32);
        }
        None
    }

    fn watch(&mut self, r: &Reading) {
        let (loss, steady_loss) = (r.loss(0.0, 1.0), r.steady_loss());
        let (queue_limit, loss_limit) = match &mut self.others {
            Some(o) => {
                o.left -= SLOT_S;
                o.since += SLOT_S;
                o.calm = if r.queue < 0.02 && loss < Self::LOSS / 2.0 {
                    o.calm + SLOT_S
                } else {
                    0.0
                };
                (
                    (o.queue * 1.25 + 0.03).max(Self::QUEUE),
                    (o.loss * 1.3 + 0.03).max(Self::LOSS),
                )
            }
            None => (Self::QUEUE, Self::LOSS),
        };
        let again = self.others.is_some_and(|o| o.left <= 0.0) && (r.queue > Self::QUEUE || steady_loss > Self::LOSS);
        // Somebody else's full queue drops packets of everyone. Those of the phone it sends again, which makes it worse:
        // take a fair share, which the losses show, rather than the most that gets through.
        if let Some(o) = self.others.as_mut().filter(|o| o.queue > Self::QUEUE) {
            let much = r.loss(0.0, 3.0) > Self::LOSS && o.since > 3.0;
            if much || (loss > 0.2 && o.since > 1.0) {
                (o.since, o.lossy) = (0.0, true);
                self.rate = self.rate.min(r.usual.max(Self::LEAST_AMONG_OTHERS)) * 0.85;
                return;
            }
        }
        let waiting = r.queue > queue_limit && !r.draining;
        if waiting || steady_loss > loss_limit || again {
            // The network just carried more than this, and all of it still gets through: the queue is not the phone's.
            if self.ceiling.is_some_and(|c| c.hold > 0.0) && r.arrived > self.rate * 0.8 && loss < Self::LOSS {
                self.not_ours(r.queue, loss);
                return;
            }
            let carried = self.rate.min(r.arrived).max(Self::LEAST);
            debug!(
                "packets wait {:.0} ms, {:.0} % lost, {:.0} kbit/s arrive: whose queue is it?",
                r.queue * 1e3,
                steady_loss * 100.0,
                r.arrived / 1e3
            );
            self.trial = Some(Trial {
                age: 0.0,
                before: self.rate,
                carried,
                queue: r.queue,
                loss,
                gone: 0.0,
                cuts: 0,
                ceiling: self.ceiling,
            });
            self.rate = carried * Self::TRIAL;
            return;
        }
        if self.others.is_some_and(|o| o.calm > 3.0) {
            self.others = None;
        }

        // Up again: quickly where there is no known limit, carefully around the last one, not while it makes things worse.
        let speed = match &mut self.ceiling {
            _ if self.others.is_some_and(|o| o.since < 2.0) => 0.0,
            _ if loss > self.others.map_or(0.0, |o| o.loss) + Self::LOSS / 2.0 => 0.0,
            Some(c) if c.hold > 0.0 => {
                c.hold -= SLOT_S;
                0.0
            }
            Some(c) if self.rate < c.rate * 1.15 => 0.06,
            _ => {
                self.ceiling = None;
                // Where others lose packets as well, their share gets smaller as this one grows.
                if self.others.is_some_and(|o| o.lossy) {
                    0.08
                } else {
                    0.3
                }
            }
        };
        // Not further ahead of what the phone really sends: a still picture needs little, and says nothing about more.
        let most = if self.others.is_some() {
            Self::MOST_AMONG_OTHERS
        } else {
            Self::MOST
        };
        if self.rate < most && self.rate < (r.usual * 1.6).max(1_000_000.0) {
            self.rate = (self.rate * (1.0 + speed * SLOT_S)).min(most);
        }
    }

    fn judge(&mut self, mut t: Trial, r: &Reading) {
        t.age += SLOT_S;
        if r.queue > t.queue * 1.2 + 0.01 && t.age > Self::REACTION {
            // Still filling up: the network carries even less than it seemed.
            t.carried = t.carried.min(r.arrived).max(Self::LEAST);
            self.rate = self.rate.min(t.carried * Self::TRIAL);
            t.age = 0.0;
        }
        t.queue = t.queue.max(r.queue);
        if r.queue > Self::QUEUE {
            t.carried = t.carried.max(r.arrived.min(t.before));
        }
        // Only what was sent since the phone follows.
        let loss = r.loss(0.0, (t.age - Self::REACTION).max(SLOT_S));
        let by_loss = t.queue < Self::QUEUE;
        t.gone = if r.queue < t.queue / 3.0 { t.gone + SLOT_S } else { 0.0 };
        let better = if by_loss {
            t.age > 1.0 && loss < t.loss / 2.0
        } else {
            // Not just between two waves of a download.
            t.gone > 0.4
        };
        if better {
            debug!("the phone's; the network carries {:.0} kbit/s", t.carried / 1e3);
            self.rate = t.carried * 0.9;
            // The same limit again: look less often whether it is still there.
            let held = match t.ceiling {
                Some(c) if (0.85..1.2).contains(&(t.carried / c.rate)) => (c.held * 2.0).min(20.0),
                _ => 5.0,
            };
            self.ceiling = Some(Ceiling {
                rate: t.carried,
                hold: held,
                held,
            });
            self.others = None;
            return;
        }
        // The phone's own queue would be gone by now, with a little to spare.
        let enough = if by_loss {
            1.0 + 2.0 * SLOT_S
        } else {
            Self::REACTION + (t.queue / (1.0 - Self::TRIAL)).min(1.2)
        };
        if t.age < enough || t.gone > 0.0 {
            self.trial = Some(t);
            return;
        }
        // Where much is still lost, it may only be that the network carries far less than it seemed.
        if loss > 0.2 && t.cuts < 3 {
            t.carried = t.carried.min(r.arrived).max(Self::LEAST);
            self.rate = self.rate.min(t.carried) * Self::TRIAL;
            (t.age, t.gone) = (0.0, 0.0);
            t.cuts += 1;
            self.trial = Some(t);
            return;
        }
        debug!(
            "not the phone's: still {:.0} ms and {:.0} % lost",
            r.queue * 1e3,
            loss * 100.0
        );
        self.not_ours(t.queue, loss);
        // Back to what it was, unless some of that got lost that gets through now.
        let again = if t.loss > loss + Self::LOSS / 2.0 {
            t.carried
        } else {
            t.before
        };
        self.rate = again.min(Self::MOST_AMONG_OTHERS);
    }

    /// Put up with this much trouble for a while.
    fn not_ours(&mut self, queue: f64, loss: f64) {
        let pause = match self.others {
            Some(o) if loss < Self::LOSS => (o.pause * 2.0).min(Self::PAUSE.1),
            _ => Self::PAUSE.0,
        };
        self.others = Some(Others {
            queue,
            loss,
            left: pause,
            pause,
            calm: 0.0,
            since: 0.0,
            lossy: self.others.is_some_and(|o| o.lossy),
        });
        self.ceiling = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFFER: &str = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
        a=extmap:2 http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time\r\n\
        m=video 9 UDP/TLS/RTP/SAVPF 102 103\r\n\
        a=extmap:2/sendonly http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time\r\n";

    /// Everything else on a simulated link: downloads that send as fast as they can and slow down on a loss (TCP).
    #[derive(Clone, Copy)]
    struct Download {
        window: f64,
        in_flight: f64,
        slowed: f64,
    }

    /// A phone that follows the rate it is told, behind a link with a limited speed and queue.
    struct Sim {
        rate: PhoneRate,
        start: Instant,
        ms: f64,
        /// Link speed in bit/s, its queue in ms, and packets that vanish for no reason.
        speed: f64,
        queue_ms: f64,
        loss: f64,
        free_at: f64,
        downloads: Vec<Download>,
        /// Acknowledgements on their way back: time, download.
        acks: std::collections::BTreeSet<(u64, usize, u64)>,
        /// Rates on their way to the phone, and the one it uses.
        told: VecDeque<(f64, f64)>,
        target: f64,
        wants: f64,
        arrivals: std::collections::BTreeMap<(u64, u64), Vec<u8>>,
        sequence: [u16; 3],
        /// Lost video on its way to being sent again: time, size, how often it was.
        again: VecDeque<(f64, usize, u32)>,
        count: u64,
        random: u32,
        // Results since `clear`.
        since: f64,
        video_bits: f64,
        waits: Vec<f64>,
        sent: u32,
        lost: u32,
    }

    impl Sim {
        fn new(speed: f64, queue_ms: f64) -> Self {
            let start = Instant::now();
            Self {
                rate: PhoneRate::for_offer(OFFER, start),
                start,
                ms: 0.0,
                speed,
                queue_ms,
                loss: 0.0,
                free_at: 0.0,
                downloads: Vec::new(),
                acks: Default::default(),
                told: VecDeque::new(),
                target: 6e6,
                wants: 6e6,
                arrivals: Default::default(),
                sequence: [0xfff0, 5, 900],
                again: VecDeque::new(),
                count: 0,
                random: 1,
                since: 0.0,
                video_bits: 0.0,
                waits: Vec::new(),
                sent: 0,
                lost: 0,
            }
        }

        fn random(&mut self) -> f64 {
            self.random = self.random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.random >> 8) as f64 / (1 << 24) as f64
        }

        /// Put bytes on the link: when they are through, unless its queue is full.
        fn through(&mut self, bytes: usize) -> Option<f64> {
            let takes = bytes as f64 * 8000.0 / self.speed;
            let start = self.free_at.max(self.ms);
            if start - self.ms + takes > self.queue_ms {
                return None;
            }
            self.free_at = start + takes;
            Some(self.free_at)
        }

        /// Send sound (0), video (1), or video that got lost (2) for the `times`th time.
        fn send(&mut self, flow: usize, bytes: usize, times: u32) {
            self.sequence[flow] = self.sequence[flow].wrapping_add(1);
            // A phone's clock that starts anywhere.
            let clock = (((self.ms / 1000.0 + 60.0) * (1 << 18) as f64) as u64 & 0xff_ffff) as u32;
            let mut p = vec![0x90, [111, 102, 103][flow]];
            p.extend(self.sequence[flow].to_be_bytes());
            p.extend([0; 4]);
            p.extend((7 + flow as u32).to_be_bytes());
            p.extend([0xBE, 0xDE, 0, 2, 0x10, 0xff, 0x22]);
            p.extend(&clock.to_be_bytes()[1..]);
            p.extend([0, 0]);
            p.resize(bytes, 0);
            self.sent += 1;
            let gone = self.random() < self.loss;
            match self.through(bytes) {
                Some(at) if !gone => {
                    self.waits.push(at - self.ms);
                    self.count += 1;
                    self.arrivals.insert(((at * 1000.0) as u64, self.count), p);
                }
                _ => {
                    self.lost += 1;
                    if flow > 0 && times < 4 {
                        let wait = 40.0 + (self.free_at - self.ms).max(0.0);
                        self.again.push_back((self.ms + wait, bytes, times + 1));
                    }
                }
            }
        }

        fn downloads_send(&mut self) {
            let now = (self.ms * 1000.0) as u64;
            let mut may: Vec<usize> = Vec::new();
            while let Some(&(at, i, n)) = self.acks.first().filter(|a| a.0 <= now) {
                self.acks.remove(&(at, i, n));
                self.downloads[i].in_flight -= 1.0;
                self.downloads[i].window += 1.0 / self.downloads[i].window;
                may.push(i);
            }
            if self.acks.is_empty() {
                may.extend(0..self.downloads.len());
            }
            for i in may {
                while self.downloads[i].in_flight < self.downloads[i].window {
                    self.count += 1;
                    self.downloads[i].in_flight += 1.0;
                    if let Some(at) = self.through(1500) {
                        self.acks.insert((((at + 8.0) * 1000.0) as u64, i, self.count));
                        continue;
                    }
                    let (ms, d) = (self.ms, &mut self.downloads[i]);
                    if ms - d.slowed > 200.0 {
                        d.window = (d.window * 0.7).max(4.0);
                        d.slowed = ms;
                    }
                    self.acks.insert((((ms + 10.0) * 1000.0) as u64, i, self.count));
                    break;
                }
            }
        }

        fn download(&mut self, on: usize) {
            self.acks.clear();
            self.downloads = vec![
                Download {
                    window: 20.0,
                    in_flight: 0.0,
                    slowed: 0.0
                };
                on
            ];
        }

        fn run(&mut self, seconds: f64) {
            let end = self.ms + seconds * 1000.0;
            let mut frame: VecDeque<usize> = VecDeque::new();
            while self.ms < end {
                self.ms += 1.0;
                self.downloads_send();
                while self.told.front().is_some_and(|t| t.0 <= self.ms) {
                    self.target = self.told.pop_front().unwrap().1;
                }
                let tick = self.ms as u64;
                if tick.is_multiple_of(10) {
                    self.send(0, 100, 0);
                }
                if tick.is_multiple_of(33) {
                    let bits = self.target.min(self.wants) / 30.0 * (0.8 + 0.4 * self.random());
                    let mut bytes = (bits / 8.0) as usize;
                    while bytes > 0 {
                        frame.push_back(bytes.clamp(60, 1200));
                        bytes = bytes.saturating_sub(1200);
                    }
                }
                while self.again.front().is_some_and(|a| a.0 <= self.ms) {
                    let (_, bytes, times) = self.again.pop_front().unwrap();
                    self.send(2, bytes, times);
                }
                // Spread a little, as WebRTC does.
                for _ in 0..2 {
                    if let Some(bytes) = frame.pop_front() {
                        self.send(1, bytes, 0);
                    }
                }
                let now = (self.ms * 1000.0) as u64;
                while let Some(entry) = self.arrivals.first_entry().filter(|e| e.key().0 <= now) {
                    let at = self.start + Duration::from_micros(entry.key().0);
                    let p = entry.remove();
                    if p[1] != 111 {
                        self.video_bits += p.len() as f64 * 8.0;
                    }
                    if let Some(rate) = self.rate.on_packet(at, &p) {
                        // To the phone, and until its encoder follows.
                        let late = self.ms + 150.0 + (self.free_at - self.ms).max(0.0) / 2.0;
                        self.told.push_back((late, rate as f64));
                    }
                }
            }
        }

        fn clear(&mut self) {
            (self.since, self.video_bits, self.sent, self.lost) = (self.ms, 0.0, 0, 0);
            self.waits.clear();
        }

        /// Video in Mbit/s, median wait in ms, share lost.
        fn result(&mut self) -> (f64, f64, f64) {
            self.waits.sort_by(f64::total_cmp);
            (
                self.video_bits / (self.ms - self.since) / 1000.0,
                self.waits[self.waits.len() / 2],
                self.lost as f64 / self.sent as f64,
            )
        }
    }

    /// After `settle` seconds, `seconds` more: video in Mbit/s, median wait in ms, share lost.
    fn after(s: &mut Sim, settle: f64, seconds: f64) -> (f64, f64, f64) {
        s.run(settle);
        s.clear();
        s.run(seconds);
        let r = s.result();
        println!("{:5.2} Mbit/s, waits {:3.0} ms, {:4.1} % lost", r.0, r.1, r.2 * 100.0);
        r
    }

    #[test]
    fn a_good_network_gets_all_of_it() {
        let (mbps, wait, _) = after(&mut Sim::new(200e6, 100.0), 0.0, 60.0);
        assert!(mbps > 5.7 && wait < 5.0);
        // Losses that have nothing to do with the rate, as on a distant Wi-Fi.
        for (loss, least) in [(0.04, 5.7), (0.15, 3.0)] {
            let mut s = Sim::new(200e6, 100.0);
            s.loss = loss;
            assert!(after(&mut s, 5.0, 60.0).0 > least);
        }
    }

    #[test]
    fn a_slow_network_is_filled_without_a_queue() {
        for speed in [2.5e6, 1e6, 0.5e6] {
            let (mbps, wait, lost) = after(&mut Sim::new(speed, 250.0), 5.0, 60.0);
            assert!(mbps > speed / 1e6 * 0.7, "{mbps} of {speed}");
            assert!(wait < 45.0, "waits {wait} ms at {speed}");
            assert!(lost < 0.02, "{lost} lost at {speed}");
        }
    }

    /// The case that WebRTC's own estimate fails at: it ends at a few kbit/s.
    #[test]
    fn a_download_does_not_starve_the_picture() {
        for (speed, downloads, least) in [
            (20e6, 1, 3.5),
            (8e6, 1, 3.5),
            (8e6, 4, 3.0),
            (4e6, 1, 1.5),
            (2e6, 1, 0.7),
        ] {
            let mut s = Sim::new(speed, 185.0);
            s.download(downloads);
            let (mbps, _, lost) = after(&mut s, 5.0, 60.0);
            assert!(mbps > least, "{mbps} of {speed} next to {downloads}");
            assert!(lost < 0.12, "{lost} lost at {speed} next to {downloads}");
        }
    }

    #[test]
    fn it_follows_the_network_down_and_up_again() {
        let mut s = Sim::new(50e6, 250.0);
        s.run(10.0);
        s.speed = 1.5e6;
        let (mbps, wait, lost) = after(&mut s, 3.0, 10.0);
        assert!(mbps > 1.0 && wait < 60.0 && lost < 0.05);
        // It keeps below a limit that it met again and again for up to 20 s before it tries for more.
        s.speed = 50e6;
        assert!(after(&mut s, 30.0, 5.0).0 > 5.5);
        // A download begins, and ends.
        (s.speed, s.queue_ms) = (8e6, 185.0);
        s.download(1);
        assert!(after(&mut s, 3.0, 30.0).0 > 3.0);
        s.download(0);
        let (mbps, wait, _) = after(&mut s, 5.0, 10.0);
        assert!(mbps > 5.5 && wait < 45.0);
    }

    #[test]
    fn the_time_of_sending_wraps_around() {
        let mut r = PhoneRate::for_offer(OFFER, Instant::now());
        assert_eq!(r.unwrap_send_time(0xff_ffff), 0.0);
        let tick = 1.0 / (1 << 18) as f64;
        assert_eq!(r.unwrap_send_time(1), 2.0 * tick);
        // An older packet that was overtaken.
        assert_eq!(r.unwrap_send_time(0xff_fffe), -tick);
    }

    #[test]
    fn packet_headers() {
        let r = PhoneRate::for_offer(OFFER, Instant::now());
        assert_eq!((r.send_time_id, &r.video[..]), (Some(2), &[102, 103][..]));

        let mut p = vec![0x90, 0x80 | 102, 0x12, 0x34, 0, 0, 0, 0, 0, 0, 0, 9];
        // Both forms: padding, another extension, then the time.
        for extensions in [
            &[0xBE, 0xDE, 0, 2, 0, 0x10, 0xff, 0x22, 1, 2, 3, 0][..],
            &[0x10, 0x00, 0, 2, 0, 1, 0, 2, 3, 1, 2, 3][..],
        ] {
            p.truncate(12);
            p.extend(extensions);
            let h = Header::read(&p, Some(2)).unwrap();
            assert_eq!((h.payload_type, h.sequence, h.ssrc), (102, 0x1234, 9));
            assert_eq!(h.send_time, Some(0x01_02_03));
            assert_eq!(Header::read(&p, Some(5)).unwrap().send_time, None);
            // Cut off anywhere: no time, or not a packet at all, but no panic.
            for end in 0..p.len() {
                assert!(Header::read(&p[..end], Some(2)).is_none());
            }
        }
        // RTCP and STUN come through the same socket.
        p[1] = 200;
        assert!(Header::read(&p, Some(2)).is_none());
        assert!(Header::read(&[0; 20], Some(2)).is_none());
    }
}
