# Contributing

Thanks for helping. Crosswire is a small project, and most of what it needs is careful, small changes: a connection
that doesn't heal, a screen that looks wrong, a Windows setup that behaves differently from the one it was tested on.

Working with a coding agent? Point it at [`AGENTS.md`](AGENTS.md): the same rules, written for agents.

Before anything else, read the [project rules](docs/RULES.md). They are short, and a pull request that breaks one can't
be merged however good it is. The reasons pull requests most often come back are in
[`docs/DOS-AND-DONTS.md`](docs/DOS-AND-DONTS.md).

## Where does my idea go?

Pick the smallest home that fits:

| Your idea | Where it goes |
|---|---|
| A bug fix, a layout fix, wording | A pull request |
| How some hardware, driver, Windows version or network behaves | An issue with the **Research finding** form, or a pull request with the evidence |
| A change to pairing, the wire format or the network code | An issue first (these touch both ends and security), then a pull request |
| A new stream, a new screen or a bigger feature | An issue first, so we can agree on it before you build it |
| A larger redesign, platform port or integration that improves Crosswire | An issue first to agree on scope, then focused pull requests here |
| A question, or "does this work with my setup?" | [Discussions](https://github.com/KeyErrorFinn/crosswire/discussions) |

## Setting up

You need Windows 11, plus [Rust](https://rustup.rs) (stable, MSVC toolchain), the Visual Studio 2022 Build Tools (C++
and CMake, because `opus` builds libopus with CMake), and the WebView2 runtime (it ships with Windows 11). The scripts
need Python 3 and Node.js. For the phone app, add the Android SDK (Android Studio installs it) and a JDK 17.

```powershell
git clone https://github.com/KeyErrorFinn/crosswire.git
cd crosswire
cargo run -p crosswire          # the PC app
```

If `cmake` isn't on your `PATH` (the Build Tools ship one but don't put it there), copy
[`docs/cargo-config.example.toml`](docs/cargo-config.example.toml) to `.cargo/config.toml` and adjust the path. That
file is machine-specific and ignored by Git.

You can try most things without a second PC: the headless client pairs with the app on the same machine, with
synthetic sound and a picture from a file (see [Build and run in the README](README.md#build-and-run)). The phone page
runs in Edge with fake devices (`scripts/test-phone-page.mjs`). A Hyper-V VM is the closest thing to a second PC;
`scripts/deploy-vm.ps1` builds the installer and copies it in.

## Checking your change

Run what CI runs before you open a pull request:

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python scripts/check-rules.py
python scripts/check-csp.py
```

`cargo fmt --all` fixes formatting for you. Rust is formatted at 120 columns (`rustfmt.toml`); the interface is plain
HTML, CSS and JavaScript with no build step, kept to the style of the file you are editing.

If you changed the phone page or the phone pairing code, also run the stress test, which pairs a real browser
against the real PC code several times:

```powershell
cargo build --release -p crosswire-core --example cli
node scripts/test-phone-stress.mjs target\release\examples\cli.exe phone-web $env:TEMP\phone-stress "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
```

If you changed the PC app's page, its commands or its security policy, start the built app once under the real policy
(quit Crosswire first; only one copy runs at a time):

```powershell
npx --yes "@tauri-apps/cli@2" build --no-bundle --config src-tauri/smoke.conf.json
node scripts/smoke-app.mjs targetelease\crosswire.exe
```

If you changed the Android app: `cd android; .\gradlew.bat :app:assembleDebug :app:lintDebug`.

### What CI can't check

CI has no audio hardware, camera, second PC, VM or phone. A green run has not checked real devices, the installer on a
clean Windows install, the virtual camera inside Teams or Zoom, or the phone on a real network. Say in your pull
request what you ran yourself.

## Marking claims

Facts about Windows, drivers, networks and other software are marked where they are written:

- **[V]** verified: checked on a real machine, and how.
- **[I]** inferred: follows from evidence but wasn't checked directly.
- **[U]** unknown: a guess or an open question.

Never invent an API behaviour, a registry key or a wire format. "Unknown" is a fine answer.

## Pull requests

Contributions build Crosswire itself: fixes, features, research, accessibility, original art and documentation. Larger
ideas are welcome; agree on their scope in an issue before implementation so they can be developed and reviewed as
manageable changes.

- One topic per pull request. Small is good.
- Fill in the template: what changed, what you tested it with, and a screenshot for anything visible. Use invented
  names and addresses so shared screenshots contain no personal details.
- For interface changes, check a narrow window (about 420 px) and a wide one, and the phone page at about 360 px.
- Add a line under **Unreleased** in [`CHANGELOG.md`](CHANGELOG.md) for anything people will notice.
- No new dependency without an issue first.
- Don't edit `.github/workflows/` in a feature pull request; open a separate one if CI needs changing.
- Be kind in reviews.

A maintainer may push a small fix to your branch to get it merged rather than ask for another round. How pull
requests are judged is written down in [`.github/maintainer/MAINTAINER.md`](.github/maintainer/MAINTAINER.md).

## Licence

Crosswire is released under either the [MIT licence](LICENSE-MIT) or the [Apache License 2.0](LICENSE-APACHE), at
your option. By contributing you agree that your contribution is released under the same terms, and that you have the
right to release it (it's your own work, or you say where it came from).
