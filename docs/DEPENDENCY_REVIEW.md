# Dependency review

What is known about the security of the libraries in the Windows app, checked with `cargo audit` against the RustSec
database before each release. Exact versions are in `Cargo.lock`. A scan finds only what somebody has reported.

## 2026-12-22

One advisory, accepted:

- **curve25519-dalek 4.1.3** (RUSTSEC-2026-0620), through **spake2 0.4.0**, the PIN pairing. [V] The advisory concerns
  the AVX-512 code, which is compiled only by a nightly toolchain with that CPU feature switched on. Crosswire is built
  with the stable toolchain (`rust-toolchain.toml` pins that, and says why), so the code is not in the program. There is
  no stable spake2 release with a newer curve25519-dalek yet: look again before each release.

Nothing is suppressed in a configuration file, so a new advisory is not hidden by this one.

## 2026-12-24

Added for the encrypted connection to the phone, both from RustCrypto like the ciphers already in use: **aes-gcm 0.11.1**
and **p256 0.14.0** (only its key exchange), with 17 small crates they need. [V] OSV lists no advisory for any of the 19.
According to their own READMEs, aes-gcm was audited (NCC Group), and the curve arithmetic in p256 never was. The keys also
depend on the pairing code, so a flaw in p256 alone would not let anyone without the code read the messages.

## Adding a dependency

Agree on it in an issue first ([CONTRIBUTING](../CONTRIBUTING.md#pull-requests)). Its licence must be permissive; run
`python scripts/third-party-licenses.py` afterwards. The installer build collects the licence texts by itself.
