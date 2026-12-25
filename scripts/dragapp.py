#!/usr/bin/env python3
"""A window to drag from and drop on, for panel.py.

Usage: dragapp.py FILE_TO_OFFER WHERE_TO_WRITE_DROPS
"""

import sys

import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, Gio, Gtk  # noqa: E402

offered, log = sys.argv[1:3]
window = Gtk.Window(title="drags")
box = Gtk.EventBox()
box.add(Gtk.Label(label="Drag me"))
window.add(box)

box.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, [], Gdk.DragAction.COPY)
box.drag_source_add_uri_targets()
box.connect("drag-data-get", lambda _w, _c, data, _i, _t: data.set_uris([Gio.File.new_for_path(offered).get_uri()]))

box.drag_dest_set(Gtk.DestDefaults.ALL, [], Gdk.DragAction.COPY)
box.drag_dest_add_uri_targets()


def received(_w, _c, _x, _y, data, _i, _t):
    with open(log, "a") as f:
        f.write("\n".join(data.get_uris()) + "\n")


box.connect("drag-data-received", received)
window.connect("destroy", Gtk.main_quit)
window.show_all()
Gtk.main()
