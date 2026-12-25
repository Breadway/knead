# Knead

A Wayland compositor for Bread OS, built on [Smithay](https://github.com/Smithay/smithay).

**Status: early prototype.** It runs in a window on another desktop, with real
apps. BOS ships Hyprland, and will keep doing so until Knead has earned the
switch.

## Try it

```sh
cargo build --release
target/release/knead kitty
```

It reads `binds.json` and `settings.json` from `~/.config/hypr`, or from
`KNEAD_CONFIG_DIR`. While nested it uses Alt wherever they say Super, because
the desktop outside keeps Super for itself. App shortcuts run real commands;
the ones that would lock or suspend the real session are refused.

Apps started inside can talk to the control socket:

```sh
knead msg '{"request":"state"}'
knead msg '{"request":"do","action":"focus","workspace":2}'
```

## Why

BOS wants the bar, windows and workspaces to move as one thing, and wants to
change how they behave while they are running. Hyprland gets part of the way,
but the rest needs plugins tied to its internals.

## Design

- **A small Rust core.** Windows, input, drawing and displays.
- **Policy lives in Lua**, inside Knead and with a time limit. Rust runs the
  springs and Lua only sets them. If a script fails to load, the last working
  version keeps running. Knead and breadd share one Lua API, and each script
  runs in only one of them.
- **One typed socket.** A bad command returns an error, never a false success.
  Any program running as the user may use it. Other users and sandboxed apps
  may not, and nothing can capture, type or unlock while the screen is locked.
- **breadd owns scenes and automations.** Knead saves and restores layouts when
  asked.
- **BOS's own config files.** BOS Settings writes the JSON; the user's Lua loads
  afterwards and wins.
- **One panel.** Knead draws its shape, and one Slint `bread-shell` process
  fills it with the bar, search, clipboard, notes and notifications.
- **Knead enforces the lock.** breadlock draws it and checks the password. If
  breadlock crashes, the screen stays locked.
- **Few effects:** corners, borders, a shadow and cached blur, which is off in
  battery saver.
- **Each monitor has its own workspaces**, created as they are needed.
- **OpenGL ES first, Vulkan later.** All graphics code stays in `knead-render`;
  CI fails if it turns up anywhere else.

| Crate | Holds |
|---|---|
| `knead-core` | Layout, springs, actions and config. No Wayland or GPU code |
| `knead-ipc` | Socket messages, shared with the bread apps |
| `knead-render` | Everything that touches a graphics API |
| `knead` | The compositor: Wayland, input and the socket |

## Targets

| | Target | Prototype |
|---|---|---|
| Frames drawn while idle | 0 | 0 in 5 s |
| Timer wakeups while idle | 0 | 0 in 5 s |
| CPU per frame | under 1 ms | 0.90 ms without blur, 1.05 to 1.14 ms with it |
| GPU per frame, with blur | under 4 ms | 0.6 to 0.8 ms |
| Memory (PSS) | under 150 MB | 34 MB |

Measured on 2026-12-26 on a Radeon 860M at 1920x1200, nested in a hidden Sway
with a few terminals. Frame times are averages while resizing a translucent
window, with the laptop in low power and its CPU held to 2 GHz. Knead turns blur
off in low power, so the test forces it on; the figure with blur has not been
measured at normal speed yet. Knead does much less than a full
desktop so far, so expect these to rise.

For reference, Hyprland on the same laptop used 72 MiB PSS, 9.4% of one core and
464 wakeups a second. That was a live desktop in use with four windows, so the
two are not directly comparable.

## Order of work

1. Nested prototype: tiling, focus, springs, workspaces, binds and the socket
2. Corners, shadow and blur
3. Lua, live reload and socket events
4. The Slint panel
5. Overview, touchpad swipes and picture in picture
6. The real display, starting with the laptop screen, then session lock,
   XWayland, screen sharing and HDR
7. Vulkan

## Testing

```sh
cargo test --workspace
scripts/hidden.sh scripts/smoke.py
```

The second drives a real build with keyboard and mouse events inside a hidden
Sway. It needs a GPU, `sway`, `kitty` and `xkbcli`, uses the binds BOS ships
(set `KNEAD_CONFIG_DIR` if yours differ), and does not touch your desktop.

## License

MIT
