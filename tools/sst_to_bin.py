#!/usr/bin/env python3
"""Convert SingleStepTests 65816 JSON slices into a compact binary fixture.

usage: sst_to_bin.py SLICE_DIR OUT_BIN CASES_PER_OPCODE [total]

Reads <dir>/<op>.<mode>.json, takes the first N cases of each, and writes a
little-endian blob:

  magic "EZSST1\0\0"   tests u32
  per test:
    op u8, mode u8 (0=native,1=emulated)
    init:  pc u16, s u16, p u8, a u16, x u16, y u16, dbr u8, d u16, pbr u8, e u8
           ram: count u16, then (addr u32, val u8)
    final: same fields, same ram encoding (only the entries listed)
    cycles: count u16, then per cycle: addr u32 (0xFFFFFFFF = none), kind u8
            (0=read,1=write,2=none), val u8 (0xFF = none)
"""
import json
import os
import struct
import sys

src, out_path, per_op = sys.argv[1], sys.argv[2], int(sys.argv[3])
total = int(sys.argv[4]) if len(sys.argv) > 4 else 0

def pack_state(st):
    return struct.pack("<HHBHHHBHBB", st["pc"], st["s"], st["p"], st["a"], st["x"],
                       st["y"], st["dbr"], st["d"], st["pbr"], st["e"])

def pack_ram(ram):
    b = struct.pack("<H", len(ram))
    for addr, val in ram:
        b += struct.pack("<IB", addr, val)
    return b

def pack_cycles(cycles):
    b = struct.pack("<H", len(cycles))
    for c in cycles:
        addr, val, flags = c
        if addr is None:
            a = 0xFFFFFFFF
        else:
            a = addr
        # flags: [0] VDA, [1] VPA, [2] VPB, [3] R/W, ...
        if "w" in flags[3:4]:
            kind = 1
        elif flags[0] == "d" or flags[1] == "p":
            kind = 0
        else:
            kind = 2  # internal cycle: no bus transaction
        v = 0xFF if val is None else val
        b += struct.pack("<IBB", a, kind, v)
    return b

chunks = []
count = 0
for op in range(256):
    for mode, letter in ((0, "n"), (1, "e")):
        path = os.path.join(src, f"{op:02x}.{letter}.json")
        if not os.path.exists(path):
            continue
        cases = json.load(open(path))[:per_op]
        for t in cases:
            if total and count >= total:
                break
            i, f = t["initial"], t["final"]
            chunks.append(struct.pack("<BB", op, mode))
            chunks.append(pack_state(i) + pack_ram(i["ram"]))
            chunks.append(pack_state(f) + pack_ram(f["ram"]))
            chunks.append(pack_cycles(t["cycles"]))
            count += 1

blob = b"EZSST1\0\0" + struct.pack("<I", count) + b"".join(chunks)
with open(out_path, "wb") as fh:
    fh.write(blob)
print(f"{out_path}: {count} cases, {len(blob)} bytes")
