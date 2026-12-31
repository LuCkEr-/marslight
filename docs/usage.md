# Marslight manual

- [Install](#install)
- [Updates](#updates)
- [Connect to a computer](#connect-to-a-computer)
- [Play up to four streams](#play-up-to-four-streams)
- [Hear several streams](#hear-several-streams)
- [Picture](#picture)
- [Shortcuts](#shortcuts)
- [Mouse, keyboard and controllers](#mouse-keyboard-and-controllers)
- [Sound output](#sound-output)
- [Read the stream diagnostics](#read-the-stream-diagnostics)
- [Settings, pairings and the log](#settings-pairings-and-the-log)
- [Command line](#command-line)
- [Environment variables](#environment-variables)
- [Known limits](#known-limits)

## Install

**Windows.** Run `marslight-…-setup.exe`. It installs Marslight for your user,
without administrator rights, and adds it to the Start menu. To remove it, use
**Installed apps** in the Windows settings. Your computers and preferences stay
in `%APPDATA%\marslight`.

To carry Marslight on a USB drive or keep it apart, unpack the zip to a folder
of your choice instead and start `marslight.exe`.

Neither is signed with a paid certificate, so Windows SmartScreen can stop the
first start with "Windows protected your PC". If you trust the download, choose
**More info** and **Run anyway**.

**Linux.** The AppImage needs x86-64, glibc 2.38 or newer (Ubuntu 24.04,
Fedora 39, Debian 13 and later) and a Vulkan driver. `ldd --version` prints
your glibc version. Make the file executable and start it.

```sh
chmod +x Marslight.AppImage
./Marslight.AppImage
```

The `.deb` is built for Ubuntu 24.04 and uses its FFmpeg. Install it with
`sudo apt install ./marslight_*.deb`.

**Check a download.** `SHA256SUMS` in a release shows whether a file arrived
complete. To check that GitHub built it from the published source, install the
[GitHub CLI](https://cli.github.com/), sign in with `gh auth login` and run
this in the folder with the file.

```sh
gh attestation verify Marslight.AppImage --repo LuCkEr-/marslight
```

## Updates

Marslight looks for a new version once a day and gets it by itself. It never
does any of this while a stream is open.

| Package | What happens to a new version |
|---|---|
| Windows, setup program or zip | It is installed when you close Marslight. **Restart to update** does that at once. |
| AppImage | It takes the place of the old file and opens the next time you start Marslight. |
| `.deb` | It is downloaded. **Install** then asks for your password. |

**Preferences → About → New versions** changes that. *Only tell me* waits until
you select **Update**, and *Off* looks only when you select **Check now**.

The same on the command line, whatever you chose there:

```sh
marslight update --check   # only say whether there is a newer version
marslight update
```

The project signs every update, and Marslight refuses one without a valid
signature. To look for it, Marslight asks github.com, which learns your IP
address and the version you have, and nothing else.

If an update fails, the version you have stays and Marslight says so. You can
always install a newer version over it by hand, without losing anything.
Marslight also has to be allowed to change its own folder, so a copy in a
protected one only tells you about new versions. One that you built with `cargo`
does not look for them.

## Connect to a computer

1. Start Sunshine on the host. Select the computer in the sidebar, or choose
   **Add computer** and enter its name or IP address. Add the HTTP port if it
   is not the usual one, for example `studio.local:48000`.
2. Select **Pair computer**. Marslight shows four digits. Enter them on
   Sunshine's PIN page while the request is pending. The library loads by
   itself after approval.
3. Choose an app to start streaming. For a first test, set
   **Preferences → Display** to H.264 and 1280 × 720 at 60 FPS. Changes save
   by themselves. **Done** returns to the library.
4. Choose **Disconnect** or press Ctrl+Alt+Shift+Q to leave the app running.
   **Resume** reconnects to it. **Quit app** ends it on the host, so save
   your work first.

**Preferences → Session → Quit the app after disconnecting** ends the app each
time you leave its stream, also by closing its window or Marslight. The app
keeps running if the connection is lost or the stream ends on the host, so you
can come back. Marslight waits for the host before it closes. Close the window
once more to leave within two seconds. An app that has not quit by then may
keep running. A stream follows the setting it was opened with.

While the library is visible, Marslight checks your computers in the
background, so one that wakes up or goes away changes state by itself. This
takes a few seconds, or up to half a minute while streams are open. Selecting
a computer that shows as offline checks it at once. Apps and covers stay on
disk and show up at once, also while a computer is offline. **Wake computer**
sends the wake signal through every network adapter and waits for the answer.

A paired computer is recognized by its certificate. If the host was
reinstalled or this client was removed there, Marslight says so and offers
**Pair computer** again. If another computer took over its address, it shows
as offline until it announces itself again or you add it by its new address.

**Sunshine on the same computer.** Connect to `127.0.0.1` for a preview.
Marslight sends no input and plays no sound for its own addresses, because
both would feed back into the stream. Use a second computer to test them.

## Play up to four streams

Start a stream, choose **Library** and start an app on another paired
computer. **Streams** returns to the running ones. Each Sunshine address uses
one of four slots. [Monitors](../packaging/MONITORS.md) explains how to open
several displays of one computer.

- Two streams sit **Side by side** or **Stacked**. **Auto** chooses from the
  shape of the window. A third goes below the first two and a fourth
  completes a 2 × 2 grid.
- Drag a computer name onto another tile to swap them, or use the arrows.
- Click a tile to select it. Only the highlighted tile receives input. While
  the mouse is captured, release it first with Ctrl+Alt+Shift+Z.
- **Enlarge** shows one stream alone and **Show all** brings the others back.
  Hidden streams keep playing sound unless you mute them or
  [hear only the selected one](#hear-several-streams).
- **F11** hides the toolbars. Press it again to bring them back. The picture
  keeps its shape, so black bars can remain.
- If one stream fails, its tile says why, with **Reconnect** and **Dismiss**.
  The others keep playing.
- Closing the main window disconnects all streams. The apps keep running,
  unless you chose to quit them.

To use separate windows, disconnect all streams and turn on
**Preferences → Session → Open streams in separate windows**.

Every stream adds to the network load and the decoder load. If four streams
stutter, lower their resolution or frame rate before the bitrate.

## Hear several streams

With two or more tiles, choose in the toolbar what you hear. **Preferences →
Sound → Sound of several streams** is the same setting, also for separate
windows. It applies at once. A single stream is always heard in full.

- **All** plays every stream on all speakers.
- **Placed** plays each stream on the speakers that match its place on the
  screen, and each tile shows which ones.
- **Selected** plays only the stream that receives your input. With separate
  windows that is the one whose window was active last, so the sound stays
  while you use the library or another program. While the selected stream
  still connects or ends, you hear another one that is live. The same goes for
  a [preview of this computer](#connect-to-a-computer), which has no sound.

The mute button is separate. A stream that you muted stays silent when you
select it, and after **Reconnect**, until you unmute it. A speaker without
waves marks a stream that is quiet only because another one is selected. A
click on it selects the stream.

**Placed** follows this table:

| Arrangement | Headphones or stereo | Quad, 5.1 or 7.1 output |
|---|---|---|
| Side by side | Left and right | Left and right |
| Stacked | Both on both sides | Front and rear |
| Three tiles | Left, right, and both sides | Front left, front right, rear pair |
| Four tiles | Left or right by column | One speaker per corner |

Select the surround layout of your output device in the system's sound
settings. Marslight can place a stereo stream on surround speakers. The
subwoofer only plays what the host sends for it. Enlarging a tile keeps its
speakers. On 5.1 the lower tiles use the surround pair. On 7.1 they use the
rear pair.

Separate windows use their position on the desktop under Windows and X11. A
minimized window keeps its last place. Wayland does not tell applications
where their windows are, so there Marslight assigns speakers in the order the
streams started. Use tiles for full control.

## Picture

**Preferences → Display** sets resolution, frame rate, bitrate and codec for
the next stream. The menus start with the size and refresh rate of your own
display, and **Custom** takes any other value. **Start streams in full
screen** is on the **Session** tab.

**Hardware decoding** is on by default.

- Windows decodes H.264, HEVC and AV1 through Media Foundation on Direct3D
  11, and the frames stay on the GPU until they are on the screen. HEVC and
  AV1 need Microsoft's video extensions for these formats. Many computers
  come with them, and the Microsoft Store has them.
- Linux tries NVDEC first and VA-API second. The frames pass through system
  memory on their way to the screen. In the AppImage, NVDEC needs NVIDIA's
  driver 470.57 or newer.
- If the GPU cannot decode the stream, Marslight continues in software.

**Codec: Auto** prefers what the GPU decodes: HEVC, then AV1, then H.264. If
it decodes none of them, Auto takes H.264, and HEVC for modes that are too
large or fast for H.264. With HDR it goes by what the GPU decodes in 10 bits.

Open the diagnostics after the picture appears to see which decoder is in
use. On Linux with several GPUs, `MARSLIGHT_VAAPI_DEVICE` selects the VA-API
adapter, for example `/dev/dri/renderD128`.

**HDR** streams arrive with 10 bits and are converted to standard brightness
and color on this computer. The stream then shows an **HDR to SDR** badge.
Marslight cannot drive a display in HDR yet. HDR needs HEVC or AV1. If the
host offers neither in 10 bits, the stream continues without it and says so.

**4:4:4** keeps colored text sharp at about twice the bitrate. It needs a host
that encodes it in AV1, or in HEVC if this computer runs Linux and its GPU
decodes that. Only HEVC in 4:4:4 cannot continue in software if the GPU fails.

**Preferences → Session → Keep the display awake** keeps the display on while a
stream is open, also if you only use a controller. Under Linux Marslight asks
the desktop, the X server and the Wayland compositor for that. If none of them
agrees, the log says so.

## Shortcuts

| Keys | Effect |
|---|---|
| F11, Ctrl+Alt+Shift+X | Full screen, and back |
| Ctrl+Alt+Shift+Z | Capture or release the mouse and system shortcuts |
| Ctrl+Alt+Shift+S | Show or hide the diagnostics |
| Ctrl+Alt+Shift+C | Hide or show the local pointer over the picture |
| Ctrl+Alt+Shift+V | Type the text of the local clipboard on the host |
| Ctrl+Alt+Shift+D | Minimize the window |
| Ctrl+Alt+Shift+Q | Disconnect. The app keeps running on the host, unless you chose to quit it |
| Start+Select+L1+R1 | Disconnect, from a controller |
| Select+L1+R1+X | Show or hide the diagnostics, from a controller |

The keys work anywhere on the page with the streams, also while a button at
the top has the keyboard. They are for the selected stream, or for the one
whose controls have the keyboard.

Minimizing and disconnecting wait until you let go of the letter. Otherwise
the window behind would get it, together with Ctrl.

If a browser or game on the host needs F11, turn off **Preferences →
Controls → F11 changes full screen**. This applies at once, also to open
streams. Ctrl+Alt+Shift+X still changes full screen.

The letters are those of Moonlight. Its shortcuts with E, K, L and M have no
counterpart. M is not needed, because a free pointer already sends positions
and a captured mouse sends motion. Ctrl+Alt+Shift+Z switches between the two.
With **Absolute positioning during capture** on, both send positions. That
setting applies to the next stream you start.

**Typing the clipboard** helps where the host has no access to it, such as a
sign-in screen. Marslight reads the clipboard only when you press the keys
and never writes the text to its log. A few points to know:

- The host types one character after the other, about 100 per second. Keys,
  clicks and what the pointer does after a click wait until the text is
  complete, so an Enter cannot land in the middle of it. Press the shortcut
  again to stop. During a longer text a message says so, also in full screen.
- If you switch to another window or stream before the end, the rest is not
  typed, and Marslight says so. Releasing the mouse or leaving full screen
  does not stop it.
- The program that holds the clipboard has one second to hand over the text.
  If it takes longer, or if you press a key or click before, nothing is typed.
- Only the first 2,000 characters are typed. Control characters are left out.
  Marslight says so in both cases.
- On Sunshine hosts, line breaks and tabs are pressed as Enter and Tab, so in
  a chat or a form the first line may already be sent. GeForce Experience gets
  the text in one piece. What it does with them depends on the program there.
- Sunshine on Linux types each character as Ctrl+Shift+U and its code, which
  not every program understands.

The library and the preferences work without a mouse, with the keyboard or a
controller. Only text, such as an address, needs a keyboard. On a Steam Deck
that can be Steam's own.

| Keyboard | Controller | Effect |
|---|---|---|
| Tab, Shift+Tab | D-pad or left stick, up and down | Next and previous control |
| Arrow keys | D-pad or left stick | Move between apps, and between the computers and the page |
| Left, Right | L1, R1 | Change the tab in Preferences |
| Enter or Space | A | Activate |
| Escape | B | Close a menu or question, or go back |

After a stream, Tab selects the app that you started, and an arrow key goes to
the one beside it. Enter and Space do nothing before that, so a key that was
still meant for the stream starts no app.

## Mouse, keyboard and controllers

By default the pointer moves freely and the host pointer follows its position
in the picture. Press **Ctrl+Alt+Shift+Z** to capture the mouse for games
that need relative motion, and again to release it. If the mouse cannot be
captured, the keys still give system shortcuts back to this computer. Turn on
**Preferences → Controls → Absolute positioning during capture** to confine a
desktop pointer to the picture instead. If you switch to another window,
capture returns with the focus in full screen, and with a click on the picture
otherwise. Leaving full screen also frees the mouse, until you click on the
picture.

Moonlight captures the mouse in full screen by default. Marslight leaves it
free and shows the shortcut for a moment. To capture without asking, turn on
**Preferences → Controls → Capture the mouse in full screen**, or add
`--capture-mouse` on the command line. The mouse is then captured when a
stream enters full screen, also at its start, and released when it leaves. It
stays free for previews of this computer, and while several streams share the
screen, because you need it to select one. To have it captured there, choose
**Enlarge** before you switch to full screen. The setting applies to the next
stream you start.

- Captured motion is read from the mouse itself, without the pointer
  acceleration or scaling of this computer.
- Wayland needs a compositor with the pointer constraints and relative
  pointer protocols. If it declines, the free pointer still works.

Marslight sends the position of each key, so the layout set on the host
decides which character appears. Use the same layout on both computers.
**Forward system shortcuts** sends combinations such as Alt+Tab to the host
while a connected stream has focus. On Wayland the compositor can refuse that
or keep some shortcuts for itself.

Controllers work for the selected stream, and sticks and triggers arrive
without an extra dead zone. For mouse control, hold **Start** alone for a
second and let go. The left stick then moves the pointer, the right stick
scrolls, and A and B click. Do it again to return to the game. **Keep a
controller connected** leaves the first controller plugged in on the host
while yours sleeps or reconnects. **Swap face buttons** exchanges A with B and
X with Y, in the library as well. The other controller settings only affect
streams.

**Allow input in the background** works on Linux with a single stream.
Windows gives controller input only to the focused window. On a Steam Deck,
bind a rear button to F11 in Steam Input to reach the toolbars from full
screen.

## Sound output

Sound plays on the system's default output. Marslight follows a change of
the default device under Windows and reconnects after an output disappears.
**Preferences → Sound → Stream audio format** asks the host for stereo, 5.1
or 7.1. The host itself stays quiet unless you turn on **Also play sound on
the host**.

Every stream has its own volume next to the mute button, and Marslight
remembers it for each computer. Very narrow tiles only show the mute button.

Marslight holds only as much sound in reserve as the network needs. After a
disturbance the delay shrinks again within a few seconds.

Linux uses PulseAudio, or PipeWire through its PulseAudio service, and falls
back to ALSA.

To send only Marslight to another output under Windows, set
`MARSLIGHT_WASAPI_ENDPOINT` to the ID of that device. List the IDs in
PowerShell, set the variable and start Marslight from the same window.

```powershell
Get-PnpDevice -Class AudioEndpoint -PresentOnly |
  Where-Object InstanceId -Like 'SWD\MMDEVAPI\{0.0.0.*' |
  Select-Object FriendlyName, @{ Name='EndpointId'; Expression={ ($_.InstanceId -split '\\')[-1].ToLowerInvariant() }} |
  Format-List
$env:MARSLIGHT_WASAPI_ENDPOINT = '<EndpointId>'
.\marslight.exe
```

If that output is missing, playback waits for it to return.

## Read the stream diagnostics

Click the **signal bars** on a stream or press Ctrl+Alt+Shift+S. Each stream
keeps its last 60 seconds, also while the panel is closed. **Stream
diagnostics** in Preferences opens the panel for every new stream.

| Section | Meaning |
|---|---|
| Codec and decoder | The negotiated format, and the decoder that produced the last frame. |
| Network | Round-trip time of the control channel, its variation and its peak. The video rate is the payload that arrived, so a still desktop shows far less than the set bitrate. |
| Lost and repaired | Video packets that stayed missing, and those rebuilt by forward error correction. A block that never arrived at all cannot be counted. |
| Decode | Average time per frame, conversion included. At 60 FPS it has to stay below 16.7 ms. On Windows a GPU decoder finishes the picture after that, so the time covers only the part of the processor. **Host** is the time the host spent on a frame. **Overflows** appears if the decoder fell so far behind that it had to start again from a new keyframe, and counts how often. |
| Receive to decode | How long a complete frame waited for the decoder. |
| Playback | New frames drawn per second, measured before the display shows them. Below it is the number of frames decoded since the stream began, and how many of the last second were replaced by a newer one before the window could draw them. |
| Decode to draw | From the finished picture to the drawing of the window. The time the display itself needs comes on top. |
| Audio | Sound waiting to be played, without the buffer of the device itself, and packets that were lost or could not be decoded. |

Values update every second. A dash means there was nothing to measure.

- **Round-trip time or loss jumps.** Try a lower bitrate on the same
  connection, then a cable.
- **Decode time is over the budget, or the panel names the decoder as the
  cause.** Check that a GPU decoder is in use, then try another codec.
- **Playback is lower than decoding.** Show fewer streams or lower the frame
  rate.

## Settings, pairings and the log

Marslight keeps `config.toml` (computers and preferences), `identity.toml`
(its certificate and private key) and `window.toml` (the place of the window
and its display) in one profile directory, the first of these that applies:

1. `MARSLIGHT_CONFIG_DIR`, if set.
2. A `portable` directory beside the program or the AppImage, if it exists and
   is writable. Create an empty one to carry Marslight on a USB drive.
   Marslight says so if it cannot write there.
3. `%APPDATA%\marslight` on Windows, `$XDG_CONFIG_HOME/marslight` or
   `~/.config/marslight` on Linux.

Anyone who has `identity.toml` can connect to your computers. Never share it.

If one of the files cannot be read, Marslight shows which one and why. **Start
fresh** renames it and creates a new one, so nothing is lost. Without
`identity.toml` you have to pair your computers again.

Several windows and commands can use one profile at the same time. Each adds
its own changes to the file and shows those of the others after a restart. The
empty `.lock` files beside it keep them from writing at the same moment.

Apps and covers for the offline library are kept in `cache` in that directory
if you use the first or second one. Otherwise they are in
`%LOCALAPPDATA%\marslight\library` on Windows and in
`$XDG_CACHE_HOME/marslight/library` or `~/.cache/marslight/library` on Linux.
Marslight loads them again if you delete them.

A new version of Marslight waits in `cache/update` in that directory or in
`marslight/update` beside `library` until it is installed. On Windows,
`setup.log` in there tells how the last installation went.

**Log.** `logs/marslight.log` and `logs/marslight.old.log` in the same
directory hold the settings, decoder and messages of each stream, the reason
it ended, problems with drawing the window and how updates went, up to 1 MiB
each. **Preferences → Session → Open log folder** opens them. They contain no
keys, PINs or certificates, but they can name your computers and folders, so
read them before you attach them to a bug report.
**Preferences → About → Copy diagnostics** never names a computer.

If a stream cannot start, the message names the ports that a firewall may
block and ends with the code to quote in a bug report.

**Forget** removes a computer from Marslight only. To revoke access, remove
the client in Sunshine's web interface as well.

## Command line

`marslight` without arguments opens the window. The other commands work with
the same profile and finish without a window, except `stream`.

```sh
marslight list
marslight pair studio.local 1234
marslight apps studio.local --csv
marslight stream studio.local Desktop --1080 --fps 120 --codec hevc
marslight wake studio.local
marslight quit studio.local
```

Of the packages, only the `.deb` makes `marslight` known to the shell. With the
others, type the path of the program instead: `./Marslight.AppImage`,
`.\marslight.exe` in the folder of the zip, or this in PowerShell after the
Windows setup program:

```powershell
& "$env:LOCALAPPDATA\Programs\Marslight\marslight.exe" list
```

- `pair` takes the four digits you then enter in Sunshine. The window is
  safer, because the shell keeps the digits in its history.
- A computer is named by its name, address or unique ID. A name or ID only
  ever reaches that computer. An address reaches whoever answers there.
- `stream` accepts an app name or an ID from `apps --csv`. It uses your saved
  preferences, and options change this stream only. Most preferences have one,
  see `marslight --help`. `--bitrate` is in kilobits per second and rounded up
  to whole Mbps, so `--bitrate 20000` asks for 20 Mbps and `--bitrate 1500`
  for 2 Mbps. The limits are those of Preferences: even sides from 256 to 8192
  pixels, 1 to 480 FPS and 1 to 500 Mbps.
- A desktop shortcut to `marslight stream` opens the window at once and shows
  problems there.
- `stream --quit-after` quits the app on the host when you leave the stream.
  `stream --exit-after` exits Marslight when its last stream ends without an
  error. With both, Marslight exits once the app has quit.
- `wake` needs the network address that the host reported while it was on.
- `quit` ends the running app on the host.
- `unpair` works with hosts that offer it. Sunshine does not, so revoke the
  client there.
- `test-ports` needs a compatible connectivity test server and fails if a port
  is blocked.
- `update` installs the newest version, see [Updates](#updates).

`marslight --help` lists every option. The exit code is 0 on success, 1 when
a command fails and 2 when it was not understood.

## Environment variables

| Variable | Effect |
|---|---|
| `MARSLIGHT_CONFIG_DIR` | Profile directory. |
| `MARSLIGHT_NO_DISCOVERY` | With any value, Marslight does not search the network for computers. Add them by address. |
| `MARSLIGHT_VAAPI_DEVICE` | Linux VA-API render node, for example `/dev/dri/renderD128`. |
| `MARSLIGHT_WASAPI_ENDPOINT` | Windows playback device ID. |
| `MARSLIGHT_UPDATE_URL` | Another address for updates, laid out like the releases on GitHub. They still need the signature of the project. |

## Known limits

- No HDR display output. HDR is converted to SDR.
- Decoded frames pass through system memory on Linux, which costs time at 4K.
  If the computer cannot keep up, it shows fewer pictures and the delay stays
  the same.
- The bitrate is fixed when a stream starts. The diagnostics can suggest a
  lower one for the next connection.
- Linux sound mixers list Marslight as `cpal-pulseaudio-` and a number, the
  name that its sound library uses.
- Touch, pen, controller motion, touchpads, LEDs and adaptive triggers are
  not supported.
- A GameStream host cannot check which app it is asked to quit. Marslight
  checks right before, but another client can change the app in between.
