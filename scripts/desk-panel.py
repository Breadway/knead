#!/usr/bin/env python3
"""Watches and takes over a desktop for agents from the bar and panel.

Run it with: PANEL_TEST=desk-panel.py scripts/panel.sh [SCREENSHOT_DIR]
"""

import json
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(__file__))
import smoke
from desks import desk, kitty, read, there
from smoke import ALT, ask, check, do, shot, until

HOME = os.environ["HOME"]
KNEAD = os.environ["KNEAD_BIN"]
smoke.KEYS |= {"m": 50, "i": 23, "n": 49, "e": 18}


def about(name):
    all = ask({"request": "state"})["data"]["desks"]
    return next((d for d in all if d["name"] == name), None)


def find(colour, step=4):
    """The box around everything on the screen that has this colour."""
    rows = smoke.pixels(0, 0, 1920, 1200)
    near = lambda p: all(abs(a - b) < 12 for a, b in zip(p, colour))
    hits = [
        (x, y)
        for y in range(0, 1200, step)
        for x in range(0, 1920, step)
        if near(rows[y][x])
    ]
    if not hits:
        return None
    xs, ys = [x for x, _ in hits], [y for _, y in hits]
    return min(xs), min(ys), max(xs), max(ys)


def main():
    keys = smoke.Input()
    smoke.terminal("user", "-o", "background=#203040")
    time.sleep(1)
    shot("desk-before")

    check("a desktop opens", desk("new", "helper", "--size", "1280x800")[0])
    kitty(
        "helper",
        f'while read line; do echo "$line" >> {HOME}/typed; done',
        "-o",
        "background=#ff0000",
    )
    time.sleep(0.5)
    shot("desk-bar")
    do("panel", open="desk")
    until("the live view shows it", lambda: find((255, 0, 0)) is not None, 5)
    time.sleep(0.6)
    shot("desk-view")
    left, top, right, bottom = find((255, 0, 0))
    check(
        "in its own shape",
        abs((right - left) / (bottom - top) - 1.6) < 0.1,
        (left, top, right, bottom),
    )

    kitty("helper", "cat", "-o", "background=#0000ff")
    until("a change there shows up", lambda: find((0, 0, 255)) is not None, 3)
    middle = lambda box: ((box[0] + box[2]) // 2, (box[1] + box[3]) // 2)
    focus = lambda: next(w["id"] for w in there("helper") if w["focused"])
    was = focus()
    keys.click(*middle(find((255, 0, 0))))
    time.sleep(0.4)
    check("watching changes nothing", focus() == was)

    # The buttons are in a row below the picture: Pause, Take over, Stop.
    left, top, right, bottom = find((255, 0, 0))
    row = bottom + 30
    keys.click(left + 40, row)
    until("Pause works", lambda: about("helper")["hold"] == "paused", 3)
    time.sleep(0.4)
    shot("desk-paused")
    ok, _, why = desk("type", "helper", "no")
    check("the agent is stopped", not ok and "paused by the user" in why, why)
    keys.click(left + 40, row)
    until("Resume works", lambda: about("helper")["hold"] is None, 3)
    check("and it goes on", desk("point", "helper", 5, 5)[0])

    time.sleep(0.4)
    keys.click(left + 150, row)
    until("Take over works", lambda: about("helper")["hold"] == "taken", 3)
    time.sleep(0.5)
    ok, _, why = desk("click", "helper", 5, 5)
    check("the agent waits meanwhile", not ok and "taken over" in why, why)
    keys.click(*middle(find((255, 0, 0))))
    time.sleep(0.4)
    for letter in "mine":
        keys.tap(letter)
    keys.tap("\n")
    until("the user's typing arrives", lambda: read(f"{HOME}/typed") == "mine\n", 4)
    check("exactly once", read(f"{HOME}/typed") == "mine\n", read(f"{HOME}/typed"))
    shot("desk-taken")
    keys.tap("esc")
    time.sleep(0.5)
    check("Escape goes there too", about("helper")["hold"] == "taken")
    do("panel", open="desk")
    until("closing the panel gives it back", lambda: about("helper")["hold"] is None, 3)

    do("panel", open="desk")
    until("the view opens for full screen", lambda: find((255, 0, 0)) is not None, 5)
    time.sleep(0.8)
    left, top, right, bottom = find((255, 0, 0))
    before = ask({"request": "state"})["data"]
    # Pause, Take over, Full screen, Stop.
    keys.click(left + 250, bottom + 30)
    until("Full screen takes it", lambda: about("helper")["hold"] == "taken", 3)
    time.sleep(1)
    shot("desk-full")
    left, top, right, bottom = find((255, 0, 0))
    check("it fills the screen", left < 40 and top < 40 and bottom > 1160, (left, top, right, bottom))
    check("the agent waits for that too", not desk("click", "helper", 5, 5)[0])
    keys.click(*middle((left, top, right, bottom)))
    time.sleep(0.3)
    for letter in "mine":
        keys.tap(letter)
    keys.tap("\n")
    until("typing there works", lambda: (read(f"{HOME}/typed") or "").endswith("mine\n") and read(f"{HOME}/typed").count("mine") == 2, 4)
    keys.tap("q", ALT)
    time.sleep(0.4)
    check("shortcuts do not reach the user's own windows", len(smoke.windows()) == 1)
    time.sleep(3.5)
    frames = ask({"request": "stats"})["data"]["frames"]
    time.sleep(2)
    drawn = ask({"request": "stats"})["data"]["frames"] - frames
    check("nothing is drawn while nothing changes", drawn <= 1, drawn)
    shot("desk-full-later")
    keys.tap("esc", ALT)
    until("the way out works", lambda: about("helper")["hold"] is None, 3)
    time.sleep(0.6)
    check("and shows the user's own", smoke.pixels(960, 900, 1, 1)[0][0] == (0x20, 0x30, 0x40))
    check("which did not change", ask({"request": "state"})["data"]["workspaces"] == before["workspaces"])
    check("the agent goes on", desk("point", "helper", 5, 5)[0])
    desk("enter", "helper")
    until("the command goes in as well", lambda: about("helper")["hold"] == "taken", 3)
    do("lock")
    until("locking works from there", lambda: not ask({"request": "state"})["ok"], 4)
    time.sleep(1.5)
    check("and hides it", find((255, 0, 0)) is None)
    keys.tap("\n")
    until("unlocking works", lambda: ask({"request": "state"})["ok"], 4)
    time.sleep(0.8)
    check("back on the user's own desktop", about("helper")["hold"] is None and find((255, 0, 0)) is None)

    asker = subprocess.Popen(
        [KNEAD, "desk", "ask", "helper", "May I use github.com for this task?"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    until("a question arrives", lambda: about("helper")["needs"] is not None, 3)
    time.sleep(0.8)
    shot("desk-needs")
    check("and it waits for the answer", asker.poll() is None)
    do("panel", open="desk")
    until("the view opens again", lambda: find((255, 0, 0)) is not None, 5)
    time.sleep(0.6)
    shot("desk-question")
    corner = smoke.pixels(1700, 100, 1, 1)[0][0]
    check("the notification makes way", corner == (0x20, 0x30, 0x40), corner)
    ask({"request": "answer_desk", "name": "helper", "yes": True})
    check("yes ends it well", asker.wait(5) == 0)
    asker = subprocess.Popen(
        [KNEAD, "desk", "ask", "helper", "And this?"],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    until("another one arrives", lambda: about("helper")["needs"] == "And this?", 3)
    ask({"request": "answer_desk", "name": "helper", "yes": False})
    check("no does not", asker.wait(5) == 1, asker.stderr.read().strip())

    asker = subprocess.Popen([KNEAD, "desk", "ask", "helper", "Still there?"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    until("a third one arrives", lambda: about("helper")["needs"] == "Still there?", 3)
    asker.kill()
    until("it goes with whoever asked", lambda: about("helper")["needs"] is None, 3)

    # Notifications have faded by then. The bar keeps its numbers up to date.
    time.sleep(7)
    frames = ask({"request": "stats"})["data"]["frames"]
    time.sleep(3)
    drawn = ask({"request": "stats"})["data"]["frames"] - frames
    check("watching a still desktop draws next to nothing", drawn <= 2, drawn)

    desk("close", "helper")
    until("it closes", lambda: about("helper") is None, 5)
    time.sleep(0.8)
    check("and takes the view along", find((255, 0, 0)) is None)
    shot("desk-after")
    do("exit")


if __name__ == "__main__":
    try:
        main()
    finally:
        for app in smoke.apps:
            app.kill()
    print(f"\n{len(smoke.failures)} failed")
    sys.exit(bool(smoke.failures))
