# Bundled code and local changes

Marslight is licensed under the [GPL, version 3 or later](LICENSE). It
contains and links the software below. Packages also include
`THIRD_PARTY_LICENSES.html` with the licence text of every Rust crate in them,
collected by cargo-about from the versions in `Cargo.lock`.

- [Sources in this repository](#sources-in-this-repository)
- [moonlight-common-c](#moonlight-common-c)
- [GPUI](#gpui)
- [gilrs](#gilrs)
- [gilrs-core](#gilrs-core)
- [xattr](#xattr)
- [Icons and artwork](#icons-and-artwork)
- [Main dependencies](#main-dependencies)

## Sources in this repository

| Directory | Original | License |
|---|---|---|
| `vendor/moonlight-common-c` | [moonlight-common-c](https://github.com/moonlight-stream/moonlight-common-c) at `94c65fd364d17b223f00a8763c9a5d94a66cb8dd` | [GPLv3 with an app store exception](vendor/moonlight-common-c/LICENSE.txt) |
| `vendor/moonlight-common-c/enet` | [ENet fork](https://github.com/cgutman/enet) at `98dbb897ac4a7208038e0782cddedf89dcf0723a`, unmodified | [MIT](vendor/moonlight-common-c/enet/LICENSE) |
| `vendor/moonlight-common-c/nanors` | [nanors](https://github.com/sleepybishop/nanors) at `a9b1636f9c98dbfdd0daeaf6982ccd24d1c30f29`, unmodified | [MIT](vendor/moonlight-common-c/nanors/LICENSE) |
| `vendor/gpui-0.2.2` | [GPUI 0.2.2](https://crates.io/crates/gpui/0.2.2) from Zed Industries | [Apache-2.0](vendor/gpui-0.2.2/LICENSE-APACHE) |
| `vendor/gilrs-0.11.2` | [gilrs 0.11.2](https://crates.io/crates/gilrs/0.11.2) | [Apache-2.0](vendor/gilrs-0.11.2/LICENSE-APACHE) or MIT |
| `vendor/gilrs-core-0.6.8` | [gilrs-core 0.6.8](https://crates.io/crates/gilrs-core/0.6.8) | [Apache-2.0](vendor/gilrs-core-0.6.8/LICENSE-APACHE) or MIT |
| `vendor/xattr-0.2.3` | [xattr 0.2.3](https://crates.io/crates/xattr/0.2.3) | [MIT](vendor/xattr-0.2.3/LICENSE-MIT) or [Apache-2.0](vendor/xattr-0.2.3/LICENSE-APACHE) |

`vendor/patches` has every local change as a patch against these originals.
`refresh.sh` in it writes the patches, and CI uses it to check that they are
complete and that every changed file says so at its top. The sections below
give the reasons. They name files in Marslight's source, most of which are not
in the packages.

## moonlight-common-c

Three changes always apply: the packet counters, the sound startup and the
install rules. The others need a definition that Marslight's build sets, and a
standalone build without it behaves like the original.

- **Four copies.** With `MARSLIGHT_STREAM_SLOTS`, `CMakeLists.txt` builds the
  core, nanors and ENet once per stream slot, so each connection has its own
  globals, callbacks and clock. The first copy keeps the original names. The
  others take the prefixes `mars1_`, `mars2_` and `mars3_` from
  `marslight-namespace.h`. `build.rs` compares the symbol index of each copy
  and fails on a name without a prefix. After an update, build on both systems
  to find new symbols. The project also takes the include directory of the
  crypto library from the caller, and has install rules, which the original
  lacks.
- **Termination.** `MARSLIGHT_QUEUE_TERMINATION` in `src/Connection.c` calls
  the termination callback on the reporting thread, which only queues an event.
  The original starts a detached thread that could end a later session.
- **No startup motion.** `MARSLIGHT_NO_STARTUP_MOUSE` leaves out two mouse
  movements and their delays, so connecting in the background does not move the
  host's pointer. `tests/stream_input_isolation.rs` checks all four copies.
- **Prompt interrupt.** With `MARSLIGHT_PROMPT_INTERRUPT`,
  `LiInterruptConnection` also ends the TCP connection attempts, the wait for
  an RTSP reply and the pauses before another attempt, within about 100 ms. The
  original finishes them first, which takes up to 15 seconds. All timeouts are
  unchanged. The two helpers are in `src/Misc.c`. The connectivity test clears
  the interrupt that the last connection left behind.
- **Packet counters.** `src/RtpVideoQueue.c` counts packets that were repaired,
  and packets that were still missing when a block was given up. The structure
  in `src/Limelight.h` is unchanged and its comments name the units.
- **First sound.** Sunshine can send sound with its first packet. The receiver
  in `src/AudioStream.c` no longer drops the first 500 ms from Sunshine.
  `src/RtpAudioQueue.c` and its header start with the first block if its first
  data packet arrives on the block boundary, and track that state separately,
  because sequence numbers can start at zero. GeForce Experience keeps the
  original filter, and `Limelight-internal.h` declares the function that
  decides, for the tests. `tests/audio_startup.rs` covers both.

The core uses AWS-LC through the `aws-lc-sys` crate for encryption. Packages
include that crate's `LICENSE` with the ISC, Apache-2.0, BSD and MIT notices
of its parts.

## GPUI

The directory has the library, build script, resources and README of the
crate. Examples, documentation and integration tests are left out, and so are
their entries in `Cargo.toml`.

- **Video frames.** An opt-in path accepts RGBA images, and both renderers
  reuse the textures of retired frames through one policy in
  `src/platform/stream_tiles.rs`. Other images keep their format and cache.
  `RenderImage::from_pixels` leaves the pixels with their owner, which can use
  the memory again once the image is dropped.
- **Frames that stay on the GPU.** Under Windows an image can also be a shared
  Direct3D 11 texture. The atlas in `src/platform/windows/directx_atlas.rs`
  copies it on the GPU when it is painted, and tells the owner why it cannot
  open it, unless only GPUI's own device was lost.
- **A lost graphics device.** Windows takes the device away when a driver is
  updated or reset. A window that cannot have a new one yet, or could not
  change its size, draws nothing and tries again until it works. It never
  draws a scene with textures of the old device. The original stopped the
  program in these cases, and could also hang when a window was opened or
  closed at that moment. This follows later versions of GPUI in part.
  `tests/windows_lost_device.rs` covers it through a probe in
  `src/platform/windows/directx_renderer/probe.rs` that only debug builds
  contain, also with a device that was really removed.
  No test covers the way there: the thread that asks for the device after each
  refresh, and the messages that make a real window paint again.
- **Early drawing.** `Window::draw_early` draws as soon as the event loop is
  idle, instead of at the next refresh, and at most once per refresh. Windows,
  X11 and Wayland implement it.
- **Physical keys.** `Context::capture_physical_keys` and
  `Window::grab_keyboard` give a view every key by its position, before input
  methods and key bindings see it. X11 reports held keys as repeats, and
  Windows detects AltGr from the keyboard layout and drops the left Ctrl that
  comes with it. `physical_key_code` is public there, so that the program's own
  keyboard hook gives keys the same names. With Num Lock on, Windows reports
  Shift as up around a key of the keypad. The view does not get that release,
  and gets a real one that Windows kept to itself. Only the key behind it shows
  that a key was made up. If the keyboard hook of a program holds that one up,
  the view gets the made up key and its opposite right before the next one. The
  rules are in `src/platform/windows/made_up_keys.rs`.
  `tests/windows_made_up_keys.rs` covers them with messages written by hand,
  not with those of a keyboard.
- **Keys released together.** When two keys come up between two reads on X11,
  both are reported. The original kept only the last one, and the other stayed
  pressed.
- **Keys from a controller.** `DispatchEventResult` is public, so the program
  can send its own key events through the window and learn whether they were
  used.
- **Wheel travel.** `ScrollWheelEvent::wheel_delta` has the movement in 1/120
  of a notch, before the system's scroll settings apply.
- **When input happened.** `gpui::input_time` tells the display server's time of
  the key, click or wheel step that a handler works on, on X11 and Wayland.
- **Hooks for pointer capture.** X11 windows implement `HasWindowHandle`, and
  Wayland calls a registered function right after it has read the socket, so
  that events on another queue are handled at once.
- **Display modes and window positions.** `Window::display_mode` tells the size
  in physical pixels and the refresh rate of the current display on Windows,
  X11 and Wayland. `WindowOptions::restore_position` makes X11 window managers
  respect a saved position. The original asked for a place two pixels off, lost
  the position after a resize, dropped a request to start maximized or in full
  screen, and under Windows used the wrong scale for a window on a second
  display. The smallest size of an X11 window follows the scale of the display.
  A minimized window keeps the place it had, and the window learns its display
  from Windows after every move, because displays with different scales can
  cover the same logical coordinates.
- **Minimized windows are not active.** When the focus on X11 falls back to
  whatever is under the pointer, the window there hears of it, also while it is
  being minimized, and never that it is over. Windows can activate a minimized
  window without restoring it. The original took both for the real focus, so a
  window that nobody saw kept its input. `tests/x11_keyboard.rs` covers X11.
- **Pointer leaving the window.** Hover effects end when the pointer leaves,
  which the original only noticed at the next motion inside. Windows now
  reports it like Linux does.
- **Focus and pressed looks.** The focus style applies after the hover style, so
  a resting pointer does not hide where the keyboard is. A button that comes up
  before its press was drawn no longer stays pressed.
- **Images out of sight.** An image outside the visible part of a list is not
  copied to the atlas.
- **First picture on X11.** Events that arrive while GPUI waits for a reply are
  handled at once. The original left them queued, so a new window could stay
  black until the pointer moved. `tests/x11_first_frame.rs` covers it.
- **Closing a window on X11.** The program can quit or release a grab when it
  is asked whether a window may close. The original still held its own state at
  that moment and panicked. `tests/x11_close.rs` covers it.
- **Closing a window on Windows.** A window stops taking dropped files while it
  is being destroyed. The original tried that afterwards, which failed for a
  window that the user had closed, and kept it in memory.
  `tests/windows_close.rs` covers it.
- **Text before pictures.** The clipboard is read as text if it has any, on
  every system. Office programs also offer a picture of the text they copy,
  and the original took that on X11 and sometimes on Windows.
- **A clipboard that does not answer.** `App::read_clipboard_text` reads away
  from the UI thread and gives up after a limit. Another program has to hand
  the text over, and it can hang. The original waited four seconds for each of
  14 formats on X11 and without any end on Wayland, and closed the Wayland pipe
  twice. Pasting in a text field now has four seconds for everything, and so
  have files dropped on a Wayland window. `tests/x11_clipboard.rs` covers this
  and the text above. Windows refuses the clipboard as long as another program
  has it open. This read asks again until its limit, which
  `tests/windows_clipboard.rs` covers. Pasting in a text field asks once, on the
  UI thread, and changes nothing if it is refused.
- **Messages.** Marslight writes GPUI's warnings to its log, so the one about
  half of a character in `src/platform/windows/events.rs` no longer names it.
- **Shortened text.** `src/elements/text.rs` no longer reuses a layout from
  before the width was known, which cut text off without an ellipsis.
- **No console window.** `resources/windows/gpui.manifest.xml` asks Windows 11
  24H2 and later not to open one for a program that was started from Explorer.
- **Sampling.** The shaders for Linux in `src/platform/blade/shaders.wgsl` and
  for Windows in `src/platform/windows/shaders.hlsl` stop at the outer pixels
  of an image, which prevents dark seams and color from neighboring images when
  video is scaled up.
- **Wayland keymaps.** The keyboard handler in
  `src/platform/linux/wayland/client.rs` keeps the latest modifier state until
  a keymap arrives, ignores keys it cannot translate yet and keeps the last
  working map if a new one is invalid. The original stopped the program in the
  first case. The keymap is read from the start of its file after checking the
  size. The original mapped the file into memory, where one that is too short
  ends the program.
- **Shader compiler.** The build script looks for `fxc.exe` in the newest
  installed Windows SDK instead of one fixed version, and takes the first of
  several that are in `PATH`. `GPUI_FXC_PATH` still takes precedence.
- **Compiler warnings.** `src/taffy.rs` names a number type that newer
  compilers no longer infer without a warning.

## gilrs

The directory has the library and its controller database. Examples and their
dependencies are left out. The crate has no license file of its own, so the
directory has the standard text of the Apache License. `SDL_GameControllerDB`
keeps its own license.

The changed code is the force feedback thread in `src/ff/server.rs`. It is
called `gilrs-rumble`, which tells it from the thread that reads the devices.
It waits for work instead of sleeping for 50 ms, writes silence once instead of
all the time, and ends together with its owner after silencing every
controller. The original kept running, delayed each change and kept wireless
controllers awake. `Cargo.toml` turns off the warnings about deprecated names,
which Cargo hides for crates from its registry but not for local ones.

## gilrs-core

This is the part of gilrs that talks to the system. Its example is left out,
and the directory has the standard text of the Apache License for the same
reason as above. Only the Windows reader in
`src/platform/windows_wgi/gamepad.rs` is changed.

- **Reading rate.** Windows does not report changes, so a thread has to ask.
  The original asked every 8 ms at all times. Now it asks about every 1.5 ms
  while a controller is in use and for a minute after that, every 8 ms while
  all of them lie still, and once per second without one. A new controller
  ends that long wait.
- **Failed readings.** A controller that is unplugged while it is read no
  longer ends the thread, or repeats its last change until it is gone from
  the list.
- **Tests.** The loop is a function of its own, so that tests can run it with
  simulated controllers.

## xattr

GPUI's HTTP client pulls in `zed-async-tar`, which needs the 0.2 series. Linux
and Android report a missing attribute as `ENODATA`, and current versions of
`libc` no longer have the old alias. The change in `src/sys/mod.rs` uses the
current name.

## Icons and artwork

Most icons in `assets/icons` are by [Lucide](https://lucide.dev), under the
[ISC License](assets/icons/LICENSE-LUCIDE). Some of these come from Feather and
are under the MIT License in the same file. They are copies of the files in
[GPUI Kit v0.3.0](https://github.com/longbridge/gpui-kit), which is under the
[Apache License 2.0](assets/icons/LICENSE-APACHE).

The other icons, `grid.svg`, `link.svg`, `list.svg`, `monitor.svg`, `play.svg`,
`power.svg`, `refresh.svg`, `signal.svg`, `spatial-audio.svg`, `volume.svg`,
`volume-2.svg`, `volume-selected.svg` and `volume-x.svg`, the Marslight logo
and the horizon are part of this project.

## Main dependencies

Cargo downloads these. Their sources are not in this repository.

| Purpose | Software | License |
|---|---|---|
| Interface controls | `gpui-component` from GPUI Kit v0.3.0 | Apache-2.0 |
| Encryption | AWS-LC through `aws-lc-sys` | ISC, Apache-2.0 and others |
| H.264 in software | Cisco's OpenH264 through `openh264` | BSD-2-Clause |
| HEVC in software | `rusty_h265` | Apache-2.0 |
| AV1 in software | `filmcraft-av1` | MIT or Apache-2.0 |
| Sound | `opus-pure`, `cpal` | BSD-3-Clause, Apache-2.0 |
| Controllers | `gilrs` | MIT or Apache-2.0 |
| Signature of updates | `ring` | Apache-2.0 and ISC |

On Linux, the hardware decoder links the system's FFmpeg libraries, which this
repository does not contain. The AppImage is the exception. It bundles
libavcodec and libavutil 6.1.7 under the LGPL, version 2.1 or later, as
separate shared libraries. They are built with NVIDIA's headers from
[nv-codec-headers](https://github.com/FFmpeg/nv-codec-headers) 11.1.5.3, which
are under the MIT License. NVIDIA's driver itself is not included. The package
has both license texts and `packaging/linux/steam-deck.sh` with the exact
configuration. Releases carry both source archives next to the AppImage. The
package also contains the MIT-licensed
[AppImage runtime](https://github.com/AppImage/type2-runtime).

The Windows setup program is made with [Inno Setup](https://jrsoftware.org/isinfo.php),
copyright 1997-2026 Jordan Russell, portions copyright 2000-2026 Martijn Laan,
and contains its unmodified installer under the
[Inno Setup License](https://jrsoftware.org/files/is/license.txt).
