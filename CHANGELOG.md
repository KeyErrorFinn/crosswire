# Changelog

Notable changes, newest first. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
versions follow [Semantic Versioning](https://semver.org/). Add a line under **Unreleased** in any pull request
that changes what people see.

## Unreleased

## 1.0.2 - 2026-12-24

- **Phone: photos are encrypted now,** and so are the messages that set up the connection. Until now, someone who could
  read the traffic on your Wi-Fi could have seen those; sound and camera picture were always encrypted. **Photo needs the
  new version on both the PC and the phone.** Everything else keeps working if you update only one of them.
- **A website:** [kef-crosswire.com](https://kef-crosswire.com/). **Settings > About** has a button for it, and Windows links to
  it in its list of installed apps.
- **A privacy policy:** [what both apps and the website do with your data](https://kef-crosswire.com/privacy.html). The phone
  app links to it at the bottom of its first screen.
- **Phone:** the part of Android that draws the app no longer sends Google diagnostic data about it.

## 1.0.1 - 2026-12-24

- **Phone, fixed: the picture got worse the longer it ran.** When something else used the network, such as a download, the
  phone gave way to it until almost nothing was left of the picture. Now the PC finds out whether the phone is really
  the cause, and tells it how much it can send. Needs the new version on both the PC and the phone.
- **Phone: full size from the first second,** and it changes size far less often. Turning the phone costs one short
  moment instead of a long recovery.
- **Phone, fixed: the picture could stand still for a long time** after a pause in the network.
- **Fewer gaps in the sound.** Each packet of sound also carries the one before it, so a single lost one is no longer
  heard. The phone's microphone is sent in higher quality (64 kbps).

## 1.0.0 - 2026-12-23

The first official release.

- **Phone: made for holding sideways.** While connected, the picture fills the height of the screen with the buttons
  beside it. The screen only turns while connected; the set-up screen stays upright.
- **Phone, fixed:** on the set-up screen, a stream that was switched off still showed a filled check mark.
- **Phone:** the note about a slow camera now says that darkness is the probable cause, instead of the certain one.

## 0.6.4 - 2026-12-23

- **Crosswire tells you about new versions.** At start it looks on GitHub for a newer release and shows a notice that
  opens its page. Settings > Updates turns this off or checks right away.
- **Updating is one step.** The installer no longer offers to uninstall the old version first: it asks once, replaces the
  files, keeps your settings and opens Crosswire again.
- **Phone: a steadier picture in dim light,** on phones whose camera allows it. A camera slows down when it is dark;
  Crosswire now asks for a mode that stays at 24 pictures a second or more. Where that is not possible, the phone says
  that it needs more light.
- **Fixed: the delay shown for sound was 10 ms too high,** and the one for a webcam left out the time the camera itself
  takes. A "+" shows when a camera does not report that.

## 0.6.3 - 2026-12-23

- **Phone, fixed: stutter and a broken picture on Wi-Fi.** Lost pieces of the picture were never sent again, so each one
  spoiled it until the next full picture. Now the phone sends them again.
- **Phone: a better picture.** It starts near full size instead of small and blurry, and may use up to 6 Mbps at 720p and
  10 Mbps at 1080p (before: 4 Mbps).
- **Phone: less microphone delay.** Sound is sent every 10 ms instead of every 20, and a lost packet no longer makes
  the PC hold back everything after it.
- **Less sound delay on the PC.** Crosswire keeps less sound waiting in Windows' output (about 10 ms less), and the Opus
  encoder works in its low-delay mode (4 ms less). The microphone is sent at 64 kbps instead of 48.
- The delay shown for a phone now includes the phone's own part. A "+" means that not all of it can be measured.
- **Phone:** the app icon has more space around the wires, so they no longer reach the edge of a round icon.

## 0.6.2 - 2026-12-22

- **Less delay for the microphone and the webcam.** The received picture is shown as soon as the network allows, and
  delay left over from a hiccup goes away within a second or so; before, it stayed for the whole session, and lip sync
  held the microphone back by the same amount. Lip sync now only steps in when the webcam is clearly slower.
- Sound that piled up in a stall no longer takes half a minute to catch up.
- **Phone, fixed:** after switching between the front and back camera the phone's own picture stayed frozen. If the
  other camera does not open, the first one comes back.

## 0.6.1 - 2026-12-22

- **The window grows to fit a session.** When the meters, webcam picture or list of PCs need more height than the
  set-up screen, the window makes room instead of scrolling. A window you made smaller stays that size.
- **One copy at a time.** Starting Crosswire while it runs, for example hidden in the tray, brings its window back.
- **Fixed:** the microphone's level meter stayed empty during a session.
- **Fixed:** a device whose clock runs slightly slow got a short gap of silence in its sound now and then, and
  after a stall of Windows the captured sound could stay a little late.
- **Fixed:** Stop now works at every moment, also while Crosswire is still dialling or Windows asks for permission.
- **Fixed:** the window no longer stalls while Windows lists devices, and it looks for new devices less often in the
  tray.
- **Fixed:** an open window that is only waiting used far more processor time than it needed.
- The licence texts of the open-source software in Crosswire are installed with it (`THIRD_PARTY_LICENSES.txt`).

### Security

- Wrong PINs from somebody else no longer end a session that is running, and sending many guesses at once no longer
  gets past the limit of five. A PC that redials with an old PIN gives up after two refusals.
- The background service waits a quarter of an hour after five wrong PINs. Its settings, which hold the PIN, can only
  be read by administrators and the service, and its folder can only be changed by them. The installer does not follow
  a link put in that folder's place.
- **Phone:** a pairing link opened from outside the app only fills in the form; connecting takes a press on Connect.
  Scanning the code inside the app still connects at once.
- The installer and the firewall repair start Windows' own tools by their full path, so a file with the same name in
  the Downloads folder cannot take their place.
- Photos are only accepted from the phone, connections that have not paired yet are limited in number and size, and the
  virtual camera checks the picture size it is given.

## 0.6.0 - 2026-12-21

- **Which apps use your microphone.** Under a received microphone, the apps recording from the virtual cable right now.
- **Tray menu.** Saved PCs to connect to; while streaming, Mute microphone and Stop.
- **Wake-on-LAN.** A saved PC that doesn't answer is woken, and Crosswire connects when it appears.
- **Test sound.** A bell button plays two short notes on the other side.
- **Lip sync.** A received microphone is held back to match a received webcam (Settings, on by default).
- **Music quality.** Sent sound at 128, 256 or 510 kbit/s.
- **Bluetooth warning** for a headset's Hands-Free device.
- **Network check.** Round trip, loss and jitter to the other PC before connecting, with a tip for Wi-Fi.
- **Pairing code and known PCs.** Both sides show the same six digits; a saved PC that answers with another ID gets a
  warning.
- **Update from the other PC.** Fetch a newer Crosswire's installer from the paired PC, checked, installed on request.
- **Wait before anyone signs in.** An optional Windows service waits for a PC before anyone signs in.
- **Phone:** Mute and Stop in the notification, a Quick Settings tile, and a document camera button (photo to the PC's
  clipboard and Pictures\Crosswire).
- **Windows 10 camera.** On Windows 10 "Crosswire Camera" is a DirectShow camera for Zoom, Teams, browsers and OBS.
- **Ready for signing.** `scripts/build-installer.ps1` signs with Microsoft's Artifact Signing when its details are set
  (docs/SIGNING.md).
- **Follow the window in front.** Stay connected to several VMs or remote PCs; the one whose window is in front gets
  the microphone and webcam (Settings, Several VMs).
- **Camera off lets go of the camera.** A muted webcam closes the camera (its light goes out) and sends black, so
  another connection or app can use it.
- The status pill no longer covers the name in a narrow window.
- When the other PC presses Stop, this one now always ends the session too; before, it sometimes took it for a
  dropped connection and waited to reconnect.

## 0.5.0 - 2026-12-21

- **Saved PCs.** "Last connected" becomes a list of saved PCs, each with the set-up and devices used with it. Connect
  dials it again (at the address it is found at now, if it moved); the pencil renames it, makes it the PC to connect to
  at start-up, or removes it. Your last PC from earlier versions is carried over.
- **End-to-end delay.** Each stream shows its whole delay, from the sound or picture on one side to the speaker or
  screen on the other, and a new Delay tile shows it for the sound. Hover for the parts (capture and encoding, network,
  buffer, output device). Both sides now report their part to each other; with the phone or an older Crosswire the
  other side's part is missing, and the number is marked with a "+".
- **Low delay or Smooth.** A new setting under While streaming: Low delay (as before) or Smooth, which keeps more in
  reserve (sound at least 60 ms, video about 120 ms) for Wi-Fi and busy networks. It applies at once.
- **A better microphone.** "Reduce background noise" and "Even out my volume" for a sent microphone, a Test button
  with a level meter that works without connecting, and a volume slider for received sound (0 to 200 %).
- **The webcam on the graphics card, and 1080p.** H.264 is encoded by the graphics card when it has an encoder, else by
  OpenH264 as before. The webcam can be sent at 1080p, 30 fps. When the network loses packets the webcam's bit rate
  steps down, and it climbs back when the network is clean.
- **"Crosswire Camera" in 1080p.** The virtual camera now offers 1920×1080 as well as 1280×720, and the camera app
  (Teams, Zoom, a browser) picks. Frames go to it at their own size and are scaled to what the app asked for.
- **VB-CABLE comes with the installer.** The installer carries VB-Audio's free VB-CABLE package, unchanged. Where a
  received microphone has no virtual cable to play into, or the PC has no audio output at all, an Install VB-CABLE
  button starts VB-Audio's own setup (Settings > This PC has one too). VB-CABLE is donationware from www.vb-cable.com.
- **Just one app's sound.** Sent sound can come from a single app (a "Just one app" group in the list) instead of a
  whole output; the whole output stays the default. If the app is closed, silence is sent until it starts again.
- **Mini window.** While streaming, a small always-on-top bar with mute keys and Stop appears when Crosswire is
  minimised or in the tray. Its close button hides it until the next session; Settings can show it always or never.
- **A suggestion in a VM.** In a VM or a Citrix or Remote Desktop session, Borrow devices is marked "Suggested" and is
  picked on the first start; on a physical PC the first start picks Lend my devices. Any set-up can still be chosen.
- **No more "First camera".** The webcam picker lists real cameras only, webcams first and capture cards or virtual
  cameras last, so the camera picked by default is the one you mean. Crosswire's own virtual camera is never offered
  as a source.
- **Change devices while streaming.** The microphone, output and webcam pickers stay available during a session; a
  new choice takes effect at once, without reconnecting, and the other side's timing does not jump. If the new device
  will not open, the stream stays on the one it had and a warning says so.
- **Less audio delay where the network allows it.** The playout buffer no longer holds a fixed 30 ms: it measures how
  unevenly packets arrive and keeps just enough for that (about 15-20 ms with steady packets, more on Wi-Fi or from a
  device that delivers audio in bursts), and raises itself for a while after a gap.
- **The window fits its contents.** At start the window sizes itself so nothing needs scrolling, whichever set-up is
  picked, and stays inside the screen's work area. The set-ups are now a row across the top, and on short screens the
  pictures shrink, then hide, so the page still fits down to about 620 pixels of height.

## 0.4.0 - 2026-12-20

A redesign of both apps and a simpler way to connect.

- **An illustrated look.** Both apps get flat, sticker-style drawings in the logo's colours: tiles for the three
  set-ups, the headphones, microphone and webcam for each stream (greyed out when off), pictures for pairing and for
  nearby PCs, and a dark patch-bay photo behind the header. Amber buttons, dark displays for meters, the PIN and live
  numbers, and headings in Barlow Semi Condensed, bundled with the app ([docs/ART.md](docs/ART.md)); nothing is loaded
  from the internet.
- **Clearer set-ups.** "Main PC" and "VM or remote PC" are now **Lend my devices** and **Borrow devices**, and "Phone"
  is **Use my phone** ("My Android phone becomes this PC's mic, webcam or headphones"). Each tile shows which way each
  stream goes.
- **One choice, one button.** The "Connect to a PC", "Let a PC connect" and "My phone" tabs are gone: the connect
  panel follows the set-up (Lend my devices dials, Borrow devices waits with a PIN, Use my phone shows the QR code).
  A "connect the other way" link swaps who dials, for networks where only one direction gets through.
- **Send and Receive have arrows.** An orange arrow going out for Send and a steel-blue arrow coming in for Receive,
  on the switches, on each stream's picture and on the phone app's tiles ("To PC", "From PC").

## 0.3.0 - 2026-12-19

First public release: the first one built by CI from tagged source, with the Android app signed.

- **Renamed to Crosswire.** The project was "Multi-PC Streamer", then "Patchbay". The installer removes either
  old version, keeps the settings and replaces the old firewall rule and start-up entry.
- **Names that carry the author's name.** Everything Crosswire puts in a namespace shared with other programs now
  carries `KeyErrorFinn` (app identifier, Android package, installer publisher and registry key, firewall rule,
  start-with-Windows entry, log folder, shared-memory section), so another program called "Crosswire" cannot clash
  with it. The installer migrates the old entries.
- **A new look, with a flat design language.** Warm greys, orange for sending and steel blue for receiving, hairline
  dividers and monospace readings, on both the PC app and the phone. Less decoration, more room for the numbers.
- **A new logo, "Patch".** A patch-cable plug in charcoal and amber, used for the app, installer, tray, Android icon and
  notification. Eight concepts are kept in `assets/logo-concepts/`.
- **Phone app is signed and versioned** (`0.3.0`, version code 3). Updates install over the top; the signing key is
  kept by the maintainer, outside the repository.
- **Camera that stops and freezes.** The virtual camera and the received picture no longer freeze after repeated
  connects; the phone stress test (repeated connect/stop against one listener) is part of CI.
- **Repository for contributors.** Workflows (CI, release, charts), rules, guides, templates and a checker for the
  repository rules (`scripts/check-rules.py`).
- `scripts/deploy-vm.ps1` no longer assumes a VM name: pass `-VMName`, set `CROSSWIRE_VM`, or have only one VM running.
- The machine-specific `.cargo/config.toml` is no longer in the repository; `docs/cargo-config.example.toml` shows what
  it held.

## 0.2.0

- Mute without stopping, always-on pairing, start with Windows into the tray, activity drawer and toasts, a settings
  drawer that checks the virtual camera, VB-Cable and the firewall, and a phone screen with mute, flip camera and torch.

## 0.1.0

- Headphones, microphone and webcam between two PCs or a VM, an Android phone as microphone, webcam or headphones,
  pairing by PIN, connections that heal themselves, and the Windows 11 virtual camera.
