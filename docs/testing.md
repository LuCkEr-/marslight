# Testing Marslight

- [Automatic checks](#automatic-checks)
- [Updates](#updates)
- [Device checks](#device-checks)
- [Live test against Sunshine](#live-test-against-sunshine)
- [Linux interface](#linux-interface)
- [Four hosts on Linux](#four-hosts-on-linux)
- [Speaker placement on Linux](#speaker-placement-on-linux)
- [Speaker placement on Windows](#speaker-placement-on-windows)
- [Windows virtual surround](#windows-virtual-surround)
- [Input and sound across machines](#input-and-sound-across-machines)
- [Wayland protocols](#wayland-protocols)

Dated results are in docs/qa: [12 December 2026](qa/2026-12-12.md) and
[29 December 2026](qa/2026-12-29.md). The fixtures create temporary hosts and
profiles. They keep the network, display, sound and profile of the person
running them out of the test, and they filter codes and keys from what they
save.

## Automatic checks

These need no host, GPU or sound device. CI runs all of them.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --locked --no-default-features --all-targets
cargo test --locked -p gilrs -p gilrs-core --lib
python3 -B -m unittest discover -s tests -p 'test_*.py'
```

The Python tests need Python 3.12 and OpenSSL 3. Those of the steps in the
workflows run only on Linux.

On Linux, also run the scripts that need no display:

```sh
bash tests/linux-sunshine-monitors.sh   # monitor helper with a stand-in Sunshine
bash tests/linux-rtp-video.sh           # loss and repair counters
bash tests/linux-x11-input.sh           # input, clipboard and the main window on a private X server
```

The last one needs `xvfb`, `dbus-daemon` and a Vulkan driver. Mesa's software
driver is enough.

On Windows, in PowerShell 7.4 or newer:

```powershell
./tests/windows-sunshine-monitors.ps1
./tests/windows_spatial_meter.ps1 -SelfTest
./tests/windows_virtual_surround.ps1 -SelfTest
```

When you filter tests by name, check the reported count. A missing build
feature leaves the filter without a match, and Cargo still reports success.

## Updates

These build the real packages in two versions and let the older one update
itself. CI runs both. The versions exist only in a copy of the sources in
`target/update-test`. A throwaway key signs them, and
[tests/update_server.py](../tests/update_server.py) stands in for GitHub on
this computer. The packages are built without the slow optimizations. The first
run takes several minutes, later ones about three on a fast computer.

```sh
bash tests/update-linux.sh           # Ubuntu 24.04
```

```powershell
./tests/update-windows.ps1           # PowerShell 7.4 or newer
```

Both check that the old version stays and says why when a signature, a download
or a package is wrong, that a good update keeps its place, and that the window
offers it, restarts and tells the news.

**Linux** needs the [build packages](building.md#packages) for both kinds of
package and these. It needs no root, but unprivileged user namespaces and FUSE.

```sh
sudo apt-get install -y curl dpkg-dev fuse3 imagemagick iproute2 openbox python3 rsync \
  squashfs-tools tesseract-ocr tesseract-ocr-eng x11-utils xdotool xvfb xz-utils
```

Ubuntu 24.04 lets only the programs it knows use such namespaces. This lifts
the restriction until the next restart:

```sh
sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0
```

It runs these parts, or only the ones that you name, such as
`bash tests/update-linux.sh appimage window`:

| Part | What it does |
|---|---|
| `build` | Builds the packages. The other parts use the last ones. |
| `appimage` | Updates the AppImage on the command line, as you, also where it has to unpack itself because FUSE is missing. |
| `window` | Updates the AppImage from its window, on a private display without a network. In between, the file is moved away. |
| `deb` | Updates the `.deb` with the real `apt-get` and `dpkg` in a private copy of the system folders, also when Marslight is interrupted or killed meanwhile. It also calls the command that runs as root with folders that someone has prepared. A stand-in for `pkexec` gives the answers. |
| `system` | Never runs by itself. Installs the `.deb` on this very computer with `sudo`, lets the real `pkexec` update it and removes it again. Use it only on a disposable machine. |

If the window does not show what it should, a picture of the private display is
in `target/update-test/failed.png`.

**Windows** needs the tools for the [packages](building.md#packages) and
Python 3.12. The windows are on a desktop that is not on the screen and do not
look for computers on the network. The script installs Marslight for your user
and removes it again, so it stops if Marslight is installed already.

With the packages of the last run, this repeats the test without building.
[tests/private-desktop.ps1](../tests/private-desktop.ps1) runs any script on
such a desktop.

```powershell
./tests/private-desktop.ps1 ./tests/update-windows.ps1 target/update-test/packages
```

[tests/windows-setup.ps1](../tests/windows-setup.ps1) tries what can go wrong
with the setup program: a locked file, a damaged setup, Marslight that stays
open, a second update or the uninstaller at the same time, and files that are
not from Marslight. CI runs it with the same packages. It takes a good minute
and also stops if Marslight is installed.

```powershell
$old, $new = 'old', 'new' | ForEach-Object { Get-Item "target/update-test/packages/$_/*-setup.exe" }
./tests/private-desktop.ps1 ./tests/windows-setup.ps1 $old $new
```

To try an update by hand, start the server with the packages of the new version
and point the old one at the port that it prints. Its description lists the
ways in which it can misbehave.

```sh
python3 tests/update_server.py target/update-test/packages/new
MARSLIGHT_UPDATE_URL=http://127.0.0.1:PORT MARSLIGHT_CONFIG_DIR=/tmp/profile \
  target/update-test/packages/old/Marslight.AppImage
```

After `tests/update-windows.ps1`, the folder to serve is
`target/update-test/packages/served`.

## Device checks

Tests that need real devices are ignored by default. Name the ones you want.
Together they also play a tone, move the pointer and keep the session awake.

| Command | Needs |
|---|---|
| `cargo test --locked --lib default_audio_device_consumes_decoded_opus -- --ignored --nocapture` | A sound device. Plays a quiet tone for a quarter of a second. |
| `cargo test --locked --lib hardware_video:: -- --ignored --skip hardware_decodes_fixture` | A GPU that decodes H.264, HEVC and AV1. Windows needs the HEVC and AV1 extensions, Linux needs FFmpeg. |
| `cargo test --locked --lib formats_that_returned -- --ignored` | The same. Checks what the codec choice learns from the GPU. |
| `cargo test --locked --lib a_stream_returns_to_the_gpu -- --ignored` | The same. Simulates a GPU that fails and comes back. |
| `cargo test --locked --lib idle_lock_lasts_only_for_the_stream -- --ignored` | Linux with a running systemd login service. |
| `MARSLIGHT_BENCH_4K=1 cargo test --locked --release --test decoder_bench -- --ignored --nocapture` | An idle machine. |

The benchmark checks a moving stripe, warms up each decoder and measures 128
frames per size. Hardware times include the copy to system memory and the
color conversion.

## Live test against Sunshine

[tests/sunshine.rs](../tests/sunshine.rs) starts Desktop, checks 60 decoded
frames, disconnects, resumes the same app, checks another 60 frames and quits
the app. It goes through the real streaming stack without the interface.

1. Start a disposable Sunshine on HTTP port 48000 with a Desktop app that has
   no commands of its own. Leave it idle.
2. Run Marslight with an empty `portable` directory beside it, add
   `127.0.0.1:48000`, pair and choose H.264 at 1280 × 720.
3. Point `MARSLIGHT_QA_DIR` at that directory and run the test.

```powershell
$env:MARSLIGHT_QA_DIR = (Resolve-Path target/qa/portable).Path
cargo test --locked --test sunshine -- --ignored --nocapture
```

Keep the profile, the codes and full host logs private.

## Linux interface

[tests/linux-fixture.sh](../tests/linux-fixture.sh) starts two private X
servers and a temporary Sunshine, pairs through the window, then hands over to
[tests/linux-ui.sh](../tests/linux-ui.sh). That script clicks and types with
xdotool and reads the picture with ImageMagick and Tesseract. It checks the
clock and colors of the remote desktop, disconnect, resume, full screen, quit
and the diagnostics.

Use Ubuntu 24.04 with the [build packages](building.md#linux), a regular user
and a disposable machine. Displays `:91` and `:92` and the ports around 48000
must be free. The last verified host was
[Sunshine v2026.914.233613](https://github.com/SunshineStream/Sunshine/releases/tag/v2026.914.233613).

```sh
sudo apt-get install -y xvfb xauth x11-apps x11-utils x11-xserver-utils \
  openbox xdotool imagemagick tesseract-ocr tesseract-ocr-eng \
  fonts-liberation2 xfonts-base python3 iproute2 util-linux
cargo build --locked --release
bash tests/linux-fixture.sh
```

| Variable | Effect |
|---|---|
| `SUNSHINE_BIN`, `MARSLIGHT_BIN` | Programs to test. Default to `sunshine` on `PATH` and `target/release/marslight`. An AppImage works too. |
| `OUTPUT` | Directory for screenshots. They can show names from the local network. |
| `VK_ICD_FILENAMES` | Mesa's lavapipe manifest, to draw without a GPU. |
| `QA_VIDEO_CODEC` | `H264` or `Hevc`. The host must be able to encode it. |
| `QA_STREAM_SIZE` | Stream size, for example `3840x2160`. The host scales a 720p desktop. |
| `QA_CLIENT_DISPLAY` | Size of the client's display. |
| `QA_EXPECT_VAAPI=1` | Turn on hardware decoding and require VA-API. Combine with `MARSLIGHT_VAAPI_DEVICE`. |
| `QA_PROFILE_VIDEO=1` | Save 15 diagnostics readings as `profile-*.png`. |
| `QA_AUDIO_SOCKET` | A private PulseAudio socket with a null sink named `qa`. |

To compare two builds, keep the window size, renderer, host load and video
settings the same.

## Four hosts on Linux

[tests/linux-multistream.sh](../tests/linux-multistream.sh) starts four
Sunshine hosts, each in its own network namespace with its own display, color,
clock and sound server. It pairs them through the command line and then
drives the window. It needs the packages above and unprivileged user
namespaces.

```sh
QA_BOARD=1 OUTPUT=target/linux-qa/board bash tests/linux-multistream.sh
QA_BOARD=0 OUTPUT=target/linux-qa/windows bash tests/linux-multistream.sh
```

`QA_BOARD=1` tests tiles through [tests/linux-board.sh](../tests/linux-board.sh)
and `QA_BOARD=0` tests separate windows. `QA_POINTER=1` adds pointer positions,
full screen on a 4K grid and a check that selecting a tile does not click
through to the host. `QA_MONITORS=1` treats the hosts as monitors of one
computer. `QA_EXPECT_VAAPI=1` uses hardware decoding.

Sound is off by default, because the hosts run on loopback addresses. To
include it, install PulseAudio's utilities and run a separate daemon whose
only sink is a stereo null sink named `qa`. Set `QA_AUDIO_SOCKET` to the
absolute path of its socket, `PULSE_COOKIE` to its cookie and `QA_PULSE_HOME`
to a prefix with `bin/pulseaudio` and `lib/x86_64-linux-gnu`.
[The verifier](../tests/verify_mixed_streams.py) checks the sinks before it
listens and never saves sound.

## Speaker placement on Linux

Add `QA_SPATIAL=1` to the four-host run with sound. Create the null sink with
the layout you want to test and an explicit channel map:

- Stereo is `front-left,front-right`.
- 5.1 is `front-left,front-right,front-center,lfe,rear-left,rear-right`.
- 7.1 appends `side-left,side-right`.

Each host plays its own tone. The verifier records every speaker on its own,
requires all tones on their speakers for at least 600 ms at the same time and
rejects tones anywhere else.

## Speaker placement on Windows

This measures what the Windows client sends to the default output, using
hosts in WSL2. Other sounds on the desktop can disturb it. The meter opens no
microphone and changes no volume.

1. Copy the release program to a fresh directory and create
   `portable/config.toml` beside it. Leave `MARSLIGHT_CONFIG_DIR` unset.

   ```toml
   [stream]
   width = 640
   height = 360
   fps = 30
   bitrate_mbps = 3
   auto_adjust_bitrate = false
   codec = "H264"
   hardware_acceleration = false
   enable_gamepad = false
   keep_awake = false
   system_shortcuts = false
   absolute_mouse_mode = true
   ```

2. In WSL2 with NAT networking, install the packages for the Linux interface
   test. Set `CLIENT_EXE` to the WSL path of that copy, `SUNSHINE_BIN` to a
   Linux Sunshine and `QA_PULSE_HOME` as above. Run
   `bash tests/windows-spatial-hosts.sh`. It pairs the profile with four
   hosts named Mars 1 to Mars 4 and prints a temporary path.
3. Start the copy on Windows. Open Desktop on Mars 1 and Mars 2 and choose
   **Placed** in the toolbar. In PowerShell 7, run one check after each change in the
   window. Positions are listed in host order.

   ```powershell
   $qa = '/tmp/marslight-windows.12345678'
   $check = './tests/windows_spatial_check.ps1'
   & $check -HostsPath $qa -Positions 'left,right'
   # Drag Mars 1 onto Mars 2.
   & $check -HostsPath $qa -Positions 'right,left'
   # Restore the order and add Mars 3, then Mars 4.
   & $check -HostsPath $qa -Positions 'fl,fr,rl,rr'
   # Drag Mars 1 onto Mars 4.
   & $check -HostsPath $qa -Positions 'rr,fr,rl,fl'
   # Mute Mars 4, then use the arrow to move it to the top right.
   & $check -HostsPath $qa -Positions 'rr,fl,rl,fr' -Muted 4
   # Unmute it in place.
   & $check -HostsPath $qa -Positions 'rr,fl,rl,fr'
   ```

4. Repeat with two hosts in separate windows. Use `'front,rear'` with Mars 1
   above Mars 2 and `'direct,direct'` for the choice **All**.
5. Close the client and stop the host script with Ctrl+C. It also stops after
   40 minutes. Delete the portable profile.

## Windows virtual surround

This repeats the speaker test on 5.1 and 7.1 without surround speakers. It
needs the Steam Streaming Speakers driver on an idle output that is not the
default. The script changes the format of that one virtual device and restores
it byte for byte. Wait for `RESTORED` before closing the terminal, because
ending the process by force skips that.

```powershell
./tests/windows_virtual_surround.ps1 -InfoOnly
./tests/windows_virtual_surround.ps1 -Channels 6 -SwitchFile target/switch-71 -StopFile target/end-surround -Seconds 1200
```

In a second terminal, send only the test client to that device:

```powershell
$id = '<endpoint ID printed above>'
$qa = '/tmp/marslight-windows.12345678'
$check = './tests/windows_spatial_check.ps1'
Start-Process './target/windows-qa/marslight.exe' -Environment @{MARSLIGHT_WASAPI_ENDPOINT=$id}
& $check -HostsPath $qa -EndpointId $id -ExpectedChannels 6 -Positions 'fl,fr,rl,rr'
# Swap both diagonals.
& $check -HostsPath $qa -EndpointId $id -ExpectedChannels 6 -Positions 'rr,rl,fr,fl'
New-Item -ItemType File -Path target/switch-71
# Wait for SWITCHED and the Rear labels. The streams stay connected.
& $check -HostsPath $qa -EndpointId $id -ExpectedChannels 8 -Positions 'rr,rl,fr,fl'
New-Item -ItemType File -Path target/end-surround
```

## Input and sound across machines

A client on the host itself sends no input and plays no sound, so these need
a second machine or an isolated seat.

1. Start `python tests/windows_stream_target.py` on the host. The test card
   shows pointer positions and typed text and plays a signal on T. It handles
   input in its own window only and closes on Escape or after four minutes.
2. Stream that desktop. Capture and release the mouse, type, and compare with
   what the card shows.
3. Measure the signal. On Linux, pipe the monitor of the output through
   `tests/verify_stream_tone.py`:

   ```sh
   timeout 6s parec -d OUTPUT.monitor --rate=48000 --channels=2 --format=s16le --raw |
     python3 tests/verify_stream_tone.py
   ```

   On Windows, `./tests/windows_audio_meter.ps1 -Seconds 30` shows the level of
   Marslight and of the whole output.
4. Stop only a disposable sound server during playback, start it again and
   check that the sound returns while video and input continue.

## Wayland protocols

This opens its own connection to a compositor and creates pointer and
keyboard requests on a hidden surface, over several cycles. Point
`WAYLAND_DISPLAY` and `XDG_RUNTIME_DIR` at an isolated compositor with a seat.
The four variables make the test fail if an extension is missing.

```sh
MARSLIGHT_REQUIRE_POINTER=1 MARSLIGHT_REQUIRE_KEYBOARD=1 \
  MARSLIGHT_REQUIRE_SHORTCUTS=1 MARSLIGHT_REQUIRE_IDLE=1 \
  cargo test --locked --lib wayland_guest_queue_keeps_its_owners_display_and_surface_alive \
  -- --ignored --nocapture
```

It does not show that a compositor grants the capture to a real window. Check
that with live input.
