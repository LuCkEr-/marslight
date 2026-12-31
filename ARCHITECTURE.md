# Marslight architecture

Marslight is one process that can hold four independent streams. The library
crate (`src/lib.rs`) contains discovery, pairing, configuration and streaming
and can be tested without a display or a GPU. It uses GPUI only where keyboard
and pointer capture need a window. The binary (`src/main.rs`) adds the
interface. Both have their modules in `src/`, and [Modules](#modules) lists
which belong to which.

- [Threads and ownership](#threads-and-ownership)
- [Data flow](#data-flow)
- [Modules](#modules)
- [Invariants](#invariants)
- [Decisions](#decisions)
- [Platform notes](#platform-notes)

## Threads and ownership

Each player view owns one `NativeStreamRuntime`. Dropping it stops the
connection and joins its threads. The boxes inside a stream exist once per
stream.

```mermaid
flowchart LR
    subgraph ui [UI thread, GPUI]
        library[Library] --> players[Players, up to four views]
        players --> board[Board or separate windows]
    end
    subgraph stream [One stream]
        runtime[marslight-native-stream<br>owns the session and its core lease]
        core[common-c threads<br>control, video, audio, input]
        video[marslight-video<br>decoder]
        audio[marslight-audio<br>Opus, output device]
        mouse[Captured mouse reader]
        device[Sound device callback]
    end
    pads[marslight-pads<br>all controllers, one per process]
    players -- commands, coalesced input --> runtime
    mouse -- motion and buttons --> runtime
    pads -- controller state --> runtime
    runtime -- rumble --> pads
    runtime -- FFI calls --> core
    core -- critical and control events --> runtime
    core -- encoded frames --> video
    core -- layout and packets --> audio
    audio -- PCM --> device
    video -- newest frame, one slot --> players
    runtime -- events --> players
```

Every arrow into a stream is a bounded queue, and every arrow back to the UI
thread is either a bounded queue or a single slot that holds the latest
value. HTTP requests and teardown run on GPUI's background executor. A launch
request can take two minutes, and pairing waits for someone to type a PIN, so
each has a thread of its own and the user can leave before the answer. The
same goes for everything that an update of Marslight waits for.
Such a thread can still ask the GPU what it decodes when Marslight ends. Under
Linux the exit handlers of NVIDIA's driver would crash beside it, so `main`
leaves without running any once everything is written. Windows ends all other
threads before a driver learns of the exit.

A stream that is still connecting cannot be left alone like that, because its
thread owns a copy of common-c. An interrupt therefore ends each wait for the
host within about 100 ms. Upstream does that for ENet only, and the vendored
copy adds TCP and RTSP. A name lookup cannot be interrupted, so the stream does
none. It connects to the address that answered the launch, and the route that
`route.rs` finds decides the packet size. common-c would ask a name server about
NAT64 first if the host has an IPv6 address.

A panic in one of these threads must not leave a stream half alive. What
happens instead depends on what the thread does for the stream:

| Thread | After a panic |
|---|---|
| `marslight-native-stream` | The stream ends with a message. Its `CoreLease` stops common-c before it unlocks the slot, so the slot can be used again at once. |
| `marslight-video` | A new decoder takes over. The third panic within 30 seconds, or one outside the decoder, ends the stream with a message. |
| `marslight-audio` | The worker starts again with the layout it had. The third panic within 30 seconds is shown as a sound failure, and the picture goes on. |
| `marslight-pads` | A new reader takes over the streams and releases what was held. The third panic within 30 seconds, also one while it starts, lets go of the controllers on the hosts and is shown as an input failure. |
| `gilrs`, which reads the devices for it | The same. The reader notices the panic, because it would get no more events. |
| `gilrs-rumble` | Only the rumble ends. |
| `marslight-raw-mouse` | The capture ends with a message and releases the buttons. |
| Threads that open a sound device | The attempt counts as failed and is repeated. |
| `marslight-awake`, one per stream under Linux | The display may go dark. The stream goes on. |
| `marslight-host`, when it works on an update | Nothing of that kind starts by itself until the next start. If someone had asked for it, the interface says so. |
| `marslight-update`, which receives a download | The file is incomplete, so its check fails and the download counts as failed. |
| `marslight-log` | Only the log ends. |

A panic in a common-c callback is caught there, because it must not unwind
into C.

The library keeps up to four players in `src/players.rs`, one per host. A
reservation counts from launch until the worker has stopped. A player reports
changes through a weak reference and the library checks which view sent them,
so a late message from a closed player changes nothing.

`Library` in `src/library.rs` is the view of the main window, and `Player` in
`src/player.rs` is the view of one stream, in a tile of the board or in a
window of its own. A player copies the settings it was opened with and saves
nothing itself. The volume, the only setting it can change, goes to the
library, which has the current configuration. A build without a video decoder
cannot open a stream, so `src/player/stand_in.rs` puts a type without values in
the place of the player there.

## Data flow

**Video.** common-c assembles a frame and its callback copies it into the
stream's queue of 15 frames. If that queue is full, the callback asks for a
keyframe instead of waiting, and the decoder thread drops what is still
queued. The decoder thread takes frames in order and publishes only the newest
picture. When it falls behind, it still decodes every frame, because later
ones refer to them, but skips the copy and conversion of those that nobody
will see. Windows converts them anyway, because that takes half a millisecond.
A one-slot notification wakes the window, which takes the picture when it
draws. A picture that is replaced before that is counted and never uploaded.

When error correction cannot rebuild a frame, common-c asks for a keyframe or
for a repair: the host encodes the next picture from an older one that did
arrive, and common-c holds back everything in between. At a constant bitrate a
keyframe gets no more bytes than any other picture, so it is blurred for
several frames. The repaired picture is not, but Sunshine sends it one frame
later than it would send a keyframe.

Sunshine repairs losses only on an NVIDIA GPU under Windows, and only while it
still keeps a picture from before the loss. It gives up when the next picture
is more than four frames after the first lost one with HEVC, or more than three
with AV1 (measured with 2026.914). It then sends a keyframe after all, and that
one frame later too. So a stream asks for repairs only on a local network,
where the request arrives within a frame, and with AV1 only up to 60 FPS: two
lost frames in a row are too many for it, and at high frame rates a short
disturbance costs that many. `NativeSession::decoder_capabilities` decides this
once, before the start. H.264 never asks. Asking also lifts the limit of one
reference picture for the whole stream, even if the host never repairs a loss.
Such streams have not been tried with a host other than Sunshine on NVENC under
Windows.

The decoder has to ignore the gap too. Media Foundation, NVDEC and both
software decoders returned the same pixels as without the loss, at 1080p and 4K
and in 8 and 10 bits. NVDEC did so in 4:4:4 as well. The only GPU in this
comparison was an NVIDIA one. Media Foundation is trusted on the others because
Moonlight does the same there. VA-API is left out until someone has compared
it: `hardware_does_not_miss_a_lost_picture_that_nothing_refers_to` is the test
to run on an AMD or Intel GPU, on both systems.

An older picture is no help to a decoder that starts in the middle of a
stream or stopped at an error. `NativeSession::request_idr` therefore makes
common-c wait for a real keyframe and drop any repaired picture before it. If
the stream has moved to a decoder that does not ignore gaps, the decoder
thread asks for a keyframe after each of them.

A unit can also arrive complete and be damaged. OpenH264 holds on to what is
left of such a unit and would then refuse every later keyframe, so
`H264Decoder` continues with a new one. OpenH264 and the AV1 crate can drop a
damaged unit without an error, so there a unit without a picture counts as one.
With HEVC the next picture misses its reference and reports it.

The first keyframe is requested at once. If it fails as well, the next request
waits until half a second after the last one. common-c passes on every request,
and a host that answers each of them sends nothing but keyframes.

`src/hardware_video.rs` decodes on the GPU, with Media Foundation on Direct3D
11 under Windows and with NVDEC or VA-API through `native/hardware_video.c`
under Linux. When it reports an error or produces nothing for 16 packets, the
thread switches to the software decoder of the same codec and asks for a
keyframe. A GPU that had shown pictures of this stream is tried again after 1,
2, 4, 8 and 16 seconds, which outlasts a driver update. Windows keeps each
frame on the GPU: the decoder converts it into a shared texture, and GPUI
copies that into its atlas when it draws. Linux copies the frame to system
memory. Two Media Foundation extensions need help: the AV1 one is drained when
a unit returns no picture, and the colour matrix of HEVC is read from the
stream, because the other one does not report it.

`src/media/convert.rs` turns every picture that ends up in memory into RGBA,
from both the software decoders and the Linux GPU decoder, and
`src/media/tone_map.rs` brings HDR10 down to the sRGB window. The Windows
shader `src/hardware_video/convert.hlsl` uses the same matrices, ranges and
tone mapping on the GPU. Only the colour samples of 4:2:0 are spread
differently: the shader interpolates between them, and the processor repeats
them, which is faster and leaves coloured edges slightly blockier.

Pictures in memory come from the `PicturePool` of their decoder and return to
it when the window drops them. A new buffer for every picture costs a quarter
to a half of the conversion of an SDR picture, for page faults and zeroing.

**Codec choice.** `src/streaming.rs` decides once per launch. Auto takes HEVC,
AV1 or H.264 on the GPU, in this order, if the GPU has returned a picture for a
built-in test keyframe. For an HDR stream that has to be a keyframe with 10
bits, because a GPU can decode a codec in 8 bits only. Without a GPU it takes
H.264 up to level 5.2 and HEVC above. H.264 is never used above 4096 pixels.
HEVC in 4:4:4 has no software decoder, so it is requested only if the GPU has
passed that test too.

**Sound.** The layout and the packets of a stream share one queue, so a
packet can never overtake its layout. The audio thread decodes Opus, maps
channels, places the stream among the speakers and writes the result to a
lock-free ring. The device callback reads from it and decides what to play:
it starts with about two packets in reserve, shortens or stretches the sound
in splices of a few milliseconds when the reserve drifts, and fades whenever
the sound stops or resumes. It never allocates and never waits for a lock.
After a stall the excess delay is gone within a few seconds. Only the depth
that the network needed during the last minute stays, never more than 80 ms.
WASAPI converts the sample rate of mono and stereo outputs. ALSA and surround
outputs that do not run at 48 kHz use the filter in `audio/resample.rs`.
Devices are opened and closed away from the audio thread, because a driver
can take seconds to answer. A device that fails is replaced by the current
default one, and so is one that stops asking for sound for three seconds.

`src/players/sound.rs` decides what each of several streams plays: everything,
the speakers at its place on the screen, or nothing while another stream is
selected. A preview of this computer has no sound, so selecting it leaves the
sound where it was. That silence is not the mute button of the user, which
stays as it is. Both only stop the output. The stream keeps decoding at its own
pace, and the callback fades within 5 ms, so the sound moves to another stream
without a click or a delay.

**Input.** GPUI offers every key by its physical position before anything
else can use it. `src/player/input.rs` handles the local shortcuts and sends
the rest to the focused stream, and `src/keymap.rs` remembers which code each
held key was sent with, so its release always matches. A captured mouse does
not go through the window. Its reader sends motion and buttons straight to
the stream's queue, which checks the focus under its own lock. That would let
a click overtake the Ctrl key before it while the window is busy, so
`src/platform/click_order.rs` holds a click back until the window has handled
the older keys and wheel steps, for at most 250 ms. Motion that waits in the
queue coalesces, and button and key events keep their order around it. Losing
focus releases every key and button that the host still sees as held.

`src/player/capture.rs` looks at every frame whether the stream has begun or
stopped filling the screen, because the desktop, a key, a button and the start
of a stream can all cause that. It captures the mouse if the preference says
so. Leaving full screen always frees the mouse, because the controls above the
picture need it. A capture by shortcut then waits for a click on the picture,
and one that came with full screen is over. The shortcut gives back the mouse
and the system shortcuts, so whatever captures the mouse again takes both. A
stream takes neither before it is connected, so Alt+Tab leaves one that hangs,
nor while a control above the picture has the keyboard. If the shortcut is
pressed there, the picture gets the keyboard first.

A local shortcut belongs to whoever had its key when it went down, also if the
F11 setting or the modifiers change before it comes up. Minimizing and
disconnecting wait for that release, because the next program would get the
repeats of a letter that is still down. The program that owns
the clipboard can hang, so typing its text starts with a read on another
thread, for at most one second. Once the text is there, everything goes up that
the host sees as held, which is usually the modifiers of the shortcut.
`HeldKeys` then ignores the real releases. The queue in
`src/native_runtime/commands.rs` hands out a text one character at a time with
a pause in between, because hosts garble characters that share a packet and
lose key events that come too fast. Keys and clicks wait behind the text, and
the pointer and controllers pass it. Only a click holds the pointer back,
because it belongs to its place. Losing the focus drops the text, but releasing
the mouse does not.

**Hosts.** `HostManager` in `src/backend/manager.rs` is the only entry for the
interface and the command line. It returns typed errors and never touches UI
state. Public server information can introduce a new host. A paired host has
to present its saved certificate before its answers count, also when it shows
up under a new address. Another computer at that address never inherits its
name, its record or its apps. `src/library/host_watch.rs` decides when the
visible library asks its hosts again and which late answers to ignore. While
streams play it asks rarely and leaves their hosts alone, and behind a board
it asks nobody. A host whose stream has ended is asked once right away, because
the app may be gone too.

**Profile.** Several processes and background tasks can change the profile.
Each works on its own copy and `AppConfig::update` merges only its changes,
setting by setting, into the file while it holds a lock. What could not be
saved is saved with the next change. `src/config.rs` chooses the directory once
per run, so pulling out a portable drive never splits a profile in two.

## Modules

The interface, which belongs to the binary. A file below `library/`, `player/`
or `players/` is a part of the module that the folder is named after, and other
modules reach it only through that module. In a row, names after the first are
in the same folder:

| Path | Responsibility |
|---|---|
| `main.rs` | Arguments and the main window |
| `library.rs` | `Library`, the main window: its state and the frame around its pages |
| `library/sidebar.rs`, `notice.rs` | The list of computers, the messages above a page |
| `library/host_page.rs`, `apps.rs`, `covers.rs`, `latency.rs` | The page of one computer, its apps, their cached covers, how fast it answers |
| `library/setup.rs`, `actions.rs` | Adding a computer and pairing, the actions that ask first: quit, unpair and forget |
| `library/hosts.rs`, `host_watch.rs` | Finding, checking and waking computers, when to ask again and which answers count |
| `library/launch.rs`, `monitors.rs` | Opening a stream, all monitors of one PC at once |
| `library/navigation.rs` | Moving through the pages with arrow keys and a controller |
| `library/startup.rs`, `window_placement.rs` | Recovery from an unreadable profile, place of the window |
| `library/updates.rs` | When to look for a new version of Marslight and who does the work |
| `library/updates/flow.rs`, `words.rs`, `bar.rs` | What may follow what, how the interface says it, the bar above the pages |
| `library/preferences.rs` | The preferences around their tabs |
| `library/preferences/display.rs`, `sound.rs`, `controls.rs`, `session.rs`, `about.rs` | One tab each |
| `library/preferences/updates.rs` | The section about new versions on the last tab |
| `library/preferences/switches.rs`, `menus.rs`, `options.rs`, `custom.rs`, `rows.rs` | What the tabs are made of: switches, menus and their choices, typed values, rows |
| `library/window_tests/updates.rs` | Tests of the updates in a real window |
| `player.rs` | `Player`, the view of one stream |
| `player/picture.rs`, `toolbar.rs`, `notices.rs` | The picture and what lies over it, the controls above it, which messages it shows for how long |
| `player/events.rs`, `input.rs`, `typing.rs` | Stream lifecycle, input on its way to the host, typing the clipboard there |
| `player/capture.rs` | What full screen means for the mouse |
| `player/sound.rs` | Volume of one stream and place of its window |
| `player/diagnostics.rs`, `diagnostics/panel.rs` | 60 seconds of samples per stream and their charts |
| `player/stand_in.rs` | Takes the place of `player.rs` in a build without a decoder |
| `players.rs` | `Players`, all open streams and what follows when one ends |
| `players/board.rs`, `sound.rs` | Tile layout and the controls above it, which streams are heard and on which speakers |
| `players/quits.rs` | Quitting the app of a stream that the user left, and closing Marslight after that |
| `theme.rs`, `elements.rs`, `assets.rs`, `page_scroll.rs` | Palette, small shared elements, embedded artwork, scrolling with the keyboard |
| `fullscreen.rs`, `scene_images.rs` | Full screen state of a window, lifetime of video textures between decoder and window |
| `supported.rs`, `sound_output.rs`, `own_thread.rs` | What this build can play, the sound device in words, work that takes minutes |

The library crate, which knows nothing about the interface:

| Path | Responsibility |
|---|---|
| `cli.rs` | Command line |
| `logging.rs`, `logging/toolkit.rs` | The log file and its writer thread, what GPUI and its renderer report |
| `config.rs`, `discovery.rs`, `route.rs` | Saved hosts and settings, mDNS and direct probing, the adapter that leads to a host |
| `update.rs`, `update/` | New versions of Marslight: finding, checking and installing them, for each kind of package |
| `backend/` | HTTP and TLS, pairing, apps and their cache, launch parameters, Wake-on-LAN |
| `protocol.rs`, `streaming.rs` | Stream settings, their limits and the automatic bitrate, codec negotiation |
| `input.rs`, `keymap.rs` | Input events and local shortcuts, physical keys and their codes |
| `native_runtime.rs` | Connection worker, its events and shutdown |
| `native_runtime/commands.rs` | Commands and coalesced input for one stream |
| `native_runtime/video.rs` | Decoder choice, recovery and the video worker |
| `native_runtime/audio_worker.rs` | Audio decoding, device recovery |
| `native_runtime/restarts.rs` | How often a worker may start again after a panic |
| `native_runtime/gamepad.rs`, `gamepad/`, `gamepad_focus.rs` | The controller reader, slots, mouse control, steps for the pages and rumble, and which stream may read them |
| `session.rs`, `session/`, `ffi.rs` | Safe wrapper around one copy of common-c: its lease, callbacks and queues, and the input it still holds down |
| `session/failure.rs` | What a failed or ended connection means for the user |
| `media.rs`, `media/software.rs` | Decoded pictures, the software decoders |
| `media/convert.rs`, `tone_map.rs` | YUV to RGBA, HDR10 to SDR |
| `media/pool.rs` | Reuses the memory of pictures |
| `media/loss_clips.rs` | Short streams in which pictures get lost, for the tests of every decoder |
| `streaming/probes.rs` | One picture per format, to ask a GPU what it decodes |
| `hardware_video.rs`, `hardware_video/` | GPU decoders for Windows and Linux |
| `audio.rs`, `audio/` | Opus, playback reserve, output layouts, placement, device startup |
| `platform.rs`, `platform/` | Pointer and keyboard capture on each system, keep-awake, console, end of the process |

`build.rs` compiles the native code and defines the `cfg` names used across
the sources. [docs/building.md](docs/building.md#features) lists the features.

## Invariants

1. The UI thread never waits for the network, a decoder, a sound device,
   common-c, or the owner of a clipboard that is typed on the host.
2. A common-c callback copies its data into a bounded queue and returns. It
   never waits for Rust code on another thread.
3. One `CoreLease` guards one copy of common-c from start until its last
   callback has returned. A new stream cannot reuse the copy earlier, also
   not after a panic. If common-c never finishes stopping, the slot stays taken.
4. The termination callback only queues an event. The worker that started the
   connection stops it.
5. An interrupt carries a connection ID, so cancelling an old attempt cannot
   stop the one that now uses its slot.
6. A codec is offered to the host only if a software decoder for it is
   compiled in, so losing the GPU does not end a stream. HEVC in 4:4:4 is the
   one exception, and its stream ends with advice.
7. Every platform change (pointer grab, keyboard hook, inhibitor, keep-awake)
   belongs to a guard that undoes it on drop. Only the keyboard hook may stay a
   little longer, until the keys that it took are up. It takes no others then.
8. Every input event has one source. Captured motion replaces GPUI's motion
   and is never added to it, and a system shortcut comes either from the
   keyboard hook or from the window.
9. Settings are copied into a stream when it starts. Later changes apply to
   the next one, except where a setting is explicitly live. Those are the sound
   of several streams and whether F11 changes full screen. The library passes
   them on, because a player cannot read the library while that opens a window.
10. Host certificates and the client key are written to a complete new file
    that then replaces the old one.
11. The log never contains keys, PINs, certificates, complete URLs or text
    from the clipboard. The warnings and errors of GPUI go there too, so look
    through them after an update of GPUI.

Changes that cross one of these need a test for it. The most useful places
are `src/session/slot_tests.rs`, `src/session/loss_tests.rs`,
`src/native_runtime/tests.rs`, `src/native_crypto_tests.rs` and
`src/players/tests.rs`.

## Decisions

**Four static copies of common-c.** moonlight-common-c and ENet keep their
state in process globals and their callbacks take no context argument. One
process per stream would isolate them, but the board needs all pictures in
one window. So the build compiles the sources four times, with a symbol
prefix for each extra copy, and `src/ffi.rs` has one function table per copy.
The callbacks are generic over the slot, so each copy has its own.
`build.rs` reads the archives and fails if a symbol has no prefix.

**A vendored GPUI.** A streaming client needs more from its window than GPUI
0.2.2 offers: GPU textures and RGBA frames without a copy, keys by position,
grabbed shortcuts, exact wheel steps, input before drawing and display modes.
That is a real fork with about 2,500 added lines, not a small patch. It is
kept as [one patch](vendor/patches/gpui-0.2.2.patch), and
[VENDOR_NOTICES.md](VENDOR_NOTICES.md#gpui) explains every change. To move to
a newer GPUI, apply the patch there and run `tests/linux-x11-input.sh` and the
live checks in [docs/testing.md](docs/testing.md).

**Drop, do not queue.** A streaming client cannot catch up by playing faster.
Each stage keeps the newest data and counts what it discards, and the
diagnostics show the counters.

**Disconnect and quit are different.** Leaving a stream does not end the app
on the host, unless the stream was opened with `quit_host_app`. Quit first
checks which app is running. GameStream cannot make the request conditional,
so a change in between remains possible, and the interface says what it
verified.

With `quit_host_app`, only the user ends the app. After a lost connection, a
failed start or an end that came from the host it keeps running, because the
user may want to come back. `players/quits.rs` keeps a list of the apps that
are still to be quit. A stream gets there once its session has stopped, or at
once if the user left before the host answered the launch: a launch cannot be
called back, so its app is quit as soon as it runs. Before that the computer
can open another stream, which then decides about the app instead. While the
request to quit is on its way, the computer opens none, because the request
would hit that one. Older versions of Sunshine refuse to quit while they still
count the session, so `HostManager::quit_left_behind` asks again for five
seconds.

Marslight closes only after these answers, each of which is bounded by the
timeouts of its requests. Closing the window once more limits the wait to two
seconds. The host may still quit an app after that. If an app could not be
quit, the window stays open once to say so.

**Forget is local.** Removing a computer deletes its record here. Only the
host can revoke access, so the interface does not claim to.

**Hosts are identified by UUID.** Addresses change and one host can have
several. Until a host reports its UUID, the address and port stand in for it.

**Updates never get in the way.** Marslight looks for a new version once a day,
but not in the first ten seconds after the start. `library/updates.rs` begins
nothing while a stream is open or opening or while the window closes, and a
stream that opens ends a download, which starts again later. Only one job runs
at a time. `flow.rs` decides what follows it and knows neither the window nor
the network, so tables can test it. A failure of something that nobody asked for
goes to the log only, and the next try waits for the next check.

The program files are never replaced under a program that needs them. Windows
runs the setup at the very end of `main`, once the window has closed. Under
Linux a running program keeps its old file, so the AppImage is replaced at once,
and a restart is an `exec`. The Debian package belongs to the system, so it asks
for a password and waits for a click.

A download counts only with a signature by a key that is compiled in. Neither
GitHub nor the update folder is trusted, so whoever uses the package checks it
again right before. [docs/releasing.md](docs/releasing.md) describes the other
side.

**Preview on the same computer is silent and read-only.** Forwarding input or
sound to the captured desktop would feed back into the stream.

## Platform notes

**Windows sound.** The worker opens the default endpoint, or the one from
`MARSLIGHT_WASAPI_ENDPOINT`. It checks the speaker mask of the mix format and
falls back to stereo if it does not recognize the layout, so rear sound never
lands on the subwoofer. If the default changes while the device opens, it
starts over before playing anything.

**Linux sound.** Opening a device can take longer than the host needs to
start, so `src/audio/startup.rs` begins before the launch request. The audio
worker accepts the device only if it matches the negotiated format.

**Wayland.** `src/platform/wayland.rs` uses its own event queue on GPUI's
connection. GPUI stays the only reader of the socket. Relative motion starts
only after the compositor confirms the pointer lock. Window positions are
unknown, so separate windows get their speakers in launch order.

**Thread priorities.** Windows runs the device callback as Pro Audio, and the
audio worker, the keyboard hook and the raw mouse reader at the highest
ordinary priority. The video decoder and the threads of common-c stay at
normal priority. With all 32 cores of a computer busy, raising them changed
nothing beyond the noise while the GPU decoded. A raised software decoder is
faster then, but it can occupy a core all the time and could hold up the
interface. Under Linux every thread runs at normal priority, because raising
one needs a privilege that desktop sessions rarely grant.

**Pointer capture.** Windows confines the pointer with `ClipCursor` and reads
the mouse as raw input on its own thread. X11 keeps the pointer inside with
XFixes barriers instead of a grab, so the window still receives clicks and
the wheel, and reads raw XInput 2 events.

**Keyboard capture.** Windows uses a low-level hook for the shortcuts that a
window never sees. The hook only queues them, and the UI thread merges them
with the window's own events by their time. A key that went down before the
stream had the focus stays with the desktop until it is up, so no program sees
only half of it. Windows never hears of a key that the hook took. If Alt is
still down when a stream ends, only the hook can tell the next stream, so that
Ctrl+Alt+Shift+Q works again without letting go, also in one that is not
connected yet. The hook therefore stays until such keys are up or another
program is in front. The hook also stops the release of Shift that Windows
makes up for the keypad while Num Lock is on. X11 grabs the keyboard while the
stream has focus, and Wayland asks the compositor to stop its shortcuts.

**Keeping awake.** Each stream has its own `KeepAwakeGuard`, because streams
start and end separately. Windows keeps this state per thread, so the guards
belong to the UI thread and the last one clears it. Linux has no single place
to ask. GNOME and KDE listen on the session bus, the X server has a timer of
its own, sway and similar compositors want an inhibitor on the window, and the
login service only decides about sleep. A thread of the guard asks the first
two and the last one, because each of them can hang, and
`src/platform/wayland.rs` asks the compositor. Each forgets the request when
Marslight is gone. If the desktop, the X server and the compositor all refuse,
the log says so.

**Controllers.** One thread reads all controllers for the whole process,
because a second reader would poll every device twice and fight over rumble.
Linux wakes it for every change. On Windows the vendored `gilrs-core` asks for
the state about every 1.5 ms while a controller is in use. After a minute
without input it asks every 8 ms, so the first press after a long rest can be
that late. Streams subscribe to it, and so do the pages of the main window.
With several streams, only the selected one receives input. A change of
ownership discards queued events and releases the buttons on the host that
loses it. The pages only get the controllers while no stream has them. The
reader turns presses into steps, and `src/library/navigation.rs` types the
matching keys, so the pages have one set of handlers for keyboard and
controller.

**Early drawing.** GPUI draws on the refresh of the display. A picture that
arrives in between would wait for up to one refresh, so `Window::draw_early`
draws it as soon as the event loop is idle, at most once per refresh.
