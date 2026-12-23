# Project rules

These hold for every change, by anyone, and a pull request that breaks one can't be merged. They exist to keep Crosswire
private, local and safe to run on people's own computers. `python scripts/check-rules.py` checks what a machine can.

## Local and private

- **Nothing leaves the network.** There is no hosted server, account, cloud relay, STUN or TURN server. Sessions use
  host candidates on the local network only. No telemetry, analytics or crash reporting.
  The one call to the internet is the PC app's update check: a single plain HTTPS request to GitHub's public release
  API at start-up, or when someone presses "Check now". It sends no identifier, downloads and installs nothing, and one
  switch in Settings turns it off.
- **Nothing is accepted before pairing.** The PC-to-PC session needs the 6-digit PIN (SPAKE2); the phone needs the
  random pairing code from the QR code. Unpaired peers get no audio, no picture and no data. Failed attempts are
  limited (five wrong PINs lock the listener out).
- **No personal details in shared files.** No user names in paths, computer names, real IP addresses, pairing codes,
  e-mail addresses, keys or screenshots of someone's own camera. Use invented ones (`STUDIO-PC`, `192.168.0.10`,
  `ABCDEFGHIJKLMNOP`) and blur anything real.
- **No secrets in the repository.** Signing keys and passwords live in GitHub secrets and in the maintainer's own
  files. The Android build reads them from the environment (`CROSSWIRE_KEYSTORE*`).

## Names in shared namespaces carry the author's name

Windows and Android have namespaces that every program shares (firewall rules, the registry, `%ProgramData%`, kernel
objects, Android package names). Anything Crosswire puts there carries `KeyErrorFinn`, so another program that is also
called "Crosswire" cannot clash with it. The table is in the [README](../README.md#names-that-carry-the-authors-name).
Protocol names (`crosswire://`, `_crosswire._tcp`) and GUIDs are not product names and stay as they are. Changing
any of these needs a migration for the old name in `src-tauri/installer-hooks.nsh`.

## It must work out of the box

- Fix problems in the app or the installer, never by asking the person to run a command. If a step is unavoidable
  (install a virtual cable, allow a Windows prompt), the app says so, in the interface, in plain words.
- The installer registers the virtual camera and the firewall rule; the uninstaller removes everything it added.
- A feature that needs hardware must behave when there is none (no camera, no microphone, no second PC): say what is
  missing instead of failing.

## Honest about what is known

- Facts about Windows, drivers, networks and other software are marked **[V]** verified, **[I]** inferred or **[U]**
  unknown (see [CONTRIBUTING](../CONTRIBUTING.md#marking-claims)). Never invent an API behaviour, GUID, registry key or
  wire format.
- Release notes and validation notes state only what was tested, and on what. They never suggest more than was done, and
  they don't list what was not tested: the maintainer keeps track of that separately.
- Claims about other software ("X doesn't support Y") are checked against its own documentation first.

## Interface

- One studio-hardware design language ([ART.md](ART.md)): flat sticker-style SVG drawings, amber for the main
  action and selection, orange and an outgoing arrow for sending, steel blue and an incoming arrow for receiving, dark
  displays with monospace for readings. No photo-like or painterly pictures, glows, glass effects, violet or cyan
  gradients, emoji as icons or tracked capitals ([DOS-AND-DONTS](DOS-AND-DONTS.md)).
- All artwork is original. Say where new art came from in the pull request (drawn by you, generated and with which
  tool).

## Repository hygiene

- No editor or agent configuration that runs commands for whoever opens the repository (hooks, a `.vscode/tasks.json`
  that runs on open, and the like). `.github` is the only hidden folder that belongs here.
- No prebuilt binaries, keystores or machine-specific settings (`.cargo/config.toml`, `local.properties`) in pull
  requests. Releases are built by CI from tagged source ([release workflow](workflows/release.md)).
- Pictures stay under 1 MB.
- The version is the same in `Cargo.toml`, `src-tauri/tauri.conf.json` and `android/app/build.gradle.kts`, and
  `CHANGELOG.md` has a section for it.
