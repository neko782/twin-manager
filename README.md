<img src="assets/icon.svg" width="64" height="64" alt="">

# Twin Manager

Watch and hear, and when allowed control, another person's Windows PC or Android phone from Linux or Android. Made for
two people who trust each other: the person being watched agrees every time, unless they chose to accept automatically, and can always see it.

| | Shares its screen | Watches |
|---|---|---|
| Windows 10/11 | Twin Manager | |
| Android 13+ (64-bit ARM) | Twin Manager | Twin Manager Server |
| Linux | | Twin Manager |

Download it from the [releases](https://github.com/neko782/twin-manager/releases/latest).

## Use

1. On the PC or phone: open Twin Manager (**Sharing** is on from the start), tap **Create pairing code**, and send the code.
2. On Linux, or in Twin Manager Server on Android: paste the code, press **Pair**. Both screens show the same number; the other person compares it and confirms.
3. From then on: **Ask to watch**, and the other person accepts. **Ask for control** is a separate question.

Android control also needs *Settings > Accessibility > Twin Manager control*. For an app installed
from a file, Android may first require *App info > ⋮ > Allow restricted settings*.

Both sides need the same version of Twin Manager.

## Updates

The apps look for a new version at startup, twice a day and with **Check for updates**, and offer it with a button. Nothing is downloaded
or installed without a tap, and never during a session. Every update must be signed with an ML-DSA-87 key that is
built into the app and is not stored on GitHub, and must be newer than the installed version. GitHub sees the IP address of
whoever checks. Its servers only support 256-bit curves for the download itself, which is why nothing depends on that connection.

On Android, the system asks for permission to install the first time. On Linux and Windows, the app must be in a
folder you can write to.

## Prompts and switches

- Sharing switches on when the app is opened, so paired devices can ask.
- The app starts with the system: minimized at sign-in on Windows, and as a notification once the phone is unlocked
  after a restart on Android (only if notifications are allowed). Both have a switch for it in the app.
- Pairing, watching and control are each asked for on the shared device, above whatever is open. The button to decline
  counts down from 45 seconds and then declines by itself. After that, the same device cannot ask again for 30 seconds.
- On Android, prompts open above other apps once the accessibility service or *Display over other apps* is on.
  Otherwise they arrive as a notification.
- The person asking can type their own message for a request. It replaces the usual sentence in the prompt; the heading, the
  buttons and your device's name stay, so it is always clear what is asked.
- **Your name** in the watching app sets the name others see instead of the device's. A device that was paired under another name
  shows both, as in *Neko (laptop)*, so nobody can pose as another paired device.
- **Accept requests automatically** is off unless the person at the shared device switches it on there. Paired devices can
  then watch and control without asking; pairing still asks. As a safety measure it stays on through one restart of the
  device and is off after the next. Stopping a session or taking back control also switches it off.
  Android asks for its own screen sharing permission once when this is switched on, and again after a restart or whenever Android ended it.
- Whoever is at the device wins: when its own mouse is moved or its screen is touched, remote input is ignored for half a second.
- While watched, Windows shows a bar that is always on top and can be shrunk to a dot, and Android shows a notification plus its own
  screen sharing indicator. While controlled, Android also shows a floating bar that shrinks the same way.
- Off switches: **Stop**, **Pause**, **Take back control**, the main switch, `Ctrl+Alt+F12` on Windows, a Quick
  Settings tile on Android, or closing the Windows app.
- Remote input is ignored on Twin Manager itself, so a viewer cannot approve its own requests.

## Through Cloudflare

When the usual connection is slow or blocked, switch on **Go through Cloudflare** on Linux (not available in the Android app). Nothing has to be set up:
no account, no domain, no open ports, and nothing to install or change on the other device.

- The Linux app starts a [quick tunnel](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/do-more-with-tunnels/trycloudflare/)
  with `cloudflared` and asks the other device to continue there. An installed `cloudflared` is used; otherwise one exact
  version is downloaded once and only run if its SHA-384 matches.
- The session stays encrypted from device to device. Cloudflare ends the HTTPS around it, as it always does, but what is
  inside is the same TLS session as everywhere else, with the same pinned keys. It cannot read or change it.
- iroh is still used for pairing, for asking, and to tell the other device about the tunnel. If the tunnel
  does not work, the session runs over iroh, and the bar at the top says so.
- Both devices need a version that knows about this. Quick tunnels are free and come without any promises from Cloudflare.

## Picture quality

- Nothing is queued: a picture is only taken when the link is ready for it, so a slow link shows fewer pictures, not old ones.
- Bitrate, size and frame rate follow the speed of the link, from about 0.1 to 14 Mbit/s.
- AV1 is used if both devices have hardware for it, then HEVC, then H.264. Hovering over the device's name while
  watching shows which. H.264 also works without any hardware support.

## Sound

- What the shared device plays is sent along, as Opus at up to 96 kbit/s. The prompt says so, and **Share sound** on that
  device switches it off. The microphone is never recorded.
- Android needs the *record audio* permission for this. Some apps do not let their sound be captured, and calls never are.
- The watching app has a mute button. Sound that comes too late is dropped, so it stays with the picture.

## Security

Everything runs inside a TLS 1.3 session between the two devices, with a single allowed choice for each part:

| Part | Used |
|---|---|
| Key exchange | SecP384r1MLKEM1024 (P-384 and ML-KEM-1024 combined) |
| Device identity | ML-DSA-87, both sides, pinned when pairing |
| Traffic | AES-256-GCM, SHA-384 |
| Pairing | one-time 384-bit secret, HMAC-SHA-384 bound to the session, valid 10 minutes, plus a number to compare |
| Updates | ML-DSA-87 signature, SHA-384 |

No fallback exists. The implementation is rustls with AWS-LC; no cryptography is home-made.

[iroh](https://github.com/n0-computer/iroh) finds the other device, connects directly when possible and otherwise
goes through its public relays, or [through Cloudflare](#through-cloudflare). Its addresses are Ed25519 keys, which cannot be changed, so nothing above depends
on them: someone who broke one could disrupt or misroute a connection, not read it or pose as a paired device.

What this does not protect against:

- The relay and lookup servers, and Cloudflare if used, can see both IP addresses, and when and how much data flows.
- Whoever gets into either computer's user account can read that device's keys (`device.json`).
- Someone in control can do whatever the person at the device could do, apart from operating this app and,
  on Windows, administrator prompts, programs running as administrator and the lock screen.
- It has had no independent security review.

## Limits

- Windows shares the main monitor.
- On Android, drags follow the mouse live but slightly behind, and only one finger is possible. Apps that block screenshots appear black.
- Files and clipboard contents are not transferred.
- Twin Manager Server disconnects after a minute in the background.

## Build

On Linux, with Rust, MinGW-w64, NASM, CMake, FFmpeg, JDK 17 and the Android SDK and NDK:

```sh
rustup target add x86_64-pc-windows-gnu aarch64-linux-android
./build.sh              # or: ./build.sh linux windows android
cargo test -p twin-core
```

The results are in `dist/`. The Linux app uses the system's FFmpeg libraries, so rebuild it after a major FFmpeg update. Keep `android/release.keystore` and `android/signing.properties` (not in git): Android
only accepts updates signed with the same key.

`release.sh` publishes a version. If you publish your own fork, change `RELEASES` in `crates/core/src/update.rs` and make
your own key with `cargo run -p twin-core --example release -- keygen KEY crates/core/src/update.pub`.

## License

[0BSD](LICENSE). The released apps also contain other open source software, listed in `THIRD-PARTY.txt` of each release.
