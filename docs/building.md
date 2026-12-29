# Building Marslight

- [Windows](#windows)
- [Linux](#linux)
- [Run and check](#run-and-check)
- [Features](#features)
- [Packages](#packages)
- [Vendored code](#vendored-code)

Marslight builds with stable Rust. `rust-version` in [Cargo.toml](../Cargo.toml)
names the release that CI uses. Cargo fetches the Rust dependencies and builds
the native ones, so the C and C++ tools below are needed on both systems.

NASM is optional but matters. Without it, the OpenH264 build silently leaves
out its SIMD code and H.264 software decoding is much slower. Set
`MARSLIGHT_REQUIRE_SIMD=1` to make the build fail instead, as CI does. If you
install NASM later, have both parts built again:

```sh
cargo clean --release -p openh264-sys2 -p marslight
```

`cargo clean -p` cleans one profile at a time. Leave out `--release` for a
debug build, here and below.

## Windows

Install these on Windows 10 or 11, x86-64:

- Rust with the MSVC toolchain
- Visual Studio 2022 or its Build Tools, with the C++ workload and a Windows SDK
- CMake and NASM, both on `PATH`

The build finds the shader compiler in the newest installed SDK. To use
another one, set `GPUI_FXC_PATH` to the path of its `fxc.exe`.

## Linux

On Ubuntu 24.04:

```sh
sudo apt-get install -y build-essential cmake git nasm pkg-config \
  libasound2-dev libfreetype-dev libudev-dev libxkbcommon-x11-dev \
  libavcodec-dev libavutil-dev \
  libvulkan1 mesa-vulkan-drivers fonts-dejavu-core
```

The two FFmpeg packages in the third line enable NVDEC and VA-API. Without
them the build prints a warning and decodes in software. If you add them
later, run `cargo clean --release -p marslight` so the build looks again.
FFmpeg 4 or newer is enough. The `ffmpeg` command does not include the headers.

Running the program needs a Vulkan driver and an X11 or Wayland session. Mesa
brings a software driver that works in a virtual display.

## Run and check

```sh
cargo run --locked --release
cargo test --locked --all-targets
cargo clippy --locked --all-targets -- -D warnings
```

Use the release profile to judge playback. [Testing](testing.md) covers the
live tests that need a host, a GPU or a sound device.

## Features

The default feature `full` turns on everything below. Building with
`--no-default-features` leaves the library, pairing, configuration and
command line, without streaming.

| Feature | Contents |
|---|---|
| `native-core` | moonlight-common-c, sessions, input capture. Part of every other feature |
| `software-video`, `software-hevc`, `software-av1` | H.264, HEVC and AV1 in software |
| `hardware-video` | GPU decoding. Needs at least one software decoder to fall back to |
| `audio-output` | Opus decoding and playback |
| `gamepad-input` | Controllers and rumble |

CI builds and tests each one on its own. To do the same for one feature:

```sh
cargo test --locked --no-default-features --features software-hevc --lib
cargo clippy --locked --no-default-features --features software-hevc --all-targets -- -D warnings
```

[build.rs](../build.rs) turns the combinations that the sources depend on
into short `cfg` names such as `video_player`.

## Packages

Every package carries the licence of each crate it links.
[cargo-about](https://github.com/EmbarkStudios/cargo-about) collects them, and
the scripts stop with an explanation if it is missing.

```sh
cargo install --locked --features cli cargo-about@0.9.3
```

Each script builds the release binary, starts the packaged program with an
empty profile and only then writes the package and its checksum.

**Windows zip**, in PowerShell 7.4 or newer. It links the C runtime
statically, so the program runs without the Visual C++ redistributable. The
result is in `target/windows-release`.

```powershell
./packaging/windows/package.ps1
```

**AppImage.** The script compiles the three FFmpeg decoders it bundles, with
NVDEC and VA-API, from a pinned source archive and pinned NVIDIA headers. The
build needs neither NVIDIA's driver nor its SDK. The build machine sets the
oldest glibc the AppImage runs on, which is 2.38 with Ubuntu 24.04. The script
fails if a newer build machine would raise it.

```sh
sudo apt-get install -y curl fuse3 libdrm-dev libva-dev python3 squashfs-tools
bash packaging/linux/steam-deck.sh
```

**Debian package**, for the release of Debian or Ubuntu it is built on.

```sh
bash packaging/linux/deb.sh
```

Both Linux packages end up in `target/linux-release`. To install without a
package, see [System installation](../packaging/linux/README.md#system-installation).

**Releases.** Set the version in `Cargo.toml` and run `cargo update --workspace`,
which writes it to `Cargo.lock` and leaves the dependencies alone. Move the
entries in [CHANGELOG.md](../CHANGELOG.md) under that version, commit the three
files and push a tag such as `v0.2.0`. The release workflow runs all checks,
builds the packages, signs where they come from and prepares a draft release to
review and publish. The [manual](usage.md#install) says how to verify a
download. A private repository gets no signature.

## Vendored code

`vendor` holds the sources that Marslight changes.
[VENDOR_NOTICES.md](../VENDOR_NOTICES.md) gives the reason for each change and
`vendor/patches` has them as patches against the original release.

```sh
bash vendor/patches/refresh.sh           # after changing anything in vendor
bash vendor/patches/refresh.sh --check   # what CI runs
```

Start every file you change for the first time with a comment that says
"Modified for Marslight, YEAR. See VENDOR_NOTICES.md.", or the script fails. It
downloads the original sources if Cargo has not done so already. Add new files
to git first, because it only compares tracked files. For a newly vendored
crate, add its checksum from the old `Cargo.lock` to
`vendor/patches/SHA256SUMS`.
