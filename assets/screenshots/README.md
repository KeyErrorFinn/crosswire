# Screenshots

Captures of the PC interface (`ui/`) and the phone page (`phone-web/`) running against a **simulated** session, made
with a headless browser at a fixed size. No real person, computer, address or camera is in them:

- The computers are called `STUDIO-PC`, `WORK-VM`, `MEDIA-PC` and "Living room"; addresses are `192.168.0.x`; the PIN
  and phone code are made up. The app names in the sound list (Spotify, Firefox) are examples.
- The webcam picture is a generated stand-in, not a camera.
- Sound levels, bit rates and delays are invented numbers in the right shape.
- The phone screens run against the real PC code on the same machine; the PC's name is replaced with `STUDIO-PC` before
  each capture.

| File | Shows |
|---|---|
| `pc-home.png` | The three set-ups, the per-stream switches with the microphone tools and webcam quality, saved PCs and PCs found on the network (dark) |
| `pc-pairing.png` | Waiting for a PC with the PIN shown |
| `pc-live.png` | A running session on the borrowing side: one app's sound sent, meters, end-to-end delay per stream, a volume slider, the received webcam |
| `pc-settings.png` | The settings drawer: appearance, Low delay or Smooth, the mini window, pairing and start-up |
| `pc-mini.png` | The mini window while streaming (one stream muted) |
| `pc-light.png` | The light theme |
| `phone-setup.png` | The phone app before connecting: the three uses as picture tiles, with the webcam options |
| `phone-live.png` | The phone app while connected |

Add new screenshots the same way and list them here. Keep each under 1 MB (`scripts/check-rules.py`).
