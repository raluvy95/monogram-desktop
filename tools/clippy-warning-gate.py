#!/usr/bin/env python3
"""Fail when cargo clippy adds warnings beyond the checked-in baseline."""

import argparse
import json
import subprocess
import sys
from collections import Counter
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
BASELINE = ROOT / "tools" / "clippy-warning-baseline.json"


def warning_counts(lines):
    counts = Counter()
    for line in lines:
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get("reason") != "compiler-message":
            continue
        message = event.get("message", {})
        if message.get("level") != "warning":
            continue
        target = event.get("target", {}).get("name", "<unknown>")
        code = (message.get("code") or {}).get("code", "rustc")
        primary = next(
            (span for span in message.get("spans", []) if span.get("is_primary")),
            {},
        )
        file_name = primary.get("file_name", "<unknown>")
        key = " | ".join(
            (target, code, file_name, message.get("message", "<unknown warning>"))
        )
        counts[key] += 1
    return dict(sorted(counts.items()))


def new_warnings(baseline, current):
    return {
        key: count - baseline.get(key, 0)
        for key, count in current.items()
        if count > baseline.get(key, 0)
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--update-baseline",
        action="store_true",
        help="replace the reviewed warning baseline with the current Clippy output",
    )
    args = parser.parse_args()

    result = subprocess.run(
        ["cargo", "clippy", "--all-targets", "--message-format=json"],
        cwd=ROOT,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    if result.returncode:
        sys.stderr.write(result.stderr)
        for line in result.stdout.splitlines():
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            message = event.get("message", {})
            if (
                event.get("reason") == "compiler-message"
                and message.get("level") == "error"
            ):
                sys.stderr.write(message.get("rendered") or message.get("message", "") + "\n")
        return result.returncode

    current = warning_counts(result.stdout.splitlines())
    if args.update_baseline:
        BASELINE.write_text(json.dumps(current, indent=2) + "\n")
        print(f"Updated Clippy baseline: {sum(current.values())} warnings")
        return 0

    try:
        baseline = json.loads(BASELINE.read_text())
    except (OSError, json.JSONDecodeError) as error:
        print(f"Cannot read Clippy warning baseline {BASELINE}: {error}", file=sys.stderr)
        return 2

    additions = new_warnings(baseline, current)
    if additions:
        print("Clippy warning baseline exceeded:", file=sys.stderr)
        for key, count in additions.items():
            print(f"  +{count}: {key}", file=sys.stderr)
        print(
            "Fix the warnings, or review and refresh the baseline with "
            "`python3 tools/clippy-warning-gate.py --update-baseline`.",
            file=sys.stderr,
        )
        return 1

    print(
        f"Clippy passed: {sum(current.values())} warnings "
        f"(baseline allows {sum(baseline.values())})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
