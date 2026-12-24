# ezsnes architecture

## The module contract

Each hardware block owns its state and exposes explicit operations. The machine
is the only place that connects the blocks:

- `romzip`: reads a ROM file that is a `.zip` (stored or deflated, CRC-32
  checked) and returns the first `.sfc`/`.smc` entry; [`inflate`] is a small
  RFC 1951 decoder so no crate is needed. A plain image passes through.
- `cartridge`: `.sfc`/`.smc` parsing, LoROM/HiROM/ExHiROM mapping, SRAM. A 512-byte
  copier header is stripped. A coprocessor chip other than the SA-1,
  SuperFX, DSP-1, CX4 and S-DD1 (DSP-2 to DSP-4, SPC7110, OBC1, S-RTC) fails at
  load with a message naming the chip, instead of running the wrong banks.
- `cpu`: 65816 execution through a small `Bus` trait; each bus access costs one
  cycle. Native and emulation modes, NMI/IRQ/ABORT/BRK/reset vectors.
- `ppu`: the $2100-$213F registers, VRAM/CGRAM/OAM, and a software renderer
  that draws a visible line in column ranges.
- `machine`: the CPU bus (WRAM, PPU, APU ports, internal registers, DMA), the
  frame loop, and the PPU/CPU timing link.
- `frame` / `present`: 0x00RRGGBB framebuffer, PNG output and the optional
  `minifb` window. The frame buffer is always 512 wide (`HIRES_W`); the active
  width is `Ppu::display_width()`, 512 in hi-res modes and 256 otherwise.
  `Machine::frame_packed()` returns rows at the active width.
- `cli`: hand-rolled argument parser.
- `sa1`: the SA-1 cartridge chip. It runs a second `Cpu` after each
  instruction of the main one, for three times its cycles, and sleeps through
  its own waiting loops. `machine` offers it every bus access outside plain
  ROM and WRAM.
- `superfx`: the SuperFX (GSU) cartridge chip. `machine` runs it after the main
  CPU, in batches of up to 32 cycles, and lets it catch up before the CPU
  reads or writes anything of the chip's. While the chip has the ROM, `machine`
  reads through a second page table that has no ROM in it.
- `dsp1`: the DSP-1 cartridge chip, as its documented commands and not its
  program. It answers at once, so it needs no clock; `machine` offers it the
  same bus accesses.
- `cx4`: the CX4 cartridge chip. `machine` runs it in the same batches as the
  SuperFX. A cache load or DMA happens at once and leaves the chip busy for the
  time it takes.
- `sdd1`: the S-DD1 cartridge chip: the ROM blocks, and the unpacker that
  general DMA reads from in place of the ROM. It needs no clock.
- `spc700`: the S-SMP CPU, bus-agnostic through `SpcBus`.
- `dsp`: the S-DSP voices, BRR decoding, envelopes, Gaussian and echo.
- `apu`: the SPC700's 64K bus, ports $F0-$FF, timers, DSP registers and the
  IPL boot ROM.
- `state`: the save-state reader and writer (little-endian, no serde).
- `rewind`: the last 15 seconds of play. The newest snapshot is whole; each
  older one is the bytes in which it differs from the next. Snapshots leave
  the picture out, so a step back runs one frame to draw it.
- `cheat`: reads cheat codes, and keeps a game's list and its menu for both
  apps. `Machine::set_cheats` writes the RAM ones before every frame and
  changes the ROM image for the others, until the next call.
- `video`: the picture filters. `pace`: the frame-rate cap and speeds, and
  `Refresh`, which follows a screen whose rate is within 0.5% of a multiple of
  the game's. The Android app feeds it the choreographer's refresh times; the
  sound's own steering takes up the difference.
- `ui`: the self-drawn launcher, ROM browser, pause menu, save slots, settings
  and live audio. Widgets and the 5x7 font are in-crate. `ui::app` is a state
  machine that knows no window; its `run` loop owns the window, gamepads and
  sound. Only `app` and `gamepad` need `--features window`.
- `android/`: the Android app, a workspace of its own on top of this library.

## Timing

The CPU is clocked by bus accesses (one per cycle). A scanline is ~227 CPU
cycles (341 dots at 4 master clocks, 6 master clocks per CPU cycle); a frame is
262 scanlines. The frame loop runs CPU instructions and advances the scanline
clock by the cycles they consumed. VBlank starts at V=225 (NMI), ends at V=0;
the H/V timer raises its IRQ at the cycle `irq_cycle` gives. HBlank is set from the dot position
and read through HVBJOY ($4212).

`Cpu::step` calls one handler per opcode from a table (`Ops`). They are all
`Cpu::execute` compiled with the decode entry as a constant, so there is a
single implementation to maintain.

Two short cuts skip work without changing the result. A CPU halted by WAI or
STP sleeps to the next timer IRQ or the end of the line in one step. And when a short backward jump
finds the CPU in exactly the state of the previous one, with no write, no
changing register read and no scanline event in between, the loop can only
repeat, so `skip_loop` skips whole rounds up to the next event (the H/V timer,
HBlank or the end of the line). A register whose reads are steady between events belongs in
the `steady` list of `map_read_slow`; everything else counts as an effect and
stops the skip.

While an instruction runs, the CPU is lent out and the bus cannot reach it.
Register writes that change interrupts only set flags on the machine, and
`sync_interrupts` passes them on after the instruction. `irq_flag` (TIMEUP) is
the CPU's IRQ line, so reading $4211 releases it.

HDMA is set up at V=0 (`hdma_init`) and moves its data just before each visible
line is drawn (`hdma_line`). It shares the register patterns (`dma_unit`) and
the B-bus (`dma_bwrite`: PPU, APU ports, WRAM port) with general DMA. HDMA
charges the CPU no cycles.

A visible line is rendered from the register state as the machine clock passes
through it. With no mid-line writes the whole line is rendered at its end.
When the CPU writes a PPU register mid-line, the machine first flushes the
columns already behind the beam (`flush_line_to`; the picture takes the 256
dots before HBlank), so scroll splits and
brightness changes land on the right pixel. Timing is scanline-driven, not
dot-exact: a mid-line write is quantised to the CPU cycle that made it.

## PPU rendering

Every visible line (`draw_line`) draws the BG layers and sprites that TM or TS
enable into one buffer each, then merges them into a main and a sub screen
(`compose`) and applies colour math and the master brightness on the way out.

A layer pixel is a CGRAM index and a depth. Depths number the mode's priority
chart (the nocash chart) from back to front (`Depths`); 0 is transparent. That
makes a merge "the larger depth wins", and a window a mask over the depths, so
`Pixels::merge` handles 16 pixels at a time. A depth also names its layer,
which is how colour math finds the CGADSUB bit.

BG tiles are fetched a tile row at a time (`bg_tile_row`): bitplanes go
through a lookup table to eight packed pixels. With offset-per-tile (modes
2/4/6) the same function draws shorter runs, split where the offsets change.
Without colour math, forced black or hi-res, a line is one lookup per pixel in
a CGRAM-to-pixel table, rebuilt only when CGRAM or the brightness changes. A
line is 256 dots wide or 512; once a frame has one hi-res line, `widen` makes
the whole picture 512 (`frame_width`). A
deterministic 48-state hash test (`renderer_byte_parity_across_random_states`)
guards the output.

Mode 7 evaluates the affine transform per pixel (ares `runMode7`: 13-bit
clip, M7SEL repeat and flip), with EXTBG adding BG2 from the same pixel, bit 7
as priority and the low 7 bits as a 128-colour index.

In the true hi-res modes (5/6) a layer is 512 pixels wide: a map cell is a
16-pixel tile pair, horizontal scroll doubles, and output dots alternate sub
screen (even) and main screen (odd). Sprites and window X stay in full pixels
and span two output dots. Pseudo-hires (SETINI bit 3) wraps the same
interleave around 256-wide layers.

Colour math in hi-res (`hires_math`) goes full pixel by full pixel. The main
dot mixes with the sub dot of its pixel, as in the other modes. The sub dot
mixes with the main dot to its left, under the rules of that one's pixel.

In overscan mode (SETINI bit 2) the PPU draws 239 lines and VBlank starts at
line 240 (`first_blank_line`). The frame keeps lines 9 to 232, the part a TV
shows, so its size does not change.

Mosaic is a pass over the finished layer line: the first pixel of each block
fills the block. The line itself is fetched from the first line of its row of
blocks (`mosaic_row`, counted in `begin_line`), so a new block height starts
when the current row of blocks ends. In direct colour a BG1 pixel is a colour
and not a CGRAM index; the tile's palette number, which adds a bit to each
channel, travels in the low bits of the depth.

An interlaced frame (SETINI bit 0) has 448 rows and is always 512 wide. Each
`run_frame` draws one field, every other row, and leaves the other field as the
frame before drew it. Modes 5 and 6 then show twice the lines, and SETINI bit 1
does the same for sprites. `frame_height` tells what the picture has; everything
that shows it takes both heights.

The line buffers (`Scratch`, a boxed `Option`) are reused across calls.
`SpriteLines` lists the sprites on each line; it is rebuilt when OAM or the
sprite sizes differ from the copy it was built from. Sprites are drawn from
the back one to the front one, the order in which the hardware fetches them.

## APU

The SPC700 core (`src/spc700.rs`) is bus-agnostic like the 65816: it executes
one instruction per step, and the APU (`src/apu.rs`) is its 64K bus — RAM,
I/O ports $F0-$FF, timers 0-2, the DSP register file and the IPL boot ROM.
The machine clocks the SPC700 from the 65816's cycle count (`APU_CLOCK`), at
the ratio that gives 32,040 samples a second at 60.0988 frames a second. The
budget is a signed balance so whole-instruction overshoot is repaid on the
next call rather than lost.

The CPU and the APU only meet at the four ports, so the machine lets SPC700
cycles pile up and runs them (`sync_apu`) when the CPU touches $2140-$2143 and
at the end of the frame. Anything new that reads APU state mid-frame must call
it first.

An instruction is atomic, with two exceptions that games depend on. A read of
$4210 that ends after VBlank has begun sees its flag. And the two CPUs meet at
the sound ports at the exact cycle: the APU runs up to the cycle of the 65816's
access, and an SPC700 instruction that would touch a port after that is undone
and run again later (`Apu::run_cycles`).

The S-DSP (`src/dsp.rs`) is a port of the ares DSP: the 32-tick-per-sample
schedule, 12-sample voice buffer, BRR IIR filters, Gaussian interpolation,
ADSR/GAIN envelope counters, noise LFSR, and the echo/FIR loop. One sample is
produced per 32 SPC700 cycles (32,040 Hz) and queued. The DSP works a whole
sample at a time, but is first brought up to the current tick whenever the
SPC700 uses $F3 or writes to RAM from $0200 up (`Apu::sync_dsp`), so a change
counts from its own cycle. Star Fox renews its samples while they play.

A DMA can end well inside the next frame. `line_cycles` carries that time
over; the sound chip has already had it, so dropping it speeds the music up.

`ui::audio::Stream` turns the 32,040 Hz into the sound card's rate with a
32-tap windowed sinc. It steers the playing speed by how full its queue is,
hardly at all near the right level so the pitch does not waver, and fully when
the game really runs slower or faster.

## Save states

`Machine::save` writes a versioned blob (`EZSNESST4` magic; versions 1 to 3 still load, the ROM's 64-bit
id, then CPU, PPU, APU, WRAM, DMA/control state and SRAM; the DSP-1, SuperFX,
CX4, S-DD1 or SA-1 comes last, in its games only). `Machine::load`
checks the magic, the ROM id, every length and rejects trailing bytes, so a
state from a different ROM or a truncated file fails with a message instead
of corrupting the run.

## Scope

BG modes 0-7, sprites, windows, colour math, general DMA and HDMA, NMI and H/V
IRQ, and joypad ports are implemented, plus offset-per-tile, Mode 7 EXTBG,
512-pixel hi-res (modes 5/6, pseudo-hires), mosaic, direct colour, interlace and
mid-scanline register effects. Not modelled: dot-exact PPU timing, PAL. Unsupported
cartridges fail at load.
