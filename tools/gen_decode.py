#!/usr/bin/env python3
"""Generate src/decode.rs: the 256-entry 65816 instruction table.

Reads an ares-style instruction.hpp (opA/opM/opX lines: group, opcode, handler,
arguments) and emits a plain Rust table: one entry per opcode with a handler
kind, an ALU operation, an argument (index register, value register, transfer
direction) and the width selector (none / accumulator M / index X).

usage: gen_decode.py INSTRUCTION_HPP > src/decode.rs
"""
import re
import sys

src = open(sys.argv[1], encoding="utf-8").read().splitlines()

KINDS = [
    # name in ares instruction.hpp -> rust const name
    "Interrupt", "IndexedIndirectRead", "StackRead", "DirectModify", "DirectRead",
    "IndirectLongRead", "ImpliedModify", "Push8", "PushD", "BankModify", "BankRead",
    "LongRead", "Branch", "BranchLong", "CallShort", "CallLong", "CallIndexedIndirect",
    "PullP", "PullD", "PullB", "Pull", "SetFlag", "ClearFlag", "TransferCS",
    "Transfer16", "TransferSX", "TransferXS", "Transfer", "PushEffectiveAddress",
    "PushEffectiveIndirectAddress", "PushEffectiveRelativeAddress", "BlockMove",
    "Prefix", "ResetP", "SetP", "Stop", "Wait", "ExchangeCE", "ExchangeBA",
    "NoOperation", "ReturnInterrupt", "ReturnShort", "ReturnLong", "JumpShort",
    "JumpLong", "JumpIndirect", "JumpIndexedIndirect", "JumpIndirectLong",
    "DirectWrite", "BankWrite", "LongWrite", "IndirectWrite", "IndexedIndirectWrite",
    "IndirectIndexedWrite", "IndirectLongWrite", "StackWrite", "IndirectStackWrite",
    "DirectIndexedModify", "BankIndexedModify", "BitImmediate", "ImmediateRead",
    "IndirectRead", "IndirectIndexedRead", "IndirectStackRead", "Push",
]
KIND_ID = {name: i for i, name in enumerate(KINDS)}
ALUS = ["ORA", "AND", "EOR", "ADC", "LDA", "CMP", "SBC", "LDY", "LDX", "CPY", "CPX",
        "BIT", "ASL", "ROL", "LSR", "ROR", "DEC", "INC", "TSB", "TRB"]
ALU_ID = {name: i for i, name in enumerate(ALUS)}

rows = {}
for line in src:
    m = re.match(r"\s*op([AMX])\((0x[0-9a-f]{2}),\s*(\w+)(?:,\s*(.*))?\)", line)
    if not m:
        continue
    group, op, handler, args = m.groups()
    rows[int(op, 16)] = (group, handler, (args or "").strip())
assert len(rows) == 256, f"expected 256 opcodes, got {len(rows)}"
assert all(h in KIND_ID for _, h, _ in rows.values()), "unknown handler"


def parse_args(handler, args, opcode, group):
    """-> (alu, arg)"""
    alu = 0
    arg = 0
    a = args
    m = re.search(r"[mx]\((\w+)\)", a)
    if m:
        alu = ALU_ID[m.group(1)]
    elif handler in ("Transfer", "Push", "Pull", "Transfer16", "DirectWrite",
                     "BankWrite", "LongWrite", "Push8"):
        pass
    if handler in ("DirectRead", "BankRead", "LongRead", "IndirectLongRead",
                   "DirectWrite", "BankWrite", "LongWrite", "IndirectLongWrite",
                   "DirectModify"):
        m = re.search(r",\s*([XY])\s*$", a)
        if m and handler not in ("DirectWrite", "BankWrite", "LongWrite", "IndirectLongWrite"):
            arg = 1 if m.group(1) == "X" else 2
    if handler in ("DirectWrite", "BankWrite"):
        parts = [p.strip() for p in a.split(",") if p.strip()]
        reg = {"A": 0, "X": 1, "Y": 2, "Z": 3}.get(parts[0], 0)
        idx = {"X": 1, "Y": 2}.get(parts[1], 0) if len(parts) > 1 else 0
        arg = reg | (idx << 2)
    if handler == "LongWrite":
        idx = {"X": 1, "Y": 2}.get(a.strip(), 0)
        arg = idx << 2
    if handler == "IndirectLongWrite":
        idx = {"Y": 2}.get(a.strip(), 0)
        arg = idx << 2
    if handler in ("Push", "Pull"):
        arg = {"A": 0, "X": 1, "Y": 2}[a.split(",")[0].strip()]
    if handler == "Push8":
        arg = {"(r16)P": 0, "(r16)PC.b": 1, "(r16)B": 2}[a.split(",")[0].strip()]
    if handler == "Transfer":
        pair = re.sub(r"[XY]", lambda x: x.group(0), a)
        pairs = [p.strip() for p in pair.split(",")]
        src, dst = pairs[0], pairs[1]
        arg = {("X", "A"): 0, ("Y", "A"): 1, ("A", "X"): 2, ("A", "Y"): 3,
               ("X", "Y"): 4, ("Y", "X"): 5}[(src, dst)]
    if handler == "Transfer16":
        pair = tuple(p.strip() for p in a.split(",")[:2])
        arg = {("S", "A"): 0, ("A", "D"): 1, ("D", "A"): 2}[pair]
    if handler == "BlockMove":
        arg = 0 if "-1" in a else 1
    if handler == "Interrupt":
        arg = 0  # vector chosen by opcode in Rust
    if handler in ("SetFlag", "ClearFlag"):
        arg = {"CF": 0, "IF": 1, "DF": 2, "VF": 3}[a.strip()]
    if handler == "Branch":
        arg = {0x10: 0, 0x30: 1, 0x50: 2, 0x70: 3, 0x80: 4,
               0x90: 5, 0xB0: 6, 0xD0: 7, 0xF0: 8}[opcode]
    if handler in ("ImpliedModify", "DirectIndexedModify", "BankIndexedModify"):
        m = re.search(r"[mx]\((\w+)\),\s*([AXY])", a)
        if m:
            arg = {"A": 0, "X": 1, "Y": 2}[m.group(2)]
    return alu, arg


entries = []
for op in range(256):
    group, handler, args = rows[op]
    alu, arg = parse_args(handler, args, op, group)
    width = {"A": 0, "M": 1, "X": 2}[group]
    entries.append((KIND_ID[handler], alu, arg, width))

out = []
out.append("//! 65816 instruction decode table, generated by tools/gen_decode.py.")
out.append("//! Do not edit by hand.")
out.append("")
out.append("#[derive(Clone, Copy, Debug)]")
out.append("pub struct Entry {")
out.append("    pub kind: u8,")
out.append("    pub alu: u8,")
out.append("    pub arg: u8,")
out.append("    pub width: u8,")
out.append("}")
out.append("")
def const_name(name):
    s = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", name)
    return "K_" + s.upper()


for i, name in enumerate(KINDS):
    out.append(f"pub const {const_name(name)}: u8 = {i};")
out.append("")
for i, name in enumerate(ALUS):
    out.append(f"pub const A_{name}: u8 = {i};")
out.append("")
out.append("pub static DECODE: [Entry; 256] = [")
for row in range(16):
    cells = []
    for col in range(16):
        k, alu, arg, w = entries[row * 16 + col]
        cells.append(f"Entry {{ kind: {k}, alu: {alu}, arg: {arg}, width: {w} }}")
    out.append("    " + ", ".join(cells) + ",")
out.append("];")
out.append("")
# A compile-time sanity list of kind names for debugging.
out.append("pub static KIND_NAMES: [&str; " + str(len(KINDS)) + "] = [")
out.append("    " + ", ".join(f'"{n}"' for n in KINDS) + ",")
out.append("];")
print("\n".join(out))
