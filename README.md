<img src="assets/marslight.svg" width="64" height="64" alt="">

# Marslight

Stream up to four desktops at once from [Sunshine](https://github.com/SunshineStream/Sunshine)
and GameStream hosts, on Windows and Linux.

Marslight is a Rust rewrite of the ideas in
[Moonlight Qt](https://github.com/moonlight-stream/moonlight-qt). It uses the
same streaming core, [moonlight-common-c](https://github.com/moonlight-stream/moonlight-common-c),
with a new client around it, drawn by [GPUI](https://gpui.rs/). It is young
software. Read the [status table](#status) before you rely on it.

<p align="center">
  <img src="docs/images/library.png" width="49%" alt="The library of a paired computer">
  <img src="docs/images/board.png" width="49%" alt="Four streams side by side in one window">
</p>

## What it does

- **Four streams in one process.** Connect to four computers, to four
  monitors of one computer, or a mix. Arrange them as tiles in one window or
  give each its own window. Swap, enlarge, mute or disconnect one while the
  others keep playing.
- **Sound that follows the picture.** With several streams open, each one can
  play from its place on screen: left and right on headphones, one speaker
  per corner on a surround output. Or hear only the stream you selected.
- **Numbers you can act on.** Every stream keeps 60 seconds of round-trip
  time, loss, repaired packets, decode time and drawn frames, and names the
  decoder in use.
- **GPU decoding with a fallback.** H.264, HEVC and AV1 decode on the GPU
  where the driver allows it. If the GPU decoder fails, the stream continues
  in software.
- **Disconnect is not quit.** Leaving a stream keeps the app running on the
  host. Quitting is a separate, confirmed action, unless you choose in
  Preferences that leaving a stream quits its app.
- **A command line** to pair, list apps, start a stream, wake a computer or
  end the running app.

## Status

The table lists what is implemented. Automatic tests cover it, except for GPU
decoders and sound devices, which have [checks](docs/testing.md#device-checks)
to run by hand. The test records of [12](docs/qa/2026-12-12.md) and [29 December
2026](docs/qa/2026-12-29.md) say what was also tried with live streams. VA-API
has only been run through the driver of WSL2. Linux has so far run in virtual
machines and virtual displays only.

| | Windows 10 and 11 | Linux, X11 | Linux, Wayland |
|---|---|---|---|
| GPU decoding | Media Foundation, frames stay on the GPU | NVDEC or VA-API, copied through system memory | Same as X11 |
| Software decoding | H.264, HEVC, AV1 | H.264, HEVC, AV1 | H.264, HEVC, AV1 |
| HDR streams | Tone-mapped to SDR | Tone-mapped to SDR | Tone-mapped to SDR |
| HDR display output | No | No | No |
| Mouse capture | Raw input | Raw input | Needs the pointer constraints and relative pointer protocols |
| Keyboard | By key position | By key position | By key position |
| System shortcuts | Yes | Yes | If the compositor allows it |
| Sound | Stereo, 5.1, 7.1 | Stereo, 5.1, 7.1 | Stereo, 5.1, 7.1 |
| Controllers | Buttons, sticks, rumble | Buttons, sticks, rumble | Buttons, sticks, rumble |
| Motion, touchpad, LEDs, adaptive triggers | No | No | No |
| Touch and pen | No | No | No |

Not tried live yet: a host on another PC over a real network with its packet
loss, a real controller, system shortcuts on a remote host, 5.1 and 7.1 sound
from a host, an HDR picture from a real host, high display scaling, AMD and
Intel graphics cards, GameStream hosts (GeForce Experience), Windows 10, a
physical Steam Deck, physical Linux desktops, and sessions longer than a few
minutes.

## Install

Download Marslight from its [releases](https://github.com/LuCkEr-/marslight/releases)
or [build the packages yourself](docs/building.md#packages).

- **Windows.** Run the setup program, which needs no administrator rights. Or
  unpack the zip anywhere and start `marslight.exe`.
- **Linux and Steam Deck.** Make the AppImage executable and start it. It
  needs glibc 2.38 or newer. See the
  [Steam Deck steps](packaging/linux/README.md#steam-deck) for Gaming Mode.
- **Ubuntu 24.04.** Install the `.deb` with `sudo apt install ./marslight_*.deb`.

All of them [update themselves](docs/usage.md#updates), but never during a
stream. You can turn that off.

## Quick start

1. Start Sunshine on the computer you want to stream from.
2. Choose it in the sidebar, or use **Add computer** and enter its address.
3. Select **Pair computer** and type the four digits on Sunshine's PIN page.
4. Pick an app. **F11** switches to full screen. **Ctrl+Alt+Shift+Z** captures
   or releases the mouse for games, and a
   [preference](docs/usage.md#mouse-keyboard-and-controllers) does it in full
   screen by itself. **Ctrl+Alt+Shift+Q** disconnects. The manual lists
   [all shortcuts](docs/usage.md#shortcuts).
5. For a second stream, open the **Library** and start another app.

The [manual](docs/usage.md) covers layouts, sound, diagnostics, profiles and
the command line. To stream several monitors of one computer, see
[Stream multiple monitors](packaging/MONITORS.md).

## Build

With stable Rust, CMake, NASM and a C++ toolchain installed:

```sh
cargo run --locked --release
```

[docs/building.md](docs/building.md) lists the packages each system needs.

## Documentation

- [Manual](docs/usage.md)
- [Building and packaging](docs/building.md), [releasing](docs/releasing.md)
- [Architecture](ARCHITECTURE.md)
- [Testing](docs/testing.md) and the [latest test record](docs/qa/2026-12-29.md)
- [Contributing](CONTRIBUTING.md), [security](SECURITY.md) and [changes](CHANGELOG.md)

## License and credit

Marslight is free software under the [GNU General Public License](LICENSE),
version 3 or later.

It exists because of the [Moonlight project](https://moonlight-stream.org/).
The network protocol, error correction and control channel are Moonlight's
moonlight-common-c, and Moonlight Qt set the behaviour this client follows.
Marslight is a separate project and is not affiliated with Moonlight,
Sunshine or NVIDIA. [VENDOR_NOTICES.md](VENDOR_NOTICES.md) lists the bundled
code, its licences and every local change.
