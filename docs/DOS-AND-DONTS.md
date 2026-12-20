# Do's and don'ts

The reasons pull requests most often come back for changes. This page grows from real reviews: when a pull request is
sent back for something that isn't here yet, a line is added with a link to it. It doesn't replace
[CONTRIBUTING](../CONTRIBUTING.md) or the [project rules](RULES.md).

## Before you start

| Do | Don't |
|---|---|
| Search open and closed issues and pull requests first, and build on what is there | Add a second version of something the app already does |
| Open an issue for a new stream, screen or a bigger feature and agree on it first | Send a large pull request that mixes a feature, a refactor and a restyle |
| Keep one topic per pull request | Bundle unrelated fixes because they were found together |

## Network and pairing

| Do | Don't |
|---|---|
| Keep everything on the local network, host candidates only | Add STUN, TURN, a relay, an account or any call to an outside service |
| Authenticate before accepting anything (PIN or phone code) | Accept audio, video or control messages from an unpaired peer |
| Change both ends of the wire format in one pull request, and keep old peers working or bump the version check | Change a message on the PC and leave the phone page behind |
| Test a drop (unplug, sleep, stop one side) as well as a clean connection | Only test the first connection |

## Audio and video

| Do | Don't |
|---|---|
| Keep the playout buffer small and adaptive; measure delay with the numbers the live view shows | Raise a buffer to hide a bug |
| Send silence or black while muted, so the stream and its clock keep running | Stop a stream to mute it |
| Retry unplugged devices and follow Windows' default device | Crash or stall when a device disappears |
| Use synthetic tones and files in tests (`--system-tone`, `--mic-wav`, `--camera-file`) | Make a test depend on real hardware |

## Interface

| Do | Don't |
|---|---|
| Use the existing colours, spacing and components in `ui/style.css` and `phone-web/style.css` | Add a UI library or a one-off style system |
| Keep sending orange and receiving steel blue wherever direction shows | Use colour for decoration |
| Use the flat SVG drawings in `ui/art` and `phone-web/art`, the send and receive arrows, and dark displays for readings ([ART.md](ART.md)) | Add photo-like or painterly pictures, glows, glass effects, violet or cyan gradients, emoji as icons, tracked capitals or "sparkle" decorations |
| Make new art match the family in [ART.md](ART.md) and say where it came from | Mix in stock icons, clip art or another style |
| Write labels and messages the way a person would say them | Write marketing copy or exclamation marks |
| Check a narrow window (about 420 px) and a wide one; check the phone page at about 360 px | Test only at one size |
| Show what is missing (no camera, no cable) and how to fix it | Leave a blank space or a spinner that never ends |

## Windows installer and system changes

| Do | Don't |
|---|---|
| Keep everything the installer adds removable by the uninstaller | Leave a rule, a registry key or a folder behind |
| Qualify shared names with `KeyErrorFinn` and migrate the old ones | Rename a shared name without a migration |
| Ask for administrator permission only for what needs it (firewall rule, camera registration) | Ask for it at start-up |

## Code

| Do | Don't |
|---|---|
| Run `cargo fmt`, `cargo clippy` and `cargo test` before pushing | Leave formatting for the reviewer |
| Say why in comments, in plain sentences | Narrate what the code already says |
| Discuss a new dependency in an issue first | Add one for something a few lines would do |
| Leave CI and workflow changes to a separate pull request | Edit `.github/workflows/` along with a feature |
| Use invented names and addresses in tests and screenshots | Paste a real computer name, IP address or pairing code |
