#!/usr/bin/env python3
"""Uses the bar and panel with real key and mouse events.

Run it with: scripts/panel.sh [SCREENSHOT_DIR]
It has its own message bus and home folder, and changes no real settings.
"""

import os
import sqlite3
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(__file__))
import smoke
from PIL import Image
from smoke import ALT, ask, check, do, pixels, shot, terminal, until, windows

HOME = os.environ["HOME"]
DATA = HOME + "/.local/share"
KEYS = dict(zip("qwertyuiop", range(16, 26))) | dict(zip("asdfghjkl", range(30, 39)))
KEYS |= dict(zip("zxcvbnm", range(44, 51))) | dict(zip("1234567890", range(2, 12)))
KEYS |= {" ": 57, "\n": 28, "esc": 1, "down": 108, "*": 9, "backspace": 14}
smoke.KEYS = KEYS


def write(keys, text):
    for c in text:
        keys.tap(c, *([smoke.SHIFT] if c == "*" else []))


def prepare():
    os.makedirs(DATA + "/breadclip")
    db = sqlite3.connect(DATA + "/breadclip/history.db")
    db.execute(
        "CREATE TABLE history (id INTEGER PRIMARY KEY AUTOINCREMENT, timestamp INTEGER NOT NULL,"
        " mime_type TEXT NOT NULL, content TEXT, image_path TEXT, content_hash TEXT NOT NULL UNIQUE,"
        " pinned INTEGER NOT NULL DEFAULT 0, is_primary INTEGER NOT NULL DEFAULT 0)"
    )
    for i, text in enumerate(("first thing", "second thing", "https://bos.breadway.dev")):
        row = (int(time.time()) - 600 + i, "text/plain", text, str(i))
        db.execute("INSERT INTO history (timestamp, mime_type, content, content_hash) VALUES (?,?,?,?)", row)
    db.commit()
    os.makedirs(DATA + "/applications")
    with open(DATA + "/applications/zztest.desktop", "w") as f:
        f.write(f"[Desktop Entry]\nType=Application\nName=Zztest App\nExec=touch {HOME}/launched %U\n")
    return db


def panel_height():
    """How far down the middle of the screen the panel reaches."""
    column = [row[0] for row in pixels(960, 40, 1, 900)]
    return next((i for i, p in enumerate(column) if p == (0x20, 0x50, 0x60)), 900)


def pasted():
    out = subprocess.run(["wl-paste", "-n"], capture_output=True, timeout=5)
    return out.stdout.decode(errors="replace")[:200]


def notify(*args):
    return subprocess.run(["notify-send", *args], capture_output=True, text=True, timeout=10).stdout


def scenes(keys):
    terminal("beside", "-o", "background=#602050")
    do("resize_dir", x=200, y=0)
    time.sleep(0.8)
    before = sorted(w["rect"]["w"] for w in smoke.placed_rects())
    keys.tap("d", ALT)
    time.sleep(0.9)
    write(keys, "desk")
    keys.tap("\n")
    time.sleep(0.9)
    shot("scenes")
    keys.tap("esc")
    time.sleep(0.6)

    old = set(windows())
    do("scene", open="desk")
    until("a scene opens its windows", lambda: len(set(windows()) - old) == 2, 6)
    time.sleep(1)
    shot("scene-open")
    new = set(windows()) - old
    after = sorted(w["rect"]["w"] for i, w in windows().items() if i in new)
    check("arranged as they were", after == before, (before, after))
    check("on a workspace of their own", smoke.active() == 2, smoke.active())
    for _ in new:
        do("close")
        time.sleep(0.4)
    keys.tap("1", ALT)
    time.sleep(0.8)

    keys.key(ALT, 1)
    time.sleep(1.2)
    shot("hints")
    check("holding Super shows the shortcuts", pixels(960, 1190, 1, 1)[0][0] not in ((0x20, 0x50, 0x60), (0x60, 0x20, 0x50)))
    keys.key(ALT, 0)
    time.sleep(0.7)
    check("and letting go hides them", pixels(960, 1150, 1, 1)[0][0] in ((0x20, 0x50, 0x60), (0x60, 0x20, 0x50)))

    do("overview")
    time.sleep(0.7)
    write(keys, "zzt")
    time.sleep(0.7)
    shot("overview-find")
    check("typing in the overview searches", panel_height() > 60, panel_height())
    keys.tap("esc")
    time.sleep(0.5)
    if ask({"request": "state"})["data"].get("overview"):
        do("overview")
    time.sleep(0.6)


def screenshots(keys):
    folder = HOME + "/Pictures/Screenshots"
    taken = lambda: sorted(os.listdir(folder)) if os.path.isdir(folder) else []
    teal, ink = (0x20, 0x50, 0x60), (0xFF, 0x5D, 0x5D)
    window = windows()[1]["rect"]

    keys.tap("s", ALT, smoke.SHIFT)
    time.sleep(0.9)
    keys.move(400, 700)
    time.sleep(0.3)
    shot("pick")
    check("the rest of the screen is dimmed", pixels(1500, 800, 1, 1)[0][0] != (0x60, 0x20, 0x50))
    check("the window under the mouse is not", pixels(400, 800, 1, 1)[0][0] == teal)
    keys.click(400, 700)
    until("a click saves the window", lambda: len(taken()) == 1, 4)
    time.sleep(0.8)
    shot("shot-saved")
    size = Image.open(f"{folder}/{taken()[0]}").size
    check("at its real size", size == (round(window["w"]), round(window["h"])), size)
    types = subprocess.run(["wl-paste", "-l"], capture_output=True, text=True, timeout=5).stdout
    check("and copies it", "image/png" in types, types.split())

    do("panel", open="shot:annotate")
    time.sleep(0.9)
    keys.move(600, 500)
    keys.button(smoke.LEFT, 1)
    keys.glide((600, 500), (900, 700))
    keys.button(smoke.LEFT, 0)
    time.sleep(0.3)
    shot("annotate")
    keys.tap("\n")
    until("Enter saves the drawing", lambda: len(taken()) == 2, 4)
    drawn = Image.open(f"{folder}/{taken()[1]}").convert("RGB")
    check("which has the arrow on it", drawn.size == size and ink in {c for _, c in drawn.getcolors(1 << 24)}, drawn.size)

    keys.tap("s", ALT, smoke.SHIFT)
    time.sleep(0.9)
    keys.move(15, 57)
    keys.button(smoke.LEFT, 1)
    keys.glide((15, 57), (315, 157))
    keys.button(smoke.LEFT, 0)
    until("dragging saves a region", lambda: len(taken()) == 3, 4)
    check("of that size", Image.open(f"{folder}/{taken()[2]}").size == (300, 100))
    time.sleep(0.5)
    do("panel", open="shot:text")
    time.sleep(2.5)
    shot("read")
    keys.tap("\n")
    time.sleep(0.6)
    check("its text can be copied", "under" in pasted(), pasted())

    do("panel", open="shot:pin")
    time.sleep(0.7)
    shot("pinned")
    # In the corner, over the purple window.
    check("a pin shows", pixels(1650, 1100, 1, 1)[0][0] == teal, pixels(1650, 1100, 1, 1)[0][0])
    check("without taking the keyboard", smoke.focused() is not None)
    keys.move(1650, 1100)
    keys.button(smoke.LEFT, 1)
    keys.glide((1650, 1100), (1350, 800))
    keys.button(smoke.LEFT, 0)
    time.sleep(0.4)
    check("it can be moved", pixels(1350, 800, 1, 1)[0][0] == teal and pixels(1650, 1110, 1, 1)[0][0] != teal)
    keys.tap("2", ALT)
    time.sleep(0.9)
    check("and stays on other workspaces", pixels(1350, 800, 1, 1)[0][0] == teal)
    keys.tap("1", ALT)
    time.sleep(0.8)

    keys.tap("s", ALT, smoke.SHIFT)
    time.sleep(0.9)
    keys.tap("esc")
    time.sleep(0.5)
    check("Escape takes nothing", len(taken()) == 3)
    keys.click(300, 600)
    time.sleep(0.3)


def wallpapers(keys):
    folder = HOME + "/Pictures/Wallpapers"
    os.makedirs(folder)
    for name, top, bottom in (("dawn", (250, 140, 40), (90, 30, 60)), ("sea", (20, 90, 200), (5, 20, 60))):
        fade = Image.linear_gradient("L").resize((2400, 1200))
        Image.composite(Image.new("RGB", fade.size, bottom), Image.new("RGB", fade.size, top), fade).save(f"{folder}/{name}.png")
    # In the gap between two windows, where only the wallpaper shows.
    x = max(round(w["rect"]["x"]) for w in windows().values() if w["rect"]["y"] == 50) - 6
    behind = lambda: pixels(x, 1100, 1, 1)[0][0]
    colour = lambda name: ask({"request": "settings"})["data"][name]
    plain, dark = behind(), colour("panel_colour")
    memory = smoke.memory()

    keys.tap("w", ALT, smoke.SHIFT)
    time.sleep(1.5)
    shot("papers")
    keys.click(960 - 360 + 16 + 100, 160)
    until("a wallpaper shows", lambda: behind() != plain, 4)
    seen = set()
    end = time.monotonic() + 1.5
    while time.monotonic() < end:
        seen.add(behind())
    check("fading in", len(seen) > 2, len(seen))
    warm = behind()
    check("the first one", warm[0] > warm[2], warm)
    accent = colour("active_border")
    check("the colours follow it", int(accent[5:7], 16) > int(accent[9:11], 16), accent)
    shot("dawn")
    keys.click(960 - 360 + 16 + 232 + 100, 160)
    time.sleep(2)
    cool = behind()
    check("another replaces it", cool[2] > cool[0], cool)
    accent = colour("active_border")
    check("and its colours", int(accent[9:11], 16) > int(accent[5:7], 16), accent)
    before = colour("panel_colour")
    keys.tap("esc")
    time.sleep(0.5)
    frames = lambda: ask({"request": "stats"})["data"]["frames"]
    drawn = frames()
    time.sleep(1.2)
    check("then nothing more is drawn", frames() - drawn <= 1, frames() - drawn)

    do("panel", open="find")
    time.sleep(0.6)
    write(keys, "light")
    time.sleep(0.4)
    keys.tap("\n")
    until("light mode has a light bar", lambda: sum(pixels(700, 20, 1, 1)[0][0]) > 600, 4)
    do("panel", open="control")
    time.sleep(0.9)
    shot("light")
    keys.tap("esc")
    time.sleep(0.4)
    do("panel", open="find")
    time.sleep(0.6)
    write(keys, "light")
    time.sleep(0.4)
    keys.tap("\n")
    until("and back", lambda: colour("panel_colour") == before, 4)
    time.sleep(0.8)
    print(f"      Knead went from {memory:.0f} to {smoke.memory():.0f} MB")


def main():
    db = prepare()
    keys = smoke.Input()
    terminal("under", "-o", "background=#205060")
    check("windows make room for the bar", windows()[1]["rect"]["y"] == 50, windows()[1]["rect"]["y"])
    keys.move(960, 800)

    keys.tap(" ", ALT)
    time.sleep(0.9)
    check("Super+Space opens search", panel_height() > 60, panel_height())
    write(keys, "zzt")
    time.sleep(0.6)
    shot("find")
    keys.tap("\n")
    until("Enter opens an app", lambda: os.path.exists(HOME + "/launched"), 3)
    time.sleep(0.7)
    check("and closes the panel", panel_height() < 20, panel_height())

    do("panel", open="find")
    time.sleep(0.6)
    write(keys, "24*7")
    time.sleep(0.4)
    keys.tap("\n")
    time.sleep(0.5)
    check("a sum is copied", pasted() == "168", pasted())

    keys.tap("v", ALT)
    time.sleep(0.8)
    shot("clip")
    keys.tap("down")
    keys.tap("\n")
    time.sleep(0.5)
    check("clipboard history copies the chosen one", pasted() == "second thing", pasted())

    keys.tap("u", ALT)
    time.sleep(0.6)
    write(keys, "buy milk")
    time.sleep(0.4)
    shot("pad")
    keys.tap("\n")
    time.sleep(0.6)
    notes = open(DATA + "/breadpad/notes.jsonl").read()
    check("a note is saved with its type", '"body":"buy milk"' in notes and '"type":"todo"' in notes)
    shot("saved")

    do("panel", open="find")
    time.sleep(0.5)
    write(keys, "3 s")
    time.sleep(0.4)
    keys.tap("\n")
    time.sleep(1.2)
    shot("timer")
    time.sleep(3)
    shot("timer-done")

    notify("-u", "critical", "Battery low", "Plug in <b>soon</b> &amp; save")
    time.sleep(0.9)
    shot("notice")
    near = pixels(1700, 60, 60, 60)
    check("a notification shows", any(p != (0x20, 0x50, 0x60) for row in near for p in row))
    do("panel", open="clock")
    time.sleep(0.9)
    shot("clock")
    keys.tap("esc")
    time.sleep(0.7)
    check("Escape closes the panel", panel_height() < 20, panel_height())

    do("panel", open="control")
    time.sleep(0.9)
    shot("control")
    keys.click(500, 800)
    time.sleep(0.7)
    shot("dismissed")
    check("clicking a window closes the panel", pixels(1700, 300, 1, 1)[0][0] == (0x20, 0x50, 0x60))
    for view in ("system", "wifi", "bt"):
        do("panel", open=view)
        time.sleep(0.9)
        shot(view)
        keys.tap("esc")
        time.sleep(0.5)

    keys.tap("s", ALT)
    time.sleep(0.9)
    shot("shelf")
    check("a window can go in the bar", smoke.placed("shelf") == [1])
    keys.click(150, 20)
    time.sleep(0.9)
    check("clicking it there brings it back", smoke.focused() == 1, smoke.placed("shelf"))

    do("fullscreen")
    time.sleep(0.9)
    shot("full")
    check("the bar leaves for full screen", pixels(960, 5, 1, 1)[0][0] == (0x20, 0x50, 0x60))
    check("but an urgent notification stays", pixels(1700, 5, 1, 1)[0][0] != (0x20, 0x50, 0x60))
    do("fullscreen")
    time.sleep(0.7)

    scenes(keys)
    screenshots(keys)
    wallpapers(keys)

    pid = subprocess.check_output(["pgrep", "-n", "bread-shell"], text=True).strip()
    pss = next(line for line in open(f"/proc/{pid}/smaps_rollup") if line.startswith("Pss:"))
    print(f"      the shell uses {int(pss.split()[1]) / 1024:.0f} MB")
    os.kill(int(pid), 9)
    time.sleep(1.5)
    again = subprocess.run(["pgrep", "-n", "bread-shell"], capture_output=True, text=True).stdout.strip()
    check("the shell comes back after a crash", again not in ("", pid))
    check("and the window under it stayed", 1 in windows() and windows()[1]["rect"]["y"] == 50)
    db.close()
    do("exit")
    time.sleep(1)
    check("it leaves with Knead", not os.path.exists(f"/proc/{again}"))


try:
    main()
finally:
    for app in smoke.apps:
        app.kill()
    log = open(os.environ["KNEAD_LOGFILE"]).read()
    check("nothing alarming in the log", "ERROR" not in log and "panicked" not in log)
    if smoke.failures:
        print(log[-3000:])
sys.exit(bool(smoke.failures))
