#!/usr/bin/env python3
"""A minimal GTK 4 text field that logs every buffer change as JSON lines.

A test target for e2e/hyprland/held-modifier: the log is the field's read-back,
so a case sees exactly what a paste put into the field, or that nothing
arrived. SIGUSR1 clears the field (and logs the empty buffer), so a case can
start from a clean field. Usage: gtk-field.py LOG
"""

import json
import signal
import sys
from pathlib import Path

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import GLib, Gtk  # noqa: E402  # gi.require_version must run first


class Field(Gtk.Application):
    def __init__(self, log):
        super().__init__(application_id="org.thalvi.rig.GtkField")
        self.log = log

    def do_activate(self):
        win = Gtk.ApplicationWindow(application=self, title="gtk-field")
        win.set_default_size(480, 240)
        view = Gtk.TextView()
        view.set_monospace(True)
        buf = view.get_buffer()

        def record(buffer):
            text = buffer.get_text(buffer.get_start_iter(), buffer.get_end_iter(), True)
            with Path(self.log).open("a", encoding="utf-8") as f:
                f.write(json.dumps(text) + "\n")

        def clear():
            buf.set_text("")
            record(buf)
            return True

        GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGUSR1, clear)
        buf.connect("changed", record)
        win.set_child(view)
        win.present()


if __name__ == "__main__":
    Field(sys.argv[1]).run(None)
