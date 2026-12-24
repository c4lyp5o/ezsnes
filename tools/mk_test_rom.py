#!/usr/bin/env python3
"""Assemble a minimal LoROM test ROM that fills VRAM with a solid red BG."""
import sys

rom = bytearray(0x8000)
code = bytearray()

def lda_imm(v):  code.extend([0xA9, v & 0xFF])
def sta_abs(a):  code.extend([0x8D, a & 0xFF, a >> 8])
def lda_abs(a):  code.extend([0xAD, a & 0xFF, a >> 8])

# VRAM address 0x0000: BG1 map, word 0 = tile 0
lda_imm(0x80); sta_abs(0x2115)      # VMAIN: high-byte-first, increment 1
lda_imm(0x00); sta_abs(0x2116)      # VMADDL = 0
lda_imm(0x00); sta_abs(0x2117)      # VMADDH = 0
lda_imm(0x00); sta_abs(0x2118)      # map entry low = 0
lda_imm(0x00); sta_abs(0x2119)

# Tile 0 at word 0x1000: 8 rows of 0xFFFF (colour 3 in 2bpp)
lda_imm(0x00); sta_abs(0x2116)      # VMADDL = 0x00
lda_imm(0x10); sta_abs(0x2117)      # VMADDH = 0x10
for _ in range(8):
    lda_imm(0xFF); sta_abs(0x2118)
    lda_imm(0xFF); sta_abs(0x2119)

# CGRAM colour 3 = red (R=31)
lda_imm(0x03); sta_abs(0x2121)
lda_imm(0x1F); sta_abs(0x2122)
lda_imm(0x00); sta_abs(0x2122)

# BG1: mode 0, scroll 0, map base 0, tile base 0x1000
lda_imm(0x00); sta_abs(0x2105)      # BGMODE = 0
lda_imm(0x00); sta_abs(0x2107)      # BG1SC = map at 0
lda_imm(0x01); sta_abs(0x210B)      # BG1NBA = tiles at 0x1000
lda_imm(0x00); sta_abs(0x210D); sta_abs(0x210D)
lda_imm(0x00); sta_abs(0x210E); sta_abs(0x210E)

# INIDISP = 0x0F (brightness 15, no forced blank), TM = BG1
lda_imm(0x0F); sta_abs(0x2100)
lda_imm(0x01); sta_abs(0x212C)

code += bytes([0x80, 0xFE])         # BRA * (infinite loop)

rom[0:len(code)] = code
rom[0x7FC0:0x7FC4] = b"SNES"
rom[0x7FD5] = 0x20
rom[0x7FD6] = 0x07
rom[0x7FD9] = 0x33
rom[0x7FDC:0x7FE0] = (0xFFFF).to_bytes(2, 'little') + (0x0000).to_bytes(2, 'little')
rom[0x7FE0:0x7FEC] = b"EZSNES TEST\x00"
rom[0x7FFC] = 0x00
rom[0x7FFD] = 0x80

open(sys.argv[1] if len(sys.argv) > 1 else '/tmp/test.sfc', 'wb').write(rom)
print("wrote", len(rom), "bytes,", len(code), "code bytes")
