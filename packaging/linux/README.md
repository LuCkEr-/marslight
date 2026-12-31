# Marslight on Linux

## Steam Deck

1. In Desktop Mode, copy `Marslight.AppImage` to a permanent folder such as
   `Home/Applications`. In Dolphin, open **Properties → Permissions** and
   enable **Is executable** if needed.
2. Double-click Marslight and pair it with Sunshine. To add it to Gaming
   Mode, use **Add a Game → Add a Non-Steam Game → Browse** in the desktop
   Steam client. Select the AppImage and choose **Add Selected Programs**.
3. Keep the compatibility override off. Launch it from **Library → Non-Steam**.
   For a docked 4K display, choose **3840 × 2160** in the shortcut's game
   resolution settings. The stream resolution is set separately in Marslight.

Pairings and preferences live in `~/.config/marslight` unless you create a
`portable` folder beside the AppImage or choose
[another profile](../../docs/usage.md#settings-pairings-and-the-log).

The AppImage needs x86-64 and glibc 2.38 or newer. It brings its own FFmpeg
for NVDEC and VA-API and uses the system's graphics, controller and sound
drivers. NVDEC needs NVIDIA's driver 470.57 or newer. The AppImage has not been
tested on a physical Steam Deck yet.

For several displays of one computer, see [Stream multiple monitors](../MONITORS.md).

Under WSL, copy the AppImage into your Linux home directory first. Starting
it from a Windows drive under `/mnt/c` can leave a blank window.

## Updates

The AppImage and the `.deb` update themselves from the releases of the project.

- **AppImage.** The new file takes the place of the old one, so shortcuts in
  Steam stay valid. The folder has to be writable for you. To update by hand,
  replace the file at the same path.
- **`.deb`.** The installation asks for the password of an administrator. That
  needs `pkexec`, which `apt` installs together with Marslight unless
  recommended packages are turned off. The text of the prompt comes from
  [com.marslight.client.policy](com.marslight.client.policy).

A program that you built with `cargo` does not update itself, wherever it is
installed.

## System installation

After `cargo build --locked --release`, install the program, its launcher
entry, icons and software center description for the current user:

```sh
bash packaging/linux/install.sh
```

They go to `~/.local`. The launcher entry finds the program through `PATH`,
which has to contain `~/.local/bin`. The script says so if it does not.

`--uninstall` removes the same files again:

```sh
bash packaging/linux/install.sh --uninstall
```

To install for every user, name the directory both times:

```sh
sudo bash packaging/linux/install.sh /usr/local
sudo bash packaging/linux/install.sh --uninstall /usr/local
```

## Build the packages

[Building Marslight](../../docs/building.md#packages) covers the AppImage and
the `.deb`. Packages that you build with these scripts update themselves to
published versions too. To run the
[interface test](../../docs/testing.md#linux-interface) against the AppImage
on a virtual 4K display:

```sh
QA_CLIENT_DISPLAY=3840x2160 MARSLIGHT_BIN=target/linux-release/Marslight.AppImage bash tests/linux-fixture.sh
```
