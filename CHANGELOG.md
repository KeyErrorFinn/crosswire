# Changelog

Notable changes, newest first. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
versions follow [Semantic Versioning](https://semver.org/). Add a line under **Unreleased** in any pull request
that changes what people see.

## Unreleased

## 0.4.0 - 2026-12-20

A redesign of both apps and a simpler way to connect.

- **An illustrated look.** Both apps get flat, sticker-style drawings in the logo's colours: tiles for the three
  set-ups, the headphones, microphone and webcam for each stream (greyed out when off), pictures for pairing and for
  nearby PCs, and a dark patch-bay photo behind the header. Amber buttons, dark displays for meters, the PIN and live
  numbers, and headings in Barlow Semi Condensed, bundled with the app ([docs/ART.md](docs/ART.md)); nothing is loaded
  from the internet.
- **Clearer set-ups.** "Main PC" and "VM or remote PC" are now **Lend my devices** and **Borrow devices**, and "Phone"
  is **Use my phone** ("My Android phone becomes this PC's mic, webcam or headphones"). Each tile shows which way each
  stream goes.
- **One choice, one button.** The "Connect to a PC", "Let a PC connect" and "My phone" tabs are gone: the connect
  panel follows the set-up (Lend my devices dials, Borrow devices waits with a PIN, Use my phone shows the QR code).
  A "connect the other way" link swaps who dials, for networks where only one direction gets through.
- **Send and Receive have arrows.** An orange arrow going out for Send and a steel-blue arrow coming in for Receive,
  on the switches, on each stream's picture and on the phone app's tiles ("To PC", "From PC").

## 0.3.0 - 2026-12-19

First public release: the first one built by CI from tagged source, with the Android app signed.

- **Renamed to Crosswire.** The project was "Multi-PC Streamer", then "Patchbay". The installer removes either
  old version, keeps the settings and replaces the old firewall rule and start-up entry.
- **Names that carry the author's name.** Everything Crosswire puts in a namespace shared with other programs now
  carries `KeyErrorFinn` (app identifier, Android package, installer publisher and registry key, firewall rule,
  start-with-Windows entry, log folder, shared-memory section), so another program called "Crosswire" cannot clash
  with it. The installer migrates the old entries.
- **A new look, with a flat design language.** Warm greys, orange for sending and steel blue for receiving, hairline
  dividers and monospace readings, on both the PC app and the phone. Less decoration, more room for the numbers.
- **A new logo, "Patch".** A patch-cable plug in charcoal and amber, used for the app, installer, tray, Android icon and
  notification. Eight concepts are kept in `assets/logo-concepts/`.
- **Phone app is signed and versioned** (`0.3.0`, version code 3). Updates install over the top; the signing key is
  kept by the maintainer, outside the repository.
- **Camera that stops and freezes.** The virtual camera and the received picture no longer freeze after repeated
  connects; the phone stress test (repeated connect/stop against one listener) is part of CI.
- **Repository for contributors.** Workflows (CI, release, charts), rules, guides, templates and a checker for the
  repository rules (`scripts/check-rules.py`).
- `scripts/deploy-vm.ps1` no longer assumes a VM name: pass `-VMName`, set `CROSSWIRE_VM`, or have only one VM running.
- The machine-specific `.cargo/config.toml` is no longer in the repository; `docs/cargo-config.example.toml` shows what
  it held.

## 0.2.0

- Mute without stopping, always-on pairing, start with Windows into the tray, activity drawer and toasts, a settings
  drawer that checks the virtual camera, VB-Cable and the firewall, and a phone screen with mute, flip camera and torch.

## 0.1.0

- Headphones, microphone and webcam between two PCs or a VM, an Android phone as microphone, webcam or headphones,
  pairing by PIN, connections that heal themselves, and the Windows 11 virtual camera.
