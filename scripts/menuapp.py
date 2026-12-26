#!/usr/bin/env python3
"""A window with menus, a dialog and a text field, for smoke.py.

Usage: menuapp.py WHERE_TO_WRITE_WHAT_HAPPENED [fullscreen]
Right click for the menu, F2 for the dialog, F11 for full screen.
"""

import sys

import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gtk  # noqa: E402

STYLE = b"""
* { transition: none; box-shadow: none; }
window, dialog { background: #304050; }
#main, #main * { background: #c02060; border-radius: 0; }
#sub, #sub * { background: #20c060; border-radius: 0; }
#dialog, #dialog box { background: #c0a020; }
"""


def note(text):
    with open(sys.argv[1], "a") as f:
        f.write(text + "\n")


def menu(name, items):
    made = Gtk.Menu(name=name)
    for text, sub in items:
        item = Gtk.MenuItem(label=text)
        if sub:
            item.set_submenu(sub)
        else:
            item.connect("activate", lambda _, text=text: note(f"chose {text}"))
        made.append(item)
    made.connect("hide", lambda _: note(f"{name} closed"))
    made.show_all()
    return made


style = Gtk.CssProvider()
style.load_from_data(STYLE)
Gtk.StyleContext.add_provider_for_screen(Gdk.Screen.get_default(), style, 800)
window = Gtk.Window(title="menus")
window.add_events(Gdk.EventMask.BUTTON_PRESS_MASK)
field = Gtk.Entry(valign=Gtk.Align.START)
window.add(field)
more = menu("sub", [("a longer choice inside", None), ("another one", None)])
main = menu("main", [("first", None), ("more", more), ("a rather long last choice", None)])
full = False


def pressed(_, event):
    if event.button == 3:
        main.popup_at_pointer(event)


def key(_, event):
    global full
    if event.keyval == Gdk.KEY_F2:
        dialog = Gtk.Dialog(title="question", transient_for=window, modal=True, name="dialog")
        dialog.set_default_size(320, 180)
        dialog.connect("response", lambda d, _: d.destroy())
        dialog.show_all()
    elif event.keyval == Gdk.KEY_F11:
        window.unfullscreen() if full else window.fullscreen()
    else:
        return False
    return True


def state(_, event):
    global full
    now = bool(event.new_window_state & Gdk.WindowState.FULLSCREEN)
    if now != full:
        full = now
        note(f"full {now}")


field.connect("changed", lambda f: note(f"text {f.get_text()}"))
window.connect("button-press-event", pressed)
window.connect("key-press-event", key)
window.connect("window-state-event", state)
window.connect("destroy", Gtk.main_quit)
if "fullscreen" in sys.argv[2:]:
    window.fullscreen()
window.show_all()
Gtk.main()
