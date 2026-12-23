//! Windows audio I/O (WASAPI) plus test sources/sinks.
//!
//! * [`spawn_capture`]   records a microphone, whatever a render device is playing (loopback, no driver
//!   needed), or the sound of one app ([`APP_PREFIX`] device ids, Windows process loopback).
//! * [`spawn_renderer`]  plays from a [`Playout`] buffer on a render device (e.g. headphones).
//! * [`spawn_tone`] / [`spawn_wav_sink`] are inaudible/offline stand-ins used by tests and the CLI.
//!
//! All streams use 48 kHz stereo f32; WASAPI's `autoconvert` handles the device format.

use std::collections::VecDeque;
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use wasapi::{initialize_mta, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

use crate::codec::{CHANNELS, FRAME_DURATION_MS, FRAME_SAMPLES, FRAME_VALUES, SAMPLE_RATE};
use crate::device::DeviceSlot;
use crate::jitter::Playout;

/// Why a device loop returned without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restart {
    /// Asked to stop.
    Stopped,
    /// Following the Windows default, which changed.
    DefaultChanged,
    /// Another device was chosen while running.
    Switched,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// Output devices play sound (headphones, speakers, virtual cable input); input devices record it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flow {
    Output,
    Input,
}

impl Flow {
    fn direction(self) -> Direction {
        match self {
            Flow::Output => Direction::Render,
            Flow::Input => Direction::Capture,
        }
    }
}

/// List active output (render) devices.
pub fn list_render_devices() -> Result<Vec<DeviceInfo>> {
    list_devices(Flow::Output)
}

/// List active devices of one flow.
pub fn list_devices(flow: Flow) -> Result<Vec<DeviceInfo>> {
    let _ = initialize_mta();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("enumerator: {e}"))?;
    let default_id = enumerator
        .get_default_device(flow.direction())
        .ok()
        .and_then(|d| d.get_id().ok());
    let coll = enumerator
        .get_device_collection(flow.direction())
        .map_err(|e| anyhow!("collection: {e}"))?;
    let mut out = Vec::new();
    for dev in &coll {
        let dev = dev.map_err(|e| anyhow!("device: {e}"))?;
        let id = dev.get_id().map_err(|e| anyhow!("id: {e}"))?;
        let name = dev.get_friendlyname().unwrap_or_else(|_| "Unknown device".into());
        out.push(DeviceInfo {
            is_default: default_id.as_deref() == Some(id.as_str()),
            id,
            name,
        });
    }
    Ok(out)
}

/// Peak-level meter shared between an audio thread and the UI/stats code.
#[derive(Default)]
pub struct Meter(AtomicU32);

impl Meter {
    pub fn update(&self, samples: &[f32]) {
        let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        let prev = f32::from_bits(self.0.load(Ordering::Relaxed));
        self.0.store(peak.max(prev).to_bits(), Ordering::Relaxed);
    }
    /// Returns the peak since the last call and resets it.
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Ordering::Relaxed))
    }
}

/// A smoothed reading (a delay in milliseconds) written by an audio or video thread and read by the
/// stats code. Empty until the first reading.
pub struct Gauge(AtomicU32);

impl Default for Gauge {
    fn default() -> Self {
        Self(AtomicU32::new(f32::NAN.to_bits()))
    }
}

impl Gauge {
    /// Add a reading; the value follows readings over about a second (at 100 readings a second).
    pub fn record(&self, v: f32) {
        if !v.is_finite() {
            return;
        }
        let prev = f32::from_bits(self.0.load(Ordering::Relaxed));
        let next = if prev.is_nan() { v } else { prev + 0.02 * (v - prev) };
        self.0.store(next.to_bits(), Ordering::Relaxed);
    }
    pub fn get(&self) -> Option<f32> {
        let v = f32::from_bits(self.0.load(Ordering::Relaxed));
        (!v.is_nan()).then_some(v)
    }
    /// Forget the readings (the device changed).
    pub fn clear(&self) {
        self.0.store(f32::NAN.to_bits(), Ordering::Relaxed);
    }
}

/// The performance counter in 100 ns units: the clock WASAPI uses for its capture timestamps.
fn qpc_hns() -> u64 {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let (mut count, mut freq) = (0i64, 0i64);
    // SAFETY: both calls only write to the integers passed in.
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    if freq <= 0 {
        return 0;
    }
    (count as u128 * 10_000_000 / freq as u128) as u64
}

/// A background audio thread that is stopped and joined on drop.
pub struct AudioThread {
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl AudioThread {
    fn spawn<F>(name: &str, f: F) -> Self
    where
        F: FnOnce(Arc<AtomicBool>) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let join = thread::Builder::new()
            .name(name.to_string())
            .spawn(move || f(s2))
            .expect("spawn audio thread");
        Self { stop, join: Some(join) }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for AudioThread {
    fn drop(&mut self) {
        self.stop();
    }
}

fn f32_format() -> WaveFormat {
    WaveFormat::new(32, 32, SampleType::Float, SAMPLE_RATE as usize, CHANNELS, None)
}

/// Ask Windows to run this thread ahead of ordinary work, as audio programs do, so that a busy program does not make it
/// miss its turn. Ends with the thread.
fn raise_priority() {
    use windows::core::w;
    use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
    let mut task = 0;
    // SAFETY: a constant string and a valid integer to write to.
    if let Err(e) = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) } {
        tracing::debug!("audio thread priority: {e}");
    }
}

fn bytes_to_f32(bytes: &[u8], out: &mut [f32]) {
    for (o, b) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *o = f32::from_le_bytes(*b);
    }
}

// ---------------------------------------------------------------------------------------------
// Capture
// ---------------------------------------------------------------------------------------------

/// What to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    /// What an output device is playing (WASAPI loopback, no driver needed).
    Loopback,
    /// A microphone / line-in.
    Microphone,
}

/// Device ids that start with this capture one app instead of a device: `app:spotify.exe` records what
/// Spotify (and the processes it started) plays, on whichever output it plays. See [`list_audio_apps`].
pub const APP_PREFIX: &str = "app:";

/// The app a capture should record is not running (or plays no sound yet): not an error, it is waited for.
#[derive(Debug)]
struct AppNotRunning(String);

impl std::fmt::Display for AppNotRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is not running", self.0)
    }
}

impl std::error::Error for AppNotRunning {}

/// Capture audio in 10 ms frames from the device in `device` (default device of the right flow if `None`,
/// one app if the id starts with [`APP_PREFIX`]).
///
/// Choosing another device in `device` while it runs switches to it; if that one will not open, it
/// goes back to the last device that worked and says so through `on_warn`.
///
/// `on_frame` runs on the capture thread. If the device delivers no data (WASAPI loopback is
/// silent when nothing plays) the thread synthesises silent frames so the stream keeps its pace.
/// `latency` receives how old each frame's first sample is when it is handed over (from WASAPI's
/// capture timestamps), so the delay readout can include the capturing side.
///
/// The stream looks after itself once it runs: if the device is unplugged it keeps sending silence and
/// tries again every second (`on_warn` is told once), and with the default device it follows a change of
/// the Windows default. An app that is not running is waited for in the same way. `on_error` is only for
/// a device that could not be opened at all.
pub fn spawn_capture<F, W, E>(
    source: CaptureSource,
    device: Arc<DeviceSlot>,
    latency: Arc<Gauge>,
    mut on_frame: F,
    on_warn: W,
    on_error: E,
) -> AudioThread
where
    F: FnMut(&[f32]) + Send + 'static,
    W: Fn(String) + Send + 'static,
    E: FnOnce(anyhow::Error) + Send + 'static,
{
    AudioThread::spawn("audio-capture", move |stop| {
        let mut ever_ran = false;
        let mut warned = false;
        let silence = vec![0f32; FRAME_VALUES];
        // The last device that opened, to go back to if a newly chosen one will not.
        let mut good: Option<Option<String>> = None;
        // Kept across a switch, so the moment spent opening the new device is filled with silence and
        // the other side's timing does not jump.
        let mut pace = Pace::new(Instant::now());
        let mut waiting_for_app: Option<String> = None;
        loop {
            let was_running = ever_ran;
            let (device_id, generation) = device.get();
            let mut opened = false;
            latency.clear();
            let result = capture_loop(
                source,
                device_id.clone(),
                &device,
                generation,
                &stop,
                &mut on_frame,
                &mut opened,
                &mut pace,
                &latency,
            );
            if opened {
                ever_ran = true;
                good = Some(device_id.clone());
                waiting_for_app = None;
            }
            match result {
                Ok(Restart::Stopped) => return,
                Ok(Restart::DefaultChanged) => on_warn("The default audio device changed; following it.".into()),
                Ok(Restart::Switched) => {}
                Err(e) => {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    if let Some(app) = e.downcast_ref::<AppNotRunning>() {
                        // Say so once per app; then wait for it like for an unplugged device.
                        if waiting_for_app.as_deref() != Some(app.0.as_str()) {
                            on_warn(format!("{app}. Crosswire sends silence until it starts."));
                            waiting_for_app = Some(app.0.clone());
                        }
                    } else {
                        if !ever_ran {
                            on_error(e);
                            return;
                        }
                        if let Some(prev) = good.clone().filter(|g| !opened && *g != device_id) {
                            on_warn(format!(
                                "Could not open that device ({e:#}); went back to the previous one."
                            ));
                            device.revert(generation, prev);
                            continue;
                        }
                        if !warned || !was_running {
                            on_warn(format!("Audio device lost ({e:#}). Waiting for it to come back..."));
                            warned = true;
                        }
                    }
                    // Keep the stream alive (silence) while we wait a second before trying again; a newly
                    // chosen device is tried at once.
                    let until = Instant::now() + Duration::from_secs(1);
                    while Instant::now() < until && !stop.load(Ordering::SeqCst) && device.generation() == generation {
                        on_frame(&silence);
                        thread::sleep(Duration::from_millis(FRAME_DURATION_MS));
                    }
                    pace = Pace::new(Instant::now());
                }
            }
            if stop.load(Ordering::SeqCst) {
                return;
            }
        }
    })
}

/// Id of the current default device (to notice when Windows switches it).
fn default_id(enumerator: &DeviceEnumerator, dir: Direction) -> Option<String> {
    enumerator.get_default_device(dir).ok().and_then(|d| d.get_id().ok())
}

/// Fills the gaps of a capture stream with silence. A device that records an output delivers nothing at all while
/// nothing plays, but the other side needs a steady stream (see [`capture_loop`]).
struct Pace {
    /// Up to when frames were handed on.
    covered: Instant,
    /// When the device last delivered something, and how long that was.
    last_data: Instant,
    last_len: Duration,
}

impl Pace {
    const FRAME: Duration = Duration::from_millis(FRAME_DURATION_MS);
    /// A device that delivered something this recently is only between two packets.
    const QUIET: Duration = Duration::from_millis(40);
    /// Most silence made up at once (e.g. after a long stall of Windows).
    const MOST: u32 = 20;

    fn new(now: Instant) -> Self {
        Self {
            covered: now,
            last_data: now,
            last_len: Duration::ZERO,
        }
    }

    /// `frames` recorded frames, delivered together, were handed on.
    fn recorded(&mut self, frames: u32, now: Instant) {
        if frames == 0 {
            return;
        }
        self.last_data = now;
        self.last_len = Self::FRAME * frames;
        self.covered += self.last_len;
        // The device's clock is not exactly ours: don't let the difference add up while it delivers.
        let earliest = now.checked_sub(Self::QUIET).unwrap_or(now);
        self.covered = self.covered.clamp(earliest, now + Self::FRAME * frames.max(2));
    }

    /// How many frames of silence are due.
    fn silence_due(&mut self, now: Instant) -> u32 {
        // A device that delivers a lot at once also leaves long pauses in between.
        if now.saturating_duration_since(self.last_data) < Self::QUIET.max(self.last_len * 2) {
            return 0;
        }
        let gap = now.saturating_duration_since(self.covered);
        let frames = (gap.as_millis() / Self::FRAME.as_millis()) as u32;
        if frames > Self::MOST {
            self.covered = now;
            return Self::MOST;
        }
        self.covered += Self::FRAME * frames;
        frames
    }
}

/// An audio client recording `device_id` (or the default device for `source`, or one app).
fn open_capture_client(source: CaptureSource, device_id: &Option<String>) -> Result<(wasapi::AudioClient, bool)> {
    let fmt = f32_format();
    if let Some(exe) = device_id.as_deref().and_then(|id| id.strip_prefix(APP_PREFIX)) {
        let pid = app_process(exe).ok_or_else(|| anyhow::Error::new(AppNotRunning(app_display_name(exe))))?;
        let mut client = wasapi::AudioClient::new_application_loopback_client(pid, true)
            .map_err(|e| anyhow!("record {exe}: {e}"))?;
        // A process loopback stream has no device period to ask for; 10 ms matches our frames.
        let mode = StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns: 100_000,
        };
        client
            .initialize_client(&fmt, Direction::Capture, mode, None)
            .map_err(|e| anyhow!("initialize capture of {exe}: {e}"))?;
        return Ok((client, false));
    }
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("enumerator: {e}"))?;
    let default_dir = match source {
        CaptureSource::Loopback => Direction::Render,
        CaptureSource::Microphone => Direction::Capture,
    };
    let device = match device_id {
        Some(id) => enumerator.get_device(id),
        None => enumerator.get_default_device(default_dir),
    }
    .map_err(|e| match source {
        CaptureSource::Loopback => anyhow!("open output device: {e}"),
        CaptureSource::Microphone => anyhow!("open microphone: {e}"),
    })?;
    let mut client = device.get_iaudioclient().map_err(|e| anyhow!("audio client: {e}"))?;
    let (_def, min_period) = client.get_device_period().map_err(|e| anyhow!("period: {e}"))?;
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: min_period,
    };
    // Capturing from a render device automatically selects loopback mode.
    client
        .initialize_client(&fmt, Direction::Capture, mode, None)
        .map_err(|e| anyhow!("initialize capture: {e}"))?;
    Ok((client, device_id.is_none()))
}

#[allow(clippy::too_many_arguments)]
fn capture_loop(
    source: CaptureSource,
    device_id: Option<String>,
    slot: &DeviceSlot,
    generation: u64,
    stop: &AtomicBool,
    on_frame: &mut dyn FnMut(&[f32]),
    opened: &mut bool,
    pace: &mut Pace,
    latency: &Gauge,
) -> Result<Restart> {
    let _ = initialize_mta();
    raise_priority();
    let (client, follow_default) = open_capture_client(source, &device_id)?;
    let event = client.set_get_eventhandle().map_err(|e| anyhow!("event handle: {e}"))?;
    let capture = client
        .get_audiocaptureclient()
        .map_err(|e| anyhow!("capture client: {e}"))?;
    client.start_stream().map_err(|e| anyhow!("start: {e}"))?;
    *opened = true;
    let default_dir = match source {
        CaptureSource::Loopback => Direction::Render,
        CaptureSource::Microphone => Direction::Capture,
    };
    let enumerator = if follow_default {
        DeviceEnumerator::new().ok()
    } else {
        None
    };
    let mut default_now = enumerator.as_ref().and_then(|e| default_id(e, default_dir));
    let mut last_check = Instant::now();

    let frame_bytes = FRAME_VALUES * 4;
    let mut queue: VecDeque<u8> = VecDeque::with_capacity(frame_bytes * 16);
    let mut pcm = vec![0f32; FRAME_VALUES];
    let silence = vec![0f32; FRAME_VALUES];

    while !stop.load(Ordering::SeqCst) {
        let _ = event.wait_for_event(10); // timeout is fine, handled below
        if slot.generation() != generation {
            let _ = client.stop_stream();
            return Ok(Restart::Switched);
        }
        if let Some(enumerator) = enumerator
            .as_ref()
            .filter(|_| last_check.elapsed() > Duration::from_secs(2))
        {
            last_check = Instant::now();
            let now = default_id(enumerator, default_dir);
            if now.is_some() && now != default_now {
                let _ = client.stop_stream();
                return Ok(Restart::DefaultChanged);
            }
            default_now = now;
        }
        // When the newest sample in the queue was recorded (the packet's first frame plus its length).
        let mut newest_hns = None;
        loop {
            let before = queue.len();
            let info = capture
                .read_from_device_to_deque(&mut queue)
                .map_err(|e| anyhow!("read: {e}"))?;
            if queue.len() > before && info.timestamp > 0 {
                let frames = ((queue.len() - before) / (CHANNELS * 4)) as u64;
                newest_hns = Some(info.timestamp + frames * 10_000_000 / SAMPLE_RATE as u64);
            }
            // After a stall several packets wait behind one event; left there, they would stay as extra delay.
            if !matches!(capture.get_next_packet_size(), Ok(Some(n)) if n > 0) {
                break;
            }
        }
        let mut recorded = 0;
        while queue.len() >= frame_bytes {
            if let Some(newest) = newest_hns {
                // Age of this frame's first sample: since the newest one, plus what is queued before it.
                let queued_ms = (queue.len() / (CHANNELS * 4)) as f32 * 1000.0 / SAMPLE_RATE as f32;
                let since_ms = qpc_hns().saturating_sub(newest) as f32 / 10_000.0;
                if since_ms < 1000.0 {
                    latency.record(since_ms + queued_ms);
                }
            }
            let (a, b) = queue.as_slices();
            let mut bytes = Vec::with_capacity(frame_bytes);
            if a.len() >= frame_bytes {
                bytes.extend_from_slice(&a[..frame_bytes]);
            } else {
                bytes.extend_from_slice(a);
                bytes.extend_from_slice(&b[..frame_bytes - a.len()]);
            }
            queue.drain(..frame_bytes);
            bytes_to_f32(&bytes, &mut pcm);
            on_frame(&pcm);
            recorded += 1;
        }
        pace.recorded(recorded, Instant::now());
        for _ in 0..pace.silence_due(Instant::now()) {
            on_frame(&silence);
        }
    }
    let _ = client.stop_stream();
    Ok(Restart::Stopped)
}

// ---------------------------------------------------------------------------------------------
// Apps playing sound
// ---------------------------------------------------------------------------------------------

/// An app that plays (or recently played) sound, for the "one app only" choice of the sound stream.
#[derive(Debug, Clone, Serialize)]
pub struct AppInfo {
    /// [`APP_PREFIX`] followed by the lower-case exe name, e.g. `app:spotify.exe`. Stays the same when the
    /// app is restarted (its process id does not).
    pub id: String,
    pub name: String,
    /// Playing right now (not just holding an idle audio session).
    pub active: bool,
}

/// Apps with an audio session on any output device, playing ones first. Crosswire itself and the Windows
/// system sounds are left out.
pub fn list_audio_apps() -> Result<Vec<AppInfo>> {
    let _ = initialize_mta();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("enumerator: {e}"))?;
    let coll = enumerator
        .get_device_collection(Direction::Render)
        .map_err(|e| anyhow!("collection: {e}"))?;
    let own = std::process::id();
    let mut apps: Vec<AppInfo> = Vec::new();
    for dev in &coll {
        let Ok(dev) = dev else { continue };
        let Ok(manager) = dev.get_iaudiosessionmanager() else {
            continue;
        };
        let Ok(sessions) = manager.get_audiosessionenumerator() else {
            continue;
        };
        for session in &sessions {
            let Ok(session) = session else { continue };
            let Ok(pid) = session.get_process_id() else { continue };
            if pid == 0 || pid == own {
                continue;
            }
            let active = matches!(session.get_state(), Ok(wasapi::SessionState::Active));
            if matches!(session.get_state(), Ok(wasapi::SessionState::Expired)) {
                continue;
            }
            let Some(exe) = process_exe(pid) else { continue };
            let id = format!("{APP_PREFIX}{}", exe.to_lowercase());
            if let Some(a) = apps.iter_mut().find(|a| a.id == id) {
                a.active |= active;
                continue;
            }
            let shown = session
                .get_display_name()
                .ok()
                .filter(|n| !n.is_empty() && !n.starts_with('@'))
                .unwrap_or_else(|| app_display_name(&exe));
            apps.push(AppInfo {
                id,
                name: shown,
                active,
            });
        }
    }
    apps.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(apps)
}

/// Apps recording right now from an input device whose name contains `device_name` (case ignored), for
/// example "CABLE Output": shows that the sound Crosswire plays into the matching virtual cable reaches an
/// app. Crosswire itself is left out.
pub fn list_recording_apps(device_name: &str) -> Result<Vec<AppInfo>> {
    let _ = initialize_mta();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("enumerator: {e}"))?;
    let coll = enumerator
        .get_device_collection(Direction::Capture)
        .map_err(|e| anyhow!("collection: {e}"))?;
    let wanted = device_name.to_lowercase();
    let own = std::process::id();
    let mut apps: Vec<AppInfo> = Vec::new();
    for dev in &coll {
        let Ok(dev) = dev else { continue };
        let name = dev.get_friendlyname().unwrap_or_default().to_lowercase();
        if wanted.is_empty() || !name.contains(&wanted) {
            continue;
        }
        let Ok(manager) = dev.get_iaudiosessionmanager() else {
            continue;
        };
        let Ok(sessions) = manager.get_audiosessionenumerator() else {
            continue;
        };
        for session in &sessions {
            let Ok(session) = session else { continue };
            if !matches!(session.get_state(), Ok(wasapi::SessionState::Active)) {
                continue;
            }
            let Ok(pid) = session.get_process_id() else { continue };
            if pid == 0 || pid == own {
                continue;
            }
            let Some(exe) = process_exe(pid) else { continue };
            let id = format!("{APP_PREFIX}{}", exe.to_lowercase());
            if apps.iter().any(|a| a.id == id) {
                continue;
            }
            let name = session
                .get_display_name()
                .ok()
                .filter(|n| !n.is_empty() && !n.starts_with('@'))
                .unwrap_or_else(|| app_display_name(&exe));
            apps.push(AppInfo { id, name, active: true });
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    Ok(apps)
}

/// "spotify.exe" -> "Spotify": what to call an app that does not name its audio session.
pub fn app_display_name(exe: &str) -> String {
    let stem = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    let stem = stem
        .strip_suffix(".exe")
        .or_else(|| stem.strip_suffix(".EXE"))
        .unwrap_or(stem);
    let mut c = stem.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => exe.to_string(),
    }
}

/// File name of a process's exe ("Spotify.exe"), if it can be read.
pub(crate) fn process_exe(pid: u32) -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: the handle is closed below; the buffer and its length describe valid memory.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(h);
        r.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().map(str::to_string)
    }
}

/// The process to record for an exe name: the first one whose parent is not the same app, so that
/// including its process tree covers helper processes too (a browser plays sound from a child process).
fn app_process(exe: &str) -> Option<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    let mut procs: Vec<(u32, u32, String)> = Vec::new();
    // SAFETY: the snapshot handle is closed below; the entry carries its own size as the API requires.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            procs.push((
                e.th32ProcessID,
                e.th32ParentProcessID,
                String::from_utf16_lossy(&e.szExeFile[..n]).to_lowercase(),
            ));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    pick_root_process(&procs, &exe.to_lowercase())
}

/// From `(pid, parent pid, exe)` entries, the first process of `exe` whose parent is another program.
fn pick_root_process(procs: &[(u32, u32, String)], exe: &str) -> Option<u32> {
    let same: Vec<&(u32, u32, String)> = procs.iter().filter(|p| p.2 == exe).collect();
    same.iter()
        .find(|p| !same.iter().any(|q| q.0 == p.1))
        .or(same.first())
        .map(|p| p.0)
}

/// Generates a sine wave in real time instead of capturing (inaudible stand-in for tests).
pub fn spawn_tone<F>(freq_hz: f64, amplitude: f32, mut on_frame: F) -> AudioThread
where
    F: FnMut(&[f32]) + Send + 'static,
{
    AudioThread::spawn("audio-tone", move |stop| {
        let mut phase = 0.0f64;
        let mut pcm = vec![0f32; FRAME_VALUES];
        let start = Instant::now();
        let mut n: u64 = 0;
        while !stop.load(Ordering::SeqCst) {
            for i in 0..FRAME_SAMPLES {
                let s = (phase * std::f64::consts::TAU).sin() as f32 * amplitude;
                pcm[i * 2] = s;
                pcm[i * 2 + 1] = s;
                phase += freq_hz / SAMPLE_RATE as f64;
                if phase >= 1.0 {
                    phase -= 1.0;
                }
            }
            on_frame(&pcm);
            n += 1;
            let due = start + Duration::from_millis(n * FRAME_DURATION_MS);
            let now = Instant::now();
            if due > now {
                thread::sleep(due - now);
            }
        }
    })
}

// ---------------------------------------------------------------------------------------------
// Playback
// ---------------------------------------------------------------------------------------------

/// Play from `playout` on the device in `device` (default render device if `None`); choosing another
/// device there while it plays switches to it (back to the last working one if it will not open).
///
/// Like [`spawn_capture`] this recovers by itself: an unplugged device is retried every second, and the
/// default device is followed when Windows changes it.
///
/// `latency` receives how long a sample written now takes to reach the speaker: what is already queued
/// in the device buffer plus the latency Windows reports for the stream.
pub fn spawn_renderer<W, E>(
    device: Arc<DeviceSlot>,
    playout: Arc<Mutex<Playout>>,
    meter: Arc<Meter>,
    latency: Arc<Gauge>,
    on_warn: W,
    on_error: E,
) -> AudioThread
where
    W: Fn(String) + Send + 'static,
    E: FnOnce(anyhow::Error) + Send + 'static,
{
    AudioThread::spawn("audio-render", move |stop| {
        let mut ever_ran = false;
        let mut warned = false;
        let mut good: Option<Option<String>> = None;
        loop {
            let (device_id, generation) = device.get();
            let mut opened = false;
            latency.clear();
            let result = render_loop(
                device_id.clone(),
                &device,
                generation,
                playout.clone(),
                meter.clone(),
                &latency,
                &stop,
                &mut opened,
            );
            if opened {
                ever_ran = true;
                good = Some(device_id.clone());
            }
            match result {
                Ok(Restart::Stopped) => return,
                Ok(Restart::DefaultChanged) => on_warn("The default audio output changed; following it.".into()),
                Ok(Restart::Switched) => {}
                Err(e) => {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    if !ever_ran {
                        on_error(e);
                        return;
                    }
                    if let Some(prev) = good.clone().filter(|g| !opened && *g != device_id) {
                        on_warn(format!(
                            "Could not open that output ({e:#}); went back to the previous one."
                        ));
                        device.revert(generation, prev);
                        continue;
                    }
                    if !warned {
                        on_warn(format!("Audio device lost ({e:#}). Waiting for it to come back..."));
                        warned = true;
                    }
                    for _ in 0..10 {
                        if stop.load(Ordering::SeqCst) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
            if stop.load(Ordering::SeqCst) {
                return;
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn render_loop(
    device_id: Option<String>,
    slot: &DeviceSlot,
    generation: u64,
    playout: Arc<Mutex<Playout>>,
    meter: Arc<Meter>,
    latency: &Gauge,
    stop: &AtomicBool,
    opened: &mut bool,
) -> Result<Restart> {
    let _ = initialize_mta();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("enumerator: {e}"))?;
    let device = match &device_id {
        Some(id) => enumerator.get_device(id),
        None => enumerator.get_default_device(Direction::Render),
    }
    .map_err(|e| anyhow!("open render device: {e}"))?;

    let mut client = device.get_iaudioclient().map_err(|e| anyhow!("audio client: {e}"))?;
    raise_priority();
    let fmt = f32_format();
    let (period, min_period) = client.get_device_period().map_err(|e| anyhow!("period: {e}"))?;
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: min_period,
    };
    client
        .initialize_client(&fmt, Direction::Render, mode, None)
        .map_err(|e| anyhow!("initialize render: {e}"))?;
    let event = client.set_get_eventhandle().map_err(|e| anyhow!("event handle: {e}"))?;
    let render = client
        .get_audiorenderclient()
        .map_err(|e| anyhow!("render client: {e}"))?;
    let stream_ms = client
        .get_stream_latency()
        .map(|hns| hns as f32 / 10_000.0)
        .unwrap_or(0.0);

    // Windows takes one block at a time out of a buffer that holds more, and all that waits in there is delay. So keep
    // little more than a block, and add to that when the device ran dry.
    let block = (period * SAMPLE_RATE as i64 / 10_000_000).max(1) as usize;
    let room = client.get_buffer_size().map_err(|e| anyhow!("buffer size: {e}"))? as usize;
    let mut keep = (block + block / 4).min(room);
    let mut started = false;

    let mut pcm: Vec<f32> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    let mut fill = |client: &wasapi::AudioClient| -> Result<()> {
        let queued = client.get_current_padding().map_err(|e| anyhow!("padding: {e}"))? as usize;
        if started && queued == 0 && keep < room {
            keep = (keep + block / 4).min(room);
            tracing::debug!("output ran dry: keeping {keep} frames");
        }
        started = true;
        let frames = keep.saturating_sub(queued);
        if frames == 0 {
            return Ok(());
        }
        pcm.resize(frames * CHANNELS, 0.0);
        playout.lock().unwrap().pull(&mut pcm);
        meter.update(&pcm);
        bytes.clear();
        for s in &pcm {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        render
            .write_to_device(&bytes, None)
            .map_err(|e| anyhow!("write: {e}"))?;
        // What this block waits for is what was queued ahead of it. Its own length is no delay: its first sample plays at
        // once, and the length is already in the capture time, which counts from a packet's first sample.
        latency.record(queued as f32 * 1000.0 / SAMPLE_RATE as f32 + stream_ms);
        Ok(())
    };

    fill(&client)?; // prime with silence so the device starts without an underrun
    client.start_stream().map_err(|e| anyhow!("start: {e}"))?;
    *opened = true;
    let follow_default = device_id.is_none();
    let mut default_now = if follow_default {
        default_id(&enumerator, Direction::Render)
    } else {
        None
    };
    let mut last_check = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        let _ = event.wait_for_event(100);
        if slot.generation() != generation {
            let _ = client.stop_stream();
            return Ok(Restart::Switched);
        }
        if follow_default && last_check.elapsed() > Duration::from_secs(2) {
            last_check = Instant::now();
            let now = default_id(&enumerator, Direction::Render);
            if now.is_some() && now != default_now {
                let _ = client.stop_stream();
                return Ok(Restart::DefaultChanged);
            }
            default_now = now;
        }
        fill(&client)?;
    }
    let _ = client.stop_stream();
    Ok(Restart::Stopped)
}

/// Offline sink: pulls from `playout` in real time and writes a 16-bit PCM WAV file.
pub fn spawn_wav_sink(path: PathBuf, playout: Arc<Mutex<Playout>>, meter: Arc<Meter>) -> Result<AudioThread> {
    let mut file = std::fs::File::create(&path).with_context(|| format!("create {path:?}"))?;
    write_wav_header(&mut file, 0)?;
    Ok(AudioThread::spawn("audio-wav-sink", move |stop| {
        let start = Instant::now();
        let mut n: u64 = 0;
        let mut pcm = vec![0f32; FRAME_VALUES];
        let mut data_bytes: u32 = 0;
        while !stop.load(Ordering::SeqCst) {
            playout.lock().unwrap().pull(&mut pcm);
            meter.update(&pcm);
            let mut buf = Vec::with_capacity(FRAME_VALUES * 2);
            for s in &pcm {
                let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                buf.extend_from_slice(&v.to_le_bytes());
            }
            if file.write_all(&buf).is_err() {
                break;
            }
            data_bytes = data_bytes.saturating_add(buf.len() as u32);
            n += 1;
            let due = start + Duration::from_millis(n * FRAME_DURATION_MS);
            let now = Instant::now();
            if due > now {
                thread::sleep(due - now);
            }
        }
        let _ = file.seek(SeekFrom::Start(0));
        let _ = write_wav_header(&mut file, data_bytes);
        let _ = file.flush();
    }))
}

fn write_wav_header(w: &mut impl Write, data_bytes: u32) -> std::io::Result<()> {
    let byte_rate = SAMPLE_RATE * CHANNELS as u32 * 2;
    w.write_all(b"RIFF")?;
    w.write_all(&(36 + data_bytes).to_le_bytes())?;
    w.write_all(b"WAVEfmt ")?;
    w.write_all(&16u32.to_le_bytes())?;
    w.write_all(&1u16.to_le_bytes())?; // PCM
    w.write_all(&(CHANNELS as u16).to_le_bytes())?;
    w.write_all(&SAMPLE_RATE.to_le_bytes())?;
    w.write_all(&byte_rate.to_le_bytes())?;
    w.write_all(&(CHANNELS as u16 * 2).to_le_bytes())?;
    w.write_all(&16u16.to_le_bytes())?;
    w.write_all(b"data")?;
    w.write_all(&data_bytes.to_le_bytes())?;
    Ok(())
}

/// Read back a WAV written by [`spawn_wav_sink`] as interleaved f32 (test helper).
pub fn read_wav_f32(path: &std::path::Path) -> Result<Vec<f32>> {
    let bytes = std::fs::read(path)?;
    anyhow::ensure!(bytes.len() >= 44, "wav too short");
    Ok(bytes[44..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_silent_device_is_filled_in_at_the_right_rate() {
        let t0 = Instant::now();
        let mut p = Pace::new(t0);
        let frames: u32 = (1..=200).map(|i| p.silence_due(t0 + ms(i * 10))).sum();
        assert_eq!(frames, 200, "two seconds are 200 frames");
        // Also after a full day without any sound.
        p.covered += Duration::from_secs(24 * 3600);
        assert_eq!(p.silence_due(t0 + ms(2_030) + Duration::from_secs(24 * 3600)), 3);
    }

    #[test]
    fn a_slow_device_clock_puts_no_silence_between_recorded_frames() {
        let t0 = Instant::now();
        let mut p = Pace::new(t0);
        for i in 1..=60_000u64 {
            // Ten minutes from a device that is 0.1 percent slow.
            let now = t0 + Duration::from_micros(i * 10_010);
            p.recorded(1, now);
            assert_eq!(p.silence_due(now + ms(9)), 0, "frame {i}");
        }
    }

    #[test]
    fn a_long_stall_is_not_made_up_for() {
        let t0 = Instant::now();
        let mut p = Pace::new(t0);
        p.recorded(1, t0);
        let later = t0 + Duration::from_secs(30);
        assert_eq!(p.silence_due(later), Pace::MOST);
        assert_eq!(p.silence_due(later), 0);
        p.recorded(1, later + ms(10));
        assert_eq!(p.silence_due(later + ms(15)), 0);
    }

    #[test]
    fn a_device_with_large_packets_gets_no_silence_in_between() {
        let t0 = Instant::now();
        let mut p = Pace::new(t0);
        for packet in 1..=50u64 {
            // Ten frames every 100 ms, now and then a little late.
            let at = t0 + ms(packet * 100 + packet % 3 * 7);
            p.recorded(10, at);
            for wake in 1..=9 {
                assert_eq!(p.silence_due(at + ms(wake * 10)), 0, "packet {packet}");
            }
        }
        // Once it really stops, the whole pause is filled.
        let stopped = t0 + ms(5_014);
        let frames: u32 = (1..=100).map(|i| p.silence_due(stopped + ms(i * 10))).sum();
        assert!((88..=100).contains(&frames), "{frames}");
    }
}
