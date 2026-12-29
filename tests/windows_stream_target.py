"""Foreground-only Windows test card. Click the button to play a known signal.

Run on the Sunshine desktop. No global input listeners, files or network.
Escape closes the card, and switching away leaves it in the background.

Optional: --startup-marker [1920x1080] plays once when the primary display
changes to that resolution. Four 2-second patterns start 2.5 seconds apart.
"""
import argparse
import array
from datetime import datetime, timezone
import io
import math
import queue
import sys
import threading
import time
import wave


def parse_args(argv=None):
    def resolution(value):
        try:
            width, height = map(int, value.lower().split("x"))
            if width > 0 and height > 0:
                return width, height
        except ValueError:
            pass
        raise argparse.ArgumentTypeError("expected a positive WIDTHxHEIGHT")

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--startup-marker", nargs="?", type=resolution,
                        const=(1920, 1080), metavar="WIDTHxHEIGHT",
                        help="play a finite startup signal on a resolution change")
    return parser.parse_args(argv)


class StartupMarker:
    """Trigger on one real transition, never on a repeated Configure."""
    def __init__(self, initial, target):
        self.previous = initial
        self.target = target
        self.fired = False

    def observe(self, size):
        if self.fired or not size or min(size) <= 0:
            return False
        changed = self.previous is not None and size != self.previous
        self.previous = size
        self.fired = changed and size == self.target
        return self.fired


def primary_resolution_reader():
    """Read physical pixels even if Tk reports DPI-scaled window sizes."""
    import ctypes as c
    from ctypes import wintypes as w

    class DisplayMode(c.Structure):
        # DEVMODEW from wingdi.h. Unused contiguous fields are grouped.
        _fields_ = [
            ("name", w.WCHAR * 32), ("versions", w.WORD * 2),
            ("size", w.WORD), ("extra", w.WORD), ("fields", w.DWORD),
            ("display", w.DWORD * 4), ("printing", w.SHORT * 5),
            ("form", w.WCHAR * 32), ("log_pixels", w.WORD),
            ("bits", w.DWORD), ("width", w.DWORD), ("height", w.DWORD),
            ("remaining", w.DWORD * 10),
        ]

    current = c.WinDLL("user32").EnumDisplaySettingsW
    current.argtypes = (w.LPCWSTR, w.DWORD, c.POINTER(DisplayMode))
    current.restype = w.BOOL

    def read():
        mode = DisplayMode()
        mode.size = c.sizeof(mode)
        if current(None, 0xffffffff, c.byref(mode)):  # ENUM_CURRENT_SETTINGS
            return mode.width, mode.height
        return None

    return read


def signal(repetitions=1):
    rate = 48000
    pcm = array.array("h")
    for hz in (997, 1481, 997, 1481):
        for i in range(rate // 2):
            envelope = min(1.0, i / 600, (rate // 2 - i) / 600)
            pcm.append(int(1450 * envelope * math.sin(math.tau * hz * i / rate)))
    if sys.byteorder != "little":
        pcm.byteswap()
    pattern = pcm.tobytes()
    gap = bytes(rate)  # 500 ms of mono s16le between complete patterns.
    output = io.BytesIO()
    with wave.open(output, "wb") as stream:
        stream.setparams((1, 2, rate, 0, "NONE", "NONE"))
        stream.writeframes(gap.join([pattern] * repetitions))
    return output.getvalue()


def startup_signal():
    # One prebuilt WAV keeps repeats sample-accurate even during a mode switch.
    return signal(4)


def main():
    args = parse_args()
    import tkinter as tk
    import winsound

    sample = signal()
    if args.startup_marker:
        read_size = primary_resolution_reader()
        marker = StartupMarker(read_size(), args.startup_marker)
        sequence = startup_signal()

    root = tk.Tk()
    root.title("Marslight • Sunshine test card")
    root.configure(background="#12151f")
    root.attributes("-fullscreen", True)

    def label(y, text, size, color="#f0f3ff"):
        widget = tk.Label(root, text=text, fg=color, bg="#12151f",
                          font=("Segoe UI", size, "bold"))
        widget.place(relx=.5, rely=y, anchor="center")
        return widget

    label(.1, "MARSLIGHT    /    WINDOWS HOST", 30, "#ff986f")
    clock = label(.22, "", 42)
    pointer = label(.34, "Move the pointer", 28)
    count = label(.63, "No clicks yet", 26)
    keyboard = label(.74, "Type MARS on the client", 36, "#83dfba")
    label(.89, "T plays the tone     /     Esc closes the card", 18, "#afaec2")
    presses = 0
    typed = ""

    def play():
        nonlocal presses
        presses += 1
        count.configure(text=f"Tone {presses}    /    997 Hz + 1481 Hz")
        threading.Thread(target=winsound.PlaySound,
                         args=(sample, winsound.SND_MEMORY), daemon=True).start()

    if args.startup_marker:
        width, height = args.startup_marker
        count.configure(text=f"Waiting for {width} × {height}")
        result = queue.SimpleQueue()

        def play_marker():
            started = datetime.now(timezone.utc)
            print("Startup marker requested at", started.isoformat(timespec="milliseconds"),
                  flush=True)
            try:
                winsound.PlaySound(sequence, winsound.SND_MEMORY)
            except RuntimeError as error:
                result.put(f"Marker playback failed. {error}")
            else:
                result.put("Startup marker complete")

        def finished(before):
            if presses != before:
                return  # Keep a later manual play visible.
            try:
                count.configure(text=result.get_nowait())
            except queue.Empty:
                root.after(100, finished, before)

        def check_size(event=None):
            if marker.fired or (event is not None and event.widget is not root):
                return
            if marker.observe(read_size()):
                threading.Thread(target=play_marker, daemon=True).start()
                count.configure(text="Startup marker    /    4 patterns")
                root.after(100, finished, presses)
            elif event is None:
                # Windows can resize the display without resizing this window.
                root.after(25, check_size)

        root.bind("<Configure>", check_size, add="+")
        root.after(0, check_size)

    def key(event):
        nonlocal typed
        if event.keysym == "Escape":
            root.destroy()
        elif event.keysym.lower() == "t":
            play()
        elif event.char and event.char.lower() in "mars":
            typed = (typed + event.char)[-4:]
            keyboard.configure(text="Received    " + typed)

    def tick():
        clock.configure(text=time.strftime("%H:%M:%S"))
        root.after(100, tick)

    tk.Button(root, text="Play test tone", command=play, bg="#ff986f", fg="#201611",
              relief="flat", font=("Segoe UI", 30, "bold")).place(
        relx=.5, rely=.5, relwidth=.26, relheight=.13, anchor="center")
    root.bind("<Motion>", lambda event: pointer.configure(
        text=f"Pointer    {event.x_root}  /  {event.y_root}"))
    root.bind("<KeyPress>", key)
    tick()
    root.after(240_000, root.destroy)
    root.mainloop()


if __name__ == "__main__":
    main()
