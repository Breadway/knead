#!/usr/bin/env python3
"""Opens desktops for agents inside a nested Knead, and checks that they and the
user's own desktop leave each other alone.

Run it with: scripts/hidden.sh scripts/desks.py [SCREENSHOT_DIR]
"""

import json
import os
import socket
import subprocess
import sys
import time

import smoke
from smoke import ALT, LEFT, ask, check, do, focused, terminal, until, windows

KNEAD = os.environ["KNEAD_BIN"]
HOME = os.environ["HOME"]
RUNTIME = os.environ["XDG_RUNTIME_DIR"]


def desk(*args, seconds=15):
    out = subprocess.run(
        [KNEAD, "desk", *map(str, args)],
        capture_output=True,
        text=True,
        timeout=seconds,
    )
    try:
        said = json.loads(out.stdout)
    except ValueError:
        said = out.stdout.strip()
    return out.returncode == 0, said, out.stderr.strip()


def start(name, *command):
    app = subprocess.Popen(
        [KNEAD, "desk", "run", name, *command],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    smoke.apps.append(app)
    return app


def names():
    return [d["name"] for d in ask({"request": "state"})["data"]["desks"]]


def there(name):
    return desk("windows", name)[1] or []


def kitty(name, script, *options):
    before = len(there(name))
    app = start(
        name, "kitty", "-o", "cursor_blink_interval=0", *options, "sh", "-c", script
    )
    until(f"a window opens on {name}", lambda: len(there(name)) == before + 1)
    time.sleep(0.8)
    return app


def read(path):
    try:
        return open(path).read()
    except OSError:
        return None


def colours(path):
    """The colour of every pixel, as three bytes each, and the size."""
    size = subprocess.check_output(
        ["magick", "identify", "-format", "%w %h", path], text=True
    )
    data = subprocess.check_output(["magick", path, "-depth", "8", "rgb:-"])
    return tuple(map(int, size.split())), data


def share_of(path, colour):
    (w, h), data = colours(path)
    return sum(
        data[i : i + 3] == bytes(colour) for i in range(0, len(data), 3 * 97)
    ) / (w * h / 97)


def copy(text, env):
    subprocess.run(
        ["wl-copy", text],
        env=env,
        timeout=5,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def paste(env):
    try:
        return subprocess.run(
            ["wl-paste", "-n"], env=env, capture_output=True, text=True, timeout=5
        ).stdout
    except subprocess.TimeoutExpired:
        return "nothing came"


def user():
    """Everything of the user's that an agent could disturb."""
    state = ask({"request": "state"})["data"]
    at = ask({"request": "pointer"})["data"]
    return state["workspaces"], state["windows"], (at["x"], at["y"])


def scripting():
    """The same from Lua."""
    said = f"{HOME}/said"
    with open(os.environ["KNEAD_LUA_DIR"] + "/init.lua", "w") as f:
        f.write(f"""
for _, what in ipairs({{ "opened", "closed" }}) do
  bread.on("bread.knead.desk." .. what, function(e)
    bread.exec("echo " .. what .. " " .. e.data.name .. " >> {said}")
  end)
end
local desk = bread.knead.desk
desk.new("lua", {{ size = {{ 1000, 700 }} }})
desk.run("lua", "kitty sh -c 'read x; echo $x > {HOME}/lua; cat'")
bread.after(2500, function()
  desk.tell("lua", {{ request = "type", text = "from lua" }})
  desk.tell("lua", {{ request = "press", keys = "enter" }})
end)
bread.after(4500, function() desk.close("lua") end)
""")
    until("Lua opens a desktop", lambda: "lua" in names(), 4)
    until("and starts an app there", lambda: len(there("lua")) == 1, 4)
    until("and types in it", lambda: read(f"{HOME}/lua") == "from lua\n", 5)
    until("and closes it", lambda: "lua" not in names(), 5)
    time.sleep(0.5)
    check("and hears of both", read(said) == "opened lua\nclosed lua\n", read(said))
    check("without a mistake", ask({"request": "state"})["data"]["config_error"] is None)


def main():
    shots = sys.argv[1] if len(sys.argv) > 1 else HOME
    os.makedirs(shots, exist_ok=True)
    pointer = smoke.Input()
    terminal("user", "-o", "background=#203040")
    pointer.move(700, 500)
    time.sleep(0.5)
    before = user()
    memory = smoke.memory()

    begun = time.monotonic()
    ok, made, why = desk("new", "one", "--size", "1280x800")
    check("a desktop opens", ok, why or f"{time.monotonic() - begun:.2f} s")
    check("the state names it", ask({"request": "state"})["data"]["desks"][0]["name"] == "one")
    check("the same name is refused", not desk("new", "one")[0])
    check("a bad name is refused", not desk("new", "../x")[0])
    check("a bad size is refused", not desk("new", "big", "--size", "99999x10")[0])
    ok, _, why = desk("new", "two", "--size", "1600x1000", "--scale", "2")
    check("a second one opens", ok, why)
    print(f"      two empty desktops take {smoke.memory() - memory:.1f} MiB")

    kitty(
        "one",
        f'read line; echo "$line" > {HOME}/typed; echo $KNEAD_DESK $DBUS_SESSION_BUS_ADDRESS > {HOME}/env; cat',
        "-o",
        "background=#ff0000",
    )
    check(
        "an app opens there and not here",
        len(there("one")) == 1 and len(windows()) == 1,
    )
    check("nor on the other one", there("two") == [])
    text = 'Hello, World! ~/x_1 "q" é漢'
    ok, _, why = desk("type", "one", text)
    check("typing is accepted", ok, why)
    check("and a key", desk("key", "one", "enter")[0])
    until("the text arrives", lambda: read(f"{HOME}/env"), 4)
    check(
        "as it was typed",
        (read(f"{HOME}/typed") or "").rstrip("\n") == text,
        read(f"{HOME}/typed"),
    )
    check(
        "the app has a D-Bus of its own",
        f"{RUNTIME}/desk-one.bus" in (read(f"{HOME}/env") or ""),
        read(f"{HOME}/env"),
    )

    ok, size, why = desk("shot", "one", f"{shots}/desk-one.png")
    check("a picture is made", ok and size == {"w": 1280, "h": 800}, why or size)
    check("with the window in it", share_of(f"{shots}/desk-one.png", (255, 0, 0)) > 0.5)
    ok, size, why = desk("shot", "two", f"{shots}/desk-two.png")
    check(
        "the other has its own size", ok and size == {"w": 1600, "h": 1000}, why or size
    )
    check("and not that window", share_of(f"{shots}/desk-two.png", (255, 0, 0)) == 0)
    window = there("one")[0]["id"]
    ok, _, why = desk("shot", "one", f"{shots}/desk-window.png", window)
    check(
        "a window by itself too",
        ok and share_of(f"{shots}/desk-window.png", (255, 0, 0)) > 0.8,
        why,
    )

    kitty("one", "cat", "-o", "background=#0000ff")
    both = {w["id"]: w for w in there("one")}
    check("two windows share it", len(both) == 2)
    first = both[window]["rect"]
    desk("click", "one", first["x"] + first["w"] / 2, first["y"] + first["h"] / 2)
    check(
        "a click chooses a window",
        next(w["id"] for w in there("one") if w["focused"]) == window,
    )
    check("a click outside is refused", not desk("click", "one", 5000, 5)[0])
    for args in (
        ("point", "one", 40, 40),
        ("scroll", "one", 300, 300, 3),
        ("drag", "one", 200, 200, 400, 300),
        ("key", "one", "ctrl+shift+c"),
    ):
        ok, _, why = desk(*args)
        check(f"{args[0]} works", ok, why)
    check(
        "the user's own desktop takes none of this",
        not ask({"request": "click", "x": 5, "y": 5})["ok"],
    )
    check("nothing of the user's has changed", user() == before)

    env = {**os.environ, "WAYLAND_DISPLAY": "desk-one"}
    copy("from the user", os.environ)
    copy("from the agent", env)
    time.sleep(0.3)
    check(
        "the user's clipboard is the user's",
        paste(os.environ) == "from the user",
        paste(os.environ),
    )
    check("and the agent has its own", paste(env) == "from the agent", paste(env))

    mine = there("one")
    pointer.glide((300, 300), (1500, 900))
    pointer.button(LEFT, 1)
    pointer.button(LEFT, 0)
    pointer.tap("2", ALT)
    time.sleep(0.6)
    pointer.tap("1", ALT)
    time.sleep(0.6)
    check("the user does not disturb the agent", there("one") == mine)
    check("the user's window has focus again", focused() is not None)

    # Whatever connected or was drawn before is over by then.
    time.sleep(2)
    ask({"request": "stats"})
    idle = [ask({"request": "stats"})["data"]["wakeups"], smoke.cpu_ticks()]
    time.sleep(5)
    after = [ask({"request": "stats"})["data"]["wakeups"], smoke.cpu_ticks()]
    check("the user's side stays idle", after[0] - idle[0] <= 4, after[0] - idle[0])
    check(
        "no CPU while everything is idle", after[1] - idle[1] <= 1, after[1] - idle[1]
    )

    do("lock")
    until("the lock begins", lambda: not ask({"request": "state"})["ok"], 4)
    time.sleep(1.5)
    for args in (
        ("type", "one", "x"),
        ("click", "one", 9, 9),
        ("shot", "one", f"{HOME}/no.png"),
        ("windows", "one"),
    ):
        ok, _, why = desk(*args)
        check(f"{args[0]} is refused while locked", not ok and "paused" in why, why)
    check("no picture was made", not os.path.exists(f"{HOME}/no.png"))
    check("nor can one be opened", not desk("new", "three")[0])
    grim = subprocess.run(
        ["timeout", "2", "grim", f"{HOME}/grim.png"], env=env, capture_output=True
    )
    check("grim gets nothing there either", grim.returncode != 0)
    pointer.tap("\n")
    until("unlocking works", lambda: ask({"request": "state"})["ok"], 4)
    time.sleep(0.8)
    ok, _, why = desk("shot", "one", f"{shots}/desk-after.png")
    check("it carries on after unlocking", ok and there("one") == mine, why)

    quiet = start("one", "sleep", "300")
    time.sleep(0.3)
    begun = time.monotonic()
    check("it closes", desk("close", "one")[0])
    until(
        "and is gone", lambda: names() == ["two"], 5
    )
    print(f"      closing took {time.monotonic() - begun:.2f} s")
    until("with a program that had no window", lambda: quiet.poll() is not None, 3)
    left = [f for f in os.listdir(RUNTIME) if f.startswith("desk-one")]
    check(
        "no sockets are left", [f for f in left if not f.endswith(".lock")] == [], left
    )
    check("the other one is still there", desk("windows", "two")[0])
    check("the user's window too", len(windows()) == 1)
    check("the name can be used again", desk("new", "one")[0])

    with socket.socket(socket.AF_UNIX) as s:
        s.connect(f"{RUNTIME}/desk-two.sock")
        s.sendall(b'{"request":"do","action":"exit"}\n')
    until(
        "a desktop can end itself",
        lambda: names() == ["one"],
        5,
    )
    check("which does not end Knead", len(windows()) == 1)

    scripting()

    do("exit")
    time.sleep(2)
    check(
        "Knead leaves none behind",
        [
            f
            for f in os.listdir(RUNTIME)
            if f.startswith("desk-") and not f.endswith(".lock")
        ]
        == [],
    )
    buses = subprocess.run(
        ["pgrep", "-af", f"{RUNTIME}/desk-"], capture_output=True, text=True
    ).stdout
    check("nor their D-Bus", buses == "", buses)


if __name__ == "__main__":
    try:
        main()
    finally:
        for app in smoke.apps:
            app.kill()
    print(f"\n{len(smoke.failures)} failed")
    sys.exit(bool(smoke.failures))
