# Writing a release description

Every GitHub release uses the layout of [v0.3.0](https://github.com/KeyErrorFinn/crosswire/releases/tag/v0.3.0). Write the
body by hand after the draft's packages are verified (see [release.md](release.md)); the workflow's own one-line body is a
placeholder.

**Title:** `Crosswire vX.Y.Z` (with the `v`).

**Body, in this order:**

1. **Summary paragraph.** One or two sentences: `Crosswire X.Y.Z adds/fixes ...`. Then the update note: `It is a drop-in
   update for <earlier versions>: install it over the top and your settings are kept.` Then: `Everything stays on your
   own network: there is no account, cloud or telemetry.`
2. **`## Downloads`** with the table below, then `Checksums are in SHA256SUMS.txt, and crosswire-X.Y.Z-source.zip is the
   corresponding source. The Windows installer is unsigned; the Android app is signed with the project's key.`

   ```
   | System | File |
   |---|---|
   | Windows 11 (x64), the PC app | `Crosswire_X.Y.Z_x64-setup.exe` (installs for all users, asks for administrator permission once, registers the virtual camera and a local-network firewall rule; updates earlier versions in place) |
   | Android 8 or newer, the phone app | `Crosswire-Phone_X.Y.Z.apk` (sideload: allow your browser or file manager to install apps, then open it) |
   ```
3. **`## What's new`** (`## What's fixed` for a release that only fixes). Bullets, each starting with a bold lead-in
   (`- **Renamed to Crosswire.** ...`). These are the changelog entries condensed to plain sentences, not pasted
   verbatim.
   - **A minor release (X.Y.0)** lists only its own changes.
   - **A patch release (X.Y.Z, Z > 0)** lists every version from X.Y.0 up to itself, newest first, each under its own
     `### X.Y.Z` heading, unless it is the only version. Use `python scripts/release-notes.py X.Y.Z` as the source so
     nothing is dropped.
   - A feature made of parts names every part, one bullet or sub-bullet each.
4. **`## Validation`** (one short paragraph): which hosted checks passed, that digests were checked and the packages
   inspected, what was tried by hand, and a link to `docs/releases/X.Y.Z-validation.md`. Say only what was checked:
   don't list what was not tested here or in the README (the maintainer keeps track of that separately).
5. Closing line: `Website: [kef-crosswire.com](https://kef-crosswire.com/). Full list of changes:
   [CHANGELOG.md](https://github.com/KeyErrorFinn/crosswire/blob/vX.Y.Z/CHANGELOG.md).`

Keep private paths, review prompts and personal data out. Assets attached to every release: the installer, the APK,
`crosswire-X.Y.Z-source.zip` and `SHA256SUMS.txt`.
