<!-- Thanks! One or two sentences on what this changes and why is plenty. -->

**Tested with:** <!-- Windows version, what you ran (cargo test, a real PC pair, a VM, the phone page, an Android device or emulator), or "unit tests only" -->

- [ ] I read the [project rules](https://github.com/KeyErrorFinn/crosswire/blob/master/docs/RULES.md); nothing private is in this pull request
- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass (see [CONTRIBUTING](https://github.com/KeyErrorFinn/crosswire/blob/master/CONTRIBUTING.md#checking-your-change))
- [ ] `python scripts/check-rules.py` passes
- [ ] One topic; no workflow changes mixed in

### If this changes what people see
- [ ] Screenshots attached (PC at a narrow and a wide window, phone at a narrow width); no real computer name, address or camera picture visible
- [ ] Follows the studio-hardware design language (`docs/ART.md`, `docs/DOS-AND-DONTS.md`): no neon glows, glass effects, violet or cyan gradients, emoji icons or tracked capitals; new art says where it came from
- [ ] A line under **Unreleased** in `CHANGELOG.md`

### If this touches pairing, the wire format or the network
- [ ] Still local only: nothing listens beyond the LAN, nothing calls out
- [ ] Pairing still needs the PIN or the phone code; nothing is accepted before it
- [ ] Both ends of the change are in this pull request (PC, phone page, tests), or the old behaviour still works

### If this changes the installer, the camera DLL or the firewall rule
- [ ] Installed and uninstalled once on a clean Windows 11 machine or VM, and said so here
- [ ] Names in shared namespaces still carry `KeyErrorFinn` (`README.md`, "Names that carry the author's name")

### If this adds art or a dependency
- [ ] Art is original; where it came from: <!-- drawn by me / generated with ... -->
- [ ] The dependency was agreed in an issue, and its licence is MIT, Apache-2.0, BSD or similar (`docs/THIRD_PARTY_LICENSES.md` refreshed)
