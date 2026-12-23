#!/usr/bin/env python3
"""Prints the licenses of everything compiled into the released apps."""
import json, pathlib, re, subprocess

crates = {}
for target in ("x86_64-unknown-linux-gnu", "x86_64-pc-windows-gnu", "aarch64-linux-android"):
    m = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--filter-platform", target]))
    used = {n["id"] for n in m["resolve"]["nodes"]}
    crates |= {(p["name"], p["version"]): p for p in m["packages"] if p["id"] in used and p["source"]}

print("""Twin Manager is licensed under 0BSD. It contains the software below, under its own licenses.

The Android app also contains AndroidX, Jetpack Compose and the Kotlin libraries (Apache-2.0, text below).
The Windows app also contains the GCC runtime (GPL-3.0 with the GCC Runtime Library Exception) and MinGW-w64
(permissive licenses, see https://www.mingw-w64.org).
""")
texts = {}
name = re.compile(r"(licen[sc]e|copying|notice|ofl|copyright)([-_. ].*)?$", re.I)
for (n, v), p in sorted(crates.items()):
    print(f"{n} {v}: {p['license'] or 'see below'}")
    root = pathlib.Path(p["manifest_path"]).parent
    for f in sorted(root.rglob("*")):
        if f.is_file() and name.match(f.name) and f.suffix.lower() not in (".rs", ".py", ".c", ".h", ".go", ".sh", ".json"):
            t = f.read_text(errors="replace").strip()
            if t:
                texts.setdefault(" ".join(t.split()), (t, []))[1].append(f"{n} {v}")
for t, who in texts.values():
    print("\n" + "=" * 80 + "\n" + ", ".join(dict.fromkeys(who)) + "\n" + "=" * 80 + "\n" + t)
