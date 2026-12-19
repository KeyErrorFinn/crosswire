# Crosswire (formerly Multi-PC Communications Streamer): Research & Plan

Date: 2026-12-18. Target stack: Tauri 2 (Rust core + web UI), fully local (no hosted server).

Evidence labels used below:
- **[verified]**: read in a primary source during this research (URL given).
- **[reported]**: forum or third-party material; treat as a lead, not a fact.
- **[my knowledge]**: background knowledge I did not re-check. Verify before depending on it.

---

## 1. Verdict

| Question | Answer |
|---|---|
| Is it possible? | **Yes.** Every piece has a known mechanism. |
| Can it stay 100% local, with no hosted server? | **Yes.** Discovery, signaling, and media can all run LAN-direct. The only "outside" dependency is optional (app updates). |
| What is the hard part? | **Not networking. Making the remote PC *see* a mic and a webcam.** Windows has no user-mode API for a virtual microphone, so a mic needs an audio driver (signing and licensing problem). A virtual webcam is easy on Windows 11 and harder on Windows 10. |
| Is Tauri 2 a good fit? | **Yes for the desktop app and UI**, with a caveat: the native parts (audio driver, camera DLL, WASAPI, Media Foundation) live outside the web layer. Tauri mobile can host the phone client, with caveats for iOS and background capture. |

Feasibility by feature:

| Feature | Needs a driver? | Difficulty | Notes |
|---|---|---|---|
| **Headphones** (consumer PC audio goes to host's headphones) | **No.** WASAPI loopback capture needs no driver. | Low | Ship first. |
| **Webcam** (host camera shows up as a camera on the consumer) | **No driver**, but a user-mode COM DLL registered in HKLM (admin install). Windows 11 only. | Medium | Windows 10 needs a DirectShow filter. |
| **Microphone** (host mic shows up as a mic on the consumer) | **Yes**: a virtual audio endpoint driver. | **High** (signing, licensing) | Best de-risked by reusing an existing signed driver. |
| **Phone as mic/camera/headphones** | No PC driver. Phone needs a client app. | Medium (Android), harder (iOS) | Optional, as you said. |

---

## 2. Terminology

- **Host**: the PC that has the real hardware (headphones, mic, webcam), or the phone.
- **Consumer**: the PC or VM that wants to *use* those devices. It needs virtual devices.
- Direction per feature:
  - **Mic**: host mic → consumer virtual mic.
  - **Webcam**: host cam → consumer virtual camera.
  - **Headphones**: consumer audio output → host's real headphones. (It runs "backwards" compared to the mic.)
- One binary, with each machine acting as host, consumer, or both.

---

## 3. Research findings

### 3.1 Virtual webcam on Windows

- **Windows 11 (build 22000+) has a supported, driver-free path: `MFCreateVirtualCamera`.** Microsoft describes it as a refresh of CustomMediaSource that lets ISVs ship cameras *without a driver package*, and recommends it for new development on Windows 11+. [verified: [MFCreateVirtualCamera](https://learn.microsoft.com/en-us/windows/win32/api/mfvirtualcamera/nf-mfvirtualcamera-mfcreatevirtualcamera), [IMFVirtualCamera](https://learn.microsoft.com/en-us/windows/win32/api/mfvirtualcamera/nn-mfvirtualcamera-imfvirtualcamera)]
- **How it works.** You write a COM *media source* DLL. Windows **Frame Server** loads it. A small host app calls `MFCreateVirtualCamera(...)` and `Start()`. At least four processes load your DLL (host app, Frame Server, Frame Server Monitor, each reader app), so frames must come from IPC (shared memory or a named pipe), not from in-process state. [verified: [VCamSample](https://github.com/smourier/VCamSample)]
- **Install requirements.** The DLL must be registered in **HKLM** (not HKCU) with admin rights. Frame Server runs as Local Service and must be able to read the DLL, so it can't live under `C:\Users\<you>\...`. `AllUsers` cameras need admin. [verified: VCamSample README]
- **Compatibility risk.** The sample's author reports the camera shows in Teams' *preview* but is "not rendered to the communicating party" (cause unknown). It works in the Windows Camera app and in browser ImageCapture. [verified: VCamSample README] OBS forum reports mix success and failure across Teams/Zoom/WebEx, and note some apps need physical-camera drivers. [reported]
  **This must be tested in Chrome, Edge, Teams, Zoom, Discord, and OBS before committing.**
- **Language.** The reference sample is C++ (there is a .NET port). No Rust example found. A Rust implementation via the `windows` crate is plausible but unproven. Pragmatic plan: write the small media-source DLL in C++ (or C++/WinRT), keep everything else in Rust.
- **Windows 10.** The API needs build 22000, so Windows 10 would need a **DirectShow filter** (candidates: [softcam](https://github.com/tshino/softcam), [AkVirtualCamera](https://github.com/webcamoid/akvirtualcamera), [Unity Capture](https://github.com/schellingb/UnityCapture)). Check licenses (AkVirtualCamera is reported as GPL-3.0 [reported]). Windows 10 mainstream support has ended [my knowledge], so I recommend **Windows 11-only for v1**.
- **Existing phone-camera feature.** Windows 11 already has "use mobile device as camera" via the Link to Windows app (Android 10+, no iPhone). It works on a physical Windows 11 PC only and does nothing for mic, headphones, or VMs. [verified: [Microsoft support](https://support.microsoft.com/windows/apps/phonelink/use-your-mobile-device-s-camera)]

### 3.2 Virtual microphone / speaker on Windows

- **Windows has no user-mode API to create an audio endpoint.** A virtual mic requires a (WDM/ACX) audio driver. [my knowledge, consistent with all sample sources found]
- **Options, from least to most work:**
  1. **Bundle an existing open-source signed driver: [VirtualDrivers/Virtual-Audio-Driver](https://github.com/VirtualDrivers/Virtual-Audio-Driver).** [verified: GitHub README and releases]
     - MIT license for original code (the Microsoft SysVAD base code is MS-PL).
     - Release 25.7.14 is marked "Signed", with signing by SignPath Foundation. The README still says "requires test signing", but credits a production-signed build. The README is likely stale.
     - Creates **one virtual speaker and one virtual mic**. Windows 10 1903+ and Windows 11. x64 tested, ARM64 supported.
     - **Unknown and critical:** the public build documents *no* cable/loopback, IPC, or API. The README says named-pipe and shared-memory routing is offered only via a paid custom build, and that the project "attempts to implement full microphone routing". **We don't yet know how to push audio into the virtual mic.** Spike S1 answers this.
     - Last release is about 17 months old, with 23 open issues. Treat as a seed to fork, not a dependency to trust.
  2. **Fork SysVAD or Virtual-Audio-Driver and add a shared-memory ring buffer.** SysVAD is Microsoft's reference virtual audio driver, with speakers, mic arrays and APO samples. Its HLK notes say it "simulates capture and loopback by generating a tone", so it needs real work to become a usable pipe. [verified: [SysVAD sample](https://learn.microsoft.com/en-us/samples/microsoft/windows-driver-samples/sysvad-virtual-audio-device-driver-sample)] Requires WDK, C/C++, and driver debugging skills.
  3. **Use VB-Audio's VB-Cable** as a user-installed prerequisite ("bring your own cable"). See 3.2a below. **This is the chosen path for the personal-use phase.**
  4. **[Scream](https://github.com/duncanthrax/scream)** is MS-PL and a virtual *speaker* that sends PCM over UDP. It has no mic. Useful as a design reference. Its wire format is a 5-byte header plus up to 1152 bytes of PCM per UDP packet. [verified]
- **Signing (the real cost for shipping your own driver).** Microsoft requires an **EV certificate** and a Partner Center hardware-dashboard account to submit drivers. Attestation signing is documented as a no-HLK path but the result is "not Windows Certified" and can't go to Windows Update; retail via Windows Update needs WHCP/HLK. [verified: [attestation](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation), [signing requirements](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs)]
  - A community answer says Azure Trusted Signing can't currently substitute for the EV certificate for driver submission. [reported, April 2026]
  - Attestation-signed drivers loading on normal retail Windows 10/11 machines is how small vendors ship [my knowledge]. The Microsoft pages I read didn't state this outright.
  - Without signing, users must enable **test-signing mode** (and typically disable Secure Boot). Fine for a private or VM-only tool, unacceptable for general release. [verified for SysVAD instructions, partially]
  - EV certificates cost several hundred dollars a year [my knowledge].
- **Headphones need no driver.** [WASAPI loopback](https://learn.microsoft.com/en-us/windows/win32/coreaudio/loopback-recording) captures what a render device is playing, and **per-process loopback** (`ActivateAudioInterfaceAsync` with `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`) can include or exclude a process tree. Microsoft's sample is C++. Doc build-number minimums conflict (20348 vs 20438), so target Windows 11. [verified: [process loopback params](https://learn.microsoft.com/en-us/windows/win32/api/audioclientactivationparams/ns-audioclientactivationparams-audioclient_process_loopback_params), [ActivateAudioInterfaceAsync](https://learn.microsoft.com/en-us/windows/win32/api/mmdeviceapi/nf-mmdeviceapi-activateaudiointerfaceasync)]
  - Caveat: capturing the consumer's *default output* keeps the consumer's own speakers playing. Per-process capture or a dedicated virtual speaker (from the driver above) fixes that.

### 3.2a Reusing VB-Audio drivers (Voicemeeter Banana vs VB-Cable)

Question asked: can we latch onto Voicemeeter Banana's drivers without installing its app?

- **Voicemeeter's driver is not a standalone component.** VB-Audio describes Voicemeeter Banana as a mixer *application* "endowed with" a virtual audio device. The engine that moves audio between its virtual devices lives in the app, and the driver is installed by the app's installer. [verified: [Voicemeeter Banana page](https://vb-audio.com/Voicemeeter/banana.htm), partial] I found no documentation of the VAIO devices working with the app closed. Based on how the engine is described (app starts/restarts the audio engine, app owns the master clock), I expect they do **not**, but I did not test it. [my inference]
- **Extracting only the driver would be a bad idea:** it is unsupported, the driver package is signed for their installer's use, and it would breach their terms. The VAIO driver extension is also gated by a paid/donationware activation code. [reported: [VB-Audio shop](https://shop.vb-audio.com/en/misc/38-vaios-extension.html)]
- **The Voicemeeter Remote API doesn't help either.** It is free for commercial use since March 2021, but needs Voicemeeter installed *and running*, and its docs say the Voicemeeter licence itself is separate and must be paid for professional/commercial distribution. [verified: [Remote API PDF](https://download.vb-audio.com/Download_CABLE/VoicemeeterRemoteAPI.pdf)]
- **The right VB-Audio product for us is VB-Cable.** It is a plain pair of devices ("CABLE Input" render endpoint → "CABLE Output" capture endpoint). Anything our app plays into CABLE Input appears as a microphone on CABLE Output. No VB-Audio app has to run, and no VB-Audio code is linked into ours. [my knowledge of how VB-Cable works; product page: [VB-Cable](https://vb-audio.com/Cable/)]
- **Licensing for VB-Cable.** Donationware for end users. For distributing it *inside* another product, VB-Audio requires a licence/invoice, and professional distribution to users who can't see or pay for it must be paid. Contact them for bundling. [verified: [VB-Audio licensing](https://vb-audio.com/Services/licensing.htm)]
  - **"Bring your own cable" avoids bundling:** our app detects VB-Cable, links the user to the official download, and uses it. We ship none of their files. This is common practice but I'm not a lawyer; ask VB-Audio if you ever sell the app. [my knowledge]
- **Costs/limits:** the free version offers a single cable. Device names are fixed ("CABLE Output (VB-Audio Virtual Cable)"). Extra cables are paid products. Expect a few ms of added buffering.

**Decision:** implement the mic against a `VirtualMicBackend` abstraction.
1. Backend A, **VB-Cable** (personal use, immediate).
2. Backend B, **own driver** (fork of Virtual-Audio-Driver or SysVAD plus a shared-memory ring buffer), only if/when you release and don't want the VB-Cable dependency. Honest effort: a fork is weeks of driver work plus EV certificate and Partner Center onboarding. It is the single hardest item in the project, so it comes last and is optional.

### 3.3 "Purely local, no hosted server": confirmed possible

- **ICE host candidates are enough on a LAN.** A W3C thread notes that on a LAN, host candidates alone can establish the connection with no STUN/TURN. [verified: [W3C archive](https://lists.w3.org/Archives/Public/public-webrtc-logs/2018Aug/0002.html)]
- **Signaling needs no server.** Peers can exchange offer/answer *directly*: one peer listens on a port (found via mDNS, typed IP, or QR code), the other connects and POSTs/WebSockets its SDP. A QR-only flow also works fully offline.
- **mDNS pitfall.** Browsers hide local IPs behind random `.local` names. A non-browser peer may fail to resolve them (reported with Firefox → aiortc). [verified: [Mozilla bug 1691189](https://bugzilla.mozilla.org/show_bug.cgi?id=1691189)] Chromium returns real IPs when the page holds camera/mic permission, but Google recommends against relying on this, and I found nothing confirming WebView behavior. [reported: [discuss-webrtc](https://groups.google.com/g/discuss-webrtc/c/6stQXi72BEU)] **Mitigation:** the host adds the phone's address from the signaling socket's remote IP as a remote candidate. Test it (spike S3).
- **Real-world blockers (not software):**
  - Wi-Fi AP/client isolation, guest networks, and VLANs.
  - Windows network profile set to *Public* (blocks inbound and mDNS).
  - **VM networking:** NAT vSwitches (Hyper-V Default Switch, VirtualBox NAT) often drop multicast, so mDNS discovery fails across them. Support manual IP and QR pairing, and recommend bridged or host-only adapters.
  - VPN adapters causing the wrong interface to be advertised.
- **Optional online touchpoint:** the Tauri updater needs an update manifest URL. It is not part of streaming, so ship it disabled or point it at a static file.

### 3.4 Transport options

| Option | Pros | Cons |
|---|---|---|
| **WebRTC everywhere** (Rust peer on desktop, browser engine on phone) | Phone side is free (WebView has a full stack). DTLS-SRTP encryption, RTCP, congestion control, standard Opus/H.264 negotiation. | The Rust side must supply capture, encode, and decode. Browser/WebView codec quirks. |
| **Custom UDP/QUIC + Opus** | Lowest latency and complete control. | Browsers can't send raw UDP, so the phone needs a native app. You write the jitter buffer, drift control, and encryption yourself. |
| **WebSocket/MJPEG** | Trivial. | Too heavy for video on Wi-Fi, TCP head-of-line blocking hurts audio. |

**Recommendation: WebRTC as the single protocol.** The Rust side is [str0m](https://github.com/algesten/str0m) (sans-IO, MIT/Apache-2.0, Opus/H.264/VP8/VP9 at frame level, DTLS-SRTP, you supply host candidates, TURN unsupported by design). The phone side uses its WebView's native `RTCPeerConnection`. [verified: str0m README]
- **Risks:** str0m notes peer-to-peer "has received less testing" (it was built for SFU use); it has no capture/encode/decode; mobile targets are "compiled" but not "tested". [verified] Fallback: [webrtc-rs](https://github.com/webrtc-rs/webrtc) (v0.21.x, pre-1.0, breaking changes possible [verified]).
- **Avoid** LiveKit's `libwebrtc` crate for this: heavy build, aimed at LiveKit servers. [verified: rust-sdks README listing]
- Spike S3 decides: if str0m↔Chrome/WebView P2P is flaky, fall back to webrtc-rs.

### 3.5 Audio engineering notes

- **Codec:** Opus, 48 kHz, 10 ms frames (5 ms or 2.5 ms are possible with low-delay mode) [my knowledge]. Use voice mode for mic, music mode for headphones. Opus has built-in packet-loss concealment and FEC [my knowledge].
- **Capture/render:** WASAPI event-driven shared mode. `IAudioClient3` allows small (~3–10 ms) buffers on supported hardware [my knowledge].
- **Clock drift:** sender and receiver sound cards run on different clocks. Without correction, a small jitter buffer will eventually underrun or overrun. Standard fix is adaptive resampling driven by buffer fill level. [verified: AES paper summary, [NetEq design](https://chromium.googlesource.com/external/webrtc/+/master/modules/audio_coding/neteq/g3doc/index.md) accounts for drift]
- **Realistic targets** [my estimate, to be measured]: ~30–60 ms end-to-end on wired LAN, ~50–120 ms on Wi-Fi.
- **Echo:** if the consumer plays headphone audio and the host mic is open in the same room, you need AEC. WebRTC's audio processing provides it when the browser engine owns the mic. A pure-Rust path would need `webrtc-audio-processing` or similar.
- **A/V sync:** with mic and camera together, carry RTP timestamps and RTCP sender reports so video can be delayed to match audio.

### 3.6 Video engineering notes

- Capture with Media Foundation (the `nokhwa` crate wraps it, or call MF via the `windows` crate). Cameras usually offer NV12, YUY2, or MJPEG.
- **Encode H.264**, using the Media Foundation H.264 encoder (hardware where available) or openh264. 1080p30 is roughly 4–8 Mbps [my estimate]. MJPEG would be 5–10× heavier, which is fine on gigabit Ethernet but not on Wi-Fi.
- Receiver decodes, converts to NV12/RGB32, and writes into shared memory read by the virtual-camera DLL.
- Virtual-camera frame format must be fixed per session (resolution/fps), with scaling in the receiver app.

### 3.7 Tauri 2 specifics

- Tauri 2 is stable with iOS/Android support. Official mobile plugins exist for NFC, barcode scanner, biometric, haptics, geolocation, and native plugins can be written in Swift (iOS) and Kotlin (Android). [verified: [Tauri 2.0 RC post](https://v2.tauri.app/blog/tauri-2-0-0-release-candidate/)] Mobile is newer than desktop. No official background-audio plugin was found, so expect a custom plugin.
- **Camera/mic permission handling in the webview:**
  - wry 0.56.0 (2026-07-30) added `WebViewBuilder::with_permission_handler(|PermissionKind| -> PermissionResponse)`, covering WebView2 (all 12 permission kinds), WKWebView, WebKitGTK, and an Android JNI bridge. [verified: [wry 0.56.0 notes](https://v2.tauri.app/release/wry/v0.56.0/), [docs.rs](https://docs.rs/wry/latest/wry/struct.WebViewBuilder.html)]
  - `tauri-runtime-wry` 2.12.0 (2026-09-26) exposes this through Tauri. Exact Tauri builder method name **not confirmed**: check docs.rs for `tauri` 2.12+. [verified release note]
  - **Android:** manifest permissions (`CAMERA`, `RECORD_AUDIO`, `MODIFY_AUDIO_SETTINGS`) are the maintainer's answer; one 2026 write-up on Tauri 2.10.3 also needed a `MainActivity` `onPermissionRequest` hook. May be unnecessary on newer wry. [verified: [discussion #12732](https://github.com/orgs/tauri-apps/discussions/12732); partly third-party]
  - **iOS:** `Info.plist` usage descriptions. Works in the simulator per the thread. [verified]
  - **Linux:** WebRTC in WebKitGTK reportedly worked only under X11, not Wayland. [reported: [tauri discussion #8426](https://github.com/tauri-apps/tauri/discussions/8426)]
- **Design consequence:** do capture and encode in **Rust** wherever possible (WASAPI/MF), and use the webview only for UI. On the *phone*, let the webview own capture and WebRTC, which avoids writing Kotlin/Swift media code at first.

### 3.8 Phone as mic / webcam / headphones

| Approach | Verdict |
|---|---|
| **Browser only** (phone opens `https://<pc-ip>:port`) | `getUserMedia` needs a secure context. `localhost` is exempt but a LAN IP isn't. Self-signed certs are inconsistent across browsers, and a trusted local CA must be installed on every phone. [verified/reported: [Medium](https://medium.com/corollarium/secure-context-for-webservers-on-lans-a-hack-306af30f74c2), [Mozilla bug 1410365](https://bugzilla.mozilla.org/show_bug.cgi?id=1410365)] Useful as a *quick-try* fallback only. |
| **Tauri mobile app (Android)** | **Recommended.** The app's webview origin counts as secure, so `getUserMedia` works with proper permissions. No cert hassle, and sideloading an APK is free [my knowledge]. Needs a foreground service for capture with the screen off [my knowledge]. |
| **Tauri mobile app (iOS)** | **Harder.** Multiple WebKit/Apple forum reports say WKWebView mic/camera capture is muted when the app is backgrounded or the screen is locked, with unreliable workarounds (background audio mode, native `AVAudioSession`). [reported: [WebKit 233419](https://bugs.webkit.org/show_bug.cgi?id=233419), [Apple forums](https://developer.apple.com/forums/thread/727009)] Probably needs a native Swift capture plugin. Apple developer account costs apply [my knowledge]. |
| **Native tools** | scrcpy 2.x does Android audio forwarding (Android 11+) and camera mirroring (Android 12+), with a V4L2 webcam sink on Linux only. [verified/reported: [scrcpy audio docs](https://www.GitHub.com/Genymobile/scrcpy/blob/master/doc/audio.md)] Not a solution for Windows virtual devices. |
| **Existing apps** (DroidCam, Iriun, Camo) | They work as client + PC driver pairs, with Windows virtual camera drivers. [reported] Useful competitive references. |

**Phone headphones** (consumer audio plays on the phone and its Bluetooth headset): same WebRTC downstream path, nothing extra.

### 3.9 VMs: alternatives worth knowing before building

- **Hyper-V Enhanced Session Mode** (RDP over VMBus) redirects audio out by default and mic in if you enable it in the Remote Audio settings. Webcam redirection is **not confirmed** by Microsoft docs I found. [verified: [Enhanced session mode](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/enhanced-session-mode); forum reports of failures]
- **VirtualBox / VMware** have their own mic and webcam passthrough features [my knowledge, not researched].
- These cover "host PC → VM on the same machine" without custom software. The custom app earns its place for **physically separate PCs, phones, and a uniform experience**.

### 3.10 Other OS consumers (later)

- **Linux consumer:** PipeWire can host virtual source nodes, and v4l2loopback is the older route. A 2026 article says PipeWire is replacing v4l2loopback, but there are reports of PipeWire 1.6.x breakage. [reported: [Ideas on Board](https://ideasonboard.com/news/pipewire-is-the-new-v4l2loopback), [LKML](https://lkml.iu.edu/hypermail/linux/kernel/2602.0/00337.html)]
- **macOS consumer:** needs a CoreMediaIO camera system extension and a virtual audio driver (BlackHole-style). Not researched. [my knowledge]
- Defer both until Windows works.

---

## 4. Architecture

```
┌──────────── HOST (real devices) ────────────┐        ┌───────── CONSUMER (PC/VM) ─────────┐
│ Tauri app                                   │        │ Tauri app                           │
│  UI (web) ── Tauri IPC ── Rust core         │        │  UI (web) ── Rust core              │
│   capture: WASAPI mic / MF webcam           │  LAN   │   WebRTC (str0m)                    │
│   render:  WASAPI → headphones              │◄══════►│   decode → shared mem               │
│   Opus / H.264 encode, WebRTC (str0m)       │ direct │                                     │
│   mDNS advertise, pairing                   │ (no    │  ┌─ virtual audio driver (mic/spk)  │
└─────────────────────────────────────────────┘ server)│  └─ vcam media-source DLL (Frame    │
                                                        │      Server) ← shared memory        │
        PHONE (Tauri mobile / WebView)                  └─────────────────────────────────────┘
         getUserMedia + RTCPeerConnection ◄═══ same WebRTC protocol ═══►
```

Components:
1. **Rust workspace:** `core` (sessions, protocol, pairing), `discovery` (mDNS + manual/QR), `transport` (str0m), `audio_win` (WASAPI), `video_win` (Media Foundation), `vdev_audio` (driver IPC), `vdev_cam` (shared-memory writer).
2. **`crosswire_vcam.dll`:** C++ COM media source for Frame Server, reading frames from shared memory.
3. **Audio driver package:** forked virtual audio driver plus an installer.
4. **Installer** (NSIS/WiX): admin install of the driver and camera DLL (HKLM registration), firewall rule for the app's listening port, and a clean uninstall.
5. **Web UI:** device list, pairing, status, latency meter, per-device toggles.
6. **Mobile client:** Tauri mobile build with a minimal capture-and-stream UI.

**Pairing and security (important):** an open LAN service that serves your mic and camera is dangerous.
- Pair with a **6-digit PIN or QR code** that carries the host's certificate fingerprint and a one-time secret.
- Run signaling over TLS pinned to that fingerprint, or use a PAKE (SPAKE2 or a Noise handshake) derived from the PIN. Then **verify the DTLS fingerprint in the SDP** through that authenticated channel.
- Store paired peers. Ask for explicit consent per device class. Show an "in use" indicator for mic and camera on the host.

---

## 5. Plan: phases and spikes

### Phase 0: de-risking spikes (about 1–2 weeks each, mostly parallel)
| ID | Question | Pass criteria |
|---|---|---|
| **S1** | Can the existing Virtual-Audio-Driver be used as a mic pipe? | In a Win11 VM: install the 25.7.14 driver, find out whether audio played to its speaker appears on its mic (cable behavior). If not, locate where to add a shared-memory ring buffer. Measure latency. |
| **S2** | Does an MF virtual camera work in the apps you care about? | Build VCamSample-style DLL, feed a test pattern via shared memory, verify it is visible **to the remote party** in Chrome (Meet), Teams, Zoom, Discord, OBS. |
| **S3** | Does str0m interoperate P2P with Chrome and an Android WebView over LAN with host candidates only? | Opus audio and H.264 video both directions, no STUN, including the mDNS-candidate case. Fallback test with webrtc-rs. |
| **S4** | Tauri 2 Android: `getUserMedia` for mic+camera, and capture with screen off. | Works with manifest permissions, `with_permission_handler`, and a foreground service. |
| **S5** | Does discovery work in your actual VM setups? | mDNS across Hyper-V/VMware/VirtualBox networks. Document which modes need manual IP or QR. |

**Go/no-go after Phase 0:** if S1 fails, plan a custom driver (needs EV certificate and Partner Center, or test-signing for private use). If S2 fails in a must-have app, plan a DirectShow-filter fallback.

### Phase 1: headphones (no driver): **IMPLEMENTED 2026-12-18**
Discovery, pairing, WebRTC session, consumer-side WASAPI loopback → Opus → host render. Latency and drift tuning. Basic UI. **Ships a working product with zero drivers.**

Built and verified (details in the README):
- str0m confirmed viable for peer-to-peer on Windows (`wincrypto` backend, no cmake/NASM needed for it); two in-process peers and two separate processes connect with host candidates only and transfer audio with 0 loss on loopback/LAN.
- End-to-end: tone → Opus → DTLS-SRTP → jitter/playout → WAV analysed: clean 1 kHz, no dropouts, 0 underruns, buffer holds at 20–30 ms.
- Real hardware: WASAPI loopback captured a real beep on the default device and it arrived intact at the player.
- GUI driven through WebView2 remote debugging: PIN shown, peer paired, UI reached "Streaming" with live stats, returned to "Stopped" when the peer left.
- Wrong-PIN handling: decrypt failure → clear error; 5 failures lock the listener.

Not yet verified (needs your setup):
- A real second PC and the Hyper-V VM (NAT/mDNS behaviour, firewall prompt, Wi-Fi jitter).
- Acoustic end-to-end latency (the buffer target is 30 ms; capture/render device periods add more). Measure with a click-track loopback before tuning.
- Default-output capture also keeps playing locally on the sender; per-app capture (process loopback) is a planned refinement.
- Reconnect-on-drop and device hot-unplug handling (currently the session ends with an error).

### Phase 2: microphone: **IMPLEMENTED 2026-12-18** (needs your VB-Cable test)
Built: multi-stream sessions (protocol v2): each side declares `{system audio, microphone} x {send, play}`; streams with opposite roles run, one WebRTC m-line each, with per-stream Opus profile (music 128 kbps / voice 48 kbps), decoder, playout buffer and stats. UI has per-stream Off/Send/Play + device pickers, host/VM presets, "CABLE Input" preselect, and a no-microphone / no-output pre-check.
Verified: an in-process test runs system audio (connector to listener, 1 kHz) and microphone (listener to connector, 2 kHz) simultaneously on one pairing and checks each recording contains only its own tone; mismatched roles give a clear error; GUI regression passes.
Not yet verified: real microphone capture and the VB-Cable path inside the VM (install VB-Cable there, play the mic into "CABLE Input", pick "CABLE Output" as the mic in an app); acoustic latency; echo/AEC when the same PC both plays and records (use headphones).

Original plan: Host WASAPI capture → Opus → consumer decode → **write to VB-Cable's "CABLE Input"** via WASAPI render → apps use "CABLE Output" as their mic. Setup wizard detects and guides installing VB-Cable. Optional AEC.
Later, only if releasing without the VB-Cable dependency (Phase 5): fork and sign our own audio driver behind the same `VirtualMicBackend` interface.

### Phase 3: webcam: **PARTLY IMPLEMENTED 2026-12-19** (streaming done, virtual camera still to do)
Done and verified: Media Foundation capture (NV12; StreamCam at 720p30/60 and 1080p), H.264 via OpenH264 (software, built from source, no nasm), a third `Camera` stream in the same session (protocol v3, video m-line, 90 kHz RTP, keyframe on connect / on request / every 2 s), in-app JPEG preview on the playing side. Verified by an end-to-end test (H.264 video one way with audio the other way, correct size, chroma planes and luma), by a real StreamCam -> WebRTC -> decoder run (1280x720, ~20 fps in a debug build, 0 lost) and by driving the real window.
Virtual camera, built (`crates/crosswire-vcam`: Rust COM DLL implementing `IMFMediaSourceEx` plus one stream; frames arrive through a shared-memory section that every process hosting the DLL reads (an earlier named-pipe version only reached one of them, so apps saw the grey "no signal" picture); the app registers the camera with `MFCreateVirtualCamera`, session lifetime, current user). Verified here without admin: the DLL loaded in-process and read through a Media Foundation source reader serves a "no signal" picture, then frames fed through the real section with correct luma/chroma at ~30 fps. NOT yet verified: registration through Windows itself (needs the one-time admin `install-vcam.ps1`) and selecting the camera in a real app (Teams/Zoom/Chrome/OBS) inside the VM.
Not attempted yet: A/V sync; Windows 10 (DirectShow fallback).

Original plan:
MF capture → H.264 → consumer decode → shared memory → `crosswire_vcam.dll`. Resolution/fps negotiation. A/V sync with mic.

### Phase 4: phone (Android): **IMPLEMENTED 2026-12-19**
Built differently from the first idea (Tauri mobile): a plain Android app (`android/`, Kotlin) that is only a shell around a web page (`phone-web/`), because the phone's WebView already has everything media needs (`getUserMedia`, `RTCPeerConnection`, Opus, H.264). The page speaks the same negotiation as the PCs (`wire::Message`) but over a WebSocket, because a WebView cannot open the PCs' raw TCP + SPAKE2 channel. Each message is HMAC-SHA256-authenticated with a random 80-bit pairing code (shown as a QR code on the PC), including the DTLS fingerprints in the SDP; wrong codes are limited to 5 tries (`crates/crosswire-core/src/phone.rs`). Android's `.local` mDNS ICE candidates are rewritten to the phone's real address on the PC. The PC accepts any Opus packet size (browsers send 20 ms).
Verified: the real page in Edge with fake devices, and the APK in the Android emulator, against the real PC code (pairing, wrong code, no-match message, phone mic -> PC, phone camera H.264 -> PC, PC sound -> phone, multi-address fallback, foreground service type mic|camera|media). Scripts: `scripts/test-phone-page.mjs`, `scripts/test-phone-stress.mjs` (4 connect/stop cycles against one listener, each checked for mic + camera at the PC), `scripts/test-android-emulator.mjs`.
Known limits: WebView suspends the camera when the app is in the background (mic and PC sound keep running via the foreground service); a camera that runs with the screen off would need a native CameraX pipeline. Not tested on a physical phone. iOS is out of scope.

### Phase 5: hardening and distribution: **MOSTLY IMPLEMENTED 2026-12-19**
Done: installer (NSIS: app, virtual camera, firewall rule), firewall self-check/repair, automatic reconnect (listener keeps the PIN and waits again; connector redials with back-off for ~2 minutes; an intentional Stop/Bye ends the session), audio device recovery (unplugged devices retried every second with silence meanwhile; the Windows default device is followed), remembered UI settings, diagnostics (virtual camera status in the app log, `vcam.log`).
Not done: A/V sync, Windows 10 virtual camera (DirectShow), code signing, auto-update, multi-peer, optional own audio driver (instead of VB-Cable), latency measurement beyond the stats shown.

---

## 6. Risks (ranked)

1. **Driver signing/licensing for the virtual mic.** Mitigation: reuse signed MIT driver, forked if needed; private-use fallback is test-signing.
2. **MF virtual camera app compatibility** (Teams/Zoom might not transmit frames). Mitigation: spike S2, DirectShow fallback.
3. **str0m P2P maturity.** Mitigation: spike S3, webrtc-rs fallback.
4. **iOS background capture.** Mitigation: Android first, native Swift plugin.
5. **VM networking blocking discovery.** Mitigation: manual IP/QR, recommend bridged/host-only.
6. **Security exposure** of mic/camera on the LAN. Mitigation: mandatory pairing and encryption.
7. **Clock drift/latency tuning effort.** Mitigation: adaptive resampler plus a measured jitter buffer.

---

## 7. Decisions so far (from the user, 2026-12-18)

1. **OS:** Windows 11 now; Windows 10 maybe later; no Linux/macOS for now.
   - Win10 impact: mic (VB-Cable) and headphones (whole-device loopback) work; the webcam needs a DirectShow-filter backend. Keep a `VirtualCameraBackend` abstraction so Win10 is an add-on, not a rewrite.
2. **Distribution:** personal first, release later if "not too hard". Keep the signing-dependent parts (own audio driver) behind interfaces so release doesn't require a redesign.
3. **Phone:** Android only (probably permanently). iOS work is dropped from scope, which removes the biggest phone-side risk.
4. **Latency:** ≈100 ms acceptable, lower is better. Design budget: aim for **~40–70 ms mic path** on wired LAN [my estimate, measure in Phase 1]. Levers: 10 ms (or 5 ms) Opus frames, small WASAPI buffers, our own jitter buffer in Rust (str0m is sans-IO, so we control it), and on the phone `RTCRtpReceiver.jitterBufferTarget` [my knowledge, check Android WebView support].
5. **Topology:** consumer is a **Hyper-V VM** today (basic session, no audio), and it should also work **across physical computers**.
   - Consequence: the app runs *inside the guest* and talks over the network, which is exactly the design here. The basic session's lack of audio is irrelevant.
   - Hyper-V **Default Switch is NAT**: host↔guest works, but other PCs on the LAN cannot reach the guest, and mDNS typically won't cross it. For cross-computer use, put the VM on an **External (bridged) switch**, or have the guest *initiate* outbound connections to the host (outbound through NAT works). Design rule: **either side can dial; discovery has a manual-IP/QR fallback.**

---

## 8. Sources

- Microsoft: [MFCreateVirtualCamera](https://learn.microsoft.com/en-us/windows/win32/api/mfvirtualcamera/nf-mfvirtualcamera-mfcreatevirtualcamera), [IMFVirtualCamera](https://learn.microsoft.com/en-us/windows/win32/api/mfvirtualcamera/nn-mfvirtualcamera-imfvirtualcamera), [driver attestation signing](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation), [driver code-signing requirements](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs), [SysVAD sample](https://learn.microsoft.com/en-us/samples/microsoft/windows-driver-samples/sysvad-virtual-audio-device-driver-sample), [process loopback params](https://learn.microsoft.com/en-us/windows/win32/api/audioclientactivationparams/ns-audioclientactivationparams-audioclient_process_loopback_params), [Hyper-V enhanced session mode](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/enhanced-session-mode), [phone as camera](https://support.microsoft.com/windows/apps/phonelink/use-your-mobile-device-s-camera)
- Projects: [VCamSample](https://github.com/smourier/VCamSample), [Virtual-Audio-Driver](https://github.com/VirtualDrivers/Virtual-Audio-Driver), [Scream](https://github.com/duncanthrax/scream), [str0m](https://github.com/algesten/str0m), [webrtc-rs](https://github.com/webrtc-rs/webrtc), [LiveKit rust-sdks](https://github.com/livekit/rust-sdks), [scrcpy](https://github.com/Genymobile/scrcpy)
- Tauri/wry: [wry 0.56.0 release](https://v2.tauri.app/release/wry/v0.56.0/), [wry WebViewBuilder docs](https://docs.rs/wry/latest/wry/struct.WebViewBuilder.html), [Tauri 2.0 RC](https://v2.tauri.app/blog/tauri-2-0-0-release-candidate/), [Android permissions discussion](https://github.com/orgs/tauri-apps/discussions/12732)
- WebRTC/LAN: [W3C thread on host candidates](https://lists.w3.org/Archives/Public/public-webrtc-logs/2018Aug/0002.html), [Mozilla bug 1691189](https://bugzilla.mozilla.org/show_bug.cgi?id=1691189), [mDNS ICE PSA](https://groups.google.com/g/discuss-webrtc/c/6stQXi72BEU), [secure-context LAN hack](https://medium.com/corollarium/secure-context-for-webservers-on-lans-a-hack-306af30f74c2)
- iOS: [WebKit bug 233419](https://bugs.webkit.org/show_bug.cgi?id=233419), [Apple forums thread](https://developer.apple.com/forums/thread/727009)
