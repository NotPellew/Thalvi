#!/usr/bin/env python3
"""Runs the installed app's commands in real Windows terminals, as a user types them.

Usage: terminal.py EXE APP_PID OUT_DIR, with EXE running normally as APP_PID.
"""

import csv
import ctypes
import msvcrt
import os
import re
import subprocess
import sys
import time
from ctypes import wintypes
from pathlib import Path
from threading import Thread

CTRL_C = "\x03"
CREATE_NO_WINDOW = 0x08000000
ERROR_INVALID_HANDLE = 6
EXTENDED_STARTUPINFO_PRESENT = 0x80000
PSEUDOCONSOLE_ATTRIBUTE = 0x20016
STARTF_USESTDHANDLES = 0x100
# How to start each shell, what goes before a quoted program, how output goes to a file, and a command that
# prints 42. PowerShell doesn't wait for a GUI program with `>`, so its file would stay empty.
SHELLS = {
    "cmd": ("cmd.exe /d", "", ">", "set /a 6*7"),
    "powershell": ("powershell.exe -NoLogo -NoProfile", "& ", "| Out-File", "6*7"),
}
# Wide enough for a whole `state` reply, so no line break splits it.
SCREEN = (2000, 40)

kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)


class Coord(ctypes.Structure):
    _fields_ = [("x", ctypes.c_short), ("y", ctypes.c_short)]


class StartupInfo(ctypes.Structure):
    _fields_ = [
        ("size", wintypes.DWORD),
        ("names", wintypes.LPWSTR * 3),
        ("layout", wintypes.DWORD * 7),
        ("flags", wintypes.DWORD),
        ("show", wintypes.WORD),
        ("reserved_size", wintypes.WORD),
        ("reserved", ctypes.c_void_p),
        ("handles", wintypes.HANDLE * 3),
        ("attributes", ctypes.c_void_p),
    ]


class ProcessInfo(ctypes.Structure):
    _fields_ = [
        ("process", wintypes.HANDLE),
        ("thread", wintypes.HANDLE),
        ("pid", wintypes.DWORD),
        ("tid", wintypes.DWORD),
    ]


kernel32.CreatePseudoConsole.argtypes = [
    Coord, wintypes.HANDLE, wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(ctypes.c_void_p),
]
kernel32.UpdateProcThreadAttribute.argtypes = [
    ctypes.c_void_p, wintypes.DWORD, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_void_p,
]
kernel32.ClosePseudoConsole.argtypes = [ctypes.c_void_p]
kernel32.ClosePseudoConsole.restype = None


def check(ok):
    if not ok:
        raise ctypes.WinError(ctypes.get_last_error())


class Terminal:
    """A shell in a pseudoconsole, which is what Windows Terminal gives it."""

    def __init__(self, command):
        input_read, self.keys = os.pipe()
        self.drawn, output_write = os.pipe()
        self.output = b""
        self.console = ctypes.c_void_p()
        result = kernel32.CreatePseudoConsole(
            Coord(*SCREEN), msvcrt.get_osfhandle(input_read), msvcrt.get_osfhandle(output_write), 0,
            ctypes.byref(self.console),
        )
        if result != 0:
            raise ctypes.WinError(result)
        os.close(input_read)
        os.close(output_write)
        size = ctypes.c_size_t()
        kernel32.InitializeProcThreadAttributeList(None, 1, 0, ctypes.byref(size))
        attributes = ctypes.create_string_buffer(size.value)
        check(kernel32.InitializeProcThreadAttributeList(attributes, 1, 0, ctypes.byref(size)))
        check(kernel32.UpdateProcThreadAttribute(
            attributes, 0, PSEUDOCONSOLE_ATTRIBUTE, self.console, ctypes.sizeof(self.console), None, None,
        ))
        startup = StartupInfo(
            size=ctypes.sizeof(StartupInfo), flags=STARTF_USESTDHANDLES, attributes=ctypes.addressof(attributes),
        )
        self.shell = ProcessInfo()
        check(kernel32.CreateProcessW(
            None, ctypes.create_unicode_buffer(command), None, None, False, EXTENDED_STARTUPINFO_PRESENT, None, None,
            ctypes.byref(startup), ctypes.byref(self.shell),
        ))
        Thread(target=self._read, daemon=True).start()

    def _read(self):
        while True:
            try:
                data = os.read(self.drawn, 65536)
            except OSError:
                return
            if not data:
                return
            self.output += data

    def type(self, text):
        os.write(self.keys, text.encode())

    def text(self):
        """Everything drawn so far, without escape sequences."""
        text = self.output.decode("utf-8", "replace")
        return re.sub(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]", "", text)

    def close(self):
        kernel32.ClosePseudoConsole(self.console)


def wait_until(done, what, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if done():
            return
        time.sleep(0.1)
    raise AssertionError(f"timed out waiting for {what}")


def running(exe):
    listed = subprocess.run(
        ["tasklist", "/fi", f"imagename eq {exe.name}", "/fo", "csv", "/nh"],
        capture_output=True, text=True, check=True, creationflags=CREATE_NO_WINDOW,
    ).stdout
    return {int(row[1]) for row in csv.reader(listed.splitlines()) if len(row) > 1}


def check_shell(exe, name, out):
    command, call, to_file, sum_up = SHELLS[name]
    before = running(exe)
    terminal = Terminal(command)
    try:
        wait_until(lambda: ">" in terminal.text(), f"the {name} prompt")
        terminal.type(f'{call}"{exe}" state\r')
        wait_until(lambda: '"ok":true' in terminal.text(), f"{name} to show the state")
        file = out / f"terminal-{name}-state.json"
        terminal.type(f'{call}"{exe}" state {to_file} "{file}"\r')
        # Windows PowerShell writes UTF-16.
        wait_until(
            lambda: file.exists() and b'"ok":true' in file.read_bytes().replace(b"\0", b""),
            f"{name} to write the state to a file",
        )
        wait_until(lambda: running(exe) == before, "the commands to end")

        terminal.type(f'{call}"{exe}" watch\r')
        wait_until(lambda: "Next recognizer:" in terminal.text(), f"{name} to show the watch view")
        assert running(exe) - before, "watch ended by itself"
        # The prompt, which is back while watch runs, has set the terminal up for itself by now.
        time.sleep(2)
        terminal.type(CTRL_C)
        wait_until(lambda: running(exe) == before, f"Ctrl+C to end watch in {name}", 10)
        seen = len(terminal.text())
        terminal.type(f"{sum_up}\r")
        wait_until(lambda: "42" in terminal.text()[seen:], f"{name} to run a command after watch")
        hidden, shown = (terminal.output.rfind(code) for code in (b"\x1b[?25l", b"\x1b[?25h"))
        assert hidden <= shown, f"{name} has no cursor after watch"
        print(f"{name}: state and watch showed on screen, a redirect kept its output, and Ctrl+C ended watch.")
    finally:
        (out / f"terminal-{name}.txt").write_text(terminal.text(), encoding="utf-8")
        for pid in running(exe) - before:
            subprocess.run(["taskkill", "/f", "/pid", str(pid)], check=False)
        terminal.close()


def check_no_terminal(exe):
    watch = subprocess.Popen([exe, "watch"])
    try:
        code = watch.wait(10)
    except subprocess.TimeoutExpired:
        watch.kill()
        raise AssertionError("watch runs unseen without a terminal") from None
    assert code == 1, f"watch without a terminal exited with {code}"
    print("Without a terminal, watch exited with 1.")


def check_no_console(pid):
    """The app has no console, so no console window either."""
    attached = kernel32.AttachConsole(pid)
    error = ctypes.get_last_error()
    assert not attached, "the app opened a console"
    assert error == ERROR_INVALID_HANDLE, f"could not ask for the app's console: {ctypes.WinError(error)}"
    print("The running app has no console.")


def main():
    exe, pid, out = Path(sys.argv[1]).resolve(), int(sys.argv[2]), Path(sys.argv[3]).resolve()
    # A CI runner can start its steps with Ctrl+C ignored, which children inherit.
    check(kernel32.SetConsoleCtrlHandler(None, False))
    for name in SHELLS:
        check_shell(exe, name, out)
    # Children would attach to this script's own console, and a process can only attach to one.
    kernel32.FreeConsole()
    check_no_terminal(exe)
    check_no_console(pid)


if __name__ == "__main__":
    main()
