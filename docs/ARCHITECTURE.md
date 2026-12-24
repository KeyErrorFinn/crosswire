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
 │  audio · voice · camera  │
 │  codec · video · hwenc   │          another PC / VM running the same app
 │  jitter · transport      │◄──── LAN only ────► (or the headless cli example)
 │  discovery · firewall    │
 │  system (VM check) · net │
 │  update · photo · service│
 │  vcam ──► shared memory ─┼──► crosswire-vcam.dll (Frame Server on Windows 11,
 └──────────────────────────┘     │                 the camera app itself on Windows 10)
                                  └─► "Crosswire Camera" in Teams, Zoom, Chrome, OBS
```

## A session

One pairing carries any mix of three streams: **system sound**, **microphone** and **webcam**. For each stream one side
sends and the other plays. Either side can start the connection.

1. **Discovery.** The listening PC advertises `_crosswire._tcp` over mDNS with the streams it offers. The other PC can
   also be reached by typing its address (needed behind NAT, e.g. Hyper-V's Default Switch).
2. **Pairing (PC to PC).** The listener shows a 6-digit PIN. Both sides run a symmetric SPAKE2 exchange keyed by the
   PIN on TCP port 47800; the resulting key protects every further message with ChaCha20-Poly1305. The WebRTC
   offer/answer travels through this channel, so the DTLS fingerprints in it are authenticated by the PIN. Five
   wrong PINs lock the listener out: nobody else gets in until it is started again, and a session that is running goes
   on. A PC that redials after a dropped connection gives up when its PIN is refused twice, so it does not use up
   those five.
3. **Pairing (phone).** The PC shows a QR code with its address and a random 80-bit pairing code. The phone page opens a
   WebSocket (port 47801). The PC greets it with a nonce and a P-256 key made for this connection; the phone makes one
   too. Every further message, the DTLS fingerprints and photos included, is encrypted with AES-256-GCM, with keys from
   HKDF-SHA256 over the ECDH secret and the pairing code. So reading along takes the code and being in the middle at that
   moment; a recording is of no use later. (P-256 and AES-GCM because every WebView has them; the page has no
   cryptography of its own.) A phone app or PC up to 1.0.1 only signs its messages (HMAC-SHA256 with the pairing code).
   The two still connect, but Photo is off, and a phone app that can encrypt says so in its signed hello, so nobody can
   make it fall back unnoticed. Details in `phone.rs`.
4. **Media.** WebRTC through `str0m`, host candidates only (no STUN or TURN), one media section per stream, DTLS-SRTP.
   Audio is Opus in 10 ms frames: a 128 kb/s stereo "music" profile for system sound and a 64 kb/s voice profile for
   the microphone, both in Opus' low-delay mode (2.5 ms look-ahead). Video is H.264: on the PC the graphics card's Media Foundation encoder when there is one
   (`hwenc.rs`: an asynchronous hardware MFT set to low latency, CBR and no B-frames), else OpenH264; the phone's own
   encoder on Android. A sent microphone can go through `voice.rs` first (RNNoise noise reduction and an automatic
   level with a soft limiter, each switched in the interface). Sent sound can be one app's instead of a whole output
   (WASAPI process loopback, `AudioClient::new_application_loopback_client`, with the app's process tree).
   **Rate.** str0m reports the loss the peer sees for each sent stream (RTCP receiver reports); the webcam's bit rate
   steps down by a quarter when more than 4 % is lost (at most every 0.9 s, not below 600 kb/s) and up by a tenth every
   4 s while under 1 % is lost, up to the chosen quality. str0m's own bandwidth estimator is not used: its pacer would
   hold back frames and keyframes, which costs delay.
   **A phone's rate.** Browsers estimate what the network carries from growing delays, and give way to all other traffic:
   next to a download that keeps a router's queue full, a phone's picture goes down to a few kb/s and stays there. So the
   PC works it out instead (`phone_rate.rs`), from the numbers and sending times in the phone's RTP headers. When packets
   start to wait or get lost, the phone sends less for a moment. If that empties the queue, it was the phone's own, and
   it stays a little below what got through; if not, somebody else fills it, and the phone goes back to what it sent
   (at most 4 Mb/s, less where it loses a lot). The phone hears the result in `bitrate` messages, keeps its encoder to
   it and picks the picture size to match. Its answer from the PC has the `transport-cc` lines taken out, which switches
   the browser's own estimate off.
5. **Playout.** Each received stream has a jitter buffer whose target follows what it measures: the device's block,
   one packet and the spread of arrival times over the last few seconds, plus a margin (about 20 ms on a steady
   network; an underrun raises it for a while). Gentle resampling absorbs clock drift, and Opus conceals lost packets.
   **Smooth** mode raises the floor to 60 ms (video: a 120 ms display delay) for Wi-Fi and busy networks.
   The output device's own buffer is kept at little more than one block; it grows if the device runs dry.
   A sound packet that has not come after 15 ms counts as lost. Lost video is asked for again (NACK, answered over RTX,
   which the phone page has to list in its codec preferences), and only if that fails is a keyframe requested, again
   every 0.7 s until it is there. Each sound packet also holds the one before it (RED, RFC 2198), so a single lost one
   costs nothing.
   Devices sit in a shared slot (`device.rs`) that the capture, render and camera threads watch, so a stream can move
   to another device without reconnecting.
6. **Delay readout.** Each side measures its own part of every stream and the two exchange them about once a second
   in a `latency` message over the control channel: the sender its capture age (from WASAPI's QPC timestamps, or the time
   the camera's driver stamps on a picture) plus the encoder's look-ahead or the video encode time, the player its buffer
   and its output device (what is queued ahead of a new block plus the stream latency Windows reports). The network part is half the ICE round trip. A peer only gets `latency` messages
   if its `hello` lists the `latency` feature, so older Crosswire versions (which would end a session on an unknown
   message) never see one; their part is then missing and the readout is marked as partial. The phone page only sends
   them: the age of its camera frames plus the encoding time, and for the microphone a lower limit (`at_least`).
7. **Healing.** If the network drops or a PC sleeps, the listening side keeps its PIN open and the connecting side
   redials (up to about two minutes). Stop, from either side, ends the session for good. Unplugged devices are retried
   every second (silence is sent meanwhile) and the app follows Windows' default device.
8. **Features in `hello`.** Every control message that came after protocol 3 is sent only when the peer's `hello`
   lists its feature (`wire.rs`, `our_features`), because an older peer, and the phone page, end a session on a message
   they don't know. `hello` also carries the app version and a random device ID (kept in `device-id.txt` in the app's
   config folder) for known-PC checks. The pairing code both sides show is derived from the session key
   (`wire::pairing_code`).
   - `test_sound`: asks the side that sends sound to mix a short two-note chime into it (`session/send.rs`, `Chime`).
   - `update`: `update_request` from the side with the older version; the newer one answers with `update_chunk`
     messages (96 KB, base64) and `update_end` with the SHA-256. The receiver accepts chunks only after it asked, checks
     offsets, size (at most 256 MB) and the hash, and saves the file as `Crosswire_<version>_x64-setup.exe` in its own
     temp folder; `update.rs` runs only a file of that name from that folder. The installer keeps a copy of itself in
     `installer\` for this.
   - `bitrate`: the PC tells a phone in `bitrate` messages how much video it may send (see "A phone's rate"). Both have to
     list it; otherwise the phone's browser decides by itself.
   - `photo`: the phone sends a JPEG in `photo_chunk` messages (at most 48 MB, only over an encrypted channel); the app decodes it with WIC, puts it on
     the clipboard (`CF_DIB`) and saves it in Pictures\Crosswire without overwriting (`photo.rs`).
9. **Lip sync.** With a received microphone and a received webcam, the stats task compares their end-to-end delays and
   holds the microphone's playout back when the webcam is more than 40 ms slower, by the part above that (in 10 ms
   steps, at most 120 ms; `jitter.rs` `set_extra_delay_ms`). Settings turns it off on the receiving PC.
10. **Network check and Wake-on-LAN** (`net.rs`). 30 ICMP echoes (`IcmpSendEcho`) give round trip, loss and jitter;
    the adapter type of the route (`GetBestInterface`, `GetIfEntry2`) tells Wi-Fi from a cable. A saved PC remembers
    its MAC address (`SendARP` after a session); waking sends the magic packet to UDP ports 9 and 7 as broadcasts.
11. **Camera off.** While the webcam is muted the capture thread closes the camera and feeds black frames at the
    camera's rate; unmuted, it opens the camera again, and if it is busy (another connection still holds it for a
    moment) it keeps sending black and retries every half second instead of ending the session (`camera.rs`).

## Several PCs at once ("Follow the window in front")

The app normally runs one session. With the setting on, it can also hold extra connections (`add_connection` in
`src-tauri/src/follow.rs`), each an ordinary `session::start_connect` with the same streams. Nothing changes on the wire:
the PC in front gets the microphone and webcam because the others are muted (silence, camera off), and received sound
from the others is muted too unless "Hear every PC" is on. A thread asks for the window in front every 150 ms
(`follow::foreground`: `GetForegroundWindow`, its title and its process's exe) and `follow::match_window` picks the
connection: a window the user linked to that PC (by title, kept in `follow-windows.json` in the app's config folder),
or a VM or remote-desktop viewer whose title names the PC. Crosswire's own window and other programs leave the PC in
front as it is, unless "Only while its window is in front" is on. The mute buttons apply to every connection.

## The virtual camera

`crosswire-vcam` is a small COM DLL that Windows' Frame Server loads as a camera source (`MFCreateVirtualCamera`,
Windows 11). While a webcam stream is received, the app registers "Crosswire Camera" and writes decoded frames into a
shared-memory section (`Global\KeyErrorFinn.CrosswireVCam`); the DLL reads them and serves them as an ordinary
camera. It offers two NV12 media types, 1920x1080 (first) and 1280x720; the camera app picks one on the stream
descriptor and `Start` brings its choice (as in Microsoft's VirtualCamera sample). The app writes each frame at its own
size, up to 1920x1080 (bigger ones are scaled down), and the DLL letterbox-scales it to the chosen size once per new
frame. The DLL of 0.4 and earlier sized the section for one 1280x720 frame and only took that size: the app reads the
section's size and keeps writing 1280x720 to such a DLL. The installer registers the DLL; the uninstaller removes it. The DLL logs to
`%ProgramData%\KeyErrorFinn\Crosswire\vcam.log`.

**Windows 10** has no `MFCreateVirtualCamera`. The same DLL is also a DirectShow video capture source filter
(`dshow.rs`, its own CLSID): one output pin with YUY2 and NV12 at 1920x1080 and 1280x720, 30 fps, answering
`IAMStreamConfig` and `IKsPropertySet` (pin category capture). On Windows 10 only (build below 22000), the installer runs
`regsvr32` on it, whose `DllRegisterServer` registers the class and calls `IFilterMapper2::RegisterFilter` in the video
input device category. The filter runs inside the camera app, so the frames go through a section in the session's
namespace, `Local\KeyErrorFinn.CrosswireCam`, with the same layout; whichever side comes first creates it, the other
opens it. The app sees the filter registered on Windows 10 (`vcam::uses_dshow`) and then skips `MFCreateVirtualCamera`.

## VB-CABLE

A received microphone needs a virtual cable to play into, and a VM without sound hardware needs an output device.
Windows has no user-mode way to create either, so Crosswire uses VB-Audio's free VB-CABLE driver instead of its own (an
own driver would need Microsoft's attestation signing, which needs an EV certificate). `scripts/build-installer.ps1`
downloads VB-Audio's driver pack, checks it against a pinned SHA-256 and unpacks it unchanged; the installer puts it in
`vbcable\` next to the app. When the person presses Install VB-CABLE, `crosswire-core/src/cable.rs` starts VB-Audio's
own `VBCABLE_Setup_x64.exe` from that folder as administrator and waits for it to close; the interface then watches the
device list for "CABLE Input". VB-Audio allows shipping the package as is when people can see it is theirs and can
donate, so the interface, README and THIRD_PARTY_NOTICES name VB-Audio and www.vb-cable.com.

## The interface contract

The PC interface talks to Rust through these only:

- commands `list_devices{flow}`, `list_cameras`, `list_audio_apps`, `device_name`, `virtual_machine`,
  `start_listen{streams}`, `start_phone{streams}`, `start_connect{streams,addr,pin}`, `stop_session`,
  `start_discovery`, `set_muted`, `set_device`, `set_volume`, `set_latency_mode`, `set_mic_processing`,
  `start_mic_test` / `stop_mic_test`, `grow_window`, `set_mini`, `show_main`, `cable_setup_available` / `install_cable` (VB-CABLE),
  `set_lip_sync`, `test_sound`, `request_update` / `run_update`, `network_check`, `peer_mac` / `wake_pc`, `mic_users`,
  `newest_release` / `open_release_page`, `open_website`, `set_tray_menu`, `service_status` / `set_service`, `set_follow`, `add_connection` / `stop_connection`,
  `pick_window` / `forget_window`, `follow_state`, plus the window, tray, firewall and start-up ones listed at the
  top of `ui/app.js`;
- events `session-event` and `discovery-event` (payload shapes in `crates/crosswire-core/src/session/events.rs` and
  `discovery.rs`), `mic-level` / `mic-test-problem` during a microphone test, `tray-stop`, `tray-action` (connect to a
  saved PC, mute), `photo`, and `follow-state` / `follow-note` for several PCs at once.

The **mini window** (`ui/mini.html`) is a second webview that the app shows while a session runs and the main window is
minimised or hidden (or always, if chosen). It has no state of its own: the main window sends it `mini-state` and it
sends back `mini-action` (mute, stop, dismiss); its position is kept in `mini-window.json` in the app's config folder.

Because of that, `ui/` can be restyled freely without touching the core.

## New versions

`release.rs` asks GitHub's public API for the newest release, through WinHTTP: at start-up unless Settings > Updates turns
it off, and on "Check now". The page then shows a notice whose button opens the release page in the browser; nothing is
downloaded. `src-tauri/installer-update.nsh` makes the installer update in place: when an older version is installed it
asks once, replaces the files behind a progress bar without uninstalling, and opens Crosswire again. An installer that
came from the other PC is started with the same two modes (`/P /UPDATE /R`).

## The background service

"Wait before anyone signs in" (`service.rs`) installs the app's own exe as the Windows service `KeyErrorFinnCrosswire`
(automatic start, LocalService). Turning it on starts the exe elevated with `--service-install <settings>`; the settings
(streams, PIN, device ID) go to `%ProgramData%\KeyErrorFinn\Crosswire\service.json`. Run with `--service`, the exe
listens like a waiting PC and starts listening again two seconds after each session, or a quarter of an hour after five
wrong PINs, because its PIN stays the same and nobody is there to change it. Only administrators and the service can
change that folder, and other users cannot read the settings; the installer and `service.rs` both set those rights,
since Windows lets every user create files in `%ProgramData%`. The service's security lets
signed-in users start and stop it, so the app stops it when its window opens and starts it again when it quits. The
installer stops it while files are replaced and removes it on uninstall (not on an update).

## One copy at a time

The app runs once per signed-in user (`instance.rs`, a named event). Starting it again brings the running one's window
back, also from the tray.

## The Android app

A thin Kotlin shell around `phone-web/`, which is bundled as assets. The page does the pairing and uses the phone's
own WebRTC engine, so there is no native media code. The shell adds the permissions, a QR scanner (Google's code
scanner, no camera permission needed for scanning), and a foreground service that keeps the microphone and PC sound
running with the screen off. Android pauses a WebView's camera in the background, so the webcam needs the app open.
The service's notification has Mute and Stop, and `MicTileService` is a Quick Settings tile for the microphone; both go
through `StreamState` to the page (`window.onNativeAction`), and the page reports its mute state back
(`setMicState`).

A code scanned inside the app connects at once. A `crosswire://pair` link opened from outside (the camera app, but any
web page can do it too) only fills in the form, because connecting sends the microphone and camera. The WebView never
leaves the app's own page, and only that page gets the microphone and camera.

## Names

Everything that lives in a namespace shared with other programs carries `KeyErrorFinn`; see the table in the
[README](../README.md#names-that-carry-the-authors-name).

## Tests

| What | Where | Needs |
|---|---|---|
| Unit tests (jitter, codec, wire, phone MACs, firewall parsing, vcam frames) | next to the code | nothing |
| End-to-end sessions with a synthetic tone, silence and a test card | `crates/crosswire-core/tests/e2e.rs` | nothing |
| The real phone page against the real PC code | `scripts/test-phone-page.mjs`, `scripts/test-phone-stress.mjs` | Edge |
| The phone page over a poor network (loss, pauses, little bandwidth): measures, does not judge | `scripts/measure-phone.mjs` | Edge |
| The phone page in the Android emulator | `scripts/test-android-emulator.mjs` | Android SDK, emulator |
| Hardware probes | `crates/crosswire-core/examples/{audio,camera}_probe.rs` | audio / camera hardware |
