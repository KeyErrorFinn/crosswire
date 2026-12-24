<p align="center"><img src="assets/logo.png" width="128" height="128" alt="Crosswire logo: two crossed patch leads in amber on charcoal"></p>

# Crosswire

[![CI](https://github.com/KeyErrorFinn/crosswire/actions/workflows/ci.yml/badge.svg)](https://github.com/KeyErrorFinn/crosswire/actions/workflows/ci.yml)
[![Licence: MIT OR Apache-2.0](https://img.shields.io/badge/licence-MIT%20OR%20Apache--2.0-blue)](#legal)
[![Latest release](https://img.shields.io/github/v/release/KeyErrorFinn/crosswire?include_prereleases)](https://github.com/KeyErrorFinn/crosswire/releases)
[![Downloads](https://img.shields.io/github/downloads/KeyErrorFinn/crosswire/total?label=downloads)](https://github.com/KeyErrorFinn/crosswire/releases)
[![Contributors](https://img.shields.io/github/contributors/KeyErrorFinn/crosswire)](https://github.com/KeyErrorFinn/crosswire/graphs/contributors)

[Contributing](CONTRIBUTING.md) · [Architecture](docs/ARCHITECTURE.md) · [Common contribution guides](docs/workflows/README.md) ·
[Discussions](https://github.com/KeyErrorFinn/crosswire/discussions)

**One mic, webcam and headset for both your PCs.** Leave them plugged into your gaming PC, and OBS on the streaming PC sees
a normal camera and microphone. Use your Android phone as a wireless webcam and mic. Or take a call inside a virtual
machine with your real headset and webcam.

Crosswire is a free, open-source Windows app with an Android companion. It links your machines directly over your own
network: no account, no cloud server, and none of your sound or picture goes through the internet.

<p align="center">
  <a href="assets/screenshots/pc-live.png"><img src="assets/screenshots/pc-live.png" width="860" alt="Crosswire on a streaming PC: the sound, microphone and webcam of the gaming PC coming in, with the delay of each, and OBS using the microphone"></a>
</p>

**[Website](https://kef-crosswire.com/)** · **[Download](https://github.com/KeyErrorFinn/crosswire/releases)** ·
[Get started](#get-started) · [Highlights](#highlights) · [Everything it does](#everything-it-does) ·
[Safety and privacy](#safety-and-privacy) · [Build it yourself](#build-and-run)

## Highlights

### Stream with two PCs

Your mic and webcam stay plugged into the gaming PC. On the streaming PC, OBS sees them as an ordinary microphone and an
ordinary camera called "Crosswire Camera".

- **Your game's sound can go too:** everything the gaming PC plays, or just one program.
- **Or turn the sound around,** and hear the streaming PC through the headset you already have on.
- **The game's picture isn't sent.** For that you still need a capture card or something similar.

### Your phone as a webcam, microphone or headphones

Scan a QR code and the phone joins in: front or back camera at up to 1080p, a torch, and a photo button that puts a
full-resolution picture straight on the PC's clipboard. Hold it upright, or sideways for a widescreen picture.

<p align="center">
  <a href="assets/screenshots/phone-setup.png"><img src="assets/screenshots/phone-setup.png" width="210" alt="The phone app: use this phone as microphone, webcam or headphones"></a>
  <a href="assets/screenshots/phone-live.png"><img src="assets/screenshots/phone-live.png" width="210" alt="The phone sending its camera, with mute, flip, photo and sound buttons"></a>
  <a href="assets/screenshots/phone-sound.png"><img src="assets/screenshots/phone-sound.png" width="210" alt="The phone as microphone and headphones, with a sound trace"></a>
</p>
<p align="center">
  <a href="assets/screenshots/pc-phone.png"><img src="assets/screenshots/pc-phone.png" width="640" alt="The phone set-up on the PC, with three steps and a button that shows the QR code"></a>
</p>

### Three set-ups, one click each

**Lend my devices**, **Borrow devices** or **Use my phone**. PCs on your network appear by themselves, a 6-digit PIN
pairs them, and every PC you have used is one click away the next time.

<p align="center">
  <a href="assets/screenshots/pc-home.png"><img src="assets/screenshots/pc-home.png" width="425" alt="The home screen: three set-ups, a switch per stream, saved PCs and PCs found on the network"></a>
  <a href="assets/screenshots/pc-pairing.png"><img src="assets/screenshots/pc-pairing.png" width="425" alt="Waiting for a PC, with the 6-digit PIN shown"></a>
</p>

### The mini window: mute from anywhere

Minimise Crosswire and a small bar stays on top of your other windows, with who you're connected to, for how long, live
levels, a mute key for each stream and Stop. Drag it wherever you like and it remembers the place.

<p align="center">
  <a href="assets/screenshots/pc-mini-desktop.png"><img src="assets/screenshots/pc-mini-desktop.png" width="860" alt="The mini window floating over another program"></a>
</p>
<p align="center">
  <img src="assets/screenshots/pc-mini.png" width="404" alt="The mini window with everything on">
  <img src="assets/screenshots/pc-mini-muted.png" width="404" alt="The mini window with the microphone and webcam muted, both keys red">
</p>

Muting the webcam really closes it: its light goes out, and the other side sees black.

### Several VMs, one headset

Stay connected to more than one VM or remote PC at once. Click into a VM's window and it gets your microphone and
webcam; the others wait with theirs off. Nothing reconnects when you switch.

<p align="center">
  <a href="assets/screenshots/pc-follow.png"><img src="assets/screenshots/pc-follow.png" width="860" alt="Two VMs connected at once: the one in front has the microphone and webcam, the other waits"></a>
</p>

### And the details

- **Works in the apps you already use.** OBS, Teams, Zoom and browsers see an ordinary camera called "Crosswire Camera"
  and an ordinary microphone.
- **Built for low delay,** and it shows you the real number for every stream, measured from one end to the other.
- **Cleans up your microphone** on your own PC: background noise reduction, even volume, and a level test.
- **Keeps going.** It reconnects after a network drop, survives an unplugged headset, and can wake a sleeping PC.
- **Encrypted, and paired by PIN.** Both PCs show the same code, so you know who you're talking to.
- **Sends one app's sound** instead of everything, at up to 510 kbit/s for music.
- **Light and dark themes,** and every option in one drawer.

<p align="center">
  <a href="assets/screenshots/pc-settings.png"><img src="assets/screenshots/pc-settings.png" width="425" alt="Settings: theme, Low delay or Smooth, lip sync, the mini window, several VMs and pairing"></a>
  <a href="assets/screenshots/pc-light.png"><img src="assets/screenshots/pc-light.png" width="425" alt="The light theme"></a>
</p>

The pictures show the real interface running a simulated session, with invented names, addresses and numbers and a drawn
stand-in for the webcam ([how they were made](assets/screenshots/README.md)).

## Get started

1. Install Crosswire on both machines ([Install](#install)).
2. On the one that needs your devices, such as the streaming PC or a VM, pick **Borrow devices** and press **Start
   waiting**. It shows a PIN.
3. On the PC with the real devices, pick **Lend my devices**, choose the other PC from the list and type the PIN.

In OBS or your call, choose **CABLE Output** as the microphone and **Crosswire Camera** as the camera. If the virtual
microphone is missing, Crosswire shows an **Install VB-CABLE** button.

To send your game's sound to the streaming PC as well, set **Sound** to **Receive** there and to **Send** on the gaming PC
before you connect.

For a phone, pick **Use my phone** on the PC, press **Show QR code**, and scan it with the Crosswire app.

> **Not affiliated with any other product called "Crosswire", or with Microsoft, Google, VB-Audio, Zoom or the makers of
> the other tools named here.** See [Names that carry the author's name](#names-that-carry-the-authors-name).

## Everything it does

A session carries any mix of three **streams** over one pairing. For each one, one side *sends* and the other *plays*:

| Stream | **Lend my devices** (the PC with your real headphones, mic and webcam) | **Borrow devices** (a streaming PC, a second PC or a VM) |
|---|---|---|
| **Sound** (headphones) | **receive**: play on the headphones | **send**: its system sound (WASAPI loopback, no driver), or just one app's |
| **Microphone** | **send** the real microphone | **receive**: play into a virtual cable such as VB-CABLE's "CABLE Input" |
| **Webcam** | **send** (Media Foundation capture, H.264 on the graphics card when it can, 720p or 1080p) | **receive**: shown in the app and as the Windows camera **"Crosswire Camera"** (1080p or 720p) |

Apps there then pick **"CABLE Output"** as their microphone and **"Crosswire Camera"** as their camera. The
installer carries VB-Audio's free **VB-CABLE** package unchanged; where it is missing, the app shows an **Install
VB-CABLE** button that starts VB-Audio's own setup (one Windows permission prompt). VB-CABLE comes from
[www.vb-cable.com](https://vb-cable.com/) and is donationware: all participations are welcome. The app preselects "CABLE
Input" for a received microphone when it finds it. The interface has three one-click set-ups: **Lend my devices**, **Borrow devices** and
**Use my phone**, and the connect panel follows the one you pick: the lending PC dials, the borrowing PC waits with a PIN,
the phone set-up shows a QR code. If only one direction gets through your network, one link swaps who dials. Each Off /
Send / Receive switch shows its direction: an orange arrow going out for Send, a steel-blue arrow coming in for Receive.

- **Pairing by 6-digit PIN.** The PC that waits shows the PIN; the other types it (or picks the PC from the list of
  nearby PCs). Five wrong PINs lock the listener out. See [Safety and privacy](#safety-and-privacy).
- **A pairing code to compare.** Once connected, both PCs show the same six digits, taken from the session's keys. A
  saved PC is remembered by its own ID, and Crosswire warns if a "known" PC suddenly answers with a different one.
- **Wake a sleeping PC.** A saved PC that doesn't answer is woken with Wake-on-LAN (its network card has to allow it),
  and Crosswire connects as soon as it shows up.
- **Check the network** before connecting: 30 pings to the other PC give the round trip, loss and jitter in plain
  words, with a tip to use a cable when Wi-Fi is the problem.
- **Connections heal themselves.** If the network drops or a PC sleeps, the waiting side keeps its PIN open and the
  connecting side redials by itself (for about two minutes). Stop, from either side, ends the session for good. Unplugged
  audio devices are retried every second (silence is sent meanwhile) and the app follows Windows' default device.
- **Saved PCs.** Every PC you connect to is saved with the set-up and devices you used; one click on **Connect**
  dials it again (at the address it has now, if it moved). Rename or remove them with the pencil.
- **Always-on pairing.** "Keep the same PIN" and "Keep the same phone code". Start with Windows into the notification
  area and automatically wait for a PC, connect to a saved PC or wait for the phone. Closing the window keeps streaming
  in the tray. The tray menu lists the saved PCs to connect to, and while streaming has Mute microphone and Stop.
- **Ready before anyone signs in.** Settings, Start-up, "Wait before anyone signs in" runs Crosswire as a small Windows
  service that waits for a PC with the streams and PIN set at that moment, so a PC that has just started can be used
  straight away. It pauses while the Crosswire window is open.
- **Tells you about new versions.** When Crosswire starts it looks on GitHub for a newer release and, if there is one,
  shows a notice that opens its page. Settings > Updates has the switch and a "Check now" button.
- **Update from the other PC.** When the paired PC has a newer Crosswire, an "Update" note offers to fetch its installer
  over the session; it is checked against its SHA-256 and runs only when you press Install.
- **A suggestion in a VM.** In a VM (Hyper-V, VMware, VirtualBox, Parallels, Xen, QEMU/KVM or a cloud VM) or a Citrix
  or Remote Desktop session, **Borrow devices** is marked "Suggested" and picked on the first start. Any set-up can
  still be chosen.
- **Mute without stopping.** Each running stream has a mute button. A muted sound or microphone sends silence, a muted
  webcam sends black and lets go of the camera (its light goes out), and received sound is silenced locally. The stream
  and its clock keep running, so unmuting the sound or microphone is instant; the webcam is back as soon as it has
  started again.
- **Several VMs: follow the window in front.** Settings, Several VMs. Stay connected to more than one VM or remote PC
  at once (add saved PCs from the strip in the session); the one whose window you click into gets your microphone and
  webcam, the others wait with them off, and switching takes no reconnect. Crosswire finds the window of Hyper-V,
  VMware, VirtualBox, Remote Desktop and Citrix by the PC's name in its title; **Pick its window** links any other
  window. Options: hear every PC instead of only the one in front, and give the microphone to none while no PC's
  window is in front.
- **Change devices while streaming.** Pick another microphone, output or webcam during a session and the stream moves
  to it at once, without reconnecting. If the new device will not open, it stays on the one it had and says so.
- **Live numbers.** Level meters, bit rate and the **end-to-end delay** per stream (from the sound or picture on one
  side to the speaker or screen on the other: capture and encoding, network, buffer and output device, each measured
  where it happens; hover for the parts), connection quality, a timer and the received webcam. An activity drawer and
  toasts replace the raw log. Light, dark or system theme.
- **Low delay or Smooth.** Settings, While streaming: **Low delay** plays what arrives as soon as it can; **Smooth**
  keeps more in reserve (sound at least 60 ms, video about 120 ms) for Wi-Fi and busy networks. It applies at once.
- **A better microphone.** "Reduce background noise" (RNNoise, on this PC, no cloud) and "Even out my volume" (automatic
  level with a soft limiter), a **Test** button with a level meter that works without connecting, and a volume slider
  for each received sound (0 to 200 %). Under the received microphone, Crosswire lists the apps that are recording from
  the virtual cable right now, so you can see whether Teams or Zoom really uses it.
- **Test sound.** A bell button plays two short notes on the other side's speakers or headphones.
- **Music quality.** Sent sound can be Standard (128 kbit/s), High (256 kbit/s) or Highest (510 kbit/s), for music.
- **Lip sync.** A received microphone is held back a little when a received webcam is clearly slower.
- **Bluetooth warning.** Picking a Bluetooth headset's "Hands-Free" device gets a note: Windows drops the headset to
  phone-call quality while it is in use.
- **Mini window.** While a session runs, a small bar with the peer, the time, a mute key per stream and Stop appears
  when Crosswire is minimised or in the tray. Drag it anywhere; it remembers where. Its close button hides it until the
  next session, and Settings can show it always or never.
- **The webcam on the graphics card.** H.264 is encoded by the graphics card (NVIDIA, AMD or Intel, through Media
  Foundation) when there is one, else by OpenH264; 1080p at 30 fps is a choice. When the network loses packets the
  webcam's bit rate steps down, and climbs back when it is clean.
- **Low delay.** Opus in 10 ms frames, a playout buffer that sizes itself to the jitter it measures (about 20 ms on a
  steady network, more on Wi-Fi or a busy VM) with gentle resampling for clock drift, and Opus packet-loss concealment.
- **Finds PCs by itself** with mDNS (`_crosswire._tcp`); typing an address is the fallback (needed behind NAT).
- **Checks its own set-up.** The settings drawer checks the virtual camera, VB-CABLE and the firewall rule, and offers
  "Fix firewall now" and "Install" (VB-CABLE) with one Windows permission prompt each.

### The phone

Use an Android phone as a **microphone**, **webcam** or **headphones** for a PC (or a VM on it). On the PC pick **Use my
phone** and press "Show QR code" (the set-up plays the phone's microphone and webcam on the PC and sends the PC's sound to the
phone), then open **Crosswire** on the phone and scan the code (or type the address and the 16-character pairing code).
The phone then shows up on the PC as a normal virtual microphone (through VB-Cable) and as the "Crosswire Camera".

- Big role tiles (microphone, webcam, headphones), front or back camera, 720p or 1080p, one-tap reconnect to the last PC,
  and a live screen with mute, camera off, flip camera, torch and PC-sound mute. A sound visualiser shows when there is no
  camera. Hold the phone sideways for a widescreen picture; the screen turns with it while connected.
- Mute and Stop in the notification, and a Quick Settings tile that mutes the microphone.
- **Document camera:** the camera button on the live screen takes a full-resolution photo; the PC copies it to the
  clipboard and saves it in Pictures\Crosswire.
- A foreground service keeps the microphone and PC sound running with the screen off. **Android pauses a WebView's
  camera when the app is in the background**, so for the webcam keep the app open (the screen stays on).
- The app is a thin Kotlin shell around the page in `phone-web/`. The page does the pairing and uses the phone's own
  WebRTC engine (`getUserMedia` and `RTCPeerConnection`: Opus, H.264), so there is no native media code.

### The virtual camera

`crates/crosswire-vcam` is a small COM DLL that Windows' Frame Server loads as a camera source (`MFCreateVirtualCamera`).
While a webcam stream is being received, the app registers the camera **"Crosswire Camera"** and feeds it decoded frames
through shared memory; Teams, Zoom, Chrome, OBS and the rest see an ordinary camera that offers 1920×1080 and
1280×720 (the app writes frames at their own size and the DLL scales them to the size the camera app picked). The installer registers
it. Without the installer you can do it by hand on the PC that *receives* the webcam, as administrator:
`.\scripts\install-vcam.ps1 -Source .\target\release\crosswire_vcam.dll` (`uninstall-vcam.ps1` removes it).

Windows 10 has no `MFCreateVirtualCamera`. There the same DLL is also a DirectShow video source, which the installer
registers on Windows 10 only. Apps that list DirectShow cameras (Zoom, Teams, Chrome, OBS and most others) show
"Crosswire Camera"; the Windows Camera app does not.

## Requirements

- **PC app:** Windows 11 or Windows 10 (x64) with the WebView2 runtime (it ships with Windows 11). On Windows 10 the
  virtual camera is a DirectShow camera (see [The virtual camera](#the-virtual-camera)); sound and microphone work
  wherever WASAPI does.
- **Phone app:** Android 8 or newer.
- **For a virtual microphone in a VM:** a virtual audio cable. The installer carries VB-Audio's
  [VB-CABLE](https://vb-cable.com/) and the app installs it when you press **Install VB-CABLE** (Windows may ask to
  restart). Uninstalling Crosswire leaves VB-CABLE installed; remove it with VB-Audio's setup from their site.
- **A network that lets devices talk to each other.** Wi-Fi "client isolation" or guest networks block it. Hyper-V's
  *Default Switch* is NAT: the host can reach the VM, other PCs cannot, and mDNS usually doesn't cross, so type the
  host's address in the VM (the VM dials out, which works through NAT) or use an External switch.
- **To build:** [Rust](https://rustup.rs) (MSVC toolchain), the Visual Studio 2022 Build Tools (C++ and CMake), Node.js
  (for the Tauri CLI); for the phone app, the Android SDK and a JDK 17.

## Install

Installers are published under [Releases](https://github.com/KeyErrorFinn/crosswire/releases).

**Windows:** run `Crosswire_<version>_x64-setup.exe`. It is a normal per-machine installer and asks for administrator
permission once. It installs the app with a Start-menu shortcut and an uninstaller, registers the virtual camera, and adds
a Windows Firewall rule for the app that allows the local subnet only, on any network profile (Hyper-V's Default Switch
counts as Public). The uninstaller removes all of it. Installing over an earlier version, or over "Multi-PC Streamer" or
"Patchbay", updates it in place, without uninstalling first, and keeps your settings. The installer is unsigned, so Windows SmartScreen may ask you to
confirm: choose **More info**, then **Run anyway**.

**Android:** download `Crosswire-Phone_<version>.apk`, allow your browser or file manager to install apps from this
source, and open it. The app is signed with the project's key, so later versions install over it. You can also build it
yourself (below) and `adb install -r` it.

The listening side needs the firewall to let other PCs in (TCP 47800 for pairing, TCP 47801 for the phone, plus dynamic UDP
ports for media). The installer creates that rule, and the app checks for itself: if the rule is missing or too narrow
(for example only Private networks, while Hyper-V's switch is "Public"), pressing "Start waiting" adds it after one Windows
permission prompt.

## Build and run

```powershell
git clone https://github.com/KeyErrorFinn/crosswire.git
cd crosswire

cargo run -p crosswire                 # the PC app
cargo test --workspace                 # unit and end-to-end tests with synthetic tones; no hardware needed
.\scripts\build-installer.ps1          # -> target\release\bundle\nsis\Crosswire_<version>_x64-setup.exe
.\scripts\build-android.ps1            # -> android\app\build\outputs\apk\debug\app-debug.apk
```

`opus` builds libopus with CMake, so `cmake` must be on `PATH`. The Visual Studio Build Tools ship one but don't put it
there; if the build can't find it, copy [`docs/cargo-config.example.toml`](docs/cargo-config.example.toml) to
`.cargo/config.toml` and adjust the path.

A headless client for testing on a VM or a second PC:

```powershell
# on the host (plays the VM's sound, sends its own microphone)
cargo run -p crosswire-core --example cli -- listen --system play --mic send
# on the VM (use the address and PIN printed above): sends its sound, plays the mic into the virtual cable
cargo run -p crosswire-core --example cli -- connect --system send --mic play --addr 192.168.0.10:47800 --pin 123456
# webcam: --camera send (add --camera-size 1280x720 --camera-fps 30 --camera-kbps 3000) or --camera play
# `cli devices` lists output, input and camera ids (--system-device / --mic-device / --camera-device);
# --system-tone / --mic-tone and --system-wav / --mic-wav give silent, hardware-free tests.
```

To push a fresh build into a Hyper-V test VM (administrator Windows PowerShell, Windows PowerShell 5.1 compatible):
`.\scripts\deploy-vm.ps1 -VMName <name>` builds the installer and copies it to `C:\crosswire\Crosswire-setup.exe` in
the VM. Without `-VMName` it uses `$env:CROSSWIRE_VM`, or the only running VM. `-SkipBuild` reuses the last build. Close the
app inside the VM first, otherwise the copy can't overwrite the running exe.

## Safety and privacy

- **Local only.** There is no server, account, relay, STUN or TURN. Sessions use host candidates on the local network
  only. No telemetry or analytics. The only call to the internet is the update check at start: it asks GitHub for the
  newest version number, sends nothing about you or your PC, and can be turned off in Settings.
- **Nothing before pairing.** PC to PC: a symmetric SPAKE2 exchange keyed by the PIN, then every control message is
  protected with ChaCha20-Poly1305; the WebRTC offer and answer travel inside it, so the DTLS fingerprints are
  authenticated by the PIN. Five wrong PINs lock the listener out. Phone: every message, photos and the DTLS
  fingerprints included, is encrypted with AES-256-GCM. The keys come from a key exchange (P-256) made for each
  connection and the random 80-bit pairing code from the QR code. Media is DTLS-SRTP.
- **A narrow firewall rule.** The installer's rule is for this program only, from the local subnet only. A second rule
  answers pings from the local subnet, for the other PC's network check.
- **Updates only from a paired PC, only when asked.** The installer comes over the encrypted session, is checked against
  the SHA-256 the other PC sends, is saved under its own fixed name pattern and runs only when you press Install.
- **A small service.** "Wait before anyone signs in" runs as LocalService, not SYSTEM, and only signed-in users may start
  or stop it.
- **A narrow camera.** The virtual camera's shared-memory section lets any signed-in user write pictures into it and
  nothing else.
- **No private data in the repository.** Signing keys live outside it; builds are made by CI with source paths remapped,
  so the installer carries no path from the build machine; `scripts/check-rules.py` checks every change.

The [privacy policy](https://kef-crosswire.com/privacy.html) says what each app uses, stores and sends. Report a security
problem privately: see [SECURITY.md](SECURITY.md).

## Names that carry the author's name

Names that live in shared Windows or Android namespaces carry `KeyErrorFinn`, so another program that is also called
"Crosswire" cannot clash with this one:

| What | ID |
|---|---|
| PC app identifier (settings folder `%LOCALAPPDATA%\dev.keyerrorfinn.crosswire`) | `dev.keyerrorfinn.crosswire` |
| Android package | `dev.keyerrorfinn.crosswire.phone` |
| Installer publisher / registry key | `KeyErrorFinn` / `HKLM\Software\KeyErrorFinn\Crosswire` |
| Firewall rule | `KeyErrorFinn Crosswire` |
| Start-with-Windows value | `KeyErrorFinn Crosswire` |
| Log folder, shared-memory sections | `%ProgramData%\KeyErrorFinn\Crosswire`, `Global\KeyErrorFinn.CrosswireVCam`, `Local\KeyErrorFinn.CrosswireCam` (Windows 10) |
| Background service, ping rule | `KeyErrorFinnCrosswire`, `KeyErrorFinn Crosswire (network check)` |

The pairing link (`crosswire://`), the LAN discovery type (`_crosswire._tcp`) and the camera's COM class are protocol names
or GUIDs, not product names, and stay as they are. If the virtual camera misbehaves, the DLL logs to
`C:\ProgramData\KeyErrorFinn\Crosswire\vcam.log`.

## Repository layout

```
crates/crosswire-core/   All logic: audio (WASAPI), codec (Opus), jitter (playout buffer), voice (noise reduction, level), wire
                         (pairing and encrypted control channel), phone (phone pairing), transport (str0m), discovery (mDNS),
                         camera, video and hwenc (H.264), firewall, system (VM check), vcam, session, net (network check,
                         Wake-on-LAN), service, update, photo, follow (the window in front)
crates/crosswire-vcam/   The virtual camera COM DLL
src-tauri/               Tauri 2 app: a thin command layer over crosswire-core, tray, installer config and NSIS hooks
ui/                      PC interface: plain HTML, CSS and JS, no build step, free to restyle
phone-web/               The phone page, bundled into the Android app
android/                 Android app (Kotlin shell: permissions, QR scanner, foreground service)
site/                    The website, one plain page without scripts
scripts/                 Installer and APK builds, VM deploy, phone tests, release notes, charts, repository rules
docs/                    Rules, do's and don'ts, architecture, research and plan, workflow guides, release validations
```

The interface talks to Rust through a small set of commands and two events; see
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md). Research and the phased plan: [`docs/RESEARCH_AND_PLAN.md`](docs/RESEARCH_AND_PLAN.md).

### Tests

`cargo test --workspace` runs the unit tests and the end-to-end sessions (synthetic tone, silence, a test card) with no
hardware. The phone page is tested in a real browser against the real PC code: `scripts/test-phone-page.mjs`, and
`scripts/test-phone-stress.mjs` (repeated connect and stop against one listener, which is part of CI), and in the Android
emulator with `scripts/test-android-emulator.mjs`. Hardware probes are in `crates/crosswire-core/examples/`.

## Help wanted

Start with [good first issues](https://github.com/KeyErrorFinn/crosswire/labels/good%20first%20issue),
[help wanted](https://github.com/KeyErrorFinn/crosswire/labels/help%20wanted), or
[research findings](https://github.com/KeyErrorFinn/crosswire/labels/research). Questions and ideas go in
[Discussions](https://github.com/KeyErrorFinn/crosswire/discussions).

## Contributing

Small fixes, original art and documented research are welcome. Read [CONTRIBUTING.md](CONTRIBUTING.md), the
[project rules](docs/RULES.md) and [do's and don'ts](docs/DOS-AND-DONTS.md) before starting. The
[workflow guides](docs/workflows/README.md) cover stream settings, the phone page, installer names, screen fixes and
releases. For larger features, redesigns or platform ports, open an issue to agree on scope before building them, then
contribute through focused pull requests. Working with a coding agent? See [AGENTS.md](AGENTS.md).

Maintainers: [repository activation and release checklist](.github/maintainer/SETUP.md) and
[review policy](.github/maintainer/MAINTAINER.md).

## Contributors

Thank you to everyone who has contributed to Crosswire.

[![Contributors](https://contrib.rocks/image?repo=KeyErrorFinn/crosswire)](https://github.com/KeyErrorFinn/crosswire/graphs/contributors)

The pictures above and the badges at the top (total release downloads, contributor count) update by themselves and are
drawn by third-party services ([contrib.rocks](https://contrib.rocks), [shields.io](https://shields.io)), so viewing this
page contacts them; the app itself never does. The download count includes every file attached to a release (installers,
the APK, checksums and source archives). Descriptions, research and testing count as contributions too; if you helped
without a commit, open an issue or discussion and we'll credit you in the changelog.

## Stars and downloads

<p>
<a href="https://github.com/KeyErrorFinn/crosswire/stargazers">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/KeyErrorFinn/crosswire/metrics/stars-dark.svg">
    <img src="https://raw.githubusercontent.com/KeyErrorFinn/crosswire/metrics/stars.svg" width="400" alt="Star history chart">
  </picture>
</a>
<a href="https://github.com/KeyErrorFinn/crosswire/releases">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/KeyErrorFinn/crosswire/metrics/downloads-dark.svg">
    <img src="https://raw.githubusercontent.com/KeyErrorFinn/crosswire/metrics/downloads.svg" width="400" alt="Download history chart">
  </picture>
</a>
</p>

This repository draws these charts itself ([the workflow](.github/workflows/charts.yml)): a new star or release redraws
them, and downloads are read every hour. Downloads count installers and packages only. GitHub keeps no history of them, so
the download line starts when the first release is published. The charts and badges need the repository to be public; while
it is private they show as broken images.

## Legal

Crosswire is licensed under either the [MIT licence](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE), at your
option. It is not affiliated with Microsoft, Google, VB-Audio or the makers of the other tools named here. See
[third-party notices](THIRD_PARTY_NOTICES.md) and the [list of Rust crates and their licences](docs/THIRD_PARTY_LICENSES.md).
Nothing here is legal advice.

I used AI to help develop Crosswire.

Created in [T3 Code](https://t3.codes).
