#!/usr/bin/env python3
"""Crashes a nested Knead, and checks that it comes back as it was.

Run it with: KNEAD_KEEP=1 scripts/hidden.sh scripts/crash.py
"""

import json
import os
import signal
import subprocess
import sys
import time

import smoke
from smoke import ask, check, do, until

KEEPER = int(os.environ["KNEAD_PID"])
SAVED = f"{os.environ['XDG_RUNTIME_DIR']}/knead-session-{KEEPER}.json"


def knead():
    out = subprocess.run(
        ["pgrep", "-P", str(KEEPER)], capture_output=True, text=True
    ).stdout.split()
    return int(out[0]) if out else None


def answers():
    try:
        return ask({"request": "state"})
    except (OSError, ValueError):
        return None


def crash(how=signal.SIGABRT):
    # Not SIGSEGV: Rust lets the first one pass if no memory was touched.
    before = knead()
    os.kill(before, how)
    until("it is gone", lambda: knead() != before, 5)
    until("another one starts", lambda: knead() not in (None, before) and answers(), 15)


def picture():
    """The title and place of every window, by workspace."""
    state = answers()
    if not state or not state["ok"]:
        return None
    data = state["data"]
    title = lambda w: data["windows"][str(w["id"])]["title"]
    return [
        (
            space["active"],
            sorted(
                (title(w), [round(v) for v in w["rect"].values()])
                for w in space["windows"]
            ),
        )
        for space in data["workspaces"]
        if space["windows"]
    ]


def saved():
    with open(SAVED) as file:
        return json.load(file)


def terminals():
    out = subprocess.run(["pgrep", "-f", "^kitty --title (one|two|three|four) sleep 600"], capture_output=True, text=True).stdout
    return {int(p) for p in out.split()}


def terminal(name):
    count = len(smoke.windows())
    do("exec", command=f"kitty --title {name} sleep 600")
    until(f"{name} opens", lambda: len(smoke.windows()) > count)


def main():
    until("it answers", answers)
    for name in ("one", "two", "three"):
        terminal(name)
    do("move", workspace=2)
    terminal("four")
    do("workspace", workspace=1)
    time.sleep(2.5)
    before = picture()
    print("     ", before)
    check("two workspaces have windows", before and len(before) == 2, before)
    check("the session file is private", os.stat(SAVED).st_mode & 0o777 == 0o600)

    do("focus", workspace=1)
    do("name_workspace", name="Work")
    do("focus", workspace=99)
    do("name_workspace", name="Empty one")
    do("focus", workspace=1)
    time.sleep(2.5)
    before = picture()
    old = terminals()
    crash()
    until("the windows come back", lambda: picture() == before, 20)
    check("where they were", picture() == before, picture())
    names = [w.get("name") for w in answers()["data"]["workspaces"]]
    check("under the names they had", names[0] == "Work" and names.count("Empty one") == 1, names)
    check("in apps that were opened again", len(terminals()) == 4 and not old & terminals(), (old, terminals()))
    given = [open(f"/proc/{p}/environ").read().split("\0") for p in terminals()]
    ours = [e for app in given for e in app if e.startswith(("KNEAD_KEPT=", "KNEAD_RECOVER="))]
    check("which are not told what is only for Knead", len(given) == 4 and not ours, ours)
    resumed = [e for app in given for e in app if e == "KNEAD_RESUME=1"]
    check("which know they came back after a crash", len(resumed) == 4, resumed)
    time.sleep(1.5)
    check(
        "and are saved again",
        sum(len(w["windows"]) for w in saved()["screens"][0]["workspaces"]) == 4,
    )

    do("lock")
    until("it locks", lambda: not answers()["ok"], 5)
    check("the lock is saved at once", saved()["locked"])
    crash(signal.SIGKILL)
    seen = [answers() for _ in range(40) if not time.sleep(0.05)]
    check("it comes back locked", not any(s and s["ok"] for s in seen))
    until(
        "with a locker",
        lambda: (
            subprocess.run(["pgrep", "-x", "locker"], capture_output=True).returncode
            == 0
        ),
        8,
    )

    # Any number of crashes must not lead past the lock.
    for _ in range(3):
        crash()
        check("still locked", not answers()["ok"])

    os.kill(knead(), signal.SIGTERM)
    time.sleep(1.5)
    check(
        "a request to stop is not a crash",
        not os.path.exists(f"/proc/{KEEPER}")
        or " Z " in open(f"/proc/{KEEPER}/stat").read(),
    )
    check("nothing is left behind", not os.path.exists(SAVED))


if __name__ == "__main__":
    main()
    if smoke.failures:
        print(open(os.environ["KNEAD_LOGFILE"]).read()[-4000:])
    sys.exit(bool(smoke.failures))
