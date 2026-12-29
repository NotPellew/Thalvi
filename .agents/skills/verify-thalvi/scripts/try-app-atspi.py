#!/usr/bin/python3
# AT-SPI controls of the Thalvi Settings window inside a verify rig sandbox; used by try-app.

import os
import socket
import subprocess
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

SKIP_APPS = {"gnome-shell", "kwin", "mutter-x11-frames", "ibus-extension-gtk3"}
CHECKABLE_ROLES = {"toggle button", "check box", "switch", "radio button"}
TEXT_ROLES = {"entry", "password text", "spin button"}
KINDS = {
    "toggle button": "switch",
    "check box": "switch",
    "switch": "switch",
    "radio button": "radio",
    "push button": "button",
    "button": "button",
    "entry": "text field",
    "password text": "text field",
    "text": "text field",
    "spin button": "number field",
    "combo box": "drop-down",
    "slider": "slider",
    "link": "link",
}


def state_names(acc):
    try:
        return {s.value_nick for s in acc.get_state_set().get_states()}
    except Exception:
        return set()


def is_defunct(acc):
    return "defunct" in state_names(acc)


def role(acc):
    try:
        return (acc.get_role_name() or "").lower()
    except Exception:
        return ""


def name(acc):
    try:
        return (acc.get_name() or "").strip()
    except Exception:
        return ""


def children(acc, limit=400):
    try:
        count = min(acc.get_child_count(), limit)
    except Exception:
        return []
    result = []
    for index in range(count):
        try:
            child = acc.get_child_at_index(index)
        except Exception:
            continue
        if child is not None:
            result.append(child)
    return result


def walk(acc, depth=0):
    if depth > 40 or is_defunct(acc):
        return
    yield acc
    for child in children(acc):
        yield from walk(child, depth + 1)


def find_settings_app():
    desktop = Atspi.get_desktop(0)
    for app in children(desktop):
        if is_defunct(app) or name(app) in SKIP_APPS:
            continue
        try:
            tree = list(walk(app))
        except Exception:
            continue
        has_settings = False
        has_search = False
        for node in tree:
            if role(node) in ("frame", "document web") and name(node) == "Thalvi settings":
                has_settings = True
            if role(node) == "entry" and name(node).casefold() == "search settings":
                has_search = True
        if has_settings and has_search:
            return app
    return None


def text_value(acc):
    try:
        if acc.get_text_iface() is not None:
            count = Atspi.Text.get_character_count(acc)
            return Atspi.Text.get_text(acc, 0, count) if count > 0 else ""
    except Exception:
        pass
    try:
        if acc.get_value_iface() is not None:
            return str(Atspi.Value.get_current_value(acc))
    except Exception:
        pass
    return None



OPTION_ROLES = {"table cell", "menu item", "list item", "option", "tree item"}


def option_nodes(combo):
    result = []
    for node in walk(combo):
        if role(node) not in OPTION_ROLES:
            continue
        states = state_names(node)
        parent = None
        try:
            parent = node.get_parent()
        except Exception:
            pass
        parent_role = role(parent) if parent is not None else ""
        if "transient" in states or parent_role in ("tree table", "menu", "list box"):
            result.append(node)
    return result


def inside_combo(node):
    try:
        parent = node.get_parent()
    except Exception:
        return False
    while parent is not None:
        if role(parent) == "combo box":
            return True
        try:
            parent = parent.get_parent()
        except Exception:
            return False
    return False


def popup_option_nodes(app):
    result = []
    for node in walk(app):
        if role(node) not in OPTION_ROLES:
            continue
        if inside_combo(node):
            continue
        states = state_names(node)
        parent = None
        try:
            parent = node.get_parent()
        except Exception:
            pass
        parent_role = role(parent) if parent is not None else ""
        if "transient" in states or parent_role in ("tree table", "menu", "list box"):
            result.append(node)
    return result


def selected_option(nodes):
    for node in nodes:
        states = state_names(node)
        if "selected" in states or "checked" in states:
            return name(node)
    return None


def close_combo_popup():
    runtime = os.environ.get("XDG_RUNTIME_DIR", "/run/user/%d" % os.getuid())
    input_socket = os.path.join(runtime, "rig-input.sock")
    if os.path.exists(input_socket):
        try:
            with socket.socket(socket.AF_UNIX) as sock:
                sock.connect(input_socket)
                sock.sendall(b"key Escape\n")
                sock.recv(8)
            time.sleep(0.06)
            return
        except Exception:
            pass
    try:
        subprocess.run(["wtype", "-k", "Escape"], timeout=5,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except Exception:
        pass


def find_combo(app, control_name):
    wanted = control_name.strip().casefold()
    for node in walk(app):
        if role(node) == "combo box" and name(node).casefold() == wanted:
            return node
    return None


def scoped_options_ready(nodes):
    for node in nodes:
        if "transient" in state_names(node):
            return True
        try:
            parent_role = role(node.get_parent())
        except Exception:
            parent_role = ""
        if parent_role != "menu":
            return True
    return False


def live_option_nodes(app, combo):
    popup = popup_option_nodes(app)
    if popup:
        return popup
    return option_nodes(combo)


def wait_options(app, combo, seconds, need_selected=False, opened=False):
    deadline = time.monotonic() + seconds
    while True:
        popup = popup_option_nodes(app)
        if popup and (not need_selected or selected_option(popup) is not None):
            return popup
        scoped = option_nodes(combo)
        if scoped and (not opened or scoped_options_ready(scoped)) and (
            not need_selected or selected_option(scoped) is not None
        ):
            return scoped
        if time.monotonic() >= deadline:
            return popup or scoped
        time.sleep(0.08)


def combo_value(app, combo):
    nodes = option_nodes(combo)
    value = selected_option(nodes) if nodes else None
    if value:
        return value
    popup = popup_option_nodes(app)
    if popup:
        value = selected_option(popup)
        if value:
            return value
    try:
        if not Atspi.Action.do_action(combo, 0):
            return "value not exposed"
    except Exception:
        return "value not exposed"
    nodes = wait_options(app, combo, 1.0, need_selected=True, opened=True)
    value = selected_option(nodes)
    close_combo_popup()
    time.sleep(0.08)
    return value or "value not exposed"


def choose_option(app, combo, control_name, option_text):
    opened = False
    nodes = popup_option_nodes(app)
    if not nodes:
        try:
            if not Atspi.Action.do_action(combo, 0):
                print(f'could not open drop-down "{control_name}"', file=sys.stderr)
                return 1
        except Exception as error:
            print(f'could not open drop-down "{control_name}": {error}', file=sys.stderr)
            return 1
        opened = True
        nodes = wait_options(app, combo, 1.0, opened=True)
    if not nodes:
        if opened:
            close_combo_popup()
        print(f'could not read the options of drop-down "{control_name}"', file=sys.stderr)
        return 1
    names = [name(node) for node in nodes]
    wanted = option_text.strip().casefold()
    matches = [node for node in nodes if name(node).casefold() == wanted]
    if not matches:
        if opened:
            close_combo_popup()
            time.sleep(0.08)
        print(f'no option "{option_text}" in drop-down "{control_name}". Options: {", ".join(names)}', file=sys.stderr)
        return 1
    target = matches[0]
    try:
        actions = []
        for index in range(target.get_n_actions()):
            try:
                actions.append((index, target.get_action_name(index)))
            except Exception:
                pass
        chosen = None
        for index, label in actions:
            if (label or "").strip().lower() in ("activate", "click", "press", "select"):
                chosen = index
                break
        if chosen is None and actions:
            chosen = actions[0][0]
        if chosen is not None:
            Atspi.Action.do_action(target, chosen)
        else:
            parent = target.get_parent()
            index = None
            if parent is not None:
                for child_index in range(parent.get_child_count()):
                    child = parent.get_child_at_index(child_index)
                    if child is not None and name(child) == name(target):
                        index = child_index
                        break
            if parent is None or index is None or not Atspi.Selection.select_child(parent, index):
                print(f'could not select option "{option_text}" in drop-down "{control_name}"', file=sys.stderr)
                if opened:
                    close_combo_popup()
                return 1
    except Exception as error:
        print(f'selecting option "{option_text}" failed: {error}', file=sys.stderr)
        if opened:
            close_combo_popup()
        return 1
    time.sleep(0.12)
    if popup_option_nodes(app):
        close_combo_popup()
        time.sleep(0.08)
    deadline = time.monotonic() + 3.0
    confirmed = False
    while time.monotonic() < deadline:
        current = find_combo(app, control_name) or combo
        value = combo_value(app, current)
        if value.casefold() == option_text.casefold():
            confirmed = True
            break
        time.sleep(0.12)
    if not confirmed:
        print(f'the drop-down "{control_name}" did not become "{option_text}"', file=sys.stderr)
        return 1
    return 0


def describe(acc):
    kind_role = role(acc)
    if kind_role not in KINDS:
        return None
    if kind_role == "text" and "editable" not in state_names(acc):
        return None
    text = name(acc)
    if not text:
        return None
    states = state_names(acc)
    if kind_role in CHECKABLE_ROLES or "checkable" in states:
        kind = "switch" if kind_role in ("toggle button", "check box", "switch") else KINDS[kind_role]
        value = "on" if "checked" in states else "off"
    elif kind_role == "combo box":
        kind = "drop-down"
        value = "value not exposed"
    elif kind_role in TEXT_ROLES or kind_role == "text":
        kind = "text field" if kind_role != "spin button" else "number field"
        found = text_value(acc)
        value = "(empty)" if found in (None, "") else str(found).replace("\n", "\\n")
    elif kind_role == "slider":
        kind = "slider"
        found = text_value(acc)
        value = "" if found is None else str(found)
    else:
        kind = KINDS[kind_role]
        value = ""
    return {"acc": acc, "kind": kind, "name": text, "value": value, "role": kind_role}


def controls(read_combo=False):
    app = find_settings_app()
    if app is None:
        return []
    found = []
    combos = []
    for node in walk(app):
        info = describe(node)
        if info is not None:
            if read_combo and info["kind"] == "drop-down":
                combos.append((info, node))
            found.append(info)
    for info, node in combos:
        current = find_combo(app, info["name"]) or node
        info["value"] = combo_value(app, current)
    return found


def snapshot(entries):
    return tuple((e["kind"], e["name"], e["value"], e["role"]) for e in entries)


def current_snapshot():
    try:
        return snapshot(controls())
    except Exception:
        return ()


def names_of(entries):
    seen = []
    for entry in entries:
        label = f'{entry["kind"]} "{entry["name"]}"'
        if label not in seen:
            seen.append(label)
    return ", ".join(seen)


def find_named(entries, wanted):
    wanted = wanted.strip().casefold()
    return [entry for entry in entries if entry["name"].casefold() == wanted]


def wait_stable(before, seconds):
    deadline = time.monotonic() + seconds
    last = current_snapshot()
    stable = 1
    while time.monotonic() < deadline:
        time.sleep(0.12)
        now = current_snapshot()
        if now == last:
            stable += 1
            if now != before and stable >= 2:
                return True
        else:
            last = now
            stable = 1
    return last != before


def find_one(entries, wanted):
    matches = find_named(entries, wanted)
    if not matches:
        print(f'no control named "{wanted}". Controls: {names_of(entries)}', file=sys.stderr)
        return None
    if len(matches) > 1:
        labels = ", ".join(f'{m["kind"]} "{m["name"]}"' for m in matches)
        print(f'several controls match "{wanted}": {labels}. Controls: {names_of(entries)}', file=sys.stderr)
        return None
    return matches[0]


def cmd_look():
    entries = controls(True)
    if not entries:
        return 1
    for entry in entries:
        line = f'{entry["kind"]:<11} {entry["name"]}'
        if entry["value"]:
            line += f'  {entry["value"]}'
        print(line)
    return 0


def cmd_press(wanted):
    entries = controls()
    if not entries:
        print("the Settings window has no controls on the accessibility bus", file=sys.stderr)
        return 1
    match = find_one(entries, wanted)
    if match is None:
        return 1
    acc = match["acc"]
    try:
        count = acc.get_n_actions()
    except Exception:
        count = 0
    if count < 1:
        print(f'"{wanted}" has no action to press', file=sys.stderr)
        return 1
    before = snapshot(entries)
    try:
        acted = Atspi.Action.do_action(acc, 0)
    except Exception as error:
        print(f'pressing "{wanted}" failed: {error}', file=sys.stderr)
        return 1
    if not acted:
        print(f'pressing "{wanted}" was refused', file=sys.stderr)
        return 1
    wait_stable(before, 3.0)
    print(f"pressed: {wanted}")
    return 0


def cmd_focus(wanted):
    entries = controls()
    if not entries:
        print("the Settings window has no controls on the accessibility bus", file=sys.stderr)
        return 1
    match = find_one(entries, wanted)
    if match is None:
        return 1
    acc = match["acc"]
    focused = False
    try:
        if acc.get_component_iface() is not None:
            focused = bool(Atspi.Component.grab_focus(acc))
    except Exception:
        focused = False
    if not focused:
        print(f'could not focus "{wanted}"', file=sys.stderr)
        return 1
    print(match["kind"])
    return 0


def cmd_wait_value(wanted, expected, seconds):
    deadline = time.monotonic() + float(seconds)
    actual = None
    while time.monotonic() < deadline:
        entries = controls()
        matches = find_named(entries, wanted)
        if len(matches) == 1:
            actual = matches[0]["value"]
            if actual == expected:
                print(f"value: {actual}")
                return 0
        time.sleep(0.15)
    print(f'"{wanted}" is {actual!r}, not {expected!r}', file=sys.stderr)
    return 1


def cmd_choose(wanted, option_text):
    app = find_settings_app()
    if app is None:
        print("the Settings window has no controls on the accessibility bus", file=sys.stderr)
        return 1
    entries = controls()
    match = find_one(entries, wanted)
    if match is None:
        return 1
    if match["kind"] != "drop-down":
        print(f'"{wanted}" is a {match["kind"]}, not a drop-down', file=sys.stderr)
        return 1
    return choose_option(app, match["acc"], wanted, option_text)


def main(argv):
    if len(argv) < 2:
        print("usage: try-app-atspi.py look|press NAME|focus NAME|choose NAME OPTION|wait-value NAME TEXT SECONDS", file=sys.stderr)
        return 2
    try:
        command = argv[1]
        if command == "look":
            return cmd_look()
        if command == "press" and len(argv) == 3:
            return cmd_press(argv[2])
        if command == "focus" and len(argv) == 3:
            return cmd_focus(argv[2])
        if command == "choose" and len(argv) == 4:
            return cmd_choose(argv[2], argv[3])
        if command == "wait-value" and len(argv) == 5:
            return cmd_wait_value(argv[2], argv[3], argv[4])
    except Exception as error:
        print(f"accessibility control failed: {error}", file=sys.stderr)
        return 1
    print("usage: try-app-atspi.py look|press NAME|focus NAME|choose NAME OPTION|wait-value NAME TEXT SECONDS", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
