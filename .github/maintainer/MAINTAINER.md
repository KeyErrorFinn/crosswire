# How Crosswire pull requests are reviewed

Crosswire (KeyErrorFinn/crosswire) is a Tauri 2 (Rust) app for Windows plus an Android phone app. It streams headphones
sound, microphone and webcam between PCs, VMs and a phone on the same local network, peer to peer, with no cloud. This
page is the review policy for people and for AI review sessions. Contributors don't need to read it; it explains the
verdicts they get.

## The policy: build Crosswire together

Contributions improve this app. Larger ideas are welcome: agree on scope before implementation, then split the work
into focused pull requests that can be reviewed and merged here.

| The pull request | Where it goes | Verdict |
|---|---|---|
| A fix, a layout fix, wording, docs, a test | merged here | merge / merge-with-fix |
| A guide-following change (`docs/workflows/`) | merged here | merge / merge-with-fix |
| A new stream, screen or bigger feature that was agreed in an issue | merged here | merge / rework |
| The same without an agreed issue | an issue first | hold |
| A larger redesign, platform port or integration | an issue to agree on scope, then focused pull requests here | hold / rework / merge |
| Anything touching pairing, the wire format, the network code, the installer, signing, licensing, CI or workflows | the maintainer | hold |

## Hard rules (a pull request that breaks one is a rework or a close, never a merge)

From `docs/RULES.md`:

- Local and private: nothing leaves the network, nothing is accepted before pairing, no telemetry.
- No personal details (user names in paths, computer names, real addresses, codes, keys, camera pictures) in committed
  files or screenshots. No secrets, keystores, binaries or machine settings.
- Names in shared namespaces carry `KeyErrorFinn`; renames need a migration.
- It works out of the box; problems are fixed in the app or installer, not by asking people to run commands.
- New facts are marked [V]/[I]/[U]; nothing invented. New art is original and says where it came from.
- The studio-hardware design language is kept ([docs/ART.md](../../docs/ART.md)): no neon glows, glass effects, violet or cyan gradients, emoji icons or tracked capitals.
- No agent or editor configuration that runs commands; no prebuilt binaries; no workflow edits inside a feature.

## Verdicts

- **merge**: correct, in scope, checked where it matters, nothing to change.
- **merge-with-fix**: one small mechanical change makes it mergeable (a missing CHANGELOG line, a formatting run, a
  missing [V]/[I]/[U] mark, a stray file). Say exactly what; the maintainer may push it.
- **rework**: worth having, but the author must change something real. One clear ask.
- **close**: duplicate, superseded, out of scope or against the rules. Be kind; point at what landed instead.
- **hold**: needs a maintainer decision, or must first be tried on real hardware.

## What to check

- **Core and wire changes**: both ends changed together (PC, phone page, tests); pairing still gates everything; the
  stress test and `cargo test --workspace` pass; a drop and a reconnect were tried, not only a clean start.
- **Installer and system changes**: everything added is removed; names are qualified; the author installed and
  uninstalled on a clean Windows 11 machine or VM and says so. CI only builds the installer.
- **Interface**: screenshots at narrow and wide sizes; direction colours kept; shows what is missing rather than a blank.
- **Android**: lint passes; tried on a device or the emulator, or says it wasn't.
- **Docs**: README, `docs/` and CHANGELOG updated when behaviour changes.

## Tone

Thank the author for something specific. Ask for one thing at a time. Prefer merge-with-fix to another round.

## Review process

[SETUP.md](SETUP.md) records GitHub activation, branch protection and release gates. An AI's verdict is advisory; only a
maintainer decides to merge. Required checks and code-owner approval are enforced by GitHub settings.
