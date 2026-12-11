#!/usr/bin/env python3
"""Capture a sidecar `page` reply as Arrow test resources.

Usage: capture_page.py <sidecar-binary> <fixture.parquet> <out.arrow> <out.expected.json>

1. Sends open + page(offset 0, limit 100) to the sidecar and splits its framed
   stdout (4-byte BE length, 1-byte kind J|A, payload).
2. Writes the page reply's A payload verbatim to <out.arrow>.
3. Writes <out.expected.json> = {"columns": [...names from the sidecar's open
   reply...], "rows": [...]}. Rows come from an independent read of the
   fixture (`parquet-tools csv`, run via pyenv 3.10.17 here) typed by the
   sidecar's column types, so the Arrow decoder is checked against a second
   reader and not against itself.
"""
import csv, io, json, struct, subprocess, sys

binary, fixture, out_arrow, out_json = sys.argv[1:5]
cmds = [{"id": 1, "cmd": "open", "path": fixture},
        {"id": 2, "cmd": "page", "offset": 0, "limit": 100}]
p = subprocess.run([binary], input="".join(json.dumps(c) + "\n" for c in cmds).encode(),
                   stdout=subprocess.PIPE, check=True)
data, pos, frames = p.stdout, 0, []
while pos < len(data):
    n, kind = struct.unpack(">IB", data[pos:pos + 5])
    frames.append((chr(kind), data[pos + 5:pos + 5 + n]))
    pos += 5 + n
arrow = [f for k, f in frames if k == "A"]
assert len(arrow) == 1, frames
open(out_arrow, "wb").write(arrow[0])
opened = [json.loads(f) for k, f in frames if k == "J"][0]
cols = opened["columns"]

def conv(t, s):
    if t.startswith(("Int", "UInt")): return int(s)
    if t.startswith("Float"): return float(s)
    if t == "Boolean": return s == "True"
    return s

csv_out = subprocess.run(["parquet-tools", "csv", fixture], check=True,
                         stdout=subprocess.PIPE, text=True).stdout
rows = [[conv(c["type"], v) for c, v in zip(cols, r)]
        for r in list(csv.reader(io.StringIO(csv_out)))[1:] if r]
json.dump({"columns": [c["name"] for c in cols], "rows": rows}, open(out_json, "w"), indent=1)
print("frames:", [(k, len(f)) for k, f in frames])
