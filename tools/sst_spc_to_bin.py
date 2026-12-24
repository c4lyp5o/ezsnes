#!/usr/bin/env python3
"""Convert SingleStepTests SPC700 JSON slices into a compact binary fixture.

usage: sst_spc_to_bin.py V1_DIR OUT_BIN CASES_PER_OPCODE

Reads <dir>/v1/<op>.json, takes CASES_PER_OPCODE spread across the file, and
writes a little-endian blob:

  magic "EZSPC1\0"    tests u32
  per test:
    op u8
    init:  pc u16, a u8, x u8, y u8, sp u8, psw u8
           ram: count u16, then (addr u16, val u8)
    final: same fields, same ram encoding
    cycles: count u16, then per cycle: addr u16 (0xFFFF = none), kind u8
            (0=read,1=write,2=wait/internal), val u8 (0xFF = none)
"""
import json
import os
import struct
import sys

src, out_path, per_op = sys.argv[1], sys.argv[2], int(sys.argv[3])

def pack_state(st):
    return struct.pack("<HBBBBB", st["pc"], st["a"], st["x"], st["y"], st["sp"], st["psw"])

def pack_ram(ram):
    b = struct.pack("<H", len(ram))
    for addr, val in ram:
        b += struct.pack("<HB", addr, val)
    return b

def pack_cycles(cycles):
    b = struct.pack("<H", len(cycles))
    for c in cycles:
        addr, val, kind = c
        a = 0xFFFF if addr is None else addr
        k = {"read": 0, "write": 1}.get(kind, 2)
        v = 0xFF if val is None else val
        b += struct.pack("<HBB", a, k, v)
    return b

chunks = []
count = 0
for op in range(256):
    path = os.path.join(src, f"{op:02x}.json")
    if not os.path.exists(path):
        continue
    cases = json.load(open(path))
    n = min(per_op, len(cases))
    if n == 0:
        continue
    # Spread samples evenly across the file rather than taking the first N.
    idx = [round(i * (len(cases) - 1) / max(n - 1, 1)) for i in range(n)]
    for i in sorted(set(idx)):
        t = cases[i]
        i0, f = t["initial"], t["final"]
        chunks.append(struct.pack("<B", op))
        chunks.append(pack_state(i0) + pack_ram(i0["ram"]))
        chunks.append(pack_state(f) + pack_ram(f["ram"]))
        chunks.append(pack_cycles(t["cycles"]))
        count += 1

blob = b"EZSPC1\0" + struct.pack("<I", count) + b"".join(chunks)
with open(out_path, "wb") as fh:
    fh.write(blob)
print(f"{out_path}: {count} cases, {len(blob)} bytes")
