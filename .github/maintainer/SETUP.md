# Activate the contributor setup

The contributor files, CI and draft-release workflow take effect once pushed. This page is a maintainer checklist; it
records what has been enabled and what still needs a person.

## Repository

- Repository `KeyErrorFinn/crosswire`, default branch `master`.
- Issues and Discussions enabled; Discussions categories Q&A, Ideas and Show and tell, matching the links in
  `.github/ISSUE_TEMPLATE/config.yml`.
- Labels: `bug`, `enhancement`, `research`, `documentation`, `dependencies`, `good first issue`, `help wanted`,
  `needs-triage`, `needs-repro`, `question`, `duplicate`, `invalid`, `wontfix`, and `area:` labels for `pairing`,
  `audio`, `video`, `phone`, `installer`, `ui`, `docs`.

Recorded on 2026-12-19: Discussions, topics, labels and the four signing secrets are set. GitHub returned "not found" when
enabling private vulnerability reporting while the repository is private, so turn it on (Settings, Code security) once it
is public; `SECURITY.md` depends on it. Branch protection is not set yet. Dependabot opened its first pull requests on
push; they are ordinary dependency bumps, so check CI on each before merging.

Recorded on 2026-12-22: Dependabot alerts are on. Every file version, commit, tag, build log and release package was
searched for personal details and secrets, and none were found. `assets/social-preview.png` still has to be uploaded by
hand (Settings, General, Social preview): GitHub has no API for it.

Recorded on 2026-12-23: the repository is public and the social preview is uploaded. Private vulnerability reporting,
secret scanning with push protection, and protection of `master` (as listed below, with admin bypass) are on.

## Secrets (Settings, Secrets and variables, Actions)

The release workflow signs the Android app with a key held in four repository secrets:

| Secret | What |
|---|---|
| `ANDROID_KEYSTORE_BASE64` | The release keystore (`.jks`), base64-encoded on one line |
| `ANDROID_KEYSTORE_PASSWORD` | Its password |
| `ANDROID_KEY_ALIAS` | The key's alias |
| `ANDROID_KEY_PASSWORD` | The key's password |

Keep a backup of the keystore and its passwords **outside** the repository and outside GitHub. If the key is lost, phones
cannot update in place: they would have to uninstall first. Never commit it; `.gitignore` and `scripts/check-rules.py`
both refuse keystores. The Windows installer is unsigned; add code signing later with a certificate stored the same way.

## Branch protection (once CI has run on `master`)

Open the repository settings. An owner/admin must apply these; committing files does not activate them.

1. **Branches or Rules:** protect `master`. Require pull requests, the CI checks (**Rust (fmt, clippy, tests)**,
   **Phone page (real PC code, headless browser)**, **Windows (release build, installer)**, **Android (build, lint)**,
   **Repository rules**) and resolution of conversations. Block force pushes and deletion. Enable code-owner review for
   contributor pull requests. `CODEOWNERS` requests reviews; it only becomes mandatory when the rule requires it. A sole
   owner can keep admin bypass.
2. **Actions:** default workflow permissions read-only; don't let workflows approve pull requests.
3. **Code security:** enable private vulnerability reporting, then check that the private report form is available;
   `SECURITY.md` depends on it. Enable Dependabot alerts. (Some of these need the repository to be public, or a paid plan,
   while it is private.)

## Going public

Before making the repository public: run `python scripts/check-rules.py`, search the history for personal details (the
history starts with the first commit and carries only the GitHub noreply address), and confirm the release assets carry no
personal path. After that the README badges, the contributors picture and the `metrics` branch charts start to render.
Add repository topics (`webrtc`, `tauri`, `rust`, `windows`, `android`, `virtual-camera`, `wasapi`, `peer-to-peer`).

## Releases

See [docs/workflows/release.md](../../docs/workflows/release.md) and
[docs/workflows/release-description.md](../../docs/workflows/release-description.md). Validation notes live in
[docs/releases/](../../docs/releases).
