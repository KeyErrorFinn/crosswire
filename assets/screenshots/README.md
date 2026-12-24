# Screenshots

Captures of the PC interface (`ui/`) and the phone page (`phone-web/`) running against a **simulated** session, made
with a headless browser at a fixed size. No real person, computer, address or camera is in them:

- The computers are called `STUDIO-PC`, `GAMING-PC`, `STREAM-PC`, `WORK-VM`, `TEST-VM` and "Living room"; addresses are
  `192.168.0.x`; the PINs and codes are made up. Device and app names in the lists are examples.
- The webcam picture is a drawing made for these screenshots, not a camera.
- Sound levels, bit rates and delays on the PC are invented numbers in the right shape.
- The phone screens run against the real PC code on the same machine, with the drawing as the camera; the PC's name is
  replaced with `STUDIO-PC` before each capture.
- In `pc-mini-desktop.png` the window behind the mini window is drawn; the mini window itself is a capture.

| File | Shows |
|---|---|
| `pc-live.png` | A running session on a streaming PC that gets all three streams: meters, end-to-end delay per stream, OBS using the microphone, the received webcam |
| `pc-mini-desktop.png` | The mini window over another program |
| `pc-mini.png`, `pc-mini-muted.png` | The mini window with everything on, and with the microphone and webcam muted |
| `pc-follow.png` | Two VMs connected at once; the one in front has the microphone and webcam |
| `pc-home.png` | The three set-ups, the per-stream switches, saved PCs and PCs found on the network |
| `pc-pairing.png` | Waiting for a PC with the PIN shown |
| `pc-phone.png` | The phone set-up on the PC |
| `pc-settings.png` | The settings drawer: appearance, Low delay or Smooth, lip sync, the mini window, several VMs, pairing |
| `pc-light.png` | The light theme |
| `phone-setup.png` | The phone app before connecting: the three uses as picture tiles, with the webcam options |
| `phone-live.png` | The phone sending its camera |
| `phone-sideways.png` | The same, with the phone held sideways |
| `phone-sound.png` | The phone as microphone and headphones |

`../social-preview.png` is the picture GitHub shows for links to the repository: `../social-preview.html`, with the logo,
the app's own font and `pc-live.png`, captured in headless Edge at 1280 x 640.

Add new screenshots the same way and list them here. Keep each under 1 MB (`scripts/check-rules.py`).
