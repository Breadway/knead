#!/usr/bin/env python3
"""Checks that apps in agent desktops get their own browser profiles.

The user's stand-in Chromium, Slack and breadweb profiles are set up under a
temporary HOME. Opening a stand-in browser and the real breadweb inside an agent
desktop must leave every one of those files untouched.

Run it with: scripts/hidden.sh scripts/desk-profiles.py
"""

import hashlib
import http.server
import os
import subprocess
import sys
import threading
import time

KNEAD = os.environ["KNEAD_BIN"]
HOME = os.environ["HOME"]
RUNTIME = os.environ["XDG_RUNTIME_DIR"]
USER_CONFIG = os.environ.get("XDG_CONFIG_HOME", os.path.join(HOME, ".config"))
USER_DATA = os.path.join(HOME, ".local", "share")
failures = []


def check(what, ok, detail=""):
    print(
        ("ok    " if ok else "FAIL  ") + what + (f": {detail}" if detail else ""),
        flush=True,
    )
    if not ok:
        failures.append(what)


def desk(*args, seconds=20):
    out = subprocess.run(
        [KNEAD, "desk", *map(str, args)],
        capture_output=True,
        text=True,
        timeout=seconds,
    )
    return out.returncode == 0, out.stdout.strip(), out.stderr.strip()


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as file:
        file.write(text)


def snapshot(*roots):
    found = {}
    for root in roots:
        if not os.path.exists(root):
            continue
        for base, dirs, files in os.walk(root):
            dirs.sort()
            for name in sorted(dirs + files):
                path = os.path.join(base, name)
                if os.path.isdir(path):
                    found[path] = "dir"
                else:
                    with open(path, "rb") as file:
                        found[path] = hashlib.sha256(file.read()).hexdigest()
    return found


def main():
    chromium = os.path.join(USER_CONFIG, "chromium", "Default", "Cookies")
    slack = os.path.join(USER_CONFIG, "slack", "Cookies")
    breadweb = os.path.join(USER_DATA, "breadweb", "Default", "Cookies")
    write(chromium, "user chromium cookie")
    write(slack, "user slack cookie")
    write(breadweb, "user breadweb cookie")
    before = snapshot(USER_CONFIG, os.path.join(USER_DATA, "breadweb"))

    ok, said, error = desk("new", "profiles", "--size", "1024x768")
    check("a desktop opens", ok, f"{said} {error}")

    standin = r"""
set -e
printf '%s\n%s\n%s\n' "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$BREADWEB_PROFILE" > "$HOME/browser-env"
mkdir -p "$XDG_CONFIG_HOME/chromium/Default" "$XDG_CONFIG_HOME/slack" "$BREADWEB_PROFILE/Default"
echo desk > "$XDG_CONFIG_HOME/chromium/Default/Cookies"
echo desk > "$XDG_CONFIG_HOME/slack/Cookies"
echo desk > "$BREADWEB_PROFILE/Default/Cookies"
"""
    ok, said, error = desk("run", "profiles", "/bin/sh", "-c", standin)
    check("a stand-in browser runs in the desktop", ok, f"{said} {error}")

    try:
        with open(os.path.join(HOME, "browser-env")) as file:
            config, data, profile = file.read().splitlines()[:3]
    except OSError as error:
        config = data = profile = f"missing: {error}"
    check(
        "the desktop has its own config directory",
        config != USER_CONFIG and config.startswith(RUNTIME),
        config,
    )
    check(
        "the desktop has its own data directory",
        data != USER_DATA and data.startswith(RUNTIME),
        data,
    )
    check(
        "the desktop has its own breadweb profile",
        profile not in ("", breadweb) and profile.startswith(RUNTIME),
        profile,
    )
    check(
        "the desktop Chromium profile was written",
        os.path.exists(os.path.join(config, "chromium", "Default", "Cookies")),
    )
    check(
        "the desktop Electron profile was written",
        os.path.exists(os.path.join(config, "slack", "Cookies")),
    )
    check(
        "the desktop breadweb profile was written",
        os.path.exists(os.path.join(profile, "Default", "Cookies")),
    )
    after = snapshot(USER_CONFIG, os.path.join(USER_DATA, "breadweb"))
    check("the user's stand-in profiles are unchanged", after == before, after)

    breadweb_bin = os.environ.get("BREADWEB_BIN")
    if breadweb_bin and os.path.exists(breadweb_bin):

        class Site(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                body = b"<title>desk browser ok</title>"
                self.send_response(200)
                self.send_header("Content-Type", "text/html")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Site)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        url = f"http://127.0.0.1:{server.server_port}/"
        app = subprocess.Popen(
            [KNEAD, "desk", "run", "profiles", breadweb_bin, url],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        time.sleep(8)
        after_browser = snapshot(USER_CONFIG, os.path.join(USER_DATA, "breadweb"))
        check(
            "the user's stand-in profiles are unchanged after breadweb opens",
            after_browser == before,
            after_browser,
        )
        desk("close", "profiles")
        try:
            app.wait(timeout=10)
        except subprocess.TimeoutExpired:
            app.kill()
            app.wait()
        server.shutdown()
    else:
        desk("close", "profiles")

    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        left = [
            name
            for name in os.listdir(RUNTIME)
            if name.startswith("desk-profiles") and not name.endswith(".lock")
        ]
        if not left:
            break
        time.sleep(0.1)
    check("no desktop profile files are left behind", not left, left)


if __name__ == "__main__":
    try:
        main()
    finally:
        subprocess.run([KNEAD, "desk", "close", "profiles"], capture_output=True)
        print(f"\n{len(failures)} failed")
        sys.exit(bool(failures))
