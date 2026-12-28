#!/usr/bin/env python3
"""Resolves the backtrace of a crash report with the symbols of its release.

Usage: symbolize.py <strata-crash-….json> <strata-<version>-windows-x64.debug[.gz]>

The report gives each return address as an offset from where strata.exe was
loaded; the symbols are of the same link, so the offset is the same there.
Needs objdump and addr2line for Windows programs (gcc-mingw-w64-x86-64).
"""

import gzip
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

PREFIX = "x86_64-w64-mingw32-"


def run(*args):
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


def resolve(report, symbols):
    head = run(PREFIX + "objdump", "-p", symbols)
    base = int(re.search(r"^ImageBase\s+([0-9a-fA-F]+)", head, re.M).group(1), 16)
    frames = report["backtrace"]
    own = [i for i, f in enumerate(frames) if f["module"] == "strata.exe"]
    # a return address is behind its call, which may be the last of its line
    at = [hex(base + int(frames[i]["offset"], 16) - 1) for i in own]
    out = run(PREFIX + "addr2line", "-a", "-f", "-i", "-C", "-e", symbols, *at) if at else ""
    # per address: the address, then a function and a place for each inlined call
    parts = re.split(r"^0x[0-9a-f]+\n", out, flags=re.M)[1:]
    return {i: list(zip(p.splitlines()[::2], p.splitlines()[1::2])) for i, p in zip(own, parts)}


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    with open(sys.argv[1], encoding="utf-8") as f:
        report = json.load(f)
    symbols = sys.argv[2]
    with tempfile.TemporaryDirectory() as tmp:
        if symbols.endswith(".gz"):
            plain = os.path.join(tmp, "symbols")
            with gzip.open(symbols) as src, open(plain, "wb") as dst:
                shutil.copyfileobj(src, dst)
            symbols = plain
        found = resolve(report, symbols)
    print(f"Strata {report['version']} ({report.get('commit') or 'no commit'}), {report['kind']} on thread {report['thread'] or '(unnamed)'}")
    print(report["message"])
    if report["location"]:
        print("at {file}:{line}:{column}".format(**report["location"]))
    for i, f in enumerate(report["backtrace"]):
        for name, place in found.get(i) or [("", "")]:
            print(f"{i:3} {f['module']}+{f['offset']} {name} {place}".rstrip())


if __name__ == "__main__":
    main()
