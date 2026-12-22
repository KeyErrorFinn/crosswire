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

## Adding a dependency

Agree on it in an issue first ([CONTRIBUTING](../CONTRIBUTING.md#pull-requests)). Its licence must be permissive; run
`python scripts/third-party-licenses.py` afterwards. The installer build collects the licence texts by itself.
