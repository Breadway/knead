# Knead

A Wayland compositor for Bread OS, built on [Smithay](https://github.com/Smithay/smithay).

**Status: not usable yet.** This repository holds the design. BOS ships
Hyprland, and will keep doing so until Knead has earned the switch.

## Why

BOS wants the bar, windows and workspaces to move as one thing, and wants to
change how they behave while they are running. Hyprland gets part of the way,
but the rest needs plugins tied to its internals.

## Design

- **A small Rust core.** Windows, input, drawing and displays. Changing it
  means a restart, so it stays small.
- **Policy lives in Lua.** Layouts, animations, gestures, keybinds and window
  rules reload on save. If a script fails to load, the last working version
  keeps running.
- **One typed socket.** Every window, workspace and animation can be read,
  changed and watched. A bad command returns an error, never a false success.
- **breadd is a client, not a special case.** It uses the same socket as
  everything else.

## First prototype

It runs in a window inside an existing Wayland session, with real apps:

1. Tiling, focus and moving windows
2. Spring animations that can be interrupted part-way
3. Workspaces that slide, and follow a touchpad swipe
4. A live overview of every workspace
5. Tucking a window into the bar and bringing it back
6. Lua reload and the socket

Running directly on the GPU comes later, along with multiple monitors, suspend,
screen sharing, XWayland, session locking and HDR.

## License

MIT
