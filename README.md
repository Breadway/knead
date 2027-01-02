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

Knead keeps its config in `~/.config/knead`. On its first boot it copies
`binds.json`, `settings.json`, `monitors.json`, `autostart.json` and
`bos-settings-v2.json` from `~/.config/hypr` when they are missing there,
and from then on its own copies win, file by file. `KNEAD_CONFIG_DIR`
points at another folder instead, as the tests use. While nested it uses Alt wherever they say Super, because
the desktop outside keeps Super for itself. App shortcuts run real commands;
the ones that would lock or suspend the real session are refused.

Apps started inside can talk to the control socket:

```sh
knead msg '{"request":"state"}'
knead msg '{"request":"do","action":"focus","workspace":2}'
knead msg '{"request":"set","values":{"gaps_out":20}}'
knead msg '{"request":"bind","bind":{"key":"F5","action":"overview"}}'
```

`subscribe` keeps the connection open and sends the state, settings and events as
they change. A subscriber that stops reading is dropped, so it can never hold
Knead up. `set` lasts until the config is next loaded.

## On a real screen

Started from a console, such as the one on Ctrl+Alt+F3, Knead uses the whole
screen, with Super as Super. This is new: save your work first.

- Ctrl+Alt+Backspace quits, except while the screen is locked
- `knead --quit-after 60` quits by itself after 60 seconds, even if it is stuck
- Ctrl+Alt+F1 to F12 switch consoles, also while it is locked

Every screen that is plugged in is used, side by side, each with its own
workspaces. Modes, scales, places and mirroring come from `monitors.json`. The
keyboard layout and scrolling come from `settings.json`, and then from
`bos-settings-v2.json`. BOS Settings edits all of these, and they apply at once.

`knead msg '{"request":"monitors"}'` lists the screens. `knead screen off` turns
them off until something is touched, and hypridle can ask for that.

`bakery install knead` puts Knead, its bar and the login scripts in
`~/.local/bin`, and `bakery update knead` keeps them current. To choose
Knead on the login screen, the session file still goes in by hand:

```sh
sudo install -m755 data/knead-session /usr/local/bin/
sudo install -m644 data/knead.desktop /usr/share/wayland-sessions/
```

Its log is then `~/.local/state/knead/session.log`, and the one from the login
before is `session.old.log`.

## Windows

Knead adds these to the binds BOS already has. If `binds.json` or Lua uses the
same keys, that wins.

| Keys | Action | |
|---|---|---|
| Super+W | `overview` | Every workspace at once. Numbers, arrows, clicks and dragging work there |
| Super+S | `tuck` | Put a window away in the bar, or bring the last one back |
| Super+O | `pip` | Shrink a window to a live corner picture, or bring it back |
| Super+G | `stack` | Share a tile with the next window as tabs, or leave the stack |
| Super+Shift+Tab | `stack_next` | Next tab |

Dropping a window on the middle of another stacks them, and dropping it on the
top edge puts it away. Three fingers sideways, or Super and two fingers, move
between workspaces, and three fingers up opens the overview. A nested Knead only gets the
Super version, because the desktop outside keeps three finger swipes.

## The bar and panel

Knead starts `bread-shell` if it is next to the `knead` program, and starts it
again if it crashes. `KNEAD_SHELL` names another program, or nothing for no bar.

| Opens from | Panel |
|---|---|
| Super+Space | Search: apps, open windows, files by meaning, sums, timers, and commands after `>` |
| Super+V | Clipboard history, from breadclip |
| Super+U | A new note for breadpad, which works out its type and time |
| Super+M | Notes and tasks, from breadpad |
| Super+Shift+N, or the clock | Notifications and a calendar |
| The bar | Control panel, Wi-Fi, Bluetooth, sound, media, system |

`breadbox`, `breadclip`, `breadpad` and `breadman` in `binds.json` open these
instead of the separate apps. Notes need
`breadpadd`, and reminders that it tells of are shown under the bar. Lua and the socket can open any of them with
`{ action = "panel", open = "control" }`.

Knead draws the shape and moves it. The shell draws only what is inside, on the
CPU, and only when that changes. In a nested Knead the desktop outside usually
owns notifications already, so they keep going there.

## Programs that start with it

On a console, Knead starts the programs in BOS's `autostart.json` once per login,
after the theme, the password prompt and the services that need a desktop. It
leaves out what it or its panel already does, such as `breadbar` and
`breadpaper`, and what only works in Hyprland. The log says which. If another
desktop is running on another console, only `hypridle` is started, and the
services stay where they are.

## Scenes

Super+D saves the workspace under a name and brings it back later, on an empty
workspace with each window in its old place. They live in
`~/.config/knead/scenes.json`. A window is reopened by running its command
again, so what was inside it is not kept. A bind can open one:
`{"action":"scene","open":"desk"}`.

Hold Super to see every shortcut. Type in the overview to search.

## Screenshots

BOS's breadshot binds open Knead's own tool, because breadshot asks Hyprland
where windows are. Click a window or drag a region. The notification then
offers to annotate, copy the text (this needs `tesseract`), or pin the picture
above every window. Drag a pin to move it, scroll to resize it, and double
click to annotate it. Files go to `~/Pictures/Screenshots`.

## Window rules

`~/.config/knead/rules.json` is a list of rules for how windows open and look.
Changes apply when you save it.

```json
[
  { "app": "mpv|vlc", "float": true, "size": [1280, 720] },
  { "app": "discord", "workspace": "Chat" },
  { "title": "Picture.in.[Pp]icture", "pin": true, "position": [-20, -20] },
  { "layer": "waybar", "blur": true }
]
```

- **Which windows:** `app`, `title`, `type` (`dialog` or `normal`) and `x11`.
  `app` and `title` are regular expressions for the whole name. A window has to
  fit all that a rule names.
- **What to do:** `float`, `size` for the ones that float, `workspace` by number
  or name, `opacity` from 0 to 1, and `blur` behind it. Named workspaces are
  numbered in the order of the rules, before any others, so the first one named
  here is always workspace 1. They are only there while they have windows. Swiping, or
  `e+1` and `e-1`, goes one number at a time and opens a closed one, so none is
  jumped over.
- `position` is where a floating window's corner goes, from the left and the top
  of the screen. Numbers below 0 count from the right and the bottom.
- `pin` keeps a window on every workspace, above all others, and makes it float.
  The `pin` action does the same for the focused window.
- `side`, `"left"` or `"right"`, gives a window a strip of the screen to itself, on
  every workspace. Other windows move over for it, and back when it closes. The
  strip is as tall as it can be and shaped like `size`, such as `[1080, 2392]`
  for a phone. A full screen window covers it.
- `"focus": false` never gives a window the keyboard. The mouse still works in it.
- `border_size`, `rounding` and `"shadow": false` change the frame of one window.
  These, `opacity` and `blur` also change windows that are already open.
- `layer` is for bars and panels of other programs, by their layer-shell name,
  and only takes `blur`.

Where two rules disagree the later one wins. Lua adds its own after these, with
`bread.knead.rule({ app = "mpv", float = true })`. The names of open windows
are in `knead msg '{"request":"state"}'`.

## Named workspaces

Type `name workspace Mail` in the search to name the one you are on, or
`name workspace` to take its name away. A workspace you name stays while it
is empty, and is still there after a restart. The bar only shows the ones with
windows. The search finds it on any screen,
and `focus` and `move` take a name in place of a number:
`{"action": "focus", "workspace": "Mail"}`. `name_workspace` with a `name` does
the naming over the socket, from a key or from Lua. The names are kept in
`~/.local/state/knead/workspaces.json`.

## Wallpaper and colours

Super+Shift+W shows the pictures in `~/Pictures/Wallpapers` and
`~/Pictures/Backgrounds`. Choosing one recolours the bar, panel and borders.
Dark, light, or with the sun, which is light from 7:00 to 18:00. The choice is
kept in `~/.config/knead/look.json`, which wins over `settings.json`. Until you
choose, Knead shows the picture breadpaper has set.

### Themes

Every colour, font, text size, corner, spacing, border and opacity is a named
value in one theme. The names say what each value is for, such as `bar_height`,
`radius_card`, `text_body`, `space_wider` or `button_hover`. The shell receives
the same values from Knead, so changing one recolours both at once.

Put a theme in `~/.config/knead/themes/<name>.json` and choose it with
`"theme": "<name>"` in `look.json`. A theme may set only the values it changes;
the rest keep their defaults. It can build on another theme with
`"extends": "parent"`, and keys can be grouped, so `{"bar": {"height": 48},
"radius": {"card": 16}}` means `bar_height` and `radius_card`. Reading
`knead msg '{"request":"settings"}'` lists every value, and the same names work
with `set` over the socket or `bread.knead.set`. A mistake in a theme is
reported and the last good one stays.

A theme's own colours win over the wallpaper's. One without colours follows the
wallpaper. To try a theme until the config is next loaded, use
`knead msg '{"request":"set","values":{"theme":"<name>"}}'`, or `""` for none.

For a program that shows themes, `{"request":"themes"}` lists them, with what is
wrong with any that cannot be used, and `{"request":"theme_values","theme":
"<name>","tone":"light"}` tells every value as it would be with that theme.
Neither changes the desktop. Subscribers get a `themes` event when a theme file
is written.

### The bar, single parts and motion

These work in a theme, in `look.json`, over the socket and from Lua. What is in
`look.json` wins over the theme:

- `bar_position` is `"top"`, `"bottom"`, `"left"` or `"right"`. Panels and
  notifications follow it. At the sides `bar_left` is at the top, and
  `bar_width` says how wide the bar is.
- `bar_left`, `bar_middle` and `bar_right` list what is in the bar, in order.
  `bar_hidden` lists what to leave out, whatever the theme's order is, such as
  `["system", "automations"]`. The names are `workspaces`, `search`, `media`,
  `shelf`, `held`, `live`, `clock`, `automations`, `system`, `bluetooth`,
  `wifi`, `battery` and `control`. breadd's widgets go where
  `right_of_workspaces`, `left_of_clock`, `right_of_clock` and `left_of_stats`
  are.
- `parts` changes values for one part only: `bar`, `panel`, `notices`, `hints`
  or `capture`. For example `{"parts": {"bar": {"panel_colour":
  "rgba(203040ff)", "radius_control": 4}}}`. The rest of that part follows the
  whole.
- `motion` is `"usual"`, `"calm"`, `"quick"`, `"bouncy"` or `"none"`. `spring`
  sets the stiffness and damping by hand.

### Icons, pointer and sounds

- `icon_theme` is an installed icon theme, such as `"Papirus"`, for the icons of
  apps. `glyphs` redraws the shell's own icons, as SVG paths on a 24 by 24
  grid: `{"glyphs": {"search": "M4 4h16v16H4z"}}`. `icon_line` is how thick
  their lines are.
- `pointer_theme` and `pointer_size` change the mouse pointer at once. Apps that
  draw it themselves follow when they are next started.
- `sound_theme` is an installed sound theme, such as `"ocean"`. There are no
  sounds without one. `sounds` chooses others for `notice`, `urgent`, `timer`,
  `shot` and `volume`, by name or path, or `""` for none. `sound_volume` goes
  from 0 to 1. Do not disturb silences all but urgent notifications.

### Light and dark in one theme

What a theme has under `"light"` or `"dark"` counts for that side only. Dark,
Light and With the sun in the wallpaper panel choose the side, and `"tone"` does
over the socket.

### Easy to read and to press

Text that is too close to what is behind it is made lighter or darker until it
can be read. `contrast` is how much it has to stand out, usually 4.5, and 1
leaves every colour as it is. A colour other than the text's that a theme sets
itself is never changed. Small things take a press a little beside them as well,
within `touch_target`, usually 36. `size_button`, `size_row`, `size_field`,
`size_tile` and `size_bar_item` make them larger.

## Drop shelf and automations

Drag files, text or images onto the bar to hold them there, and drag them out
somewhere else. Super+Y shows them.

Super+A shows breadd's rules in plain words, what they did today and why. Rules
stay in breadd's own `~/.config/bread/rules.toml`, with your comments. A rule
that is switched off is kept there as `[[rule-off]]`, which breadd ignores.

## Desktops for agents and scripts

An agent or a script can have a desktop of its own inside the running Knead. It
has its own windows, pointer, keyboard, clipboard and D-Bus, so it does not get
in your way and you do not get in its. No screen shows it, and it is only drawn
when somebody looks.

```sh
knead desk new test --size 1280x800
knead desk run test breadedit notes.txt   # waits until the program ends
knead desk windows test
knead desk click test 400 300
knead desk type test "hello"
knead desk key test ctrl+s
knead desk shot test out.png
knead desk close test                     # and everything in it
```

`knead desk` lists the rest. Places are pixels in the picture `shot` makes.
Each desktop has a control socket, `$XDG_RUNTIME_DIR/desk-NAME.sock`, which
takes the same requests as Knead's own, and `click`, `type`, `press`, `shot` and
others that Knead's own refuses. The reply to `open_desk` says what a program
needs in its environment to open there.

From Lua, `bread.knead.desk` has `new(name, { size = { 1280, 800 } })`,
`run(name, command)`, `tell(name, request)` and `close(name)`. The events are
`bread.knead.desk.opened`, `bread.knead.desk.needs` and
`bread.knead.desk.closed`.

The bar has a sign for as long as there is such a desktop. It opens a live view,
where you can pause whoever uses it, take over with your own mouse and keyboard,
or stop it. Full screen there, or `knead desk enter NAME`, takes you into it, and
Super+Escape or three fingers take you back out. It waits for you meanwhile. `knead desk ask NAME "May I?"` asks you something there, and ends
well only if you say yes. Input and pictures also pause while your screen is
locked, but programs carry on.

Programs started in a desktop get their own `XDG_CONFIG_HOME`, `XDG_DATA_HOME`,
`XDG_CACHE_HOME`, `XDG_STATE_HOME` and `BREADWEB_PROFILE` under
`$XDG_RUNTIME_DIR/desk-NAME.*`, removed when the desktop closes. Chromium,
Electron and breadweb therefore use fresh profiles there instead of the user's
own profiles and saved logins. `HOME` stays the user's so files and tools still
work. This covers apps that honor the XDG directories; apps that ignore them or
keep profiles elsewhere, such as Firefox in `~/.mozilla`, still use the user's
files, and a program that guesses the user's paths can reach them.

This prevents accidents. It is not a sandbox: a program there can still do
whatever you can.

## Recording and the bar

Super+Shift+R records the screen to `~/Videos/Recordings`, without sound, and
stops again. This needs `ffmpeg`, and uses the graphics chip to encode if it
can. "Hide the bar" in the control panel, or `bar_autohide` in the settings,
keeps the bar away until the mouse reaches its edge of the screen.

## Touch

- One or two fingers go to the app. A tap also focuses its window.
- Three fingers sideways change workspace. Three up, or a pinch, open the
  overview, where windows and workspaces can be tapped and dragged.
- Hold three fingers still on a window to pick it up. Drag the gap between
  windows to resize them.
- Swipe in from the left edge for search, and from the right for the control
  panel.

The screen turns with a device that has an accelerometer: while it is folded
into a tablet, or always if it has no hinge. "Turn the screen" in the control
panel, or `turn_screen` in the settings, keeps it as it is. This needs
`iio-sensor-proxy`.

A pen on the screen or on a drawing tablet gives apps its pressure, tilt and
buttons. Apps that do not know about pens, the bar and Knead itself see a mouse,
with the lower button for a right click. Fingers do nothing while a pen is near,
so a hand can rest on the screen.

While the device is folded, its own keyboard and touchpad do nothing.

A keyboard comes up from the bottom when a text field is tapped, while the
device is folded or if no other keyboard is there. It works on the login and lock
screens too, and has the letters of the layout in use. Tap Shift twice to keep
it. Swipe up from the bottom edge to bring the keyboard up for apps that do not
say when they want one, or bind the `keyboard` action. `touch_keyboard` set to
false in the settings stops it from coming by itself, and `keyboard_height`,
`keyboard_gap`, `keyboard_radius` and `keyboard_text` change its looks.

## Widgets and builds

Widgets that breadd's Lua modules register show in the bar and the control
panel, as they do in breadbar. `examples/weather-widget.lua` shows the
temperature outside, once you set your position in it.

Builds such as `cargo build` show beside the clock while they run. This needs
breadd's shell hook: `bread hooks install-shell`.

## Crashes and sleep

On a console, a small second process waits for Knead and starts it again after a
crash, but not after a normal exit. Set `KNEAD_KEEP` to 1 or 0 to choose.

- Apps lose their connection when Knead crashes, so they close, and anything
  unsaved in them is lost. Knead opens them again, on the same workspaces and in
  the same places, after starting the shell and the login services. Windows
  that take over 30 seconds are no longer waited for.
- Bread apps that keep their own state (`bos-settings`, `breadbin`,
  `breadcalc`, `breadcode`, `breadedit`, `breadhelp`, `breadweb`) come back
  with what they had open. Knead starts them with no arguments, in the same
  folder, so their saved state is what returns. After a crash, `breadweb`
  restores every saved tab and space, even when "reopen tabs" is off. Every app
  that is opened again gets `KNEAD_RESUME=1`, so it can tell that it came back
  after a crash. Other apps are opened with their old command line as a best
  effort.
- If the screen was locked it comes back locked, and shows nothing until the lock
  screen is there.
- After three crashes close together, apps are not opened again. After four,
  Knead gives up, unless the screen is locked.

What is open is kept in `$XDG_RUNTIME_DIR`, readable only by the user, and
removed on a normal exit.

Before the computer sleeps, Knead locks the screen and asks logind to wait until
the lock is showing, for 4 seconds at most.

## Sharing the screen

Apps such as Discord and browsers share a screen or a window through
`xdg-desktop-portal-hyprland`, which Knead speaks the protocols of. Copy
`data/knead-portals.conf` to `~/.config/xdg-desktop-portal/` so that it is used.

To choose in the panel, with pictures of each screen and window, link
`knead-share-picker` to `bread-shell` and name it in `~/.config/hypr/xdph.conf`:

```
screencopy {
    allow_token_by_default = true
    custom_picker_binary = /home/you/.local/bin/knead-share-picker
}
```

The first setting is for Electron apps, which ask twice for each share. In
Hyprland, or if the panel does not answer, `hyprland-share-picker` opens instead.

The bar says "Sharing" while an app is watching. A shared window keeps updating
on another workspace, and nothing is sent while the screen is locked. If another
desktop is running on another console, the portal belongs to that one, so log out
of it first.

## Everyday apps and hardware

- **Night light**: BOS Settings and `hyprsunset` use `hyprland_ctm_control_manager_v1`. The graphics chip applies the colour matrix. If it cannot, Knead draws it, which still lowers red, green and blue but cannot mix them. In a window the desktop outside owns the colours, so it is not offered there.
- **Variable refresh rate**: `"vrr": 1` in `monitors.json` keeps it on, `2` or `3` only while a window fills the screen, and `0` keeps it off. A screen that does not support it says so in the log and stays at a fixed rate. `monitors` over the socket says whether each screen uses it now.
- **HDR**: `"hdr": true` for a screen in `monitors.json` shows HDR10 when its EDID and connector support it, and is ignored on screens that do not. The screen is driven with 10-bit PQ in BT.2020 and `HDR_OUTPUT_METADATA`; ordinary sRGB windows are converted with their white at 203 cd/m². Apps can describe their pixels with `wp_color_management_v1` (parametric sRGB and HDR10 BT.2020/PQ), and HDR surfaces are drawn beside sRGB ones without being treated as sRGB. HDR is offered only on a full, unturned picture. `monitors` over the socket says `hdr` (in use) and `hdrAvailable` for each screen. In a window, `KNEAD_HDR=1` forces the HDR drawing path for testing.
- **Typing**: text-input-v3 and input-method-v2 work with input methods such as IBus and fcitx5, and `zwp_virtual_keyboard_v1` works with `wtype`. A virtual keyboard's keymap is used only while its keys arrive, and the real keyboard's layout comes back afterwards.
- **Apps coming to the front**: `xdg_activation_v1`. A token is accepted only from the app that has the keyboard or pointer, and expires after 10 seconds. A notification that is clicked hands the app a token over the socket (`{"request":"token"}`).
- **Games and remote desktops**: `zwp_keyboard_shortcuts_inhibit_manager_v1` holds every key bind while an app asks, except the binds that lock the screen.
- **The rest**: `wp_presentation` reports when frames reach the screen, pinch and hold gestures go to apps, `wp_alpha_modifier_v1` and `xdg_foreign` are offered, and `wp_security_context_manager_v1` lets sandboxes connect: an app inside one cannot copy the screen, keep a window list, control the clipboard, lock the session or set the night light.
- **Not offered**: commit timing, fifo, explicit sync (`linux-drm-syncobj`), content type, toplevel icons, the XDG system bell and output power management. No BOS app asks for them, and the renderer does not use them yet. The existing `zwlr_foreign_toplevel_manager_v1` list, which the portal uses, is kept.

## Lock screen

`lock`, or `loginctl lock-session` in a bind, starts breadlock, or the command
in `KNEAD_LOCKER`. Until it unlocks, Knead shows nothing else, runs no binds, and
refuses screenshots and the socket. If the locker crashes the screen stays
locked and the locker is started again. A nested Knead locks only itself.

## Login screen

`knead --login breadgreet` shows only the login screen, and ends when it does.
No keys, scripts, bar or programs work in it, apart from switching consoles.
With greetd, use `data/knead-greeter`: if Knead or the login screen cannot start
twice in a row, it shows it in `cage` instead, and then a login in text.

```toml
[default_session]
command = "/usr/local/bin/knead-greeter"
user = "greeter"
```

When the screen already shows the right size and rate, Knead does not turn it
off and on while starting, so there is no mode change after logging in.

## Lua

Knead runs `~/.config/knead/init.lua` (or the one in `KNEAD_LUA_DIR`) after the
JSON files, so Lua wins. Saving any of them applies the change at once. If one
has a mistake, a notification says why and the last working setup keeps running.

```lua
bread.knead.set({ gaps_out = 12, spring = { stiffness = 500, damping = 34 } })

bread.knead.bind({ key = "G", mods = { "SUPER" }, run = function()
    bread.knead.act({ action = "float" })
end })

bread.on("bread.knead.window.opened", function(event)
    bread.log(event.data.class .. " opened on " .. event.data.workspace)
end)
```

| | |
|---|---|
| `bread.knead` | `set`, `bind`, `unbind`, `act` |
| Events | `bread.on`, `once`, `off`, `emit`, `wait`, `wait_any`, `wait_all`, `spawn` |
| Timers | `bread.after`, `every`, `cancel`, `debounce` |
| State | `bread.state.get`, `active_window`, `active_workspace` |
| Other | `bread.exec`, `notify`, `log`, `warn`, `error`, `fs.read`, `exists`, `readlink`, `expand`, `json.decode`, `machine.name`, `tags`, `has_tag` |

`set` takes the names used in `settings.json`, plus `spring`. `act` and `bind`
take the same actions as `binds.json`. Knead sends `bread.system.startup`,
`bread.knead.window.opened`, `closed`, `moved` and `focused`, and
`bread.knead.workspace.changed`. Everything outside `bread.knead` works as it
does in breadd, which has many more functions.

A script runs in one place, and its folder says which: `~/.config/knead` in
Knead, for keys, rules, looks and what has to happen within a frame, and
`~/.config/bread` in breadd, for devices, widgets, workflows and anything slow.
The common part comes from the `bread-lua` crate in the bread repo, and both run
its `same.lua` in their tests.

Loading may take 500 ms and each handler 50 ms, with 64 MB of memory between
them. A handler that runs over is stopped and turned off. The limit is checked
between Lua instructions, so one very slow built-in call, such as a bad
`string.find` pattern, can still hold Knead up.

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
| `knead-lua` | Runs the user's Lua, with limits |
| `knead-render` | Everything that touches a graphics API |
| `knead` | The compositor: Wayland, input and the socket |
| `bread-shell` | The bar, search, clipboard, notes and notifications, in Slint |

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
cargo build --release -p bread-shell --example locker
scripts/hidden.sh scripts/smoke.py
scripts/panel.sh
KNEAD_KEEP=1 scripts/hidden.sh scripts/crash.py
scripts/hidden.sh scripts/share.py
```

`smoke.py` drives a real build with keyboard and mouse events inside a hidden
Sway. It needs a GPU, `sway`, `kitty` and `xkbcli`, uses the binds BOS ships
(set `KNEAD_CONFIG_DIR` if yours differ), and does not touch your desktop.

Set `KNEAD_FRAME_TIMING=1` to log every frame over 20 ms while Knead runs. Each
line gives the time spent in `arrange`, `scene`, `draw`, `share` and `answer`,
the thread's CPU time, major page faults, and which sources woke the event loop
since the previous frame. It is off by default and adds no work to normal frames.

To provide a draw breakdown, the slow frame line has a `draw: [...]` list of its
parts in milliseconds and first-seen order. Times are CPU wall time around the
waits, except `gpu`, which is Vulkan timestamp-query GPU elapsed time for the
submissions of that draw. A Vulkan slow frame's warning waits until its GPU
sample is read, usually on the next frame (or is logged without `gpu` if no
sample arrives). The labels are `dmabuf` (building the scene
and importing client dmabufs), `dmabuf_wait` (waiting on a client dmabuf
fence), `acquire` (swapchain acquire, buffer age, or resize wait), `encode`
(scene command encoding and submission; on GLES this is the whole render call),
`vk_submit` (the Vulkan vkQueueSubmit call on its own), `render_wait` (waiting
for Knead's render fence or completion), `gpu_wait` (waiting for a render or
shared-buffer fence), `present` (swapchain present), `kms_commit` (DRM/KMS
atomic commit or queued page flip), and `read` (picture readback). Vulkan
records the detailed `encode`, `vk_submit`, `render_wait` and `gpu_wait` parts;
GLES reports the coarser sections around the same calls.

## License

MIT

Third-party components and their licences are listed in
[THIRD_PARTY.md](THIRD_PARTY.md).
