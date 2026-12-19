# Security

Crosswire runs on people's own computers, listens on the local network while a session is being set up, and carries
their microphone, camera and sound. A security bug here can reach someone's machine or their conversations, so please
report anything you find privately, not in a public issue.

## How to report

Use GitHub's private vulnerability reporting: open the
[Security tab](https://github.com/KeyErrorFinn/crosswire/security) and choose **Report a vulnerability**. Only the
maintainer sees the report.

Please include what is affected, the steps to reproduce it, the version (or commit) you used, and what an attacker
could do with it. You should hear back within a week.

## What counts

- Any way to join a session, hear or see a stream, or inject one, without the PIN or the phone pairing code, or
  to get around the lock-out after five wrong PINs.
- A weakness in the PC pairing (SPAKE2 key exchange, ChaCha20-Poly1305 control channel, the DTLS fingerprint check) or
  in the phone pairing (WebSocket messages authenticated with HMAC-SHA256 under the pairing code).
- The app listening somewhere it shouldn't: beyond the local network, on a port that was not asked for, or after the
  person stopped the session.
- A crafted network packet, mDNS record or phone message that crashes, hangs or runs code in the app.
- The installer, uninstaller or firewall helper changing something it shouldn't: a firewall rule that is wider than
  "this app, from the local subnet", a writable install folder, a leftover that survives uninstall.
- The virtual camera's shared-memory section being readable or writable by someone it shouldn't (it is meant to let any
  signed-in user write pictures into it, and nothing else).
- The Android app exposing the page or the pairing code to other apps.
- Anything that would make a release build run code it shouldn't, or carry a secret or a personal path.

## What doesn't

- Someone who already has the PIN or the code taking part in the session: that is what the PIN is for.
- Anyone on the same machine as an administrator.
- Problems in Windows, VB-Cable, Android or a browser themselves: report those to their owners.
- Wi-Fi networks that block or sniff traffic. Media is encrypted (DTLS-SRTP) and the pairing is authenticated, but
  Crosswire does not hide that two devices are talking.

## Supported versions

Only the latest release and the `master` branch get fixes.
