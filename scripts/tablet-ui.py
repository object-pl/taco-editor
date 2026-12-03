#!/usr/bin/env python3
"""Drives the Taco app on the tablet through Android's accessibility tree (uiautomator), for
scripts/internet-check.sh. The release build has no automation endpoint; the app exposes its UI to
accessibility services, so every control has a label and a box.

    tablet-ui.py dump                 list the labelled nodes with their boxes
    tablet-ui.py tap LABEL [last]     tap the centre of the first (or last) node whose label contains LABEL
    tablet-ui.py has LABEL            exit 0 when such a node exists
    tablet-ui.py text LABEL           print the labels that contain LABEL
    tablet-ui.py wait LABEL SECONDS   exit 0 when such a node appears within SECONDS

Every adb call runs under `flock $TABLET_LOCK` (default ~/tablet.lock). Only the screen is touched.
"""
import os
import re
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

LOCK = os.environ.get("TABLET_LOCK", os.path.expanduser("~/tablet.lock"))


def adb(*args):
    r = subprocess.run(["flock", "-w", "300", LOCK, "adb", *args], capture_output=True)
    return r.stdout.decode("utf8", "replace")


def nodes():
    text = adb("exec-out", "uiautomator", "dump", "/dev/tty")
    start, end = text.find("<?xml"), text.rfind("</hierarchy>")
    if start < 0 or end < 0:
        return []
    root = ET.fromstring(text[start : end + len("</hierarchy>")])
    found = []
    for n in root.iter("node"):
        label = n.get("content-desc") or n.get("text") or ""
        m = re.match(r"\[(\d+),(\d+)\]\[(\d+),(\d+)\]", n.get("bounds", ""))
        if label and m:
            box = tuple(int(v) for v in m.groups())
            if box[2] > box[0] and box[3] > box[1]:
                found.append((label, box))
    return found


def find(want):
    want = want.lower()
    return [(label, box) for label, box in nodes() if want in label.lower()]


def main(argv):
    cmd = argv[1]
    if cmd == "dump":
        for label, box in nodes():
            print(box, repr(label[:120]))
    elif cmd == "tap":
        hits = find(argv[2])
        if not hits:
            print("no node", argv[2], file=sys.stderr)
            return 1
        label, box = hits[-1] if len(argv) > 3 and argv[3] == "last" else hits[0]
        x, y = (box[0] + box[2]) // 2, (box[1] + box[3]) // 2
        adb("shell", "input", "tap", str(x), str(y))
        print("tapped", repr(label[:60]), x, y)
    elif cmd == "has":
        return 0 if find(argv[2]) else 1
    elif cmd == "text":
        for label, _ in find(argv[2]):
            print(label)
    elif cmd == "wait":
        end = time.time() + float(argv[3])
        while time.time() < end:
            if find(argv[2]):
                return 0
            time.sleep(1)
        return 1
    else:
        print(__doc__)
        return 2
    return 0


sys.exit(main(sys.argv))
