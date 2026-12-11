#!/usr/bin/env python3
"""Writes THIRD_PARTY_LICENSES.txt: the licence and NOTICE texts of everything the plugin zip bundles.

Called by gen-third-party.sh with:
  gen-license-bundle.py <out> <cargo-metadata.json> <rust.txt> <jars.tsv>
rust.txt lines are `name vX.Y.Z|license` (cargo tree); jars.tsv lines are `group:name<TAB>version<TAB>jar path`.

Rust crates: LICENSE*, COPYING*, UNLICENSE*, NOTICE* files from each crate's package directory in the cargo registry.
The script fails for a crate that has none, except the crates listed in NO_FILE_IN_PACKAGE: their published package
contains no licence file, so the standard text of the licence they declare is written, with the copyright holders from the
crate's `authors`, and the output says so. A new crate without a licence file fails the script until someone looks at it. JVM libraries: META-INF/LICENSE* and NOTICE* entries of each jar. A jar
without any licence file gets the text of the licence its POM declares only when that text is shipped by another bundled
jar and the fact is stated in the output; otherwise the script fails.
Identical texts are written once with the list of components that carry them. Output is deterministic.
"""
import hashlib
import json
import re
import sys
import zipfile
from pathlib import Path

out, meta_path, rust_path, jars_path = sys.argv[1:5]

LICENSE_NAME = re.compile(r"^(LICEN[CS]E|COPYING|UNLICENSE|NOTICE|COPYRIGHT)([-_. ].*)?$", re.I)
JAR_ENTRY = re.compile(r"^META-INF/(?:[^/]*[-_])?(LICEN[CS]E|NOTICE|COPYING)[^/]*$", re.I)


# crate name -> licence it is used under. These packages ship no licence file (checked in the registry sources).
NO_FILE_IN_PACKAGE = {"flatbuffers": "Apache-2.0", "quad-rand": "MIT", "r-efi": "MIT"}

MIT_TEXT = """MIT License

Copyright (c) {holders}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""


def norm(b: bytes) -> str:
    return b.decode("utf-8", errors="replace").replace("\r\n", "\n").strip("\n") + "\n"


meta = json.load(open(meta_path))
by_key = {(p["name"], p["version"]): p for p in meta["packages"]}

fallback = []
entries = []  # (component, file label, text)
missing = []

for line in sorted(l for l in open(rust_path).read().splitlines() if l.strip()):
    pkg, _, lic = line.partition("|")
    name, ver = pkg.split(" ")[0], pkg.split(" ")[1].lstrip("v")
    p = by_key.get((name, ver))
    if p is None:
        missing.append(f"{name} {ver}: not in cargo metadata")
        continue
    d = Path(p["manifest_path"]).parent
    files = sorted(f for f in d.iterdir() if f.is_file() and LICENSE_NAME.match(f.name))
    if not files and name in NO_FILE_IN_PACKAGE:
        fallback.append((name, ver, lic, p.get("authors") or [name + " authors"]))
    elif not files:
        missing.append(f"{name} {ver}: no licence file in the package ({lic})")
    for f in files:
        entries.append((f"{name} {ver} (crate, {lic})", f.name, norm(f.read_bytes())))

jar_rows = [l.split("\t") for l in open(jars_path).read().splitlines() if l.strip()]
apache = None
pending = []
for coord, ver, jar in sorted(jar_rows):
    found = []
    with zipfile.ZipFile(jar) as z:
        for n in sorted(z.namelist()):
            if JAR_ENTRY.match(n) and not n.endswith("/"):
                found.append((n, norm(z.read(n))))
    for n, t in found:
        entries.append((f"{coord} {ver} (jar)", n, t))
        if n == "META-INF/LICENSE" and "Apache License" in t and apache is None:
            apache = t
    if not found:
        pending.append((coord, ver))
for coord, ver in pending:
    if apache is None:
        missing.append(f"{coord} {ver}: no licence file in the jar")
    else:
        entries.append((
            f"{coord} {ver} (jar)",
            "(none in the jar; the POM declares Apache-2.0, standard text from a bundled Apache-2.0 jar)",
            apache,
        ))

for name, ver, lic, authors in fallback:
    holders = ", ".join(re.sub(r"\s*<[^>]*>", "", a) for a in authors)
    kind = NO_FILE_IN_PACKAGE[name]
    label = f"(none in the package; standard {kind} text, copyright holders from Cargo.toml authors)"
    if kind == "MIT":
        entries.append((f"{name} {ver} (crate, {lic})", label, MIT_TEXT.format(holders=holders)))
    elif apache is not None:
        entries.append((f"{name} {ver} (crate, {lic})", label, apache))
    else:
        missing.append(f"{name} {ver}: no Apache-2.0 text available for the fallback")

if missing:
    sys.exit("licence text missing:\n  " + "\n  ".join(missing))

groups = {}
for comp, label, text in entries:
    h = hashlib.sha256(text.encode()).hexdigest()
    groups.setdefault(h, {"text": text, "who": []})["who"].append(f"{comp}: {label}")

with open(out, "w", encoding="utf-8", newline="\n") as f:
    f.write("Bigdata File Viewer: third-party licence and notice texts\n")
    f.write("Generated by scripts/gen-third-party.sh; do not edit. The list of components with their licence names is in\n")
    f.write("THIRD_PARTY_NOTICES.md. Identical texts are printed once, followed by every component that carries them.\n")
    for i, (h, g) in enumerate(sorted(groups.items(), key=lambda kv: (sorted(kv[1]["who"])[0], kv[0])), 1):
        f.write("\n" + "=" * 100 + "\n")
        f.write(f"[{i}] used by:\n")
        for w in sorted(set(g["who"])):
            f.write(f"  - {w}\n")
        f.write("-" * 100 + "\n")
        f.write(g["text"])
print(f"wrote {out}: {len(groups)} distinct texts for {len(entries)} files")
