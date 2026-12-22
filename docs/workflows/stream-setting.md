# Adding a setting to a stream

For a new option on system sound, the microphone or the webcam (a device choice, a bitrate, a picture size).

1. **Core.** Add the field to the stream's config in `crates/crosswire-core/src/session/config.rs` with a default that keeps
   today's behaviour. Use it where the stream is built (`audio*`, `codec.rs`, `camera.rs`, `video.rs`).
2. **Both ends.** If the other side must know (a size, a codec parameter), put it in the offer the pairing carries, and
   make an old peer's offer still work. Change the phone page (`phone-web/app.js`) in the same pull request.
3. **Command layer.** Pass it through `src-tauri/src/sessions.rs` (`start_listen`, `start_connect`, `start_phone`). The
   interface contract in [ARCHITECTURE.md](../ARCHITECTURE.md#the-interface-contract) changes only if a command or an
   event does; update that list if so.
4. **Interface.** Add the control to `ui/`, using the existing components and classes. Direction colours stay: orange
   sends, steel blue receives. Remember it across restarts where the other settings are remembered.
5. **Headless client.** Add a flag to `crates/crosswire-core/examples/cli.rs` so it can be tested without the interface.
6. **Test.** Add a unit or end-to-end test with a synthetic source (`--system-tone`, `--mic-wav`, `--camera-file`). Never
   depend on real hardware.
7. **Check.** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test
   --workspace`, `python scripts/check-rules.py`. Add a line under **Unreleased** in the changelog.
