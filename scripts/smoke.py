#!/usr/bin/env python3
"""Drives a nested Knead with real key and mouse events and checks the result.

Run it with: scripts/hidden.sh scripts/smoke.py [SCREENSHOT_DIR]
"""

import array
import json
import os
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
KEYS = {"q": 16, "f": 33, "h": 35, "l": 38, "v": 47, "1": 2, "2": 3, "right": 106, "a": 30}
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


def shot(name):
    if SHOTS:
        os.makedirs(SHOTS, exist_ok=True)
        subprocess.run(["grim", f"{SHOTS}/{name}.png"], env=OUTER, check=True)


def cpu_ticks():
    fields = open(f"/proc/{PID}/stat").read().rsplit(")", 1)[1].split()
    return int(fields[11]) + int(fields[12])


def memory():
    for line in open(f"/proc/{PID}/smaps_rollup"):
        if line.startswith("Pss:"):
            return int(line.split()[1]) / 1024


apps = []


def terminal(text):
    before = len(windows())
    # A blinking cursor would keep drawing, and hide a compositor that does.
    command = ["kitty", "-o", "cursor_blink_interval=0", "sh", "-c", f"echo {text}; cat"]
    apps.append(subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
    until(f"{text} opens", lambda: len(windows()) == before + 1)
    time.sleep(0.6)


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

    for bad in ("nonsense", '{"request":"do","action":"focus"}', '{"request":"do","action":"exec","command":"loginctl lock-session"}'):
        check("bad request refused", not ask(bad)["ok"])

    os.kill(apps[0].pid, signal.SIGKILL)
    until("a killed app leaves", lambda: len(windows()) == 2)
    count = len(windows())
    pointer.tap("q", ALT)
    time.sleep(1)
    # kitty asks before closing a busy window, so do not insist it goes.
    check("Alt+Q does no harm", len(windows()) in (count, count - 1), len(windows()))
    print(f"      memory {memory():.0f} MB")

    do("exit")
    time.sleep(1)
    gone = not os.path.exists(f"/proc/{PID}") or " Z " in open(f"/proc/{PID}/stat").read()
    check("exits when asked", gone)
    check("leaves no sockets behind", not os.path.exists(os.environ["KNEAD_SOCKET"]))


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
