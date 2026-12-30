#!/usr/bin/python3 -I
"""Helpers for the GNOME mode of thalvi-desktop-rig; each subcommand runs inside the rig's sandbox.

Daemons (started by the rig): logind, input, execd, mic, and (when installed) the real xdg-desktop-portal and
its GNOME backend. Tools: shot, windows, focus, key, down, up, type, lock, unlock, clip, clip-set,
victim, portal-*, and exec (a client for the execd socket, run on the host).
"""
import json
import os
import re
import shlex
import socket
import sys
import time

RUNTIME = "/run/user/%d" % os.getuid()
INPUT_SOCKET = RUNTIME + "/rig-input.sock"
EXEC_SOCKET = RUNTIME + "/rig-exec.sock"
SYSTEM_BUS = "unix:path=" + RUNTIME + "/rig-system-bus"
# gnome-shell answers Screenshot calls only from the owner of a name on its Screenshot allow-list and
# Introspect calls only from the owner of a portal backend name (DBusSenderChecker allow-lists in
# gnome-shell's js/ui/screenshot.js and js/misc/introspect.js). The real xdg-desktop-portal-gnome owns
# org.freedesktop.impl.portal.desktop.gnome, so the helper takes the other allow-listed names: MediaKeys
# for Screenshot, the gtk backend name for Introspect (the portal activates only the gnome backend).
SHELL_NAMES = ("org.gnome.SettingsDaemon.MediaKeys", "org.freedesktop.impl.portal.desktop.gtk")


def gio():
    import gi

    gi.require_version("Gdk", "3.0")
    from gi.repository import Gdk, Gio, GLib

    return Gdk, Gio, GLib


LOGIND_XML = """<node>
<interface name="org.freedesktop.login1.Manager">
 <method name="GetSession"><arg type="s" direction="in"/><arg type="o" direction="out"/></method>
 <method name="GetSessionByPID"><arg type="u" direction="in"/><arg type="o" direction="out"/></method>
 <method name="GetUser"><arg type="u" direction="in"/><arg type="o" direction="out"/></method>
 <method name="LockSession"><arg type="s" direction="in"/></method>
 <method name="UnlockSession"><arg type="s" direction="in"/></method>
 <method name="ListSessions"><arg type="a(susso)" direction="out"/></method>
 <method name="Inhibit"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="h" direction="out"/></method>
 <method name="CanSuspend"><arg type="s" direction="out"/></method>
 <method name="CanHibernate"><arg type="s" direction="out"/></method>
 <method name="CanPowerOff"><arg type="s" direction="out"/></method>
 <method name="CanReboot"><arg type="s" direction="out"/></method>
 <signal name="PrepareForSleep"><arg type="b"/></signal>
 <signal name="PrepareForShutdown"><arg type="b"/></signal>
 <property name="IdleHint" type="b" access="read"/>
 <property name="BlockInhibited" type="s" access="read"/>
 <property name="DelayInhibited" type="s" access="read"/>
</interface></node>"""
SESSION_XML = """<node>
<interface name="org.freedesktop.login1.Session">
 <method name="SetIdleHint"><arg type="b" direction="in"/></method>
 <method name="SetLockedHint"><arg type="b" direction="in"/></method>
 <method name="SetType"><arg type="s" direction="in"/></method>
 <method name="Activate"/>
 <method name="TakeControl"><arg type="b" direction="in"/></method>
 <method name="ReleaseControl"/>
 <signal name="Lock"/><signal name="Unlock"/>
 <property name="Id" type="s" access="read"/>
 <property name="Active" type="b" access="read"/>
 <property name="State" type="s" access="read"/>
 <property name="Type" type="s" access="read"/>
 <property name="Class" type="s" access="read"/>
 <property name="Remote" type="b" access="read"/>
 <property name="Name" type="s" access="read"/>
 <property name="Seat" type="(so)" access="read"/>
 <property name="User" type="(uo)" access="read"/>
 <property name="IdleHint" type="b" access="read"/>
 <property name="LockedHint" type="b" access="read"/>
</interface></node>"""
# gnome-shell has a lock screen only beside a display manager.
GDM_XML = """<node>
<interface name="org.gnome.DisplayManager.Manager">
 <method name="RegisterSession"/>
 <method name="RegisterDisplay"/>
 <property name="Version" type="s" access="read"/>
</interface></node>"""
USER_XML = """<node>
<interface name="org.freedesktop.login1.User">
 <property name="UID" type="u" access="read"/><property name="Name" type="s" access="read"/>
 <property name="State" type="s" access="read"/><property name="Sessions" type="a(so)" access="read"/>
 <property name="Display" type="(so)" access="read"/><property name="IdleHint" type="b" access="read"/>
</interface></node>"""


def run_logind():
    """A stand-in for systemd-logind on the sandbox's private system bus: one active graphical session.

    gnome-shell cannot start without logind, and the real one is the developer's session.
    """
    _, Gio, GLib = gio()
    uid = os.getuid()
    session = "/org/freedesktop/login1/session/_31"
    user = "/org/freedesktop/login1/user/_%d" % uid
    gdm = "/org/gnome/DisplayManager/Manager"
    fds = []
    props = {
        "/org/freedesktop/login1": {
            "IdleHint": ("b", False), "BlockInhibited": ("s", ""), "DelayInhibited": ("s", ""),
        },
        session: {
            "Id": ("s", "1"), "Active": ("b", True), "State": ("s", "active"), "Type": ("s", "wayland"),
            "Class": ("s", "user"), "Remote": ("b", False), "Name": ("s", "rig"),
            "Seat": ("(so)", ("seat0", "/org/freedesktop/login1/seat/seat0")),
            "User": ("(uo)", (uid, user)), "IdleHint": ("b", False), "LockedHint": ("b", False),
        },
        gdm: {"Version": ("s", "50.0")},
        user: {
            "UID": ("u", uid), "Name": ("s", "rig"), "State": ("s", "active"),
            "Sessions": ("a(so)", [("1", session)]), "Display": ("(so)", ("1", session)), "IdleHint": ("b", False),
        },
    }

    def on_call(conn, sender, path, iface, method, params, inv):
        if method in ("GetSession", "GetSessionByPID"):
            inv.return_value(GLib.Variant("(o)", (session,)))
        elif method == "GetUser":
            inv.return_value(GLib.Variant("(o)", (user,)))
        elif method == "ListSessions":
            inv.return_value(GLib.Variant("(a(susso))", ([],)))
        elif method == "Inhibit":
            read, write = os.pipe()
            fds.append(write)
            inv.return_value_with_unix_fd_list(GLib.Variant("(h)", (0,)), Gio.UnixFDList.new_from_array([read]))
        elif method in ("LockSession", "UnlockSession"):
            conn.emit_signal(None, session, "org.freedesktop.login1.Session", method.removesuffix("Session"), None)
            inv.return_value(None)
        elif method == "SetLockedHint":
            props[session]["LockedHint"] = ("b", params.unpack()[0])
            changed = {"LockedHint": GLib.Variant(*props[session]["LockedHint"])}
            conn.emit_signal(None, session, "org.freedesktop.DBus.Properties", "PropertiesChanged",
                             GLib.Variant("(sa{sv}as)", ("org.freedesktop.login1.Session", changed, [])))
            inv.return_value(None)
        elif method.startswith("Can"):
            inv.return_value(GLib.Variant("(s)", ("na",)))
        else:
            inv.return_value(None)

    def on_get(conn, sender, path, iface, prop):
        typed = props[path].get(prop)
        return GLib.Variant(*typed) if typed else None

    def on_bus(conn, name):
        for xml, path in ((LOGIND_XML, "/org/freedesktop/login1"), (SESSION_XML, session), (USER_XML, user), (GDM_XML, gdm)):
            for info in Gio.DBusNodeInfo.new_for_xml(xml).interfaces:
                conn.register_object(path, info, on_call, on_get, None)

    Gio.bus_own_name(Gio.BusType.SYSTEM, "org.freedesktop.login1", Gio.BusNameOwnerFlags.NONE, on_bus, None,
                     lambda *_: sys.exit(1))
    Gio.bus_own_name(Gio.BusType.SYSTEM, "org.gnome.DisplayManager", Gio.BusNameOwnerFlags.NONE, None, None, None)
    GLib.MainLoop().run()


def set_locked(locked):
    """Asks logind for what `loginctl lock-session` and `unlock-session` ask; gnome-shell acts on it."""
    _, Gio, GLib = gio()
    flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
    Gio.DBusConnection.new_for_address_sync(SYSTEM_BUS, flags, None, None).call_sync(
        "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager",
        "LockSession" if locked else "UnlockSession", GLib.Variant("(s)", ("1",)), None,
        Gio.DBusCallFlags.NONE, 5000, None)


def run_input():
    """Holds a RemoteDesktop session so the seat has a keyboard, and types what arrives on the socket.

    Without it headless mutter has no keyboard: clients never get focus and cannot set the clipboard.
    """
    Gdk, Gio, GLib = gio()
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    desktop = "org.gnome.Mutter.RemoteDesktop"

    def call(path, iface, method, args=None, sig=None):
        variant = GLib.Variant(sig, args) if sig else None
        return bus.call_sync(desktop, path, iface, method, variant, None, Gio.DBusCallFlags.NONE, 5000, None)

    path = call("/org/gnome/Mutter/RemoteDesktop", desktop, "CreateSession").unpack()[0]
    iface = desktop + ".Session"
    call(path, iface, "Start")

    def tap(keyval):
        for pressed in (True, False):
            call(path, iface, "NotifyKeyboardKeysym", (keyval, pressed), "(ub)")

    def hold(keyval, pressed):
        call(path, iface, "NotifyKeyboardKeysym", (keyval, pressed), "(ub)")

    # The first event makes the seat advertise a keyboard.
    tap(Gdk.keyval_from_name("Shift_L"))
    server = socket.socket(socket.AF_UNIX)
    server.bind(INPUT_SOCKET)
    server.listen(4)
    print("ready", flush=True)
    while True:
        conn, _ = server.accept()
        for line in conn.makefile():
            verb, _, arg = line.rstrip("\n").partition(" ")
            if verb == "key":
                tap(Gdk.keyval_from_name(arg))
            elif verb == "down":
                hold(Gdk.keyval_from_name(arg), True)
            elif verb == "up":
                hold(Gdk.keyval_from_name(arg), False)
            elif verb == "type":
                for char in arg:
                    tap(Gdk.unicode_to_keyval(ord(char)))
            conn.sendall(b"ok\n")
        conn.close()


def run_mic(fifo, queue):
    """Plays each .raw file queued in `queue` into the PipeWire microphone's pipe, in real time, and prints
    `played NAME` once the file's last sample is in the pipe.

    Samples are 16 kHz mono signed 16-bit. The source reads the pipe only while an app captures, and drops what
    is written faster than it plays: the pipe is kept to one page and the clock restarts after every wait and
    whenever the feeder falls a chunk behind it (after idle time, or a stall), so it never catches up in a burst.
    """
    import fcntl

    rate, chunk_ms = 16000, 20
    chunk_bytes = rate * chunk_ms // 1000 * 2
    fd = None
    pending = b""
    playing = None
    start, tick = time.monotonic(), 0
    while True:
        if not pending:
            if playing:
                print("played", playing, flush=True)
                playing = None
            names = sorted(n for n in os.listdir(queue) if n.endswith(".raw"))
            if not names:
                time.sleep(chunk_ms / 1000)
                continue
            with open(os.path.join(queue, names[0]), "rb") as f:
                pending = f.read()
            os.unlink(os.path.join(queue, names[0]))
            playing = names[0]
        if time.monotonic() > start + (tick + 1) * chunk_ms / 1000:
            start, tick = time.monotonic(), 0
        try:
            if fd is None:
                fd = os.open(fifo, os.O_WRONLY | os.O_NONBLOCK)  # fails until an app captures
                fcntl.fcntl(fd, 1031, 4096)  # F_SETPIPE_SZ
            written = os.write(fd, pending[:chunk_bytes])
        except OSError as e:
            if fd is not None and e.errno != 11:  # not EAGAIN: the reader went away
                os.close(fd)
                fd = None
            time.sleep(chunk_ms / 1000)
            start, tick = time.monotonic(), 0
            continue
        pending = pending[written:]
        tick += 1
        time.sleep(max(0.0, start + tick * chunk_ms / 1000 - time.monotonic()))


def run_execd():
    """Runs each command line received on the exec socket in this process's (the compositor's) namespace.

    Portal clients must run through here: the bus can attribute a PID only to callers in the same PID
    namespace as the bus daemon, and xdg-desktop-portal refuses callers whose PID it cannot determine.
    Each connection gets its own thread, so a long-running command (the victim) does not block others.
    """
    import subprocess
    import threading

    def serve(conn):
        try:
            cmd = conn.makefile().readline().rstrip("\n")
            proc = subprocess.Popen(["bash", "-c", cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            for line in proc.stdout:
                conn.sendall(line)
            proc.wait()
            conn.sendall(("EXIT %d\n" % proc.returncode).encode())
        except OSError:
            pass
        finally:
            conn.close()

    try:
        os.unlink(EXEC_SOCKET)
    except OSError:
        pass
    server = socket.socket(socket.AF_UNIX)
    server.bind(EXEC_SOCKET)
    server.listen(8)
    print("ready", flush=True)
    while True:
        conn, _ = server.accept()
        threading.Thread(target=serve, args=(conn,), daemon=True).start()


def run_exec(sock, cmd):
    """Runs cmd in the compositor's sandbox through the run's exec socket; prints its output and exit line."""
    with socket.socket(socket.AF_UNIX) as s:
        s.connect(sock)
        s.sendall((cmd + "\n").encode())
        s.shutdown(socket.SHUT_WR)
        while True:
            data = s.recv(65536)
            if not data:
                break
            sys.stdout.write(data.decode(errors="replace"))
            sys.stdout.flush()


def shell_call(path, iface, method, args, sig):
    """Calls gnome-shell as the owner of allow-listed names; returns the unpacked reply."""
    _, Gio, GLib = gio()
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    owned = set()
    for name in SHELL_NAMES:
        Gio.bus_own_name_on_connection(bus, name, Gio.BusNameOwnerFlags.NONE,
                                       lambda *_a, name=name: owned.add(name), None)
    context = GLib.MainContext.default()
    while len(owned) < len(SHELL_NAMES):
        context.iteration(True)
    GLib.usleep(400000)  # the shell watches the names asynchronously
    variant = GLib.Variant(sig, args) if sig else None
    return bus.call_sync("org.gnome.Shell", path, iface, method, variant, None, Gio.DBusCallFlags.NONE, 5000,
                         None).unpack()


def windows():
    return shell_call("/org/gnome/Shell/Introspect", "org.gnome.Shell.Introspect", "GetWindows", None, None)[0]


def send_input(line):
    with socket.socket(socket.AF_UNIX) as s:
        s.connect(INPUT_SOCKET)
        s.sendall((line + "\n").encode())
        s.recv(8)


PORTAL = "org.freedesktop.portal.Desktop"
PORTAL_PATH = "/org/freedesktop/portal/desktop"
REMOTE_DESKTOP = "org.freedesktop.portal.RemoteDesktop"
REQUEST_IFACE = "org.freedesktop.portal.Request"
SESSION_IFACE = "org.freedesktop.portal.Session"


def run_portal_introspect():
    """The live read: RemoteDesktop's properties and methods as the run's session bus reports them."""
    _, Gio, GLib = gio()
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    props = bus.call_sync(PORTAL, PORTAL_PATH, "org.freedesktop.DBus.Properties", "GetAll",
                          GLib.Variant("(s)", (REMOTE_DESKTOP,)), GLib.VariantType("(a{sv})"),
                          Gio.DBusCallFlags.NONE, 5000, None).unpack()[0]
    xml = bus.call_sync(PORTAL, PORTAL_PATH, "org.freedesktop.DBus.Introspectable", "Introspect", None,
                        GLib.VariantType("(s)"), Gio.DBusCallFlags.NONE, 5000, None).unpack()[0]
    node = re.search(r"<interface name=\"%s\">.*?</interface>" % re.escape(REMOTE_DESKTOP), xml, re.S)
    methods = re.findall(r'<method name="(\w+)"', node.group(0)) if node else []
    print(json.dumps({"properties": props, "methods": methods}))


def portal_round(bus, Gio, GLib, method, args, sig, timeout=180):
    """One request/response round on org.freedesktop.portal.RemoteDesktop; returns (request path, response)."""
    loop = GLib.MainLoop()
    out = {}
    handle = [None]

    def on_response(_conn, _sender, path, _iface, _signal, params):
        if path == handle[0]:
            out["response"], out["results"] = params.unpack()
            loop.quit()

    sub = bus.signal_subscribe(PORTAL, REQUEST_IFACE, "Response", None, None, Gio.DBusSignalFlags.NONE,
                               on_response)
    handle[0] = bus.call_sync(PORTAL, PORTAL_PATH, REMOTE_DESKTOP, method, GLib.Variant(sig, args), None,
                              Gio.DBusCallFlags.NONE, 30000, None).unpack()[0]
    GLib.timeout_add_seconds(timeout, loop.quit)
    loop.run()
    bus.signal_unsubscribe(sub)
    return handle[0], out


def portal_key(bus, Gio, GLib, session, keycode, pressed):
    # NotifyKeyboardKeycode takes an evdev keycode (i) and a state (u): 1 press, 0 release.
    bus.call_sync(PORTAL, PORTAL_PATH, REMOTE_DESKTOP, "NotifyKeyboardKeycode",
                  GLib.Variant("(oa{sv}iu)", (session, {}, int(keycode), 1 if pressed else 0)), None,
                  Gio.DBusCallFlags.NONE, 5000, None)


def portal_paste(bus, Gio, GLib, session):
    """Ctrl+V as evdev keycodes: 29 is left Ctrl, 47 is V; press 1, release 0."""
    for keycode, pressed in ((29, True), (47, True), (47, False), (29, False)):
        portal_key(bus, Gio, GLib, session, keycode, pressed)
        GLib.usleep(80000)


def run_portal_flow(token):
    """The end-to-end RemoteDesktop keyboard flow against the real portal, over one client connection.

    A session dies with its client, so the whole scenario runs in one process: CreateSession ->
    SelectDevices(types=1 keyboard, persist_mode=2) -> Start (GNOME's permission dialog must be answered
    with rig input while this blocks) -> Ctrl+V via NotifyKeyboardKeycode -> Close -> NotifyKeyboardKeycode
    on the closed session -> a second session restored with the restore_token (no dialog) -> Ctrl+V again.
    Prints one JSON line per step.
    """
    _, Gio, GLib = gio()
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    step = 0

    def say(**kw):
        nonlocal step
        step += 1
        print(json.dumps({"step": step, **kw}), flush=True)

    h, out = portal_round(bus, Gio, GLib, "CreateSession", ({"session_handle_token": GLib.Variant("s", token)},),
                          "(a{sv})")
    say(method="CreateSession", request=h, **out)
    session = out["results"]["session_handle"]
    h, out = portal_round(bus, Gio, GLib, "SelectDevices",
                          (session, {"types": GLib.Variant("u", 1), "persist_mode": GLib.Variant("u", 2)}),
                          "(oa{sv})")
    say(method="SelectDevices", request=h, **out)
    h, out = portal_round(bus, Gio, GLib, "Start",
                          (session, "", {"handle_token": GLib.Variant("s", token + "start")}), "(osa{sv})")
    say(method="Start", request=h, **out)
    restore = out.get("results", {}).get("restore_token")
    try:
        portal_paste(bus, Gio, GLib, session)
        say(method="paste", session=session)
    except GLib.GError as e:
        say(method="paste", session=session, error=Gio.dbus_error_get_remote_error(e) or str(e))
    bus.call_sync(PORTAL, session, SESSION_IFACE, "Close", None, None, Gio.DBusCallFlags.NONE, 5000, None)
    say(method="Close")
    time.sleep(1)
    try:
        portal_key(bus, Gio, GLib, session, 47, True)
        say(method="key-on-closed-session", error=None)
    except GLib.GError as e:
        say(method="key-on-closed-session", error=Gio.dbus_error_get_remote_error(e) or str(e))
    h, out = portal_round(bus, Gio, GLib, "CreateSession", ({"session_handle_token": GLib.Variant("s", token + "2")},),
                          "(a{sv})")
    say(method="CreateSession2", request=h, **out)
    session2 = out["results"]["session_handle"]
    options = {"types": GLib.Variant("u", 1), "persist_mode": GLib.Variant("u", 2)}
    if restore:
        options["restore_token"] = GLib.Variant("s", restore)
    h, out = portal_round(bus, Gio, GLib, "SelectDevices", (session2, options), "(oa{sv})")
    say(method="SelectDevices2", request=h, restore_token=restore, **out)
    say(method="pause", note="watch for a dialog before Start2")
    time.sleep(3)
    h, out = portal_round(bus, Gio, GLib, "Start",
                          (session2, "", {"handle_token": GLib.Variant("s", token + "start2")}), "(osa{sv})")
    restore2 = out.get("results", {}).get("restore_token")
    say(method="Start2", request=h, restore_token=restore, restore_token2=restore2,
        token_changed=restore != restore2, **out)
    try:
        portal_paste(bus, Gio, GLib, session2)
        say(method="paste2", session=session2)
    except GLib.GError as e:
        say(method="paste2", session=session2, error=Gio.dbus_error_get_remote_error(e) or str(e))
    bus.call_sync(PORTAL, session2, SESSION_IFACE, "Close", None, None, Gio.DBusCallFlags.NONE, 5000, None)
    say(method="Close2")


def run_clip():
    """Prints the clipboard text through X11, which reads without taking focus (wl-paste does)."""
    os.environ["GDK_BACKEND"] = "x11"
    import gi

    gi.require_version("Gdk", "3.0")
    gi.require_version("Gtk", "3.0")
    from gi.repository import Gdk, GLib, Gtk

    result = []

    def done(_clipboard, text):
        result.append(text)
        Gtk.main_quit()

    Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).request_text(done)
    GLib.timeout_add_seconds(3, Gtk.main_quit)
    Gtk.main()
    if not result or result[0] is None:
        sys.exit("clip: the clipboard holds no text")
    sys.stdout.write(result[0])


def run_clip_set(text):
    """Replaces the clipboard text. store() hands it to the session clipboard manager."""
    os.environ["GDK_BACKEND"] = "x11"
    import gi

    gi.require_version("Gdk", "3.0")
    gi.require_version("Gtk", "3.0")
    from gi.repository import Gdk, GLib, Gtk

    clipboard = Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD)
    clipboard.set_text(text, -1)
    clipboard.store()
    GLib.timeout_add(200, Gtk.main_quit)
    Gtk.main()


def run_victim(log_path, x11):
    """A window that logs every focus change and writes its text buffer to victim.txt."""
    if x11:
        os.environ["GDK_BACKEND"] = "x11"
    import gi

    gi.require_version("Gtk", "3.0")
    from gi.repository import Gtk

    log = open(log_path, "a", buffering=1)
    buffer = open(os.path.join(os.path.dirname(log_path), "victim.txt"), "w", buffering=1)
    buffer.write("")

    def stamp(event):
        print("%.3f %s" % (time.time(), event), file=log)

    def changed(widget):
        buffer.seek(0)
        buffer.truncate()
        buffer.write(widget.get_text())
        buffer.flush()

    window = Gtk.Window(title="victim")
    window.set_default_size(600, 300)
    entry = Gtk.Entry()
    entry.connect("changed", changed)
    window.add(entry)
    window.connect("focus-in-event", lambda *_: stamp("focus-in"))
    window.connect("focus-out-event", lambda *_: stamp("focus-out"))
    window.connect("destroy", Gtk.main_quit)
    window.show_all()
    entry.grab_focus()
    stamp("mapped")
    Gtk.main()


def main(argv):
    verb = argv[1] if len(argv) > 1 else ""
    if verb == "logind":
        run_logind()
    elif verb == "input":
        run_input()
    elif verb == "execd":
        run_execd()
    elif verb == "exec" and len(argv) >= 4:
        run_exec(argv[2], shlex.join(argv[3:]))
    elif verb == "mic" and len(argv) == 4:
        run_mic(argv[2], argv[3])
    elif verb == "shot" and len(argv) == 3:
        print(shell_call("/org/gnome/Shell/Screenshot", "org.gnome.Shell.Screenshot", "Screenshot",
                         (False, False, argv[2]), "(bbs)"))
    elif verb == "shot-window" and len(argv) == 3:
        print(shell_call("/org/gnome/Shell/Screenshot", "org.gnome.Shell.Screenshot", "ScreenshotWindow",
                         (False, False, False, argv[2]), "(bbbs)"))
    elif verb == "windows":
        for w in windows().values():
            print("%s\t%s\t%sx%s\t%s" % ("focus" if w.get("has-focus") else "-", w.get("wm-class"), w.get("width"),
                                         w.get("height"), w.get("title")))
    elif verb == "focus":
        print(json.dumps([w.get("title") for w in windows().values() if w.get("has-focus")]))
    elif verb in ("key", "down", "up", "type") and len(argv) == 3:
        send_input("%s %s" % (verb, argv[2]))
    elif verb in ("lock", "unlock"):
        set_locked(verb == "lock")
    elif verb == "clip":
        run_clip()
    elif verb == "clip-set" and len(argv) >= 3:
        run_clip_set(" ".join(argv[2:]))
    elif verb in ("victim", "victim-x11") and len(argv) == 3:
        run_victim(argv[2], x11=verb == "victim-x11")
    elif verb == "portal-introspect":
        run_portal_introspect()
    elif verb == "portal-flow" and len(argv) == 3:
        run_portal_flow(argv[2])
    else:
        sys.exit("usage: thalvi-gnome-rig.py logind|input|execd|exec SOCKET CMD...|mic FIFO QUEUE|shot FILE|shot-window FILE|windows|focus|key NAME|down NAME|up NAME|type TEXT|clip|clip-set TEXT|victim LOG|victim-x11 LOG|portal-introspect|portal-flow TOKEN")


main(sys.argv)
