#!/usr/bin/env python3
"""Shares a screen and a window through the desktop portal, as a call does.

Run it with: scripts/hidden.sh scripts/share.py [PICTURE_DIR]
It needs xdg-desktop-portal-hyprland, PipeWire, and GStreamer's PipeWire plugin.
"""

import os
import subprocess
import sys
import time

if "KNEAD_SHARE_BUS" not in os.environ:
    os.environ["KNEAD_SHARE_BUS"] = "1"
    os.execvp("dbus-run-session", ["dbus-run-session", "--", *sys.argv])

import dbus
import dbus.mainloop.glib
from gi.repository import GLib
from PIL import Image

import smoke
from smoke import ask, check, do, until

HOME = os.environ["HOME"]
OUT = sys.argv[1] if len(sys.argv) > 1 else HOME
RED, GREEN = (0x90, 0x20, 0x20), (0x20, 0x90, 0x40)
SCREEN, WINDOW = 1, 2
dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
started = []


def start(*command, **more):
    log = open(f"{HOME}/{os.path.basename(command[0])}.log", "w")
    started.append(subprocess.Popen(command, stdout=log, stderr=log, **more))


class Cast:
    """One share, from asking for it to closing it."""

    def __init__(self, kind):
        self.bus, self.loop, self.kind, self.count = dbus.SessionBus(private=True), GLib.MainLoop(), kind, 0
        self.stream = self.session = self.refused = None
        portal = self.bus.get_object("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop")
        self.portal = dbus.Interface(portal, "org.freedesktop.portal.ScreenCast")
        self.me = self.bus.get_unique_name()[1:].replace(".", "_")
        self.ask("CreateSession", then=self.made, session_handle_token="s")
        GLib.timeout_add_seconds(20, self.loop.quit)
        self.loop.run()

    def ask(self, call, *args, then, **options):
        self.count += 1
        token = f"t{self.count}"

        def answer(code, results):
            if code:
                self.refused = (call, int(code))
                self.loop.quit()
            else:
                then(results)

        path = f"/org/freedesktop/portal/desktop/request/{self.me}/{token}"
        self.bus.add_signal_receiver(answer, "Response", "org.freedesktop.portal.Request", path=path)
        options = dbus.Dictionary({"handle_token": token, **options}, signature="sv")
        getattr(self.portal, call)(*args, options)

    def made(self, results):
        self.session = results["session_handle"]
        types, cursor = dbus.UInt32(self.kind), dbus.UInt32(2)
        self.ask("SelectSources", self.session, then=self.chosen, types=types, cursor_mode=cursor)

    def chosen(self, _):
        self.ask("Start", self.session, "", then=self.running)

    def running(self, results):
        self.stream = int(results["streams"][0][0])
        self.loop.quit()

    def watch(self, name, frames):
        options = dbus.Dictionary({}, signature="sv")
        fd = self.portal.OpenPipeWireRemote(self.session, options).take()
        source = ["pipewiresrc", f"fd={fd}", f"path={self.stream}", f"num-buffers={frames}"]
        save = ["videoconvert", "!", "pngenc", "snapshot=false", "!", "multifilesink", f"location={OUT}/{name}-%03d.png"]
        return subprocess.Popen(["gst-launch-1.0", "-q", *source, "!", *save], pass_fds=[fd], stderr=subprocess.DEVNULL)

    def close(self):
        session = self.bus.get_object("org.freedesktop.portal.Desktop", self.session)
        dbus.Interface(session, "org.freedesktop.portal.Session").Close()


def last(name):
    files = sorted(f for f in os.listdir(OUT) if f.startswith(f"{name}-") and f.endswith(".png"))
    return (Image.open(f"{OUT}/{files[-1]}").convert("RGB"), len(files)) if files else (None, 0)


def has(picture, colour):
    if picture is None:
        return 0
    near = lambda p: all(abs(a - b) < 14 for a, b in zip(p, colour))
    spots = [picture.getpixel((x, y)) for x in range(0, picture.width, 20) for y in range(0, picture.height, 20)]
    return sum(map(near, spots)) / len(spots)


def terminal(name, colour):
    count = len(smoke.windows())
    busy = "while :; do date +%N; sleep .05; done"
    do("exec", command=f"kitty --title {name} -o background=#{'%02x%02x%02x' % colour} sh -c '{busy}'")
    until(f"{name} opens", lambda: len(smoke.windows()) > count)


def sharing():
    return ask({"request": "state"})["data"]["sharing"]


def main():
    os.makedirs(OUT, exist_ok=True)
    config = f"{HOME}/.config"
    os.makedirs(f"{config}/hypr", exist_ok=True)
    os.makedirs(f"{config}/xdg-desktop-portal", exist_ok=True)
    data = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../data/knead-portals.conf")
    with open(data) as ours, open(f"{config}/xdg-desktop-portal/knead-portals.conf", "w") as out:
        out.write(ours.read())
    # Chooses for the user: a screen, or the window called "shared".
    with open(f"{HOME}/pick", "w") as out:
        out.write("""#!/usr/bin/env python3
import os
want = open(os.environ["HOME"] + "/want").read()
listed = os.environ.get("XDPH_WINDOW_SHARING_LIST", "")
open(os.environ["HOME"] + "/listed", "w").write(listed)
if want == "screen":
    name = os.environ["XDPH_OUTPUT_SHARING_LIST"].split(":")[1]
    print("[SELECTION]/screen:" + name)
else:
    for one in listed.split("[HA>]"):
        if "shared[HE>]" in one:
            print("[SELECTION]/window:" + one.split("[HC>]")[0])
""")
    os.chmod(f"{HOME}/pick", 0o755)
    with open(f"{config}/hypr/xdph.conf", "w") as out:
        out.write(f"screencopy {{\n  custom_picker_binary = {HOME}/pick\n}}\n")
    env = {**os.environ, "XDG_CURRENT_DESKTOP": "Knead", "XDG_SESSION_TYPE": "wayland"}
    start("pipewire", env=env)
    time.sleep(0.5)
    # Only the part that connects streams, so that the real sound is left alone.
    start("wireplumber", "-p", "policy", env=env)
    time.sleep(1)
    start("/usr/lib/xdg-desktop-portal-hyprland", "-v", env=env)
    time.sleep(1.5)
    start("/usr/lib/xdg-desktop-portal", "-v", env=env)
    time.sleep(1.5)

    terminal("shared", RED)
    terminal("other", GREEN)
    time.sleep(1)
    for kind, name in ((SCREEN, "screen"), (WINDOW, "window")):
        with open(f"{HOME}/want", "w") as out:
            out.write(name)
        cast = Cast(kind)
        check(f"a {name} can be chosen", cast.stream is not None, cast.refused or "")
        if cast.stream is None:
            continue
        watching = cast.watch(name, 60)
        until("the bar is told", sharing, 6)
        if kind == WINDOW:
            # Out of sight, but still being watched.
            do("workspace", workspace=2)
        try:
            watching.wait(25)
        except subprocess.TimeoutExpired:
            watching.kill()
        picture, frames = last(name)
        check(f"the {name} arrives", frames == 60, (frames, picture and picture.size))
        red, green = has(picture, RED), has(picture, GREEN)
        right = red > 0.3 and green > 0.3 if kind == SCREEN else red > 0.8 and green == 0
        check("and shows what it should", right, (round(red, 2), round(green, 2)))
        do("workspace", workspace=1)
        time.sleep(0.5)
        if kind == SCREEN:
            count = lambda: last("locked")[1]
            watching = cast.watch("locked", 200)
            until("it goes on", lambda: count() > 5, 10)
            do("lock")
            time.sleep(1.5)
            before = count()
            time.sleep(1.5)
            check("nothing is sent while locked", count() == before, (before, count()))
            smoke.Input().tap("\n")
            until("it unlocks", lambda: ask({"request": "state"})["ok"], 5)
            until("and goes on after", lambda: count() > before + 5, 10)
            watching.kill()
        cast.close()
        until("the bar is told when it ends", lambda: not sharing(), 6)
    print("      windows offered:", open(f"{HOME}/listed").read()[:200])


if __name__ == "__main__":
    try:
        main()
    finally:
        if smoke.failures or sys.exc_info()[0]:
            for name in ("xdg-desktop-portal-hyprland", "xdg-desktop-portal", "wireplumber"):
                path = f"{HOME}/{name}.log"
                if os.path.exists(path):
                    print(name, open(path).read()[-1800:])
            print(open(os.environ["KNEAD_LOGFILE"]).read()[-1500:])
        for process in reversed(started):
            process.kill()
    sys.exit(bool(smoke.failures))
