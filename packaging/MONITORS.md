# Stream multiple monitors

Marslight has four slots. Use all four for one computer, open two monitors
from each of two PCs, or mix individual displays. Each monitor can be moved,
enlarged, disconnected and resumed independently. The monitors of a computer
share its desktop session, pointer and keyboard.

## Set up the Sunshine host

Leave your existing Sunshine installation running on monitor 1. Sunshine
selects one [capture output](https://docs.lizardbyte.dev/projects/sunshine/latest/md_docs_2configuration.html#output_name)
per instance. The helpers run a separate Desktop-only instance for each
extra active display. Use extended displays. The helpers do not create
virtual displays, install drivers or change firewall settings. The GPU and
network must sustain one more video stream per monitor. The original
Sunshine instance carries the computer's audio to avoid echoes.

Run the helper as your signed-in user on **each host** that needs multiple
displays. There is nothing to install on the Steam Deck beyond Marslight.

### Windows

Use [sunshine-monitors.ps1](windows/sunshine-monitors.ps1) in PowerShell 7.4 or newer
on the PC running Sunshine. Windows blocks scripts that come from a download,
so allow this one once. Then list the active displays.

```powershell
Unblock-File ./sunshine-monitors.ps1
./sunshine-monitors.ps1 List
```

Choose the numbers shown for the extra displays, excluding the one marked
**Stock**. For example, to add displays 5 and 6, run the commands below.
For a two-monitor PC supply only one extra display ID.

```powershell
./sunshine-monitors.ps1 Plan -DisplayId 5,6
./sunshine-monitors.ps1 Configure -DisplayId 5,6
./sunshine-monitors.ps1 Start
./sunshine-monitors.ps1 Status
```

The helper copies Sunshine and its assets into per-display folders under
`%LOCALAPPDATA%\Marslight\Sunshine`. Run **Configure** again after updating
Sunshine. Run **Start** when you sign back in. To stop the additional
instances after disconnecting, run `./sunshine-monitors.ps1 Stop`.

### Linux

Use [sunshine-monitors.sh](linux/sunshine-monitors.sh) from the graphical
session with a native Sunshine installation, Bash, curl, iproute2 and flock.
It needs Sunshine v2026.516 or newer. Older packages hide their process from
the user who started it, so the helper could not stop them again.
Choose the extra output IDs from **list**. For example, if the original
output is 0 and three extra outputs are numbered 1 to 3, run the following.

```sh
bash sunshine-monitors.sh list
bash sunshine-monitors.sh configure 1 2 3
bash sunshine-monitors.sh start
bash sunshine-monitors.sh status
```

Profiles are stored in `~/.config/marslight/sunshine-monitors` by default.
Run **start** again after signing in. Use `bash sunshine-monitors.sh stop`
after disconnecting. Stop the extra instances before changing the outputs.

## Connect in Marslight

1. On the host, open each extra instance's local PIN page from **Status**.
   Set up the Sunshine login for that instance on first use. Each monitor
   has its own identity, credentials and pairing.
2. In Marslight, pair the original computer. Open **Monitors** in its
   library. Choose **Find** for each additional monitor, then **Pair
   computer**. Enter the displayed code on the matching host PIN page.
3. Use **Open** for a single monitor or **Open ready** for all paired
   desktops with available slots. For 2 + 2, open the first two, choose
   **Library**, then select the second PC and repeat.
4. Drag tile titles to swap positions. Select the destination tile to
   direct input. To use separate windows, change **Preferences → Session**
   before launching any streams.

| Monitor | Default endpoint port | Local PIN page on the host |
|---|---:|---|
| 1 | 47989 | `https://localhost:47990/pin` |
| 2 | 48089 | `https://localhost:48090/pin` |
| 3 | 48189 | `https://localhost:48190/pin` |
| 4 | 48289 | `https://localhost:48290/pin` |

If **Find** fails, check **Status**, the network route and host firewall.
Use the same address for every monitor on a PC. The picker expects the
extra HTTP ports to increase by 100 from the original Sunshine port, with
the helper's `[M2]`, `[M3]` or `[M4]` suffix. **Add computer** also accepts
individual `address:port` endpoints. If a custom app is already running,
open that display's library to resume it. The group button only opens
Desktop and will leave other apps alone.
