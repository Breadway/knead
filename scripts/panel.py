#!/usr/bin/env python3
"""Uses the bar and panel with real key and mouse events.

Run it with: scripts/panel.sh [SCREENSHOT_DIR]
It has its own message bus and home folder, and changes no real settings.
"""

import os
import json
import socket
import sqlite3
import subprocess
import sys
import threading
import time
from urllib.parse import unquote

sys.path.insert(0, os.path.dirname(__file__))
import smoke
from PIL import Image
from smoke import ALT, ask, check, do, pixels, shot, terminal, until, windows

HOME = os.environ["HOME"]
DATA = HOME + "/.local/share"
KEYS = dict(zip("qwertyuiop", range(16, 26))) | dict(zip("asdfghjkl", range(30, 39)))
KEYS |= dict(zip("zxcvbnm", range(44, 51))) | dict(zip("1234567890", range(2, 12)))
KEYS |= {" ": 57, "\n": 28, "esc": 1, "down": 108, "up": 103, "left": 105, "right": 106, "tab": 15, "*": 9, "backspace": 14}
smoke.KEYS = KEYS


def write(keys, text):
    for c in text:
        keys.tap(c, *([smoke.SHIFT] if c == "*" else []))


class Breadd:
    """Stands in for the real one. Remembers what it was asked."""

    def __init__(self):
        folder = os.environ["XDG_RUNTIME_DIR"] + "/bread"
        os.makedirs(folder)
        self.asked, self.listeners, self.widgets = [], [], []
        self.server = socket.socket(socket.AF_UNIX)
        self.server.bind(folder + "/breadd.sock")
        self.server.listen()
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        while True:
            client = self.server.accept()[0]
            line = client.makefile().readline()
            if line:
                ask = json.loads(line)
                if ask["method"] == "events.subscribe":
                    client.sendall(json.dumps({"id": ask["id"], "result": {"subscribed": True}}).encode() + b"\n")
                    self.listeners.append(client)
                    continue
                if ask["method"] == "widgets.list":
                    client.sendall(json.dumps({"id": ask["id"], "result": self.widgets}).encode() + b"\n")
                    client.close()
                    continue
                self.asked.append(ask)
                now = int(time.time() * 1000)
                past = [{"event": "bread.ram.pressure", "timestamp": now}, {"event": "bread.power.ac.disconnected", "timestamp": now}]
                result = past if ask["method"] == "events.replay" else {"ok": True}
                client.sendall(json.dumps({"id": ask["id"], "result": result}).encode() + b"\n")
            client.close()

    def tell(self, event, **data):
        for client in self.listeners:
            client.sendall(json.dumps({"event": "bread." + event, "data": data}).encode() + b"\n")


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


def shelf(keys):
    offered, log = HOME + "/a file & more.txt", HOME + "/drops"
    with open(offered, "w") as f:
        f.write("held")
    keys.tap("3", ALT)
    time.sleep(0.8)
    before = len(windows())
    app = subprocess.Popen([os.path.dirname(os.path.abspath(__file__)) + "/dragapp.py", offered, log], env={**os.environ, "GDK_BACKEND": "wayland", "NO_AT_BRIDGE": "1"})
    smoke.apps.append(app)
    until("the drag app opens", lambda: len(windows()) == before + 1)
    time.sleep(1)

    def drag(start, end, name):
        keys.move(*start)
        keys.button(smoke.LEFT, 1)
        keys.glide(start, end, 30)
        time.sleep(0.6)
        shot(name)
        check("no panel is in the way", pixels(300, 160, 1, 1)[0][0] == (0xF6, 0xF5, 0xF4), pixels(300, 160, 1, 1)[0][0])
        keys.button(smoke.LEFT, 0)
        time.sleep(0.9)

    drag((900, 700), (700, 20), "to-bar")
    keys.tap("y", ALT)
    time.sleep(0.8)
    shot("held")
    drag((100, 110), (900, 800), "from-bar")
    until("a held file can be dropped on a window", lambda: os.path.exists(log), 2)
    dropped = open(log).read().strip() if os.path.exists(log) else ""
    check("and is the same file", unquote(dropped) == "file://" + offered, dropped)
    keys.tap("y", ALT)
    time.sleep(0.7)
    shot("held-after")
    # Two rows down, where the file was.
    check("it leaves the shelf", pixels(300, 190, 1, 1)[0][0] == (0xF6, 0xF5, 0xF4), pixels(300, 190, 1, 1)[0][0])
    keys.tap("esc")
    time.sleep(0.5)
    app.kill()
    smoke.apps.remove(app)
    until("the drag app closes", lambda: len(windows()) == before)
    keys.tap("1", ALT)
    time.sleep(0.8)


def automations(keys):
    rules = HOME + "/.config/bread/rules.toml"
    os.makedirs(os.path.dirname(rules), exist_ok=True)
    written = '# By hand\n[[rule]]\non = "power.ac.disconnected"\nnotify = "Unplugged"\n'
    with open(rules, "w") as f:
        f.write(written)
    keys.tap("a", ALT)
    time.sleep(0.8)
    shot("auto")
    # Its switch, at the right of the first row.
    left = 1920 - 420 - 300
    keys.click(left + 600 - 36, 40 + 8 + 40 + 4 + 23)
    time.sleep(0.6)
    check("a rule can be switched off", "[[rule-off]]" in open(rules).read(), open(rules).read())
    check("and breadd is told", BREADD.asked[-1]["method"] == "modules.reload", BREADD.asked[-1])
    keys.click(left + 600 - 36, 40 + 8 + 40 + 4 + 23)
    time.sleep(0.6)
    check("and on again, as it was written", open(rules).read() == written, open(rules).read())
    keys.tap("esc")
    time.sleep(0.5)
    do("panel", open="log")
    time.sleep(1)
    shot("log")
    keys.tap("esc")
    time.sleep(0.5)
    do("panel", open="build")
    time.sleep(0.9)
    shot("build")
    keys.tap("esc")
    time.sleep(0.5)


def breadds(keys):
    """What breadd's modules and events do in the shell."""
    parts = [{"type": "icon", "name": "cloud"}, {"type": "label", "text": "WWWWWW", "style": {"color": "red"}, "on_click": "refresh"}, {"type": "progress", "value": 0.5}]
    card = {"type": "box", "orientation": "vertical", "children": [{"type": "label", "text": "A card"}, {"type": "box", "children": parts}]}
    BREADD.widgets = [
        {"id": "w.weather", "placement": "left_of_stats", "order": 0, "visible": True, "tooltip": "Fine", "root": {"type": "box", "children": parts}},
        {"id": "w.card", "placement": "tray", "order": 0, "visible": True, "root": card},
    ]
    BREADD.tell("widget.registered")
    # Smoothed letters are rarely the exact colour.
    red = lambda p: p[0] > 190 and p[0] - p[1] > 80 and p[0] - p[2] > 80
    at = lambda: next((x + 1000 for x, p in enumerate(pixels(1000, 18, 800, 1)[0]) if red(p)), None)
    until("a Lua widget shows in the bar", lambda: at() is not None, 3)
    do("panel", open="control")
    time.sleep(0.9)
    shot("widgets")
    keys.tap("esc")
    time.sleep(0.5)
    keys.click((at() or 1000) + 8, 20)
    time.sleep(0.4)
    last = BREADD.asked[-1]
    check("clicking it tells its module", last["params"].get("data") == {"widget_id": "w.weather", "action": "refresh"}, last)
    BREADD.widgets = []
    BREADD.tell("widget.removed")
    until("and it goes when removed", lambda: at() is None, 3)

    BREADD.tell("terminal.command.started", cmd="cargo build --token hunter2", cwd="/")
    time.sleep(1.5)
    shot("building")
    do("panel", open="find")
    time.sleep(0.3)
    keys.tap("esc")
    BREADD.tell("terminal.command.finished", cmd="cargo build --token hunter2", cwd="/", exit_code=0, duration_ms=1)
    time.sleep(0.5)

    rules = HOME + "/.config/bread/rules.toml"
    saved = open(rules).read()
    with open(rules, "w") as f:
        f.write('[[rule]]\non = "device.dock.connected"\nexec = "wpctl set-mute @DEFAULT_AUDIO_SINK@ 1"\n')
    BREADD.tell("device.dock.connected")
    time.sleep(1)
    shot("ran")
    keys.click(1890, 68)
    time.sleep(0.4)
    with open(rules, "w") as f:
        f.write("")
    for _ in range(2):
        BREADD.tell("device.dock.connected")
        time.sleep(0.2)
        do("panel", open="scenes")
        time.sleep(0.8)
        keys.click(700, 130)
        time.sleep(1.5)
        for _ in range(2):
            keys.tap("q", ALT)
            time.sleep(0.5)
        keys.tap("1", ALT)
        time.sleep(0.5)
    shot("offer")
    with open(rules, "w") as f:
        f.write(saved)
    keys.click(1890, 68)
    time.sleep(0.4)


def recording(keys):
    folder = HOME + "/Videos/Recordings"
    keys.tap("r", ALT, smoke.SHIFT)
    time.sleep(2)
    keys.move(400, 400)
    keys.glide((400, 400), (900, 900), 40)
    shot("recording")
    ask({"request": "stats"})
    time.sleep(1.5)
    stats = ask({"request": "stats"})["data"]
    print(f"      recording costs {stats['cpu_ms_average']:.1f} ms of CPU per frame")
    keys.tap("r", ALT, smoke.SHIFT)
    time.sleep(1.5)
    files = os.listdir(folder)
    check("a recording is saved", len(files) == 1, files)
    probe = ["ffprobe", "-v", "error", "-count_frames", "-show_entries", "stream=width,height,nb_read_frames", "-of", "csv=p=0", f"{folder}/{files[0]}"]
    seen = subprocess.run(probe, capture_output=True, text=True).stdout.strip()
    width, height, count = (int(n) for n in seen.split(","))
    check("of the whole screen", (width, height) == (1920, 1200), (width, height))
    check("with enough frames", count > 40, count)
    subprocess.run(["ffmpeg", "-v", "error", "-sseof", "-0.5", "-i", f"{folder}/{files[0]}", "-frames:v", "1", HOME + "/frame.png"])
    r, g, b = Image.open(HOME + "/frame.png").convert("RGB").getpixel((400, 800))
    check("that look right", abs(r - 0x20) < 12 and abs(g - 0x50) < 12 and abs(b - 0x60) < 12, (r, g, b))


def bar(keys):
    keys.move(58, 20)
    time.sleep(1.1)
    shot("peek")
    # Its panel is on the left, over the first window.
    check("resting on a number opens a preview", pixels(260, 60, 1, 1)[0][0] != (0x20, 0x50, 0x60))
    # The two halves of the other workspace, small.
    inside = {p for row in pixels(20, 90, 240, 140) for p in row}
    check("with its real windows", {(0x20, 0x50, 0x60), (0x60, 0x20, 0x50)} <= inside, len(inside))
    check("without taking the keyboard", smoke.focused() is not None)
    keys.move(700, 700)
    time.sleep(0.7)
    check("and it leaves again", pixels(260, 60, 1, 1)[0][0] == (0x20, 0x50, 0x60), pixels(260, 60, 1, 1)[0][0])

    top = lambda: windows()[1]["rect"]["y"]
    do("panel", open="find")
    time.sleep(0.6)
    write(keys, "hide the bar")
    time.sleep(0.4)
    keys.tap("\n")
    until("windows take the hidden bar's place", lambda: top() < 20, 3)
    time.sleep(0.8)
    shot("bar-hidden")
    check("the bar is away", pixels(700, 20, 1, 1)[0][0] == (0x20, 0x50, 0x60), pixels(700, 20, 1, 1)[0][0])
    keys.move(700, 0)
    time.sleep(0.8)
    shot("bar-back")
    check("the top edge brings it", pixels(700, 20, 1, 1)[0][0] != (0x20, 0x50, 0x60))
    check("and moves no windows", top() < 20)
    keys.move(700, 600)
    time.sleep(0.8)
    check("and it leaves with the mouse", pixels(700, 20, 1, 1)[0][0] == (0x20, 0x50, 0x60))
    do("panel", open="find")
    time.sleep(0.8)
    check("a panel brings the bar too", pixels(700, 20, 1, 1)[0][0] != (0x20, 0x50, 0x60))
    write(keys, "hide the bar")
    time.sleep(0.4)
    keys.tap("\n")
    until("the bar can stay again", lambda: top() == 50, 3)
    time.sleep(0.8)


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
    # The clock and the readings in the bar may each change in that time.
    more = frames() - drawn
    check("then nothing more is drawn", more <= 3, more)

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

    # Many pictures, and the other folder is a link to the same ones.
    for n in range(30):
        Image.new("RGB", (320, 180), (40 + n * 7, 60, 250 - n * 7)).save(f"{folder}/many{n:02}.png")
    os.symlink(folder, HOME + "/Pictures/Backgrounds")
    keys.tap("w", ALT, smoke.SHIFT)
    time.sleep(2.5)
    shot("many")
    left = 960 - 360 + 16
    row = lambda: [pixels(left + 60 + 232 * n, 160, 1, 1)[0][0] for n in range(3)]
    first = row()
    check("a linked folder is not shown twice", len(set(first)) == 3, first)
    check("the desktop stays in view below", pixels(960, 1000, 1, 1)[0][0] == pixels(960, 1100, 1, 1)[0][0])
    title = pixels(left, 55, 688, 30)
    keys.move(960, 400)
    for _ in range(10):
        keys.wheel(1)
    time.sleep(0.8)
    shot("many-scrolled")
    check("the pictures scroll", row() != first, row())
    check("and the choices above stay", pixels(left, 55, 688, 30) == title)
    keys.tap("esc")
    time.sleep(0.6)
    print(f"      Knead went from {memory:.0f} to {smoke.memory():.0f} MB")


def arranged(keys):
    """The bar at the bottom, its items elsewhere, and parts of their own."""
    under = (0x20, 0x50, 0x60)
    at = lambda x, y: pixels(x, y, 1, 1)[0][0]
    rect = lambda: windows()[1]["rect"]

    def put(**values):
        reply = ask({"request": "set", "values": values})
        time.sleep(0.9)
        return reply

    keys.move(700, 600)
    reply = put(bar_position="bottom")
    check("the bar goes to the bottom", reply["ok"] and rect()["y"] == 10, (reply, rect()))
    check("and windows make room there", rect()["y"] + rect()["h"] == 1150, rect())
    check("it is drawn there", at(700, 1180) != under and at(700, 20) == under)
    shot("low")
    for name in ("control", "find", "clock"):
        do("panel", open=name)
        time.sleep(0.9)
        shot(f"low-{name}")
        if name == "find":
            check("panels rise out of it", at(960, 1130) != under and at(960, 60) == under)
        do("panel", open=name)
        time.sleep(0.6)
    notify("-t", "1500", "Down here", "Beside the bar")
    time.sleep(0.9)
    shot("low-notice")
    check("notifications too", at(1800, 1140) != under, at(1800, 1140))
    time.sleep(1.5)
    put(bar_autohide=True)
    check("it can hide there", at(700, 1175) == under, at(700, 1175))
    keys.move(700, 1199)
    time.sleep(0.8)
    check("the bottom edge brings it", at(700, 1175) != under)
    keys.move(700, 600)
    put(bar_autohide=False)
    do("overview")
    time.sleep(0.9)
    shot("low-overview")
    do("overview")
    time.sleep(0.7)

    # On the sides
    for side in ("left", "right"):
        reply = put(bar_position=side)
        # The room that all windows leave at the left and right.
        room = lambda: (min(w["rect"]["x"] for w in smoke.placed_rects()), 1920 - max(w["rect"]["x"] + w["rect"]["w"] for w in smoke.placed_rects()))
        wanted = (66, 10) if side == "left" else (10, 66)
        check(f"the bar goes to the {side}, and windows make room", reply["ok"] and room() == wanted and rect()["y"] == 10 and rect()["h"] == 1180, (reply, room(), rect()))
        # In a window if the bar is not there.
        inside = 30 if side == "left" else 1890
        behind = lambda: [at(inside, y) for y in (420, 780)]
        with_bar = behind()
        shot(side)
        for name in ("control", "find", "clock", "system"):
            do("panel", open=name)
            time.sleep(0.9)
            shot(f"{side}-{name}")
            layer = next(l for l in ask({"request": "state"})["data"]["screens"][0]["layers"] if l["name"] == "bread-shell-panel")["rect"]
            touches = layer["x"] == 56 if side == "left" else layer["x"] + layer["w"] == 1864
            check(f"{name} comes out of its side", touches and layer["y"] >= 0 and layer["y"] + layer["h"] <= 1200, layer)
            do("panel", open=name)
            time.sleep(0.6)
        notify("-t", "1500", "Over here", "Beside the bar")
        time.sleep(0.9)
        shot(f"{side}-notice")
        check("notifications are there too", at(200 if side == "left" else 1720, 1170) != under)
        time.sleep(1.5)
        put(bar_autohide=True)
        check("it can hide there", room() == (10, 10) and all(a != b for a, b in zip(behind(), with_bar)), (room(), behind(), with_bar))
        keys.move(0 if side == "left" else 1919, 600)
        time.sleep(0.8)
        check("its edge brings it", behind() == with_bar, (behind(), with_bar))
        keys.move(960, 600)
        put(bar_autohide=False)
        do("overview")
        time.sleep(0.9)
        shot(f"{side}-overview")
        do("overview")
        time.sleep(0.7)

    put(bar_position="top", bar_left=["clock"], bar_middle=["workspaces"], bar_right=["control", "battery"])
    shot("rearranged")
    put(bar_position="top", bar_right=["control", "battery"], bar_hidden=["control", "clock"])
    shot("hidden-items")
    def ink(x, w):
        plain = at(500, 20)
        return sum(p != plain for row in pixels(x, 8, w, 24) for p in row)
    left_out = lambda: ink(10, 180) == 0 and ink(1800, 110) > 0
    until("items can be left out of any order", left_out, 5)
    check("and stay out", left_out(), (ink(10, 180), ink(1800, 110)))
    put(bar_hidden=[])
    check("and come back", ink(10, 180) > 0)
    reply = put(bar_right=["toaster"])
    check("the bar refuses what it does not have", "toaster" in reply.get("error", ""), reply)
    parts = {"bar": {"panel_colour": "rgba(e8e4dcff)", "text_colour": "rgba(202020ff)"}, "panel": {"radius_card": 2}}
    reply = put(parts=parts)
    check("what is read can be set again", put(**ask({"request": "settings"})["data"])["ok"])
    check("the bar alone has another colour", at(500, 20) == (0xE8, 0xE4, 0xDC), (reply, at(500, 20)))
    do("panel", open="control")
    time.sleep(0.9)
    shot("parts")
    check("and the panel keeps its own", at(1890, 60) != (0xE8, 0xE4, 0xDC), at(1890, 60))
    do("panel", open="control")
    time.sleep(0.6)
    put(motion="none")
    do("panel", open="find")
    time.sleep(0.25)
    first = pixels(960, 40, 1, 500)
    time.sleep(0.5)
    check("without motion a panel is there at once", first == pixels(960, 40, 1, 500))
    do("panel", open="find")
    put(theme="")
    check("and all of it goes back", rect()["y"] == 50 and at(500, 20) != (0xE8, 0xE4, 0xDC), rect())


def dressed(keys):
    """Icons, the pointer, sounds, both sides of a theme, and what keeps it usable."""
    lua = os.environ["KNEAD_LUA_DIR"]
    settings = lambda: ask({"request": "settings"})["data"]

    def put(**values):
        reply = ask({"request": "set", "values": values})
        time.sleep(0.9)
        return reply

    # Icons
    icons = f"{DATA}/icons"
    for name, size, colour in (("Odd", "32x32", "00ff00"), ("Base", "scalable", "ff00ff")):
        os.makedirs(f"{icons}/{name}/{size}/apps")
        with open(f"{icons}/{name}/index.theme", "w") as f:
            f.write(f"[Icon Theme]\nName={name}\nInherits={'Base' if name == 'Odd' else 'hicolor'}\n")
            f.write(f"Directories={size}/apps\n\n[{size}/apps]\nContext=Applications\nSize=32\nType=Fixed\n")
        with open(f"{icons}/{name}/{size}/apps/{'kitty' if name == 'Odd' else 'zzicon'}.svg", "w") as f:
            f.write(f'<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#{colour}"/></svg>')
    with open(DATA + "/applications/zzicon.desktop", "w") as f:
        f.write("[Desktop Entry]\nType=Application\nName=Zzicon\nIcon=zzicon\nExec=true\n")
    reply = put(icon_theme="Odd")
    for query, colour, what in (("kitty", (0, 255, 0), "an icon theme is used"), ("zzicon", (255, 0, 255), "and the one it builds on")):
        do("panel", open="find")
        time.sleep(0.7)
        write(keys, query)
        time.sleep(0.7)
        shot(f"icons-{query}")
        seen = {p for row in pixels(600, 40, 300, 400) for p in row}
        check(what, colour in seen, reply)
        do("panel", open="find")
        time.sleep(0.6)

    # The shell's own icons
    before = pixels(140, 5, 95, 30)
    put(glyphs={"search": "M4 4h16v16H4z"})
    check("the shell's icons can be redrawn", pixels(140, 5, 95, 30) != before)
    check("but only with drawings", not put(glyphs={"search": "<svg>"})["ok"])

    # The pointer. Not drawn by Knead itself while it runs in a window.
    seen = f"{HOME}/pointer"
    put(pointer_theme="Odd", pointer_size=96)
    do("exec", command=f"echo $XCURSOR_THEME $XCURSOR_SIZE > {seen}")
    time.sleep(0.6)
    said = open(seen).read().split() if os.path.exists(seen) else None
    check("and new apps are told", said == ["Odd", "96"], said)

    # Sounds
    played = lambda: open(os.environ["PLAYED"]).read().splitlines() if os.path.exists(os.environ["PLAYED"]) else []
    notify("-t", "1500", "Silent")
    time.sleep(0.5)
    check("there are no sounds unless a theme is chosen", not played(), played())
    os.makedirs(f"{DATA}/sounds/Odd/stereo")
    for name in ("message-new-instant", "mine"):
        open(f"{DATA}/sounds/Odd/stereo/{name}.oga", "w").close()
    put(sound_theme="Odd", sound_volume=0.5, sounds={"urgent": "mine"})
    first = notify("-p", "-t", "1500", "Heard").strip()
    time.sleep(0.5)
    notify("-r", first, "-t", "1500", "Changed")
    notify("-t", "1500", "-h", "boolean:suppress-sound:true", "Hush")
    time.sleep(0.5)
    check("a notification is heard once", [p.split("/")[-1] for p in played()] == ["message-new-instant.oga"], played())
    check("as loud as asked", played() and "--volume 0.5" in played()[0], played())
    notify("-u", "critical", "-t", "1500", "Loud")
    time.sleep(0.5)
    check("and an urgent one with a sound of its own", played()[-1].endswith("/mine.oga"), played())
    do("panel", open="clock")
    time.sleep(0.7)
    do("panel", open="clock")
    time.sleep(0.5)

    # Both sides of a theme
    with open(f"{lua}/themes/sides.json", "w") as f:
        json.dump({
            "radius": {"card": 3},
            "light": {"panel_colour": "rgba(f4efe6ff)", "text_colour": "rgba(b0b0b0ff)"},
            "dark": {"panel_colour": "rgba(101820ff)"},
        }, f)
    time.sleep(1)
    put(theme="sides", tone="dark")
    check("a theme has a dark side", settings()["panel_colour"] == "rgba(101820ff)" and not settings()["day"])
    put(tone="light")
    now = settings()
    check("and a light one", now["panel_colour"] == "rgba(f4efe6ff)" and now["day"], now["panel_colour"])
    check("with the rest of it kept", now["theme"] == "sides" and now["radius_card"] == 3)
    check("weak text is made readable", now["text_colour"] != "rgba(b0b0b0ff)", now["text_colour"])
    shot("sides-light")
    put(contrast=1)
    check("unless the theme says not to", settings()["text_colour"] == "rgba(b0b0b0ff)")

    put(theme="", contrast=4.5, tone="light")
    now = settings()
    check("light is light without a theme or wallpaper", now["day"] and now["panel_colour"] == "rgba(f0f4f4ff)", now["panel_colour"])
    shot("light-plain")

    # Told about without being used
    put(theme="", tone="dark")
    listener = socket.socket(socket.AF_UNIX)
    listener.connect(os.environ["KNEAD_SOCKET"])
    listener.settimeout(4)
    listener.sendall(b'{"request":"subscribe"}\n')
    heard = listener.makefile()
    heard.readline()
    with open(f"{lua}/themes/broken.json", "w") as f:
        f.write('{"no_such_thing": 1}')
    event = {}
    while event.get("event") != "themes":
        event = json.loads(heard.readline())
    listener.close()
    listed = {t["name"]: t["wrong"] for t in event["data"]["themes"]}
    check("a new theme file is told of", "broken" in listed, event)
    check("with what is wrong with it", "no_such_thing" in (listed["broken"] or "") and listed["sides"] is None, listed)
    check("and they can be asked for", ask({"request": "themes"})["data"] == event["data"])
    before = settings()
    told = {side: ask({"request": "theme_values", "theme": "sides", "tone": side})["data"] for side in ("light", "dark")}
    check("asking for values changes nothing", settings() == before)
    for side, values in told.items():
        put(theme="sides", tone=side)
        now = settings()
        check(f"what is told of the {side} side is what it is", now == values, {k: (v, now.get(k)) for k, v in values.items() if now.get(k) != v})
    refused = ask({"request": "theme_values", "theme": "broken"})
    check("a broken theme has no values", not refused["ok"] and "no_such_thing" in refused["error"], refused)
    os.remove(f"{lua}/themes/broken.json")
    time.sleep(0.4)

    # Sizes
    put(theme="", tone="dark")
    keys.move(700, 600)
    keys.click(1892, 3)
    time.sleep(0.8)
    check("a press just beside a small thing counts", at_panel(), at_panel())
    do("panel", open="control")
    time.sleep(0.6)
    put(touch_target=0)
    keys.click(1892, 3)
    time.sleep(0.8)
    check("but not without that room", not at_panel())
    put(bar_height=60, size_bar_item=48, size_button=48, size_row=60, icon_line=3)
    do("panel", open="control")
    time.sleep(0.9)
    shot("large")
    do("panel", open="control")
    time.sleep(0.6)
    put(theme="")
    keys.move(700, 600)


def by_keyboard(keys):
    """The panel without the mouse."""
    ring = (0xE8, 0xF1, 0xEF)

    def ringed():
        """Where the ring round the chosen thing is."""
        rows = pixels(1500, 40, 420, 860)
        # Letters have the same colour, but never this much of it side by side.
        for y, row in enumerate(rows):
            run = 0
            for x, p in enumerate(row):
                run = run + 1 if p == ring else 0
                if run == 40:
                    return (x - 39, y)
        return None

    keys.move(700, 600)
    do("panel", open="control")
    time.sleep(0.9)
    check("nothing is ringed at first", ringed() is None, ringed())
    seen = []
    for _ in range(6):
        keys.tap("tab")
        time.sleep(0.25)
        seen.append(ringed())
    shot("keyboard")
    check("Tab goes from one thing to the next", None not in seen and len(set(seen)) == 6, seen)
    keys.tap("tab", smoke.SHIFT)
    time.sleep(0.3)
    check("Shift+Tab goes back", ringed() == seen[4], (ringed(), seen))
    keys.tap("up")
    time.sleep(0.3)
    check("and so does an arrow", ringed() == seen[3], (ringed(), seen))
    time.sleep(3)
    check("it stays there while the panel is kept up to date", ringed() == seen[3], (ringed(), seen))
    keys.tap("esc")
    time.sleep(0.6)

    # The switch of the first rule: after two tabs, New, Try and remove.
    rules = HOME + "/.config/bread/rules.toml"
    before = open(rules).read()
    do("panel", open="auto")
    time.sleep(0.9)
    for _ in range(6):
        keys.tap("tab")
        time.sleep(0.15)
    keys.tap("\n")
    time.sleep(0.8)
    shot("keyboard-switch")
    check("Enter presses it", "[[rule-off]]" in open(rules).read(), open(rules).read())
    keys.tap(" ")
    time.sleep(0.8)
    check("and so does Space, still in the same place", open(rules).read() == before, open(rules).read())
    keys.tap("esc")
    time.sleep(0.6)


def at_panel():
    """The control panel is open at the right, below where notifications are."""
    return pixels(1890, 300, 1, 1)[0][0] not in ((0x20, 0x50, 0x60), (0x60, 0x20, 0x50))


def downloads(keys):
    """What breadweb says it is downloading, from a stand-in for it."""
    path = os.environ["XDG_RUNTIME_DIR"] + "/breadweb.sock"
    heard, streams = [], []
    server = socket.socket(socket.AF_UNIX)
    server.bind(path)
    server.listen()

    def answer():
        while True:
            try:
                stream = server.accept()[0]
            except OSError:
                return
            heard.append(json.loads(stream.makefile().readline()))
            if heard[-1]["type"] == "follow":
                streams.append(stream)

    def tell(*all):
        streams[0].sendall(json.dumps({"downloads": all}).encode() + b"\n")
        time.sleep(0.8)

    threading.Thread(target=answer, daemon=True).start()
    terminal("web", "--class", "breadweb", "-o", "background=#205060")
    until("the bar listens to breadweb", lambda: streams, 4)
    # Left of the clock, where there is nothing but this.
    spots = lambda: {p for row in pixels(800, 12, 70, 16) for p in row}
    time.sleep(0.5)
    check("there is nothing in the bar at first", len(spots()) == 1)
    loaf = {"name": "loaf.iso", "note": "45 MB of 100 MB", "received": 45, "total": 100, "paused": False}
    tell(loaf)
    shot("download")
    check("a download shows in the bar", len(spots()) > 1)
    keys.click(860, 20)
    time.sleep(0.9)
    shot("download-panel")
    check("clicking it shows more", panel_height() > 60, panel_height())
    tell({**loaf, "received": 80, "note": "80 MB of 100 MB", "paused": True}, {**loaf, "received": 10})
    shot("download-two")
    check("it stays open as they go on", panel_height() > 60, panel_height())
    tell()
    check("it closes when they are done", panel_height() < 20, panel_height())
    check("and leaves the bar", len(spots()) == 1)
    tell(loaf)
    streams[0].shutdown(socket.SHUT_RDWR)
    time.sleep(0.8)
    check("a breadweb that is gone downloads nothing", len(spots()) == 1)
    server.close()
    os.remove(path)
    smoke.leave(smoke.apps[-1])


def main():
    global BREADD
    BREADD = Breadd()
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
    until("clipboard history copies the chosen one", lambda: pasted() == "second thing", 5)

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
    keys.click(118, 20)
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
    shelf(keys)
    automations(keys)
    breadds(keys)
    recording(keys)
    downloads(keys)
    bar(keys)
    arranged(keys)
    dressed(keys)
    by_keyboard(keys)
    wallpapers(keys)

    # Only the one this Knead started: the real desktop has one too.
    ours = lambda: subprocess.run(["pgrep", "-P", str(smoke.PID), "-x", "bread-shell"], capture_output=True, text=True).stdout.strip()
    pid = ours()
    check("there is one shell", pid.isdigit(), pid)
    if not pid.isdigit():
        return
    pss = next(line for line in open(f"/proc/{pid}/smaps_rollup") if line.startswith("Pss:"))
    print(f"      the shell uses {int(pss.split()[1]) / 1024:.0f} MB")
    os.kill(int(pid), 9)
    time.sleep(1.5)
    again = ours()
    check("the shell comes back after a crash", again not in ("", pid))
    time.sleep(0.5)
    left = subprocess.run(["pgrep", "-P", "1", "-f", "pactl subscribe"], capture_output=True, text=True).stdout.split()
    stray = [p for p in left if os.environ["KNEAD_SOCKET"].encode() in open(f"/proc/{p}/environ", "rb").read()]
    check("and leaves nothing running", not stray, stray)
    check("and the window under it stayed", 1 in windows() and windows()[1]["rect"]["y"] == 50)
    db.close()
    do("exit")
    until("it leaves with Knead", lambda: not os.path.exists(f"/proc/{again}"), 8)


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
