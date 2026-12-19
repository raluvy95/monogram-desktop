#!/usr/bin/env python3
"""Test-only Wayland command adapter; supports the input vocabulary used by our GTK tests.

Window IDs are KWin UUIDs, not XIDs. All events go through the private compositor.
Unknown commands/options fail rather than silently reducing acceptance coverage.
"""
import os
import re
import socket
import sys
import time


def request(command):
    path = os.environ.get("MONOGRAM_HEADLESS_INPUT_SOCKET")
    if not path:
        raise RuntimeError("Run input tests through tools/headless-gtk-test.sh (KWin backend)")
    if os.environ.get("MONOGRAM_INPUT_TRACE"):
        print(f"Wayland input: {command}", file=sys.stderr)
    with socket.socket(socket.AF_UNIX) as connection:
        connection.settimeout(8)
        connection.connect(path)
        connection.sendall((command + "\n").encode())
        with connection.makefile("r") as response:
            status = response.readline().rstrip()
            if status != "OK":
                raise RuntimeError(status or "Wayland input service disconnected")
            payload = response.read()
            if command == "list" and os.environ.get("MONOGRAM_INPUT_TRACE"):
                print(payload, file=sys.stderr, end="")
            return payload


def windows():
    return [line.split("\t", 5) for line in request("list").splitlines()]


def window(wid):
    for row in windows():
        if row[0] == wid:
            return row
    raise RuntimeError(f"Window no longer exists: {wid}")


ALIASES = {"ctrl": "Control_L", "Control": "Control_L", "shift": "Shift_L",
           "alt": "Alt_L", "super": "Super_L"}
MODIFIERS = ("Control_L", "Control_R", "Shift_L", "Shift_R", "Alt_L", "Alt_R", "Super_L", "Super_R")
COMMANDS = {"search", "windowfocus", "windowactivate", "mousemove", "mousemove_relative",
            "click", "mousedown", "mouseup", "key", "keydown", "keyup", "sleep"}


def key(name, state):
    name = ALIASES.get(name, name)
    if not re.fullmatch(r"[a-zA-Z0-9_]+", name):
        raise ValueError(f"Unsupported keysym: {name}")
    request(f"key {name} {state}")


def button(number, state):
    number = int(number)
    if number in (4, 5, 6, 7):
        if state:
            request(f"axis {int(number >= 6)} {-15 if number in (4, 6) else 15}")
    else:
        codes = {1: 272, 2: 274, 3: 273, 8: 275, 9: 276}
        request(f"button {codes[number]} {state}")


def focus(wid, synchronous):
    request(f"focus {wid}")
    if synchronous:
        deadline = time.monotonic() + 5
        while not int(window(wid)[4]) & 1:
            if time.monotonic() >= deadline:
                raise RuntimeError("Window did not receive keyboard focus")
            time.sleep(0.01)


def main(args):
    selected = []
    while args:
        command = args.pop(0)
        if command not in COMMANDS:
            raise ValueError(f"Unsupported input command: {command}")
        options = {}
        while args and args[0].startswith("--"):
            option = args.pop(0)
            if option in ("--sync", "--onlyvisible", "--all", "--name", "--clearmodifiers"):
                options[option] = True
            elif option in ("--window", "--pid", "--repeat", "--delay"):
                options[option] = args.pop(0)
            else:
                raise ValueError(f"Unsupported {command} option: {option}")
        if command == "search":
            pattern = re.compile(args.pop(0))
            deadline = time.monotonic() + 8
            while True:
                selected = [w[0] for w in windows()
                            if pattern.search(w[5]) and ("--pid" not in options or w[1] == options["--pid"])]
                if selected:
                    break
                if time.monotonic() >= deadline:
                    raise RuntimeError(f"No mapped Wayland window matches {pattern.pattern!r}")
                time.sleep(0.05)
            if not args:
                print("\n".join(selected))
        elif command in ("windowfocus", "windowactivate"):
            wid = args.pop(0) if args and args[0] not in COMMANDS else "%@"
            for value in selected if wid == "%@" else [wid]:
                focus(value, "--sync" in options)
            if wid == "%@" and not selected:
                raise ValueError("No window selected")
        elif command in ("mousemove", "mousemove_relative"):
            x, y = float(args.pop(0)), float(args.pop(0))
            if "--window" in options:
                wid = options["--window"]
                row = window(selected[0] if wid == "%@" else wid)
                x += int(row[2])
                y += int(row[3])
            request(f"{'move' if command == 'mousemove' else 'relative'} {x} {y}")
        elif command in ("click", "mousedown", "mouseup"):
            number = args.pop(0)
            repeat = int(options.get("--repeat", 1))
            if not 1 <= repeat <= 100:
                raise ValueError("Invalid click repeat count")
            for i in range(repeat):
                button(number, int(command != "mouseup"))
                if command == "click":
                    time.sleep(0.015)
                    button(number, 0)
                if i + 1 < repeat:
                    time.sleep(float(options.get("--delay", 100)) / 1000)
        elif command in ("key", "keydown", "keyup"):
            if "--window" in options:
                focus(options["--window"], True)
            if "--clearmodifiers" in options:
                for modifier in MODIFIERS:
                    key(modifier, 0)
            count = 0
            while args and args[0] not in COMMANDS:
                combo = args.pop(0).split("+")
                if command == "key":
                    for part in combo:
                        key(part, 1)
                    time.sleep(0.015)
                    for part in reversed(combo):
                        key(part, 0)
                else:
                    for part in combo:
                        key(part, int(command == "keydown"))
                count += 1
                time.sleep(float(options.get("--delay", 12)) / 1000)
            if not count:
                raise ValueError("Missing key")
        elif command == "sleep":
            seconds = float(args.pop(0))
            if not 0 <= seconds <= 10:
                raise ValueError("Invalid sleep duration")
            time.sleep(seconds)


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (OSError, ValueError, RuntimeError, IndexError, KeyError) as error:
        print(f"native-input: {error}", file=sys.stderr)
        sys.exit(1)
