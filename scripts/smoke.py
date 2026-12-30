#!/usr/bin/env python3
"""Drives a nested Knead with real key and mouse events and checks the result.

Run it with: scripts/hidden.sh scripts/smoke.py [SCREENSHOT_DIR]
"""

import array
import json
import os
import shutil
import signal
import socket
import struct
import subprocess
import sys
import time

SHOTS = sys.argv[1] if len(sys.argv) > 1 else None
OUTER = {
    **os.environ,
    "XDG_RUNTIME_DIR": os.environ["OUTER_RUNTIME"],
    "WAYLAND_DISPLAY": os.environ["OUTER_DISPLAY"],
}
ALT, SHIFT, CTRL = 56, 42, 29
KEYS = {"q": 16, "f": 33, "h": 35, "l": 38, "v": 47, "1": 2, "2": 3, "right": 106, "a": 30, "w": 17, "s": 31, "o": 24, "g": 34, "tab": 15, "esc": 1, "\n": 28, "3": 4, "c": 46, "f2": 60, "f11": 87}
LEFT, RIGHT = 272, 273
PID = int(os.environ["KNEAD_PID"])


class Input:
    """A virtual keyboard and mouse, speaking Wayland to the hidden Sway."""

    def __init__(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(f"{OUTER['XDG_RUNTIME_DIR']}/{OUTER['WAYLAND_DISPLAY']}")
        self.next = 2
        registry = self.new()
        self.send(1, 1, struct.pack("I", registry))
        names = self.globals(registry)
        ids = {}
        for wanted in ("wl_seat", "zwp_virtual_keyboard_manager_v1", "zwlr_virtual_pointer_manager_v1"):
            ids[wanted] = self.new()
            text = wanted.encode() + b"\0"
            text += b"\0" * (-len(text) % 4)
            body = struct.pack("II", names[wanted], len(wanted) + 1) + text
            self.send(registry, 0, body + struct.pack("II", 1, ids[wanted]))
        self.keyboard, self.pointer = self.new(), self.new()
        seat = ids["wl_seat"]
        self.send(ids["zwp_virtual_keyboard_manager_v1"], 0, struct.pack("II", seat, self.keyboard))
        self.send(ids["zwlr_virtual_pointer_manager_v1"], 0, struct.pack("II", seat, self.pointer))
        keymap = subprocess.check_output(["xkbcli", "compile-keymap", "--layout", "us"]) + b"\0"
        fd = os.memfd_create("keymap")
        os.write(fd, keymap)
        self.send(self.keyboard, 0, struct.pack("II", 1, len(keymap)), fd)
        time.sleep(0.3)

    def new(self):
        self.next += 1
        return self.next - 1

    def send(self, target, opcode, body, fd=None):
        message = struct.pack("II", target, (len(body) + 8) << 16 | opcode) + body
        extra = [] if fd is None else [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", [fd]))]
        self.sock.sendmsg([message], extra)

    def globals(self, registry):
        done = self.new()
        self.send(1, 0, struct.pack("I", done))
        data, names = b"", {}
        while True:
            data += self.sock.recv(65536)
            while len(data) >= 8:
                target, word = struct.unpack_from("II", data)
                size = word >> 16
                if len(data) < size:
                    break
                if target == done:
                    return names
                if target == registry:
                    name, length = struct.unpack_from("II", data, 8)
                    names[data[16 : 15 + length].decode()] = name
                data = data[size:]

    @staticmethod
    def now():
        return int(time.monotonic() * 1000) & 0xFFFFFFFF

    def key(self, code, down):
        self.send(self.keyboard, 1, struct.pack("III", self.now(), code, down))

    def tap(self, key, *mods, hold=0.02):
        for code in (*mods, KEYS[key]):
            self.key(code, 1)
        time.sleep(hold)
        for code in (KEYS[key], *reversed(mods)):
            self.key(code, 0)
        time.sleep(0.05)

    def move(self, x, y):
        self.send(self.pointer, 1, struct.pack("IIIII", self.now(), x, y, 1920, 1200))
        self.send(self.pointer, 4, b"")
        time.sleep(0.03)

    def glide(self, start, end, steps=12):
        for i in range(steps + 1):
            self.move(*(round(a + (b - a) * i / steps) for a, b in zip(start, end)))

    def button(self, code, down):
        self.send(self.pointer, 2, struct.pack("III", self.now(), code, down))
        self.send(self.pointer, 4, b"")
        time.sleep(0.05)

    def scroll(self, dx):
        """Two fingers sideways on a touchpad."""
        self.send(self.pointer, 5, struct.pack("I", 1))
        self.send(self.pointer, 3, struct.pack("IIi", self.now(), 1, int(dx * 256)))
        self.send(self.pointer, 4, b"")
        time.sleep(0.016)

    def click(self, x, y):
        self.move(x, y)
        self.button(LEFT, 1)
        self.button(LEFT, 0)

    def wheel(self, direction):
        self.send(self.pointer, 5, struct.pack("I", 0))
        body = struct.pack("IIii", self.now(), 0, direction * 15 * 256, direction)
        self.send(self.pointer, 7, body)
        self.send(self.pointer, 4, b"")
        time.sleep(0.05)


def ask(request):
    with socket.socket(socket.AF_UNIX) as s:
        s.connect(os.environ["KNEAD_SOCKET"])
        s.sendall((request if isinstance(request, str) else json.dumps(request)).encode() + b"\n")
        return json.loads(s.makefile().readline())


def do(action, **more):
    return ask({"request": "do", "action": action, **more})


def spaces():
    return ask({"request": "state"})["data"]["workspaces"]


def windows():
    return {w["id"]: w for space in spaces() for w in space["windows"]}


def placed(where):
    return ask({"request": "state"})["data"][where]


def placed_rects():
    """The windows on this workspace."""
    here = next(s for s in spaces() if s["active"])
    return here["windows"]


def focused():
    return next((i for i, w in windows().items() if w["focused"]), None)


def active():
    return next(s["number"] for s in spaces() if s["active"])


def until(what, test, seconds=8):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if test():
            return
        time.sleep(0.05)
    check(what, False)


failures = []


def check(what, ok, detail=""):
    print(("ok    " if ok else "FAIL  ") + what + (f": {detail}" if detail != "" else ""), flush=True)
    if not ok:
        failures.append(what)


def grim(*args):
    """Runs grim, which sometimes waits for ever on the hidden screen."""
    for tries in range(3):
        try:
            return subprocess.run(
                ["grim", *args], env=OUTER, capture_output=True, check=True, timeout=8
            ).stdout
        except subprocess.TimeoutExpired:
            if tries == 2:
                raise
            time.sleep(0.2)


def shot(name):
    if SHOTS:
        os.makedirs(SHOTS, exist_ok=True)
        grim(f"{SHOTS}/{name}.png")


def pixels(x, y, w, h):
    """Rows of (r, g, b) from the hidden screen."""
    data = grim("-t", "ppm", "-g", f"{x},{y} {w}x{h}", "-")
    data = data[len(data) - w * h * 3 :]
    return [[tuple(data[i : i + 3]) for i in range(r * w * 3, (r + 1) * w * 3, 3)] for r in range(h)]


def sharpness(rows):
    """Average step between neighbouring pixels."""
    steps = [abs(a[1] - b[1]) for row in rows for a, b in zip(row, row[1:])]
    return sum(steps) / len(steps)


def cpu_ticks():
    fields = open(f"/proc/{PID}/stat").read().rsplit(")", 1)[1].split()
    return int(fields[11]) + int(fields[12])


def low_power():
    try:
        return open("/sys/firmware/acpi/platform_profile").read().strip() == "low-power"
    except OSError:
        return False


def memory():
    for line in open(f"/proc/{PID}/smaps_rollup"):
        if line.startswith("Pss:"):
            return int(line.split()[1]) / 1024


apps = []


def terminal(text, *options, script=None):
    before = len(windows())
    # A blinking cursor would keep drawing, and hide a compositor that does.
    command = ["kitty", "-o", "cursor_blink_interval=0", *options]
    command += ["sh", "-c", script or f"echo {text}; cat"]
    apps.append(subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
    until(f"{text} opens", lambda: len(windows()) == before + 1)
    time.sleep(0.6)


def scripting(pointer):
    """Everything here saves files and waits for Knead to notice."""
    init = os.environ["KNEAD_LUA_DIR"] + "/init.lua"
    settings = os.environ["KNEAD_CONFIG_DIR"] + "/settings.json"

    def save(path, text):
        with open(path + ".new", "w") as f:
            f.write(text)
        os.rename(path + ".new", path)

    def config_error():
        return ask({"request": "state"})["data"]["config_error"]

    def left():
        return min(w["rect"]["x"] for w in windows().values())

    original = open(settings).read()
    good = """
        bread.knead.set({ gaps_out = 40, spring = { stiffness = 900, damping = 60 } })
        bread.knead.bind({ key = "a", run = function()
            bread.knead.act({ action = "fullscreen" })
        end })
        bread.on("bread.knead.workspace.changed", function(e)
            if e.data.workspace == 2 then bread.after(200, function()
                bread.knead.act({ action = "focus", workspace = 1 })
            end) end
        end)
    """
    save(init, good)
    until("saving Lua applies it", lambda: left() == 40)
    check("Lua wins over the JSON", left() == 40, left())

    def key_works(what):
        before = windows()[focused()]["fullscreen"]
        pointer.tap("a", ALT)
        check(what, windows()[focused()]["fullscreen"] != before)
        pointer.tap("a", ALT)

    key_works("a key can run Lua")
    do("focus", workspace=2)
    until("Lua answers an event, after a delay", lambda: active() == 1, 3)

    for name, bad, why in (("broken", "oops(", "syntax error"), ("endless", "while true do end", "too long")):
        save(init, "bread.knead.set({ gaps_out = 7 }) " + bad)
        until(f"{name} Lua is reported", lambda: why in (config_error() or ""), 4)
        check(f"{name} Lua changes nothing", left() == 40, config_error())
        key_works(f"the last working Lua still runs after {name} Lua")
    check("asking to reload reports the mistake", not ask({"request": "reload"})["ok"])

    save(init, "")
    until("fixing it clears the error", lambda: config_error() is None and left() == 10)
    changed = json.loads(original)
    changed["gaps_out"] = 25
    save(settings, json.dumps(changed))
    until("saving settings.json applies it", lambda: left() == 25)
    save(settings, original[: len(original) // 2])
    until("broken JSON is reported", config_error)
    check("broken JSON changes nothing", left() == 25)
    save(settings, original)
    until("the original settings return", lambda: config_error() is None and left() == 10)
    time.sleep(0.8)


def middle(rect):
    return round(rect["x"] + rect["w"] / 2), round(rect["y"] + rect["h"] / 2)


def arranging(pointer):
    """Stacks, the bar's shelf, corner pictures, the overview and swipes."""
    do("focus", workspace=9)
    time.sleep(0.8)
    base = len(windows())
    for name in ("red", "green", "blue"):
        terminal(name, "-o", f"background={dict(red='#602020', green='#205030', blue='#203060')[name]}")
    red, green, blue = sorted(windows())[-3:]

    pointer.tap("g", ALT)
    time.sleep(0.8)
    stack = windows()[blue].get("stack", [])
    check("Alt+G stacks two windows", len(stack) == 2, stack)
    shot("stack")
    pointer.tap("tab", ALT, SHIFT)
    time.sleep(0.8)
    check("Alt+Shift+Tab shows the next tab", focused() in stack and focused() != blue, focused())
    front = windows()[focused()]["rect"]
    side = 0.25 if stack.index(blue) == 0 else 0.75
    tab = round(front["x"] + front["w"] * side), round(front["y"] - 20)
    pointer.click(*tab)
    time.sleep(0.8)
    check("clicking a tab shows it", focused() == blue, focused())
    pointer.move(*tab)
    pointer.button(LEFT, 1)
    pointer.glide(tab, (300, 1100), 20)
    shot("drop")
    pointer.button(LEFT, 0)
    time.sleep(0.8)
    check("dragging a tab pulls it out", not windows()[blue].get("stack", []))

    start = middle(windows()[blue]["rect"])
    pointer.move(*start)
    pointer.key(ALT, 1)
    pointer.button(LEFT, 1)
    # Picking it up lets the others grow, so aim only after that.
    pointer.glide(start, (start[0] + 40, start[1]), 4)
    pointer.glide((start[0] + 40, start[1]), middle(windows()[red]["rect"]), 20)
    time.sleep(0.4)
    shot("drop-stack")
    pointer.button(LEFT, 0)
    pointer.key(ALT, 0)
    time.sleep(0.8)
    check("dropping in the middle stacks", red in windows()[blue].get("stack", []), windows()[blue].get("stack", []))
    pointer.tap("g", ALT)
    time.sleep(0.8)

    do("show", window=green)
    pointer.tap("s", ALT)
    time.sleep(0.8)
    check("Alt+S puts a window in the bar", green not in windows() and placed("shelf") == [green])
    do("show", window=green)
    time.sleep(0.8)
    check("and it comes back", focused() == green and not placed("shelf"))

    pointer.tap("o", ALT)
    time.sleep(0.8)
    check("Alt+O shrinks a window to a corner", placed("pips") == [green])
    corner = pixels(1700, 1100, 1, 1)[0][0]
    check("its picture is live in the corner", corner == (0x20, 0x50, 0x30), corner)
    pointer.move(1700, 1100)
    pointer.button(LEFT, 1)
    pointer.glide((1700, 1100), (200, 200), 20)
    pointer.button(LEFT, 0)
    time.sleep(0.9)
    shot("corner")
    corner = pixels(100, 100, 1, 1)[0][0]
    check("it moves to the nearest corner", corner == (0x20, 0x50, 0x30), corner)
    pointer.click(100, 100)
    time.sleep(0.8)
    check("a click brings it back", focused() == green and not placed("pips"))

    pointer.tap("w", ALT)
    time.sleep(1)
    shot("overview")
    first = ask({"request": "stats"})["data"]["frames"]
    time.sleep(2)
    check("no frames while idle in the overview", ask({"request": "stats"})["data"]["frames"] == first)
    here = active()
    pointer.tap("1")
    time.sleep(0.9)
    check("a number leaves the overview for that workspace", active() == 1, active())
    pointer.tap("w", ALT)
    time.sleep(0.9)
    pointer.tap("2")
    time.sleep(0.9)
    check("no keys leak to apps", active() == 2, active())

    for _ in range(4):
        pointer.scroll(25)
    time.sleep(0.9)
    check("sideways scrolling alone is left to apps", active() == 2, active())
    pointer.key(ALT, 1)
    for _ in range(3):
        pointer.scroll(-12)
    shot("swipe")
    time.sleep(0.9)
    check("a small swipe springs back", active() == 2, active())
    for _ in range(60):
        pointer.scroll(-30)
    time.sleep(1)
    pointer.key(ALT, 0)
    check("a long swipe moves one workspace", active() == 1, active())

    for _ in range(3):
        apps.pop().kill()
    until("closed windows leave", lambda: len(windows()) == base)
    time.sleep(0.8)
    do("focus", workspace=1)
    time.sleep(0.8)


def helper(name, *args):
    """Start one of the small apps beside this file."""
    before = set(windows())
    path = os.path.join(os.path.dirname(os.path.abspath(__file__)), name)
    env = {**os.environ, "GDK_BACKEND": "wayland", "NO_AT_BRIDGE": "1"}
    app = subprocess.Popen([path, *args], env=env, stderr=subprocess.DEVNULL)
    apps.append(app)
    until(f"{name} opens", lambda: len(windows()) == len(before) + 1)
    time.sleep(0.8)
    return app, next(iter(set(windows()) - before), None)


def leave(app):
    before = len(windows())
    app.kill()
    app.wait()
    apps.remove(app)
    until("it leaves", lambda: len(windows()) == before - 1)
    time.sleep(0.6)


def patch(colour, x, y, w, h):
    """The box around everything of one colour, and how much of it there is."""
    rows = pixels(x, y, w, h)
    spots = [(i, j) for j, row in enumerate(rows) for i, p in enumerate(row) if p == colour]
    if not spots:
        return None, 0
    xs, ys = [p[0] for p in spots], [p[1] for p in spots]
    return (x + min(xs), y + min(ys), x + max(xs), y + max(ys)), len(spots)


def menus(pointer):
    """What apps open, copy and drag."""
    home = os.environ["HOME"]
    log = home + "/menus"
    said = lambda: open(log).read().splitlines() if os.path.exists(log) else []
    pink, green, yellow = (0xC0, 0x20, 0x60), (0x20, 0xC0, 0x60), (0xC0, 0xA0, 0x20)
    do("focus", workspace=99)
    time.sleep(0.8)
    app, id = helper("menuapp.py", log)

    def open_at(x, y):
        pointer.move(x, y)
        pointer.button(RIGHT, 1)
        pointer.button(RIGHT, 0)
        time.sleep(0.5)

    size = lambda box: box and (box[2] - box[0], box[3] - box[1])
    open_at(900, 600)
    whole, _ = patch(pink, 700, 400, 700, 500)
    check("a menu opens where it was asked for", whole and abs(whole[0] - 900) < 20 and abs(whole[1] - 600) < 20, whole)
    pointer.move(whole[0] + 30, (whole[1] + whole[3]) // 2)
    time.sleep(0.6)
    inner, _ = patch(green, 700, 400, 900, 500)
    check("and a menu inside it", inner and inner[0] >= whole[2] - 10, (whole, inner))
    pointer.tap("esc")
    pointer.tap("esc")
    time.sleep(0.4)
    check("Escape closes them", patch(pink, 700, 400, 700, 500)[1] == 0, said()[-2:])

    open_at(1895, 1180)
    edge, _ = patch(pink, 1420, 800, 500, 400)
    shot("menu-edge")
    check("in a corner the whole menu is on screen", size(edge) == size(whole), (edge, whole))
    pointer.move(edge[0] + 30, (edge[1] + edge[3]) // 2)
    time.sleep(0.6)
    turned, _ = patch(green, 1220, 800, 700, 400)
    check("and so is the one inside it", size(turned) == size(inner), (turned, inner))
    pointer.click(edge[0] + 30, edge[1] + 12)
    time.sleep(0.4)
    check("a click there chooses", "chose first" in said(), said()[-3:])

    open_at(900, 600)
    pointer.click(300, 900)
    time.sleep(0.4)
    check("a click beside a menu closes it", patch(pink, 700, 400, 700, 500)[1] == 0)

    before_dialog = len(windows())
    pointer.tap("f2")
    until("a dialog opens", lambda: len(windows()) == before_dialog + 1)
    time.sleep(0.8)
    shot("dialog")
    asked = windows()[focused()]
    check("it floats and has the keyboard", asked["floating"] and asked["id"] != id, asked)
    r, under = asked["rect"], windows()[id]["rect"]
    middle_of = lambda r: (r["x"] + r["w"] / 2, r["y"] + r["h"] / 2)
    off = [abs(a - b) for a, b in zip(middle_of(r), middle_of(under))]
    check("in the middle, at its own size", max(off) < 30 and r["w"] < 700, (r, off))
    check("it is drawn", patch(yellow, 700, 400, 500, 400)[1] > 5000)
    pointer.tap("esc")
    until("Escape closes it", lambda: len(windows()) == before_dialog)
    check("and the app has the keyboard again", focused() == id, focused())

    # Between two kinds of app, both ways.
    pasted = home + "/pasted"
    terminal("paste", script=f"read line; printf %s \"$line\" > {pasted}; printf from-kitty | wl-copy; cat")
    time.sleep(0.5)
    mine, theirs = (windows()[i]["rect"] for i in (id, focused()))
    into = lambda r: (round(r["x"] + r["w"] / 2), round(r["y"] + 18))
    pointer.click(*into(mine))
    for key in "wash":
        pointer.tap(key)
    pointer.tap("a", CTRL)
    pointer.tap("c", CTRL)
    pointer.click(*into(theirs))
    pointer.tap("v", CTRL, SHIFT)
    time.sleep(0.4)
    pointer.tap("\n")
    until("copied text can be pasted in another app", lambda: os.path.exists(pasted) and open(pasted).read() == "wash", 3)
    time.sleep(0.6)
    pointer.click(*into(mine))
    pointer.tap("a", CTRL)
    pointer.tap("v", CTRL)
    until("and the other way round", lambda: "text from-kitty" in said(), 3)
    leave(apps[-1])

    terminal("beside")
    beside = windows()[id]["rect"]
    pointer.click(*into(beside))
    pointer.tap("f11")
    until("an app can go full screen by itself", lambda: windows()[id]["fullscreen"], 3)
    time.sleep(0.8)
    r = windows()[id]["rect"]
    check("over all of the screen", (r["x"], r["y"], r["w"], r["h"]) == (0, 0, 1920, 1200), r)
    check("and is told so", said()[-1] == "full True", said()[-2:])
    pointer.tap("f11")
    until("and back again", lambda: not windows()[id]["fullscreen"] and windows()[id]["rect"] == beside, 3)
    leave(apps[-1])
    leave(app)

    app, id = helper("menuapp.py", log, "fullscreen")
    until("or start that way", lambda: windows()[id]["fullscreen"], 2)
    pointer.tap("f11")
    until("and leave it", lambda: not windows()[id]["fullscreen"], 3)
    leave(app)

    # From one window to another.
    offered, drops = home + "/offered.txt", home + "/dropped"
    open(offered, "w").close()
    source, a = helper("dragapp.py", offered, home + "/wrong")
    target, b = helper("dragapp.py", offered, drops)
    start, end = (tuple(round(v) for v in middle_of(windows()[i]["rect"])) for i in (a, b))
    pointer.move(*start)
    pointer.button(LEFT, 1)
    pointer.glide(start, end, 30)
    time.sleep(0.5)
    shot("dragging-file")
    pointer.button(LEFT, 0)
    until("a file can be dragged to another window", lambda: os.path.exists(drops), 3)
    said_drop = open(drops).read().split() if os.path.exists(drops) else []
    check("once, and to that one only", said_drop == ["file://" + offered] and not os.path.exists(home + "/wrong"), said_drop)
    check("the windows stayed where they were", not windows()[a].get("stack") and windows()[a]["rect"]["w"] > 100)
    pointer.move(end[0] + 9, end[1])
    check("the keyboard follows the mouse there", focused() == b, focused())
    pointer.move(*start)
    check("and back", focused() == a, focused())
    leave(target)
    leave(source)
    do("focus", workspace=1)
    time.sleep(0.8)


def on_screen_keys(pointer):
    """The keyboard on the screen, with the mouse for a finger."""
    top, unit, row = 1200 - 340, (1920 - 6) / 15, (340 - 6) / 5
    spot = lambda column, line: (round(6 + unit * column), round(top + 6 + row * (line + 0.5)))
    a, one, shift, space, hide = spot(2.2, 2), spot(1.5, 0), spot(1, 3), spot(7, 4), spot(14.5, 4)
    log = os.environ["HOME"] + "/typed"
    open(log, "w").close()
    said = lambda: open(log).read().splitlines()
    app, id = helper("menuapp.py", log)
    do("show", window=id)
    time.sleep(0.8)
    room = lambda: max(w["rect"]["y"] + w["rect"]["h"] for w in placed_rects())
    before = room()
    check("no keyboard until it is asked for", not placed("keyboard") and before > top)
    do("keyboard")
    until("the keyboard comes when asked", lambda: placed("keyboard") and room() <= top)
    time.sleep(0.8)
    shot("keyboard")
    # Away from the text field, whose cursor blinks.
    do("show", window=next(w["id"] for w in placed_rects() if w["id"] != id))
    time.sleep(1.5)
    frames = lambda: ask({"request": "stats"})["data"]["frames"]
    first = frames()
    time.sleep(2)
    check("it draws nothing while it waits", frames() == first, frames() - first)
    do("show", window=id)
    time.sleep(0.8)
    pointer.click(*a)
    pointer.click(*shift)
    pointer.click(*a)
    pointer.click(*a)
    pointer.click(*space)
    pointer.click(*shift)
    pointer.click(*one)
    time.sleep(0.3)
    check("it types, with Shift for one letter", said()[-1:] == ["text aAa !"], said())
    pointer.click(*shift)
    pointer.click(*shift)
    for _ in range(2):
        pointer.click(*a)
    pointer.click(*shift)
    pointer.click(*a)
    time.sleep(0.3)
    check("Shift tapped twice stays until it is tapped again", said()[-1:] == ["text aAa !AAa"], said()[-1:])
    pointer.click(*hide)
    until("it goes away again", lambda: not placed("keyboard") and room() == before)
    leave(app)


def rules(pointer):
    """How chosen windows open and look."""
    lua = os.environ["KNEAD_LUA_DIR"]
    colour = (0xC0, 0x40, 0x20)
    options = ("--class", "ruled", "-o", "background=#c04020", "-o", "background_opacity=1")
    error = lambda: ask({"request": "state"})["data"]["config_error"]

    def save(name, text):
        with open(f"{lua}/{name}.new", "w") as f:
            f.write(text)
        os.rename(f"{lua}/{name}.new", f"{lua}/{name}")
        time.sleep(0.6)

    do("focus", workspace=99)
    time.sleep(0.8)
    terminal("ruled", *options)
    id = focused()
    r = windows()[id]["rect"]
    at = lambda: pixels(round(r["x"] + r["w"] / 2), round(r["y"] + r["h"] / 2), 1, 1)[0][0]
    check("without a rule it is tiled and solid", not windows()[id]["floating"] and at() == colour, at())
    save("rules.json", '[{ "app": "ruled", "opacity": 0.5, "float": true, "size": [640, 400], "workspace": "Rules" }]')
    seen = at()
    check("opacity changes a window that is open", all(abs(a - b) > 20 for a, b in zip(seen[:1], colour[:1])), seen)
    check("but it stays where it is", not windows()[id]["floating"])
    leave(apps[-1])
    terminal("ruled", *options)
    new = windows()[focused()]
    size = [new["rect"][k] - 4 for k in "wh"]
    check("a rule makes it float, at its size", new["floating"] and size == [640, 400], new)
    names = [s.get("name") for s in spaces()]
    check("on its own workspace, which is the first", names[0] == "Rules" and active() == 1, (names, active()))
    shot("ruled")
    save("rules.json", '[{ "app": "x", "workspace": "Before" }, { "app": "ruled", "workspace": "Rules" }]')
    names = [s.get("name") for s in spaces()]
    check("the rules give the order", names[0] == "Rules" and active() == 2, (names, active()))
    check("and one is made when it is asked for", do("focus", workspace=1)["ok"] and active() == 1, active())
    time.sleep(0.8)
    do("focus", workspace="Rules")
    time.sleep(1)
    names = [s.get("name") for s in spaces()]
    check("but leaves again when it is empty", "Before" not in names and active() == 2, (names, active()))
    save("rules.json", '[{ "app": "ruled", "glue": true }]')
    check("a mistake is reported", "rule 1" in (error() or ""), error())
    save("rules.json", "[]")
    check("and gone when it is put right", not error(), error())
    names = [s.get("name") for s in spaces()]
    check("without the rules their names go", not {"Before", "Rules"} & set(names), names)
    init = open(f"{lua}/init.lua").read() if os.path.exists(f"{lua}/init.lua") else ""
    save("init.lua", 'bread.knead.rule({ app = "ruled", float = false, opacity = 1 })')
    leave(apps[-1])
    terminal("ruled", *options)
    check("Lua has rules too", not windows()[focused()]["floating"], error())
    save("init.lua", init)
    leave(apps[-1])

    # Kept on top everywhere, out of the way of the keyboard.
    save("rules.json", """[{ "app": "ruled", "pin": true, "focus": false, "size": [500, 300], "position": [-30, 90],
        "border_size": 0, "rounding": 0, "shadow": false }]""")
    terminal("below", "-o", "background=#205060")
    mine = focused()
    terminal("ruled", *options)
    find = lambda: next((w for w in windows().values() if w["pinned"]), None)
    r = find()["rect"]
    check("it goes to its place", (r["x"], r["y"], r["w"], r["h"]) == (1920 - 500 - 30, 90, 500, 300), r)
    corner = lambda: pixels(1390, 90, 1, 1)[0][0]
    check("without border or corners", corner() == colour, corner())
    check("or a shadow", len({p for p in pixels(1370, 200, 20, 1)[0]}) == 1)
    pointer.move(1600, 200)
    pointer.click(1600, 200)
    check("and never has the keyboard", focused() == mine, (focused(), mine))
    do("focus", workspace=1)
    time.sleep(0.8)
    check("a pinned window is on every workspace", corner() == colour and active() == 1, corner())
    do("show", window=mine)
    time.sleep(0.8)
    pointer.move(300, 700)
    do("fullscreen")
    time.sleep(0.8)
    shot("pinned-over")
    check("above a full screen window too", windows()[mine]["fullscreen"] and corner() == colour, corner())
    do("fullscreen")
    save("rules.json", '[{ "app": "ruled", "border_size": 6 }]')
    time.sleep(0.5)
    check("a border changes at once", corner() != colour, corner())
    save("rules.json", "[]")
    leave(apps[-1])
    do("pin")
    time.sleep(0.6)
    check("any window can be pinned", windows()[mine]["pinned"] and windows()[mine]["floating"])
    leave(apps[-1])
    do("name_workspace", name="")
    do("focus", workspace=1)
    time.sleep(0.8)


def locking(pointer):
    """Uses examples/locker.rs, which needs no password."""
    colour = (0x60, 0x20, 0x80)
    title = "SECRET"
    terminal(title, "-o", "background=#ff0000")

    def grim(name):
        path = f"{os.environ['HOME']}/{name}.png"
        # A refused grim waits for ever instead of saying so.
        subprocess.run(["timeout", "2", "grim", path], capture_output=True)
        return os.path.exists(path) and os.path.getsize(path) > 0

    def corner():
        return pixels(960, 600, 1, 1)[0][0]

    def lockers():
        out = subprocess.run(["pgrep", "-x", "locker"], capture_output=True, text=True).stdout
        return [int(p) for p in out.split()]

    check("a screenshot tool works", grim("open"))
    do("lock")
    until("the lock begins", lambda: not ask({"request": "state"})["ok"], 4)
    pointer.tap("q", ALT)
    shot("locking")
    until("the lock screen shows", lambda: corner() == colour, 4)
    time.sleep(0.8)
    whole = {p for row in pixels(0, 0, 1920, 1200) for p in row}
    check("and covers everything", whole == {colour}, len(whole))
    check("screenshots are refused", not grim("locked"))
    for request in ({"request": "state"}, {"request": "do", "action": "exit"}, {"request": "subscribe"}, {"request": "do", "action": "exec", "command": "true"}):
        check("the socket refuses", not ask(request)["ok"], request["request"])
    pointer.tap("q", ALT)
    pointer.tap("w", ALT)
    time.sleep(0.5)
    check("keybinds do nothing", corner() == colour)

    first = lockers()
    os.kill(first[0], signal.SIGKILL)
    time.sleep(0.4)
    seen = {p for row in pixels(0, 0, 1920, 1200) for p in row}
    check("a crash shows no windows", len(seen) == 1 and (0xFF, 0, 0) not in seen, seen)
    check("and stays locked", not ask({"request": "state"})["ok"])
    until("the locker comes back", lambda: corner() == colour, 6)
    second = lockers()
    check("as a new one", second and second != first, second)
    shot("locked")

    pointer.tap("\n")
    until("unlocking works", lambda: ask({"request": "state"})["ok"], 4)
    shot("unlocking")
    time.sleep(0.8)
    check("windows are back, and none closed", focused() is not None and corner() != colour)
    check("screenshots work again", grim("after"))
    apps.pop().kill()
    time.sleep(1)


def talking():
    """Subscribing, and settings changed over the socket."""
    s = socket.socket(socket.AF_UNIX)
    s.connect(os.environ["KNEAD_SOCKET"])
    s.settimeout(3)
    s.sendall(b'{"request":"subscribe"}\n')
    lines = s.makefile()
    first = json.loads(lines.readline())
    check("subscribing sends the state first", first["ok"] and first["data"]["workspaces"] != [])

    def hears(event, seconds=3):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            message = json.loads(lines.readline())
            if message["event"] == event:
                return message["data"]

    before = ask({"request": "settings"})["data"]
    check("settings change live", ask({"request": "set", "values": {"gaps_out": 33}})["ok"])
    check("subscribers hear about settings", hears("settings")["gaps_out"] == 33)
    bad = {"gaps_out": 5, "rounding": "big"}
    check("a wrong setting is refused", not ask({"request": "set", "values": bad})["ok"])
    check("and nothing else in it is used", ask({"request": "settings"})["data"]["gaps_out"] == 33)
    check("settings go back as they were read", ask({"request": "set", "values": before})["ok"])
    do("focus", workspace=2)
    check("subscribers hear about workspaces", hears("bread.knead.workspace.changed")["workspace"] == 2)
    do("panel", open="find")
    check("and about the panel", hears("panel")["open"] == "find")

    if shutil.which("bwrap"):
        # As much of a Flatpak as Knead can see from outside.
        code = "import os,socket;s=socket.socket(socket.AF_UNIX);s.connect(os.environ['KNEAD_SOCKET']);"
        code += "s.sendall(b'{\"request\":\"stats\"}\\n');s.settimeout(3);print(len(s.recv(99)))"
        box = ["bwrap", "--ro-bind", "/usr", "/usr", "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64"]
        box += ["--dev", "/dev", "--proc", "/proc", "--bind", os.environ["XDG_RUNTIME_DIR"], os.environ["XDG_RUNTIME_DIR"]]
        run = lambda *more: subprocess.run([*box, *more, "/usr/bin/python3", "-c", code], capture_output=True, text=True)
        heard = run().stdout.strip()
        check("a program in a box of its own can ask", heard not in ("", "0"), heard)
        said = run("--dir", "/tmp", "--symlink", "/usr/bin/python3", "/.flatpak-info")
        check("an app in a sandbox cannot", said.stdout.strip() in ("", "0"), said.stdout + said.stderr[-200:])

    slow = socket.socket(socket.AF_UNIX)
    slow.connect(os.environ["KNEAD_SOCKET"])
    slow.sendall(b'{"request":"subscribe"}\n')
    start = time.monotonic()
    for i in range(600):
        ask({"request": "set", "values": {"gaps_out": i % 40}})
    took = time.monotonic() - start
    check("one that never reads holds nothing up", took < 3, f"{took:.2f} s")
    slow.close()
    s.close()
    ask({"request": "set", "values": before})
    do("focus", workspace=1)
    time.sleep(0.8)


def naming():
    """A workspace with a name stays, is found by it, and is written down."""
    kept = os.environ["HOME"] + "/.local/state/knead/workspaces.json"
    names = lambda: [s.get("name") for s in spaces()]
    do("focus", workspace=99)
    time.sleep(0.8)
    check("a workspace gets a name", do("name_workspace", name="Mail")["ok"] and "Mail" in names(), names())
    do("focus", workspace=1)
    time.sleep(1.2)
    check("and stays while it is empty", "Mail" in names(), names())
    until("the name is written down", lambda: os.path.exists(kept) and "Mail" in open(kept).read(), 3)
    check("two cannot have the same", not do("name_workspace", name="Mail")["ok"])
    check("a number is no name", not do("name_workspace", name="3")["ok"])
    check("it is found by name", do("focus", workspace="Mail")["ok"] and names()[active() - 1] == "Mail", active())
    check("but only if it is there", not do("focus", workspace="Post")["ok"])
    do("name_workspace", name="")
    do("focus", workspace=1)
    until("without its name it goes away", lambda: "Mail" not in names(), 4)
    until("there too", lambda: "Mail" not in open(kept).read(), 3)


def following(pointer):
    """When the keyboard follows the mouse, as BOS Settings can choose."""
    if len(windows()) < 2:
        terminal("other")
    a, b = [w for w in windows().values() if w["rect"]["w"] > 100][:2]
    spot = lambda w: (round(w["rect"]["x"] + w["rect"]["w"] / 2), round(w["rect"]["y"] + w["rect"]["h"] / 2))
    before = ask({"request": "settings"})["data"]
    ask({"request": "set", "values": {"follow_mouse": 1}})
    pointer.move(*spot(a))
    pointer.move(*spot(b))
    check("the keyboard follows the mouse", focused() == b["id"], focused())
    ask({"request": "set", "values": {"follow_mouse": 2}})
    pointer.move(*spot(a))
    check("or stays until a click", focused() == b["id"], focused())
    pointer.click(*spot(a))
    check("which moves it", focused() == a["id"], focused())
    ask({"request": "set", "values": {"follow_mouse": 3}})
    pointer.click(*spot(b))
    check("or not even then", focused() == a["id"], focused())
    ask({"request": "set", "values": before})


def effects(pointer):
    do("focus", workspace=9)
    time.sleep(0.8)
    # Wide lines of text, with bare background in the bottom rows.
    lines = "for i in $(seq 40); do printf 'Hx%.0s' $(seq 95); echo; done; cat"
    terminal("solid", "-o", "background=#205060", script=lines)
    bare = {p for row in pixels(20, 900, 1880, 280) for p in row}
    check("window colours are exact", bare == {(0x20, 0x50, 0x60)}, list(bare)[:3])
    # Rows from top to bottom, since a shader can fail in only part of the screen.
    left = [row[0] for row in pixels(12, 30, 1, 1140)]
    check("nothing is missing from top to bottom", set(left) == {(0x20, 0x50, 0x60)})
    check("corners are cut", pixels(10, 10, 1, 1)[0][0] != (0x20, 0x50, 0x60))

    terminal("glass", "-o", "background_opacity=0.6", "-o", "background=#101418")
    do("float")
    time.sleep(1)
    shot("blur")
    outside, inside = sharpness(pixels(60, 300, 280, 400)), sharpness(pixels(450, 300, 280, 400))
    # The tint alone would leave about 0.4 of it.
    check("blur softens what is behind", inside < outside * 0.15, f"{outside:.1f} to {inside:.1f}")

    before = ask({"request": "stats"})["data"]
    for _ in range(10):
        pointer.tap("a")
    time.sleep(0.3)
    after = ask({"request": "stats"})["data"]
    check("typing draws", after["frames"] > before["frames"], after["frames"] - before["frames"])
    check("typing reuses the blur", after["blurs"] == before["blurs"], after["blurs"] - before["blurs"])

    for i in range(16):
        do("resize_dir", x=60 if i % 2 else -60, y=30 if i % 2 else -30)
        time.sleep(0.15)
    stats = ask({"request": "stats"})["data"]
    check("moving things renew the blur", stats["blurs"] > after["blurs"], stats["blurs"] - after["blurs"])
    if stats.get("gpu_ms_average"):
        times = f"{stats['gpu_ms_average']:.2f} average, {stats['gpu_ms_worst']:.2f} worst"
        check("GPU per frame with blur under 4 ms", stats["gpu_ms_average"] < 4, times)
    times = f"{stats['cpu_ms_average']:.2f} average, {stats['cpu_ms_worst']:.2f} worst"
    if low_power():
        # Knead turns blur off here. The test forces it on with a slowed CPU.
        print(f"      CPU per frame with blur, not judged in low power: {times}")
    else:
        check("CPU per frame with blur under 1 ms", stats["cpu_ms_average"] < 1, times)
    time.sleep(0.8)
    first = ask({"request": "stats"})["data"]["frames"]
    time.sleep(2)
    check("no frames while idle with blur", ask({"request": "stats"})["data"]["frames"] == first)
    do("focus", workspace=1)
    time.sleep(0.8)


def colour_management():
    """Ask for an image description's information, which ends with a destructor event."""
    path = os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"])
    sock = socket.socket(socket.AF_UNIX)
    sock.settimeout(5)
    sock.connect(path)
    buffer = b""

    def send(obj, opcode, body=b""):
        sock.sendall(struct.pack("II", obj, (len(body) + 8) << 16 | opcode) + body)

    def text(value):
        raw = value.encode() + b"\0"
        return struct.pack("I", len(raw)) + raw + b"\0" * (-len(raw) % 4)

    def read():
        nonlocal buffer
        while len(buffer) < 8:
            chunk = sock.recv(65536)
            if not chunk:
                raise EOFError("wayland socket closed")
            buffer += chunk
        obj, word = struct.unpack_from("II", buffer, 0)
        size, opcode = word >> 16, word & 0xFFFF
        while len(buffer) < size:
            chunk = sock.recv(65536)
            if not chunk:
                raise EOFError("wayland socket closed")
            buffer += chunk
        body = buffer[8:size]
        buffer = buffer[size:]
        return obj, opcode, body

    try:
        send(1, 1, struct.pack("I", 2))
        send(1, 0, struct.pack("I", 3))
        manager = None
        while True:
            obj, opcode, body = read()
            if obj == 2 and opcode == 0:
                name, length = struct.unpack_from("II", body, 0)
                if body[8 : 8 + length - 1] == b"wp_color_manager_v1":
                    manager = name
            elif obj == 3 and opcode == 0:
                break
        check("the colour manager is offered", manager is not None)
        if manager is None:
            return
        send(2, 0, struct.pack("I", manager) + text("wp_color_manager_v1") + struct.pack("II", 1, 4))
        send(4, 6, struct.pack("I", 5))
        send(5, 1, struct.pack("I", 6))
        seen = set()
        while True:
            obj, opcode, body = read()
            if obj == 6:
                seen.add(opcode)
                if opcode == 0:
                    break
        check(
            "image description information arrives and ends with done",
            {0, 3, 5, 6} <= seen,
            sorted(seen),
        )
        check("knead survives image description information", os.path.exists(f"/proc/{PID}"))
    except (OSError, EOFError) as error:
        check("image description information does not close the connection", False, error)
    finally:
        sock.close()


def main():
    pointer = Input()
    for name in ("one", "two", "three"):
        terminal(name)
    shot("tiled")
    check("new window has focus", focused() == 3)

    ask({"request": "stats"})
    time.sleep(1)
    first, ticks = ask({"request": "stats"})["data"], cpu_ticks()
    time.sleep(5)
    second = ask({"request": "stats"})["data"]
    check("no frames while idle", second["frames"] == first["frames"], second["frames"] - first["frames"])
    # Asking for the counters wakes it: one for the connection, one or two to read it.
    check("no wakeups while idle", second["wakeups"] - first["wakeups"] <= 4, second["wakeups"] - first["wakeups"])
    check("no CPU while idle", cpu_ticks() - ticks <= 1, cpu_ticks() - ticks)

    pointer.tap("h", ALT)
    check("Alt+H focuses left", focused() == 1, focused())
    pointer.glide((300, 300), (1500, 300))
    check("focus follows the mouse", focused() == 2, focused())
    pointer.tap("h", ALT)
    time.sleep(0.8)
    check("a still mouse does not take focus back", focused() == 1, focused())

    pointer.tap("2", ALT)
    check("Alt+2 changes workspace", active() == 2, active())
    time.sleep(0.8)
    pointer.tap("1", ALT)
    check("Alt+1 returns", active() == 1, active())
    time.sleep(0.8)
    pointer.key(ALT, 1)
    pointer.wheel(1)
    pointer.key(ALT, 0)
    check("Alt+wheel changes workspace", active() == 2, active())
    time.sleep(0.8)
    pointer.tap("1", ALT)
    time.sleep(0.8)

    width = windows()[1]["rect"]["w"]
    pointer.tap("right", ALT, CTRL, hold=0.6)
    grown = windows()[1]["rect"]["w"] - width
    check("holding a resize key repeats", grown > 60, grown)
    time.sleep(0.3)
    after = windows()[1]["rect"]["w"]
    time.sleep(0.3)
    check("and stops on release", windows()[1]["rect"]["w"] == after)

    ask({"request": "stats"})
    pointer.move(300, 600)
    pointer.key(ALT, 1)
    pointer.button(LEFT, 1)
    pointer.glide((300, 600), (1500, 1100), 25)
    shot("dragging")
    pointer.button(LEFT, 0)
    pointer.key(ALT, 0)
    time.sleep(0.8)
    moved = windows()[1]["rect"]
    check("Alt+drag moves a window", moved["x"] > 100 or moved["y"] > 100, moved)
    stats = ask({"request": "stats"})["data"]
    check("CPU per frame under 1 ms", stats["cpu_ms_average"] < 1, f"{stats['cpu_ms_average']:.2f} average, {stats['cpu_ms_worst']:.2f} worst")
    shot("dropped")

    do("fullscreen")
    time.sleep(0.8)
    check("fullscreen covers the screen", windows()[focused()]["rect"]["w"] == 1920)
    do("fullscreen")

    for bad in ("nonsense", '{"request":"do","action":"focus"}', '{"request":"do","action":"exec","command":"systemctl suspend"}'):
        check("bad request refused", not ask(bad)["ok"])

    colour_management()
    scripting(pointer)
    arranging(pointer)
    talking()
    naming()
    following(pointer)
    menus(pointer)
    on_screen_keys(pointer)
    rules(pointer)
    locking(pointer)
    effects(pointer)

    os.kill(apps[0].pid, signal.SIGKILL)
    until("a killed app leaves", lambda: 1 not in windows())
    count = len(windows())
    pointer.tap("q", ALT)
    time.sleep(1)
    # kitty asks before closing a busy window, so do not insist it goes.
    check("Alt+Q does no harm", len(windows()) in (count, count - 1), len(windows()))
    print(f"      memory {memory():.0f} MB")

    home = os.environ["HOME"]
    started = open(f"{home}/started").read().split()
    check("autostart runs once, inside Knead", started == [os.environ["KNEAD_SOCKET"], "wayland"], started)
    others = [n for n in ("disabled", "left-out") if os.path.exists(f"{home}/{n}")]
    check("autostart skips what is off or not for Knead", not others, others)

    do("exit")
    time.sleep(1)
    gone = not os.path.exists(f"/proc/{PID}") or " Z " in open(f"/proc/{PID}/stat").read()
    check("exits when asked", gone)
    check("leaves no sockets behind", not os.path.exists(os.environ["KNEAD_SOCKET"]))


if __name__ == "__main__":
    try:
        main()
    finally:
        for app in apps:
            app.kill()
        log = open(os.environ["KNEAD_LOGFILE"]).read()
        check("nothing alarming in the log", "ERROR" not in log and "panicked" not in log)
        if failures:
            print(log[-3000:])
    sys.exit(bool(failures))
