# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

The first release. Marslight streams from Sunshine hosts to Windows and Linux.
It is written for GameStream hosts (GeForce Experience) too, but has not been
tried with one yet.

### Added

- Up to four streams at once, as tiles in one window or in separate windows.
- Several monitors of one computer, with helper scripts that set up the extra
  Sunshine instances on Windows and Linux.
- H.264, HEVC and AV1 in software, and on the GPU through Media Foundation
  under Windows and NVDEC or VA-API under Linux.
- Stereo, 5.1 and 7.1 sound. Several streams play together, from their places
  on the screen, or only while they are selected.
- Pointer capture, by shortcut or whenever a stream is in full screen, system
  shortcuts and controllers with rumble. A controller can also move through the
  library and the preferences.
- Moonlight's shortcuts for full screen, minimizing and typing the text of the
  clipboard on the host. F11 can be left to the host.
- Live diagnostics for every stream.
- The display stays on during a stream, also if you only use a controller.
- Leaving a stream keeps its app running on the host, or quits it if you
  choose so in Preferences or with `--quit-after`.
- A command line for pairing, listing apps, streaming, waking and quitting.
- Portable profiles beside the program or the AppImage.
- A setup program and a zip for Windows, an AppImage for Linux and Steam Deck,
  and a `.deb` for Ubuntu 24.04.
- Signed updates. Marslight looks for a new version once a day, but never during
  a stream, and installs it when you close it. With the `.deb`, you choose
  **Install** and enter your password. Preferences → About → New versions changes
  that, and `marslight update` does the same on the command line.
