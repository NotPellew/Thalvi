#!/usr/bin/env python3
"""A minimal GTK 4 text field with no application ID, so Hyprland lists an
empty class. Logs every buffer change as JSON lines; SIGUSR1 clears the field.

A test target for the classless-window case (#927): a window with an empty
class must not break the client list for a paste into another window. Usage:
classless-field.py LOG
"""

import json
import signal
import sys

import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gio, GLib, Gtk


class Field(Gtk.Application):
    def __init__(self, log):
        super().__init__(
            application_id=None,
            flags=Gio.ApplicationFlags.NON_UNIQUE,
        )
        self.log = log

    def do_activate(self):
        win = Gtk.ApplicationWindow(application=self, title="classless-field")
        win.set_default_size(480, 240)
        view = Gtk.TextView()
        view.set_monospace(True)
        buf = view.get_buffer()

        def record(buffer):
            text = buffer.get_text(buffer.get_start_iter(), buffer.get_end_iter(), True)
            with open(self.log, "a", encoding="utf-8") as f:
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
