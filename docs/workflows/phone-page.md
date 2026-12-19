# Changing the phone page or the phone pairing

The phone page (`phone-web/`) is bundled into the Android app and also served to a browser in tests. Its pairing
messages are authenticated with the pairing code (`crates/crosswire-core/src/phone.rs`).

1. **Change both ends together.** A message the page sends or expects has a matching change in `phone.rs`. Never leave
   the page and the PC code in different states in one pull request.
2. **Don't weaken the pairing.** Nothing is accepted before a message with a valid HMAC; the MAC covers direction,
   nonce, sequence number and the JSON (the DTLS fingerprints included). A change here needs an issue first.
3. **Interface.** Keep to `phone-web/style.css`: flat, hairline dividers, small radii, direction colours. Check a
   narrow screen (about 360 px) and landscape.
4. **Run the real thing.** Build the client and run the stress test, which pairs Edge (fake devices) against the real PC
   code several times and fails unless every round delivers sound and picture:

   ```powershell
   cargo build --release -p crosswire-core --example cli
   node scripts/test-phone-stress.mjs target\release\examples\cli.exe phone-web $env:TEMP\phone-stress "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
   ```

5. **Android.** If the Kotlin shell changes: `cd android; .\gradlew.bat :app:assembleDebug :app:lintDebug`, and try the
   debug APK on a device or the emulator (`scripts/test-android-emulator.mjs`). Say what you tried; CI has no phone.
6. **Screenshots** with an invented computer name and address (`STUDIO-PC`, `192.168.0.10`).
