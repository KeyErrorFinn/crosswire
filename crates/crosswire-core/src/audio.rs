//! Windows audio I/O (WASAPI) plus test sources/sinks.
//!
//! * [`spawn_loopback`]  captures whatever a render device is playing (no driver needed).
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
use crate::jitter::Playout;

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

/// Capture audio in 10 ms frames from `device_id` (default device of the right flow if `None`).
///
/// `on_frame` runs on the capture thread. If the device delivers no data (WASAPI loopback is
/// silent when nothing plays) the thread synthesises silent frames so the stream keeps its pace.
///
/// The stream looks after itself once it runs: if the device is unplugged it keeps sending silence and
/// tries again every second (`on_warn` is told once), and with the default device it follows a change of
/// the Windows default. `on_error` is only for a device that could not be opened at all.
pub fn spawn_capture<F, W, E>(
    source: CaptureSource,
    device_id: Option<String>,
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
        loop {
            let was_running = ever_ran;
            match capture_loop(source, device_id.clone(), &stop, &mut on_frame, &mut ever_ran) {
                Ok(false) => return,
                Ok(true) => on_warn("The default audio device changed; following it.".into()),
                Err(e) => {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    if !ever_ran {
                        on_error(e);
                        return;
                    }
                    if !warned || !was_running {
                        on_warn(format!("Audio device lost ({e:#}). Waiting for it to come back..."));
                        warned = true;
                    }
                    // Keep the stream alive (silence) while we wait a second before trying again.
                    let until = Instant::now() + Duration::from_secs(1);
                    while Instant::now() < until && !stop.load(Ordering::SeqCst) {
                        on_frame(&silence);
                        thread::sleep(Duration::from_millis(FRAME_DURATION_MS));
                    }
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

fn capture_loop(
    source: CaptureSource,
    device_id: Option<String>,
    stop: &AtomicBool,
    on_frame: &mut dyn FnMut(&[f32]),
    ever_ran: &mut bool,
) -> Result<bool> {
    let _ = initialize_mta();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("enumerator: {e}"))?;
    let default_dir = match source {
        CaptureSource::Loopback => Direction::Render,
        CaptureSource::Microphone => Direction::Capture,
    };
    let device = match &device_id {
        Some(id) => enumerator.get_device(id),
        None => enumerator.get_default_device(default_dir),
    }
    .map_err(|e| match source {
        CaptureSource::Loopback => anyhow!("open output device: {e}"),
        CaptureSource::Microphone => anyhow!("open microphone: {e}"),
    })?;

    let mut client = device.get_iaudioclient().map_err(|e| anyhow!("audio client: {e}"))?;
    let fmt = f32_format();
    let (_def, min_period) = client.get_device_period().map_err(|e| anyhow!("period: {e}"))?;
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: min_period,
    };
    // Capturing from a render device automatically selects loopback mode.
    client
        .initialize_client(&fmt, Direction::Capture, mode, None)
        .map_err(|e| anyhow!("initialize capture: {e}"))?;
    let event = client.set_get_eventhandle().map_err(|e| anyhow!("event handle: {e}"))?;
    let capture = client
        .get_audiocaptureclient()
        .map_err(|e| anyhow!("capture client: {e}"))?;
    client.start_stream().map_err(|e| anyhow!("start: {e}"))?;
    *ever_ran = true;
    let follow_default = device_id.is_none();
    let mut default_now = if follow_default {
        default_id(&enumerator, default_dir)
    } else {
        None
    };
    let mut last_check = Instant::now();

    let frame_bytes = FRAME_VALUES * 4;
    let mut queue: VecDeque<u8> = VecDeque::with_capacity(frame_bytes * 16);
    let mut pcm = vec![0f32; FRAME_VALUES];
    let silence = vec![0f32; FRAME_VALUES];
    let started = Instant::now();
    let mut produced: u64 = 0; // frames emitted
    let mut had_data = false;

    while !stop.load(Ordering::SeqCst) {
        let _ = event.wait_for_event(10); // timeout is fine, handled below
        if follow_default && last_check.elapsed() > Duration::from_secs(2) {
            last_check = Instant::now();
            let now = default_id(&enumerator, default_dir);
            if now.is_some() && now != default_now {
                let _ = client.stop_stream();
                return Ok(true);
            }
            default_now = now;
        }
        capture
            .read_from_device_to_deque(&mut queue)
            .map_err(|e| anyhow!("read: {e}"))?;
        while queue.len() >= frame_bytes {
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
            produced += 1;
            had_data = true;
        }
        // Keep pace with the wall clock when the device is silent.
        let expected = (started.elapsed().as_millis() as u64) / FRAME_DURATION_MS;
        if queue.is_empty() && produced + 2 < expected {
            let mut missing = expected - produced - 1;
            // Never synthesise more than 200 ms at once (e.g. after a long OS stall).
            if missing > 20 {
                missing = 1;
            }
            for _ in 0..missing {
                on_frame(&silence);
                produced += 1;
            }
        }
        if !had_data && started.elapsed() > Duration::from_secs(3600 * 24) {
            break;
        }
    }
    let _ = client.stop_stream();
    Ok(false)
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

/// Play from `playout` on `device_id` (default render device if `None`).
///
/// Like [`spawn_capture`] this recovers by itself: an unplugged device is retried every second, and the
/// default device is followed when Windows changes it.
pub fn spawn_renderer<W, E>(
    device_id: Option<String>,
    playout: Arc<Mutex<Playout>>,
    meter: Arc<Meter>,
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
        loop {
            match render_loop(device_id.clone(), playout.clone(), meter.clone(), &stop, &mut ever_ran) {
                Ok(false) => return,
                Ok(true) => on_warn("The default audio output changed; following it.".into()),
                Err(e) => {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    if !ever_ran {
                        on_error(e);
                        return;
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

fn render_loop(
    device_id: Option<String>,
    playout: Arc<Mutex<Playout>>,
    meter: Arc<Meter>,
    stop: &AtomicBool,
    ever_ran: &mut bool,
) -> Result<bool> {
    let _ = initialize_mta();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("enumerator: {e}"))?;
    let device = match &device_id {
        Some(id) => enumerator.get_device(id),
        None => enumerator.get_default_device(Direction::Render),
    }
    .map_err(|e| anyhow!("open render device: {e}"))?;

    let mut client = device.get_iaudioclient().map_err(|e| anyhow!("audio client: {e}"))?;
    let fmt = f32_format();
    let (_def, min_period) = client.get_device_period().map_err(|e| anyhow!("period: {e}"))?;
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

    let mut pcm: Vec<f32> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    let mut fill = |client: &wasapi::AudioClient| -> Result<()> {
        let frames = client
            .get_available_space_in_frames()
            .map_err(|e| anyhow!("space: {e}"))? as usize;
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
        Ok(())
    };

    fill(&client)?; // prime with silence so the device starts without an underrun
    client.start_stream().map_err(|e| anyhow!("start: {e}"))?;
    *ever_ran = true;
    let follow_default = device_id.is_none();
    let mut default_now = if follow_default {
        default_id(&enumerator, Direction::Render)
    } else {
        None
    };
    let mut last_check = Instant::now();
    while !stop.load(Ordering::SeqCst) {
        let _ = event.wait_for_event(100);
        if follow_default && last_check.elapsed() > Duration::from_secs(2) {
            last_check = Instant::now();
            let now = default_id(&enumerator, Direction::Render);
            if now.is_some() && now != default_now {
                let _ = client.stop_stream();
                return Ok(true);
            }
            default_now = now;
        }
        fill(&client)?;
    }
    let _ = client.stop_stream();
    Ok(false)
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
