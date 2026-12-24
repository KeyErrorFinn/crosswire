# Publishing a release

Releases are built by CI from an immutable tag and published by hand after checking them.

## Before tagging

1. Set the version in `Cargo.toml` (`[workspace.package]`), `src-tauri/tauri.conf.json` and
   `android/app/build.gradle.kts` (`versionName`, and raise `versionCode`). `python scripts/check-rules.py` checks
   that they agree and that `CHANGELOG.md` has a dated section for it.
2. Move the **Unreleased** lines into a new `## X.Y.Z - YYYY-MM-DD` section.
3. Refresh `Cargo.lock` (`cargo check`), regenerate `docs/THIRD_PARTY_LICENSES.md` if dependencies changed, look for
   known vulnerabilities (`cargo audit`) and update [DEPENDENCY_REVIEW.md](../DEPENDENCY_REVIEW.md), and run the checks
   from [CONTRIBUTING](../../CONTRIBUTING.md#checking-your-change).
4. Write `docs/releases/X.Y.Z-validation.md`: what was tested, and on what. Leave out what was not
   ([RULES](../RULES.md#honest-about-what-is-known)).
5. Push to `master`, wait for CI to pass, then tag: `git tag -a vX.Y.Z -m "Crosswire X.Y.Z" && git push origin vX.Y.Z`.

## What the workflow does

`.github/workflows/release.yml` checks the tag against the three versions, builds the NSIS installer on a Windows
runner, starts the built app once to check its page under the security policy, and builds the signed APK on Linux (source paths are remapped so binaries carry no build-machine paths), then creates a
**draft** release with the installer, the APK, `crosswire-X.Y.Z-source.zip` and `SHA256SUMS.txt`.

The APK is signed with the release key held in repository secrets: `ANDROID_KEYSTORE_BASE64`,
`ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`. The key must stay the same for every release,
or phones cannot update in place. The maintainer keeps a backup outside the repository. The Windows installer is
unsigned.

## Before publishing the draft

- Hosted checks passed for the tag.
- Download the assets. Check their SHA-256 against `SHA256SUMS.txt` and the digests GitHub shows.
- Inspect them: no personal path, user name or secret inside (`strings`/a text search of the binaries; GitHub's own
  `runneradmin` paths from the Opus C library are expected), the installer
  carries `crosswire_vcam.dll` and `THIRD_PARTY_LICENSES.txt`, the APK's signature verifies (`apksigner verify --print-certs`).
- Install the installer once on a clean Windows 11 machine or VM and the APK on a phone if you can; say in the
  validation what you did. Local checks on one PC do not establish other Windows versions, a physical
  phone's camera, or Wi-Fi power saving.

- Once the repository is public: scan the two packages with VirusTotal and put the section it prints into the
  description. An unsigned installer often gets a false alarm from one or two engines, and people look. Uploads are public
  for good, so only files that are about to be published:

  ```powershell
  $env:VT_API_KEY = "<key>"; python scripts/virustotal.py <folder with the packages>
  ```

The commit numbers in the notes up to 1.0.1 were brought up to date on 2026-12-24, when the commit messages were tidied
up. The checks they describe ran on the same code under its earlier numbers.

## Publishing

Write the description in the layout of [release-description.md](release-description.md), then:

```powershell
gh release edit vX.Y.Z --title "Crosswire vX.Y.Z" --notes-file <file>
gh release edit vX.Y.Z --draft=false
```

`python scripts/release-notes.py X.Y.Z` prints the changelog sections to condense. Patch releases include every version
back through the latest minor release, each under its own heading.
