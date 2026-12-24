# AGENTS.md

Instructions for coding agents working in this repository.
People should start with [README.md](README.md) and [CONTRIBUTING.md](CONTRIBUTING.md); this file repeats their rules in
the form an agent needs and links to them for detail.

## Rules that are not negotiable

From [docs/RULES.md](docs/RULES.md):

- **Local and private.** No cloud, account, relay, STUN/TURN, or telemetry. The one call to the internet is
  the PC app's update check (`release.rs`): no identifier, no download, and one switch turns it off. Nothing is accepted
  from a peer before pairing (PIN or phone code). No personal details (user names in paths, computer names, real IP addresses,
  pairing codes, e-mail addresses, camera pictures) in committed files; tests and screenshots use invented ones
  (`STUDIO-PC`, `192.168.0.10`, `ABCDEFGHIJKLMNOP`).
- **No secrets in the repository.** Signing keys and passwords come from GitHub secrets and the environment. Never
  print, log or commit them. `scripts/check-rules.py` fails the build on keys, keystores, binaries and personal paths.
- **Names in shared namespaces carry `KeyErrorFinn`** (firewall rule, registry key, `%ProgramData%` folder,
  shared-memory section, Android package, app identifier). Don't rename them without a migration in
  `src-tauri/installer-hooks.nsh`.
- **It must work out of the box.** Fix problems in the app or the installer; don't tell the person to run a command.
- **Never invent** an API behaviour, GUID, registry key or wire format. Mark facts [V] verified, [I] inferred or
  [U] unknown, and say how a [V] was checked.
- **Studio-hardware design language** ([docs/ART.md](docs/ART.md)). Flat sticker-style SVG drawings, amber for the
  main action and what is selected, orange and an outgoing arrow for sending, steel blue and an incoming arrow for
  receiving, dark displays with monospace for readings, Barlow Semi Condensed for headings. No photo-like or
  painterly pictures, glows, glass effects, violet or cyan gradients, emoji icons or tracked capitals
  (docs/DOS-AND-DONTS.md).
- Don't commit agent or editor configuration that runs commands (hooks, tasks that run when a folder opens).
- Don't edit `.github/workflows/` as part of a feature change.
- Don't commit, push, tag or open pull requests unless the person asked you to.
- Don't credit yourself or any other tool in commits, pull requests, release notes or files: no co-author lines and no
  "generated with" footers. The README says once that AI helped.

## Repo map

```
crates/crosswire-core/    All logic (no UI)
  src/audio*, codec.rs    WASAPI capture/playback (loopback, mic, devices) and Opus
  src/camera.rs, video.rs Media Foundation capture, H.264 (OpenH264), frame handling
  src/jitter.rs           Adaptive playout buffer with drift resampling
  src/wire.rs             PC pairing: SPAKE2 key exchange, ChaCha20-Poly1305 control channel
  src/phone.rs            Phone pairing: WebSocket + HMAC-SHA256 with the QR code's pairing code
  src/transport.rs        WebRTC (str0m), host candidates only
  src/phone_rate.rs       How much video a phone may send, worked out from its packets
  src/discovery.rs        mDNS (_crosswire._tcp)
  src/session/            Orchestration: listen, connect, pairing, media, control, stats (module table in mod.rs)
  src/vcam.rs, firewall.rs  Virtual camera registration/feed, Windows Firewall rule helper
  src/release.rs          The update check: asks GitHub for the newest version number
  src/service.rs, elevate.rs  Background service; starting programs as administrator, by full path only
  examples/cli.rs         Headless client used by tests and VMs
  tests/e2e.rs            End-to-end session tests with synthetic tones
crates/crosswire-vcam/    COM DLL loaded by Windows' Frame Server (MFCreateVirtualCamera)
src-tauri/                Tauri 2 app: thin command layer over crosswire-core (module table in main.rs), installer
                          config and hooks
ui/                       PC interface: plain HTML/CSS/JS, no build step
phone-web/                Phone page (HTML/JS/CSS), bundled into the Android app as assets
android/                  Kotlin shell: permissions, QR scanner, foreground service
site/                     The website (GitHub Pages): one page and the privacy policy, no scripts; docs/workflows/website.md
scripts/                  Installer/APK builds, VM deploy, app and phone tests, release notes, charts, check-rules.py,
                          check-csp.py
docs/                     RULES, DOS-AND-DONTS, ARCHITECTURE, DEPENDENCY_REVIEW, workflows/, releases/
```

## Commands

```powershell
# repository root
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python scripts/check-rules.py
python scripts/check-csp.py             # the pages' security policies

cargo run -p crosswire                  # the PC app
.\scripts\build-installer.ps1           # NSIS installer under target\release\bundle\nsis
.\scripts\build-android.ps1             # debug APK
# the built app's page under its real security policy (quit Crosswire first)
npx --yes "@tauri-apps/cli@2" build --no-bundle --config src-tauri/smoke.conf.json
node scripts/smoke-app.mjs target\release\crosswire.exe
cd android; .\gradlew.bat :app:assembleDebug :app:lintDebug

# phone page against the real PC code (Edge with fake devices)
cargo build --release -p crosswire-core --example cli
node scripts/test-phone-stress.mjs target\release\examples\cli.exe phone-web $env:TEMP\phone-stress "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
```

`cmake` must be on `PATH` (libopus is built from source); see `docs/cargo-config.example.toml`. Tests use synthetic
tones and files; say so if you couldn't run something that needs real hardware, a VM or a phone.

## Conventions

- Rust at 120 columns (`rustfmt.toml`); clippy clean with warnings denied. The interface has no build step: match the
  style of the file you edit.
- Comments say why, in plain sentences, and match the density of the surrounding code.
- A change to the wire format or pairing touches both ends (PC, phone page) and the tests in the same pull request.
- Sent and received streams use different colours in the interface; keep that wherever direction shows.
- Windows is the only supported desktop platform. Keep Windows-specific code behind the modules that already hold it.
- The interface resizes: check a narrow window (about 420 px) and a wide one; the phone page at about 360 px.
- Screenshots live in `assets/screenshots/` with provenance in its README; capture them with invented names and
  addresses.

## Before you finish

Run the commands above, update the docs a change affects (README, `docs/`), add a line under **Unreleased** in
`CHANGELOG.md`, and describe in the pull request what you tested and on what, or that only unit tests ran.

For releases, follow [docs/workflows/release.md](docs/workflows/release.md). Write the GitHub release description in the
layout from [docs/workflows/release-description.md](docs/workflows/release-description.md).
