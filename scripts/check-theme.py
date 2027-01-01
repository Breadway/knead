#!/usr/bin/env python3
"""Refuse fixed colours, text sizes, corners, gaps, borders or opacities in
the shell's UI. They belong in ui/theme.slint, by the role they are for.
"""
import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
UI = ROOT / "crates/bread-shell/ui"
THEME = UI / "theme.slint"


def read_theme():
    text = THEME.read_text()
    if re.search(r'export\s*\{\s*Theme\s*\}\s*from\s*"@bread-ui/theme\.slint"', text):
        meta = subprocess.run(
            [
                "cargo",
                "metadata",
                "--format-version",
                "1",
                "--locked",
                "--manifest-path",
                str(ROOT / "Cargo.toml"),
            ],
            cwd=ROOT,
            check=True,
            capture_output=True,
            text=True,
        )
        for package in json.loads(meta.stdout)["packages"]:
            if package["name"] == "bread-ui":
                theme = pathlib.Path(package["manifest_path"]).parent / "ui" / "theme.slint"
                return theme.read_text(), "@bread-ui/theme.slint"
        sys.exit("check-theme: cannot find the bread-ui package")
    return text, "theme.slint"


theme, theme_name = read_theme()
tokens = set(re.findall(r"in-out property <[^>]+>\s+([a-z0-9-]+)\s*:", theme))
tokens.update(("named", "glyph"))
problems = []
for path in sorted(UI.glob("*.slint")):
    if path == THEME:
        continue
    for n, raw in enumerate(path.read_text().splitlines(), 1):
        line = raw.split("//", 1)[0]
        where = f"{path.name}:{n}"
        for hexes in re.findall(r"#[0-9a-fA-F]{3,8}\b", line):
            problems.append(f"{where}: fixed colour {hexes} (use Theme.*)")
        for ref in re.findall(r"\bTheme\.([a-zA-Z0-9_-]+)", line):
            if ref not in tokens:
                problems.append(f"{where}: Theme.{ref} is not a theme value")
        for prop, value in re.findall(
            r"\b(border-radius|border-width|font-size|text-cursor-width|padding(?:-[a-z]+)?|spacing)\s*:\s*([^;]+);",
            line,
        ):
            value = value.strip()
            literals = [
                m for m in re.finditer(r"(?<![\w.])(\d+(?:\.\d+)?)px", value)
                if not value[max(0, m.start() - 2):m.start()] == "* "
            ]
            # A bare number is fixed unless it is part of a larger expression.
            bare = re.findall(r"(?:^|[\s?:])(\d+(?:\.\d+)?)(?![\d.px%])", value)
            if literals or bare:
                problems.append(f"{where}: fixed {prop} {value!r} (use Theme.*)")
        for prop, value in re.findall(
            r"\b(background|border-color|color|draw-background|with-alpha|mix)\s*:?\s*\(?\s*([^;]+);", line
        ):
            if re.search(r"\d+(?:\.\d+)?%", value):
                problems.append(f"{where}: fixed opacity or mix in {raw.strip()!r} (use Theme.*)")
                break
        if re.search(r"with-alpha\([^)]*\d", line) or re.search(r"\.mix\([^)]*\d", line):
            problems.append(f"{where}: fixed opacity or mix in {raw.strip()!r} (use Theme.*)")
if theme_name == "theme.slint":
    for token in sorted(tokens - {"named", "glyph"}):
        used = any(re.search(rf"Theme\.{token}(?![a-z0-9-])", p.read_text()) for p in UI.glob("*.slint"))
        if not used and len(re.findall(rf"(?<![a-z-]){token}(?![a-z0-9-])", theme)) < 2:
            problems.append(f"theme.slint: nothing uses {token}")
if problems:
    print("\n".join(problems))
    sys.exit(1)
print(f"check-theme: OK; {len(tokens) - 2} theme values used by the shell")
