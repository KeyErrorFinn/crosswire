# Architecture

A short map of how Crosswire fits together. The research behind the choices, and the phased plan, are in
[RESEARCH_AND_PLAN.md](RESEARCH_AND_PLAN.md).

## Pieces

```
 PC app (src-tauri + ui)                         Phone (android + phone-web)
 ┌──────────────────────────┐                    ┌──────────────────────────┐
 │ ui/  plain HTML/CSS/JS   │                    │ Kotlin shell: permissions│
 │   │ Tauri commands/events│                    │ QR scanner, service      │
 │ src-tauri  thin layer    │                    │ phone-web page in a      │
 │   │                      │                    │ WebView (getUserMedia +  │
 │ crosswire-core           │◄──── LAN only ────►│ RTCPeerConnection)       │
 │  session · wire · phone  │                    └──────────────────────────┘
 │  audio · camera · codec  │
 │  jitter · transport      │          another PC / VM running the same app
 │  discovery · firewall    │◄──── LAN only ────► (or the headless cli example)
 │  vcam ──► shared memory ─┼──► crosswire-vcam.dll (loaded by Frame Server)
 └──────────────────────────┘          └─► "Crosswire Camera" in Teams, Zoom, Chrome, OBS
```

## A session

One pairing carries any mix of three streams: **system sound**, **microphone** and **webcam**. For each stream one side
sends and the other plays. Either side can start the connection.

1. **Discovery.** The listening PC advertises `_crosswire._tcp` over mDNS with the streams it offers. The other PC can
   also be reached by typing its address (needed behind NAT, e.g. Hyper-V's Default Switch).
2. **Pairing (PC to PC).** The listener shows a 6-digit PIN. Both sides run a symmetric SPAKE2 exchange keyed by the
   PIN on TCP port 47800; the resulting key protects every further message with ChaCha20-Poly1305. The WebRTC
   offer/answer travels through this channel, so the DTLS fingerprints in it are authenticated by the PIN. Five
   wrong PINs lock the listener out.
3. **Pairing (phone).** The PC shows a QR code with its address and a random 80-bit pairing code. The phone page opens a
   WebSocket (port 47801), and every message carries an HMAC-SHA256 over direction, nonce, sequence number and JSON,
   keyed with the pairing code. The same MAC covers the DTLS fingerprints.
4. **Media.** WebRTC through `str0m`, host candidates only (no STUN or TURN), one media section per stream, DTLS-SRTP.
   Audio is Opus in 10 ms frames: a 128 kb/s stereo "music" profile for system sound and a 48 kb/s voice profile for
   the microphone. Video is H.264 (OpenH264 on the PC, the phone's own encoder on Android).
5. **Playout.** Each received stream has an adaptive jitter buffer (30 ms target) with gentle resampling for clock drift
   and Opus packet-loss concealment.
6. **Healing.** If the network drops or a PC sleeps, the listening side keeps its PIN open and the connecting side
   redials (up to about two minutes). Stop, from either side, ends the session for good. Unplugged devices are retried
   every second (silence is sent meanwhile) and the app follows Windows' default device.

## The virtual camera

`crosswire-vcam` is a small COM DLL that Windows' Frame Server loads as a camera source (`MFCreateVirtualCamera`,
Windows 11). While a webcam stream is received, the app registers "Crosswire Camera" and writes decoded frames into a
shared-memory section (`Global\KeyErrorFinn.CrosswireVCam`); the DLL reads them and serves them as an ordinary
1280x720 camera. The installer registers the DLL; the uninstaller removes it. The DLL logs to
`%ProgramData%\KeyErrorFinn\Crosswire\vcam.log`.

## The interface contract

The PC interface talks to Rust through these only:

- commands `list_devices{flow}`, `device_name`, `start_listen{streams}`, `start_phone{streams}`,
  `start_connect{streams,addr,pin}`, `stop_session`, `start_discovery`, `set_muted`;
- events `session-event` and `discovery-event` (payload shapes in `crates/crosswire-core/src/session.rs` and
  `discovery.rs`).

Because of that, `ui/` can be restyled freely without touching the core.

## The Android app

A thin Kotlin shell around `phone-web/`, which is bundled as assets. The page does the pairing and uses the phone's
own WebRTC engine, so there is no native media code. The shell adds the permissions, a QR scanner (Google's code
scanner, no camera permission needed for scanning), and a foreground service that keeps the microphone and PC sound
running with the screen off. Android pauses a WebView's camera in the background, so the webcam needs the app open.

## Names

Everything that lives in a namespace shared with other programs carries `KeyErrorFinn`; see the table in the
[README](../README.md#names-that-carry-the-authors-name).

## Tests

| What | Where | Needs |
|---|---|---|
| Unit tests (jitter, codec, wire, phone MACs, firewall parsing, vcam frames) | next to the code | nothing |
| End-to-end sessions with a synthetic tone, silence and a test card | `crates/crosswire-core/tests/e2e.rs` | nothing |
| The real phone page against the real PC code | `scripts/test-phone-page.mjs`, `scripts/test-phone-stress.mjs` | Edge |
| The phone page in the Android emulator | `scripts/test-android-emulator.mjs` | Android SDK, emulator |
| Hardware probes | `crates/crosswire-core/examples/{audio,camera}_probe.rs` | audio / camera hardware |
