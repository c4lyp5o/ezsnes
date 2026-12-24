//! The SNES Picture Processing Unit: registers, video memory and a
//! line-at-a-time software renderer.
//!
//! Rendering is deliberately simple: a visible scanline is composed from the
//! register state as the machine clock advances through it. With no mid-line
//! writes the whole line is rendered at once at its end; a register write
//! mid-line flushes the columns already behind the beam first, so scroll
//! splits and brightness changes land on the right pixel. That is accurate
//! enough for the vast majority of games and keeps the inner loop small.
//!
//! Implemented: BG modes 0-7 (2/4/8 bpp tiles, 8x8 and 16x16, Mode 7 affine
//! BG with EXTBG), up to 128 sprites with the OBSEL sizes, h/v flip, the
//! BG/OBJ priority chart, windows (layer masking and colour-math masking),
//! colour math (add/subtract/half with the fixed colour), master brightness,
//! offset-per-tile (modes 2/4/6), true 512-pixel hi-res (modes 5/6, tile
//! pairs and main/sub dot interleave), pseudo-hires, mosaic, direct colour,
//! interlace (448 lines, one field per frame), and mid-scanline register
//! effects. Of a 239-line picture the middle 224 lines are kept, as a TV
//! shows them. Not implemented: dot-exact PPU timing.

pub const SCREEN_W: usize = 256;
/// Modes 5 and 6 draw 512 pixels across (main screen on odd half-pixels,
/// sub screen on even). The PPU frame buffer is always this wide; the
/// active width is `Ppu::display_width()`.
pub const HIRES_W: usize = 512;
pub const SCREEN_H: usize = 224;
/// Lines the PPU draws in overscan mode (SETINI bit 2), and how many of them
/// are above the part that is kept.
const OVERSCAN_H: usize = 239;
const OVERSCAN_TOP: usize = 8;
/// Lines of an interlaced picture: two fields, drawn in turn.
pub const TALL_H: usize = SCREEN_H * 2;
pub const VRAM_WORDS: usize = 0x8000;

const MAX_OBJS: usize = 32;
const MAX_OBJ_TILES: usize = 34;

/// (small, large) sprite sizes as (width, height), by OBSEL bits 7-5.
const OBJ_SIZES: [[(u16, u16); 2]; 8] = [
    [(8, 8), (16, 16)],
    [(8, 8), (32, 32)],
    [(8, 8), (64, 64)],
    [(16, 16), (32, 32)],
    [(16, 16), (64, 64)],
    [(32, 32), (64, 64)],
    [(16, 32), (32, 64)],
    [(16, 32), (32, 32)],
];

/// Layer identifiers for the priority chart and colour math.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Layer {
    Bg(usize),
    Obj,
}

/// The priority chart per BG mode, top to bottom. Each entry is a layer and
/// the per-pixel priority rank (BG map bit 13 / OAM bits 5-4) it matches.
/// `bg3_high` is BGMODE bit 3: mode 1 shows BG3's priority-1 tiles over
/// everything, which is how most games draw their status bar.
fn priority_order(mode: u8, bg3_high: bool) -> &'static [(Layer, u8)] {
    use Layer::{Bg, Obj};
    match mode {
        0 => &[
            (Obj, 3), (Bg(0), 1), (Bg(1), 1), (Obj, 2), (Bg(0), 0), (Bg(1), 0),
            (Obj, 1), (Bg(2), 1), (Bg(3), 1), (Obj, 0), (Bg(2), 0), (Bg(3), 0),
        ],
        1 if bg3_high => &[
            (Bg(2), 1), (Obj, 3), (Bg(0), 1), (Bg(1), 1), (Obj, 2), (Bg(0), 0), (Bg(1), 0),
            (Obj, 1), (Obj, 0), (Bg(2), 0),
        ],
        1 => &[
            (Obj, 3), (Bg(0), 1), (Bg(1), 1), (Obj, 2), (Bg(0), 0), (Bg(1), 0),
            (Obj, 1), (Bg(2), 1), (Obj, 0), (Bg(2), 0),
        ],
        2..=5 => &[
            (Obj, 3), (Bg(0), 1), (Obj, 2), (Bg(1), 1), (Obj, 1), (Bg(0), 0),
            (Obj, 0), (Bg(1), 0),
        ],
        6 => &[(Obj, 3), (Bg(0), 1), (Obj, 2), (Obj, 1), (Bg(0), 0), (Obj, 0)],
        // Mode 7 chart (nocash): OBJ.3 > OBJ.2 > BG2.1p > OBJ.1 > BG1 >
        // OBJ.0 > BG2.0p > backdrop. BG2 only exists with EXTBG enabled.
        _ => &[
            (Obj, 3), (Obj, 2), (Bg(1), 1), (Obj, 1), (Bg(0), 0), (Obj, 0), (Bg(1), 0),
        ],
    }
}

/// Layer buffers hold a whole line plus one tile of slack on each side, so
/// tile rows can be written eight pixels at a time without edge checks.
const PAD: usize = 8;
const LINE_W: usize = HIRES_W + 2 * PAD;

/// One line of pixels: a CGRAM index and a depth per pixel. Depth 0 means
/// transparent; otherwise a larger depth is nearer the viewer. Depths come
/// from [`Depths`] and are unique per (layer, priority), so the depth alone
/// also identifies the layer. The low three bits are free: a direct-colour
/// tile keeps its palette number there.
#[derive(Clone, Debug)]
struct Pixels {
    color: [u8; LINE_W],
    depth: [u8; LINE_W],
}

impl Pixels {
    const EMPTY: Self = Self { color: [0; LINE_W], depth: [0; LINE_W] };

    /// Write one tile row (eight packed colour indices) at buffer index `at`.
    #[inline(always)]
    fn put_row(&mut self, at: usize, color: u64, depth: u64) {
        self.color[at..at + 8].copy_from_slice(&color.to_le_bytes());
        self.depth[at..at + 8].copy_from_slice(&depth.to_le_bytes());
    }

    /// Lay `layer` over this line in columns `[from, to)`, nearest pixel
    /// wins. `hidden` is the layer's window mask (0xFF = not drawn), if any.
    /// Both bounds are multiples of 16: fixed-size blocks compile to a
    /// handful of SIMD instructions each.
    /// Kept out of line: inlined into `compose`, LLVM loses the vectorisation
    /// (about 10% of a whole frame).
    #[inline(never)]
    fn merge(&mut self, layer: &Pixels, from: usize, to: usize, hidden: Option<&[u8; HIRES_W]>) {
        let r = from + PAD..to + PAD;
        let out_color = self.color[r.clone()].as_chunks_mut::<16>().0;
        let out_depth = self.depth[r.clone()].as_chunks_mut::<16>().0;
        let color = layer.color[r.clone()].as_chunks::<16>().0;
        let depth = layer.depth[r].as_chunks::<16>().0;
        let hidden = hidden.map(|v| v[from..to].as_chunks::<16>().0);
        for (n, (oc, od)) in out_color.iter_mut().zip(out_depth).enumerate() {
            let c = &color[n];
            let mut d = depth[n];
            if let Some(v) = hidden {
                for i in 0..16 {
                    d[i] &= !v[n][i];
                }
            }
            for i in 0..16 {
                // A mask, not an `if`: LLVM makes the `if` 16 scalar moves.
                let nearer = u8::from(d[i] > od[i]).wrapping_neg();
                oc[i] = (c[i] & nearer) | (oc[i] & !nearer);
            }
            for i in 0..16 {
                od[i] = od[i].max(d[i]);
            }
        }
    }

    /// Mosaic: the first pixel of every `size`-wide block fills the block.
    /// `from` is the start of one.
    fn mosaic(&mut self, from: usize, to: usize, size: usize) {
        for x in (from + PAD..to + PAD).step_by(size) {
            let end = (x + size).min(to + PAD);
            let (color, depth) = (self.color[x], self.depth[x]);
            self.color[x..end].fill(color);
            self.depth[x..end].fill(depth);
        }
    }
}

/// The priority chart as numbers: the depth of each (layer, priority), and
/// the CGADSUB bit of the layer behind each depth (without its low bits).
struct Depths {
    bg: [[u8; 2]; 4],
    obj: [u8; 4],
    math_bit: [u8; 16],
}

impl Depths {
    fn new(mode: u8, bg3_high: bool) -> Self {
        let mut d = Self { bg: [[0; 2]; 4], obj: [0; 4], math_bit: [0; 16] };
        d.math_bit[0] = 0x20; // backdrop
        let order = priority_order(mode, bg3_high);
        for (i, &(layer, prio)) in order.iter().enumerate() {
            let rank = order.len() - i;
            let depth = (rank as u8) << 3;
            match layer {
                Layer::Bg(b) => {
                    d.bg[b][prio as usize] = depth;
                    d.math_bit[rank] = 1 << b;
                }
                Layer::Obj => {
                    d.obj[prio as usize] = depth;
                    d.math_bit[rank] = 0x10;
                }
            }
        }
        d
    }
}

/// Which sprites touch each visible line, so a line looks at a handful of
/// sprites instead of all 128. Rebuilt when OAM or the sizes change.
#[derive(Clone, Debug)]
struct SpriteLines {
    oam: [u8; 544],
    sizes: u8,
    first: u8,
    /// The first [`MAX_OBJS`] sprites on each line, front to back; the
    /// hardware ignores the rest.
    list: [[u8; MAX_OBJS]; OVERSCAN_H],
    count: [u8; OVERSCAN_H],
}

impl SpriteLines {
    /// `first` is the sprite in front of all others (see `$2103` bit 7).
    /// `half`: sprites are half as high (SETINI bit 1).
    fn update(&mut self, oam: &[u8; 544], obsel: u8, first: u8, half: bool) {
        let sizes = obsel >> 5 | u8::from(half) << 3;
        if self.sizes == sizes && self.first == first && self.oam == *oam {
            return;
        }
        self.sizes = sizes;
        self.first = first;
        self.oam = *oam;
        self.count = [0; OVERSCAN_H];
        for n in 0..128 {
            let i = (first as usize + n) & 127;
            let high = oam[0x200 + i / 4] >> ((i & 3) * 2);
            let (width, height) = OBJ_SIZES[(obsel >> 5) as usize][usize::from(high >> 1 & 1)];
            let height = height >> u8::from(half);
            // Wholly off the left edge: does not count towards the limit.
            if high & 1 != 0 && oam[i * 4] as u16 + width <= 256 {
                continue;
            }
            // Y 0 is the first visible line, and lines wrap at 256.
            let top = oam[i * 4 + 1] as usize;
            for line in top..top + height as usize {
                let line = line & 0xFF;
                if line < OVERSCAN_H && (self.count[line] as usize) < MAX_OBJS {
                    self.list[line][self.count[line] as usize] = i as u8;
                    self.count[line] += 1;
                }
            }
        }
    }

    fn on_line(&self, y: usize) -> &[u8] {
        &self.list[y][..self.count[y] as usize]
    }
}

/// Working memory for one line, reused between calls. Not part of the save
/// state: nothing here outlives a `render_columns` call except the palette
/// and the sprite lists, which are checked against what they were built from
/// before use.
#[derive(Clone, Debug)]
struct Scratch {
    bg: [Pixels; 4],
    obj: Pixels,
    sprites: SpriteLines,
    main: Pixels,
    sub: Pixels,
    /// CGRAM converted to output pixels at brightness `pal_bright`.
    pal: [u32; 256],
    /// CGRAM in [`spread`] form, for colour math.
    pal_math: [u32; 256],
    pal_cgram: [u16; 256],
    pal_bright: u8,
}

impl Scratch {
    fn new() -> Self {
        Self {
            bg: [Pixels::EMPTY; 4],
            obj: Pixels::EMPTY,
            sprites: SpriteLines {
                oam: [0; 544],
                sizes: 0xFF, // no such value: built on first use
                first: 0,
                list: [[0; MAX_OBJS]; OVERSCAN_H],
                count: [0; OVERSCAN_H],
            },
            main: Pixels::EMPTY,
            sub: Pixels::EMPTY,
            pal: [0; 256],
            pal_math: [0; 256],
            pal_cgram: [0; 256],
            pal_bright: 0xFF, // no such brightness: built on first use
        }
    }
}

const BYTES: u64 = 0x0101_0101_0101_0101;

/// Bitplane byte -> eight pixels of one bit each, leftmost (bit 7) in the
/// lowest byte.
static PLANE: [u64; 256] = {
    let mut t = [0u64; 256];
    let mut v = 0;
    while v < 256 {
        let mut i = 0;
        while i < 8 {
            t[v] |= (((v >> (7 - i)) & 1) as u64) << (i * 8);
            i += 1;
        }
        v += 1;
    }
    t
};

/// 0xFF in every byte of `v` that is not zero.
#[inline(always)]
fn nonzero_bytes(v: u64) -> u64 {
    const LOW7: u64 = 0x7F * BYTES;
    let high = (((v & LOW7) + LOW7) | v) & !LOW7;
    (high >> 7) * 0xFF
}

/// OAM byte behind an address: 512 bytes, then the 32-byte high table,
/// mirrored up to $3FF.
fn oam_index(addr: u16) -> usize {
    let addr = addr as usize & 0x3FF;
    if addr < 0x200 { addr } else { 0x200 | (addr & 0x1F) }
}

/// Where a background's tile map is in VRAM (BGnSC).
#[derive(Clone, Copy)]
struct Map {
    base: usize,
    size: u8,
}

impl Map {
    fn new(sc: u8) -> Self {
        Self { base: ((sc >> 2) as usize) << 10, size: sc & 3 }
    }

    /// The map entry of tile (tx, ty).
    #[inline(always)]
    fn entry(self, vram: &[u16; VRAM_WORDS], tx: usize, ty: usize) -> u16 {
        let (right, below) = ((tx >> 5) & 1, (ty >> 5) & 1);
        let screen = match self.size {
            0 => 0,
            1 => right,
            2 => below,
            _ => below << 1 | right,
        };
        vram[(self.base + screen * 0x400 + ((ty & 31) << 5) + (tx & 31)) & 0x7FFF]
    }
}

/// Stretch columns `[from, to)` of a line to twice their width, in place.
fn double(row: &mut [u32], from: usize, to: usize) {
    for x in (from..to).rev() {
        row[x * 2 + 1] = row[x];
        row[x * 2] = row[x];
    }
}

/// What one background layer's tiles have in common across a line.
struct BgLayer {
    bpp: u8,
    map: Map,
    tile_base: usize,
    /// First colour of the layer's palettes: mode 0 gives each BG its own.
    palette: u8,
    tile16: bool,
    hires: bool,
    /// The pixels are colours, not CGRAM indices (CGWSEL bit 0).
    direct: bool,
    /// Depth of the layer's priority-0 and priority-1 tiles.
    depth: [u8; 2],
}

/// 15-bit colour with room between the channels (red at bit 0, green at 10,
/// blue at 20), so colour math works on all three at once.
#[inline(always)]
fn spread(c: u16) -> u32 {
    let c = c as u32;
    (c & 0x1F) | ((c & 0x3E0) << 5) | ((c & 0x7C00) << 10)
}
const LANES: u32 = 1 | 1 << 10 | 1 << 20;

/// Colour math on two [`spread`] colours; `halve` is all ones to halve the
/// result, else 0.
#[inline(always)]
fn mix(c: u32, other: u32, subtract: bool, halve: u32) -> u32 {
    // `x * 31` for lanes of 0 or 1, without a multiplication.
    let fill = |x: u32| (x << 5) - x;
    if subtract {
        // Borrow from a guard bit above each channel; a channel that used it
        // went negative and becomes 0.
        let diff = (c | LANES << 5) - other;
        let mixed = diff & fill((diff >> 5) & LANES);
        (((mixed >> 1) & (LANES * 15)) & halve) | (mixed & !halve)
    } else {
        // The halved sum always fits; only the whole one is clipped.
        let sum = c + other;
        let mixed = (sum | fill((sum >> 5) & LANES)) & (LANES * 31);
        (((sum >> 1) & (LANES * 31)) & halve) | (mixed & !halve)
    }
}

/// A direct-colour pixel, BBGGGRRR, as a [`spread`] colour. The tile's
/// palette number `group` gives each channel one more bit.
fn direct_colour(pixel: u8, group: u8) -> u32 {
    let (p, g) = (pixel as u16, group as u16);
    let red = (p & 7) << 2 | (g & 1) << 1;
    let green = (p >> 3 & 7) << 2 | (g & 2);
    let blue = (p >> 6) << 3 | (g & 4);
    spread(red | green << 5 | blue << 10)
}

/// A [`spread`] colour as an output pixel, through the brightness table.
#[inline(always)]
fn output(lut: &[u32; 32], c: u32) -> u32 {
    let channel = |shift: u32| lut[((c >> shift) & 31) as usize];
    (channel(0) << 16) | (channel(10) << 8) | channel(20)
}

#[derive(Clone, Debug)]
pub struct Ppu {
    // --- registers ---
    pub inidisp: u8,
    pub obsel: u8,
    pub bgmode: u8,
    pub mosaic: u8,
    pub bg_sc: [u8; 4],
    pub bg_nba: [u8; 4],
    pub bg_hofs: [u16; 4],
    pub bg_vofs: [u16; 4],
    pub vmain: u8,
    pub vram_addr: u16,
    pub vram_read_buf: u16,
    pub vram_latch: u8,
    pub cgram_addr: u8,
    pub cgram_latch: u8,
    pub cgram_low: u8,
    /// Byte address of the next OAM access.
    pub oam_addr: u16,
    /// $2102/$2103 as written: the word address `oam_addr` goes back to at
    /// VBlank, and in bit 15 whether that sprite is drawn in front.
    pub oam_reload: u16,
    /// The even byte of an OAM word, kept until the odd one arrives.
    pub oam_low: u8,
    pub bgofs_latch: u8,

    // Mode 7
    pub m7a: i16,
    pub m7b: i16,
    pub m7c: i16,
    pub m7d: i16,
    pub m7x: i16,
    pub m7y: i16,
    pub m7_latch: u8,
    pub m7_sel: u8,

    // Window, layers, colour math
    pub wh: [u8; 4],
    pub w12sel: u8,
    pub w34sel: u8,
    pub wobjsel: u8,
    pub wbglog: u8,
    pub wobjlog: u8,
    pub tm: u8,
    pub ts: u8,
    pub tmw: u8,
    pub tsw: u8,
    pub cgws: u8,
    pub cgadsub: u8,
    /// The fixed colour, 15-bit. Each COLDATA write sets one or more of its
    /// channels and leaves the others.
    pub fixed_color: u16,
    pub setini: u8,

    // --- status and counters ---
    pub vcounter: u16,
    pub hcounter: u16,
    pub field: bool,
    pub nmi_flag: bool,
    pub ophct: u16,
    pub opvct: u16,
    pub slhv_latch: bool,
    pub h_latch_hi: bool,
    pub v_latch_hi: bool,
    pub bright: u8,
    pub forced_blank: bool,

    // --- memory ---
    pub vram: Vec<u16>,
    pub cgram: [u16; 256],
    pub oam: [u8; 544],

    // --- render output ---
    /// Output frame: 0x00RRGGBB per pixel, rows [`HIRES_W`] apart. The first
    /// [`Ppu::frame_height`] rows count.
    pub frame: Vec<u32>,
    /// The current frame has lines 512 dots wide, so all of it is.
    wide: bool,
    /// The current frame is interlaced: 448 rows, of which each frame draws
    /// every other one. Always `wide` too.
    tall: bool,
    /// Lines above the part of the picture that is kept (overscan only).
    top: usize,
    /// Mosaic: lines since the current row of blocks began, and lines until
    /// the next one does.
    mosaic_row: u8,
    mosaic_left: u8,
    /// Reused per-line buffers. Boxed and optional so `render_columns` can
    /// take them for the duration of one call without copying.
    scratch: Option<Box<Scratch>>,
}

impl Default for Ppu {
    fn default() -> Self {
        Self::new()
    }
}

impl Ppu {
    pub fn new() -> Self {
        Self {
            inidisp: 0,
            obsel: 0,
            bgmode: 0,
            mosaic: 0,
            bg_sc: [0; 4],
            bg_nba: [0; 4],
            bg_hofs: [0; 4],
            bg_vofs: [0; 4],
            vmain: 0,
            vram_addr: 0,
            vram_read_buf: 0,
            vram_latch: 0,
            cgram_addr: 0,
            cgram_latch: 0,
            cgram_low: 0,
            oam_addr: 0,
            oam_reload: 0,
            oam_low: 0,
            bgofs_latch: 0,
            m7a: 0,
            m7b: 0,
            m7c: 0,
            m7d: 0,
            m7x: 0,
            m7y: 0,
            m7_latch: 0,
            m7_sel: 0,
            wh: [0; 4],
            w12sel: 0,
            w34sel: 0,
            wobjsel: 0,
            wbglog: 0,
            wobjlog: 0,
            tm: 0,
            ts: 0,
            tmw: 0,
            tsw: 0,
            cgws: 0,
            cgadsub: 0,
            fixed_color: 0,
            setini: 0,
            vcounter: 0,
            hcounter: 0,
            field: false,
            nmi_flag: false,
            ophct: 0,
            opvct: 0,
            slhv_latch: false,
            h_latch_hi: false,
            v_latch_hi: false,
            bright: 0,
            forced_blank: true,
            vram: vec![0; VRAM_WORDS],
            cgram: [0; 256],
            oam: [0; 544],
            frame: vec![0; HIRES_W * TALL_H],
            wide: false,
            tall: false,
            top: 0,
            mosaic_row: 0,
            mosaic_left: 0,
            scratch: None,
        }
    }

    /// Start a new picture.
    pub fn begin_frame(&mut self) {
        self.field = !self.field;
        let tall = self.setini & 1 != 0;
        if tall && !self.tall {
            // This frame draws half of the rows: the others start out with
            // the last picture.
            if !self.wide {
                self.widen(SCREEN_H);
            }
            for y in (0..SCREEN_H).rev() {
                let row = y * HIRES_W..(y + 1) * HIRES_W;
                self.frame.copy_within(row.clone(), (y * 2 + 1) * HIRES_W);
                self.frame.copy_within(row, y * 2 * HIRES_W);
            }
        }
        self.tall = tall;
        self.top = if self.first_blank_line() == 240 { OVERSCAN_TOP } else { 0 };
        self.wide = tall || self.hires();
    }

    /// The line VBlank starts at: 225, or 240 in overscan mode.
    pub fn first_blank_line(&self) -> u16 {
        if self.setini & 4 != 0 { 240 } else { 225 }
    }

    /// Start visible line `y`: count the rows of mosaic blocks.
    pub fn begin_line(&mut self, y: usize) {
        if y == 0 || self.mosaic_left == 0 {
            self.mosaic_left = self.mosaic >> 4;
            self.mosaic_row = 0;
        } else {
            self.mosaic_left -= 1;
            self.mosaic_row += 1;
        }
    }

    /// Lines in the finished picture: 448 if it is interlaced.
    pub fn frame_height(&self) -> usize {
        if self.tall { TALL_H } else { SCREEN_H }
    }

    /// Where line `y` is in the frame. An interlaced frame has its lines
    /// between those of the one before.
    fn frame_row(&self, y: usize) -> usize {
        let y = y - self.top;
        let row = if self.tall { y * 2 + usize::from(self.field) } else { y };
        row * HIRES_W
    }

    /// Width of the finished picture: 512 if any line of it is in hi-res.
    pub fn frame_width(&self) -> usize {
        if self.wide { HIRES_W } else { SCREEN_W }
    }

    /// Start of VBlank: unless the screen is off, the OAM address goes back
    /// to where the program set it.
    pub fn begin_vblank(&mut self) {
        if !self.forced_blank {
            self.reload_oam_addr();
        }
    }

    fn reload_oam_addr(&mut self) {
        self.oam_addr = (self.oam_reload & 0x1FF) << 1;
    }

    pub fn reset(&mut self) {
        let frame = self.frame.clone();
        *self = Self::new();
        self.frame = frame;
    }

    /// Active displayed width in pixels: 512 in the hi-res modes 5/6,
    /// 256 otherwise. The frame buffer stride is always [`HIRES_W`].
    pub fn display_width(&self) -> usize {
        if self.hires() { HIRES_W } else { SCREEN_W }
    }

    /// True in the true 512-pixel modes (5/6): each BG layer renders 512
    /// pixels across (a map entry covers 16 hi-res pixels, tiles `char` and
    /// `char+1`), and the main screen fills the odd dots and the sub screen
    /// the even ones.
    pub fn true_hires(&self) -> bool {
        matches!(self.bgmode & 7, 5 | 6)
    }

    /// Pseudo 512 mode (SETINI bit 3) in a normal BG mode: the layers stay
    /// 256 wide, but main and sub are interleaved on the even/odd dots.
    pub fn pseudo_hires(&self) -> bool {
        !self.true_hires() && (self.setini & 0x08) != 0
    }

    /// True in any 512-pixel output mode (5/6 or pseudo-hires).
    pub fn hires(&self) -> bool {
        self.true_hires() || self.pseudo_hires()
    }

    // ------------------------------------------------------------------
    // CPU-visible register interface ($2100-$213F)
    // ------------------------------------------------------------------

    pub fn read_reg(&mut self, reg: u16) -> u8 {
        match reg {
            // Mode 7's multiplier: M7A times the high byte of M7B.
            0x2134..=0x2136 => {
                let product = self.m7a as i32 * (self.m7b >> 8) as i32;
                (product >> ((reg - 0x2134) * 8)) as u8
            }
            0x2137 => {
                self.ophct = self.hcounter;
                self.opvct = self.vcounter;
                self.slhv_latch = true;
                0
            }
            0x2138 => {
                let v = self.oam[oam_index(self.oam_addr)];
                self.oam_addr = (self.oam_addr + 1) & 0x3FF;
                v
            }
            0x2139 => {
                let v = self.vram_read_buf as u8;
                if self.vmain & 0x80 == 0 {
                    self.vram_prefetch();
                    self.vram_addr = self.vram_addr_step();
                }
                v
            }
            0x213A => {
                let v = (self.vram_read_buf >> 8) as u8;
                if self.vmain & 0x80 != 0 {
                    self.vram_prefetch();
                    self.vram_addr = self.vram_addr_step();
                }
                v
            }
            0x213B => {
                let i = (self.cgram_addr as usize) & 0xFF;
                let c = self.cgram[i];
                if self.cgram_latch == 0 {
                    self.cgram_latch = 1;
                    (c & 0xFF) as u8
                } else {
                    self.cgram_latch = 0;
                    self.cgram_addr = self.cgram_addr.wrapping_add(1);
                    ((c >> 8) & 0x7F) as u8
                }
            }
            0x213C => {
                if !self.h_latch_hi {
                    self.h_latch_hi = true;
                    (self.ophct & 0xFF) as u8
                } else {
                    self.h_latch_hi = false;
                    ((self.ophct >> 8) & 1) as u8
                }
            }
            0x213D => {
                if !self.v_latch_hi {
                    self.v_latch_hi = true;
                    (self.opvct & 0xFF) as u8
                } else {
                    self.v_latch_hi = false;
                    ((self.opvct >> 8) & 1) as u8
                }
            }
            0x213E => 0x01,
            0x213F => {
                let mut v = 0x03;
                if self.field {
                    v |= 0x80;
                }
                if self.slhv_latch {
                    v |= 0x40;
                }
                self.slhv_latch = false;
                self.h_latch_hi = false;
                self.v_latch_hi = false;
                v
            }
            _ => 0,
        }
    }

    pub fn write_reg(&mut self, reg: u16, value: u8) {
        match reg {
            0x2100 => {
                self.inidisp = value;
                self.forced_blank = value & 0x80 != 0;
                self.bright = value & 0x0F;
            }
            0x2101 => self.obsel = value,
            0x2102 => {
                self.oam_reload = (self.oam_reload & 0xFF00) | value as u16;
                self.reload_oam_addr();
            }
            0x2103 => {
                self.oam_reload = (self.oam_reload & 0x00FF) | ((value & 0x81) as u16) << 8;
                self.reload_oam_addr();
            }
            0x2104 => {
                // The low table is written a word at a time, the high table
                // byte by byte.
                let at = oam_index(self.oam_addr);
                if at & 1 == 0 {
                    self.oam_low = value;
                }
                if at >= 0x200 {
                    self.oam[at] = value;
                } else if at & 1 != 0 {
                    self.oam[at - 1] = self.oam_low;
                    self.oam[at] = value;
                }
                self.oam_addr = (self.oam_addr + 1) & 0x3FF;
            }
            0x2105 => self.bgmode = value,
            0x2106 => {
                if self.mosaic & 15 == 0 {
                    // Switching it on starts a row of blocks on the next line.
                    (self.mosaic_row, self.mosaic_left) = (0, 0);
                }
                self.mosaic = value;
            }
            0x2107..=0x210A => self.bg_sc[(reg - 0x2107) as usize] = value,
            0x210B => {
                self.bg_nba[0] = value & 0x0F;
                self.bg_nba[1] = value >> 4;
            }
            0x210C => {
                self.bg_nba[2] = value & 0x0F;
                self.bg_nba[3] = value >> 4;
            }
            0x210D..=0x2114 => {
                let bg = ((reg - 0x210D) / 2) as usize;
                let is_vert = (reg - 0x210D) & 1 != 0;
                let (new, latch) = ((value as u16) << 8, self.bgofs_latch as u16);
                if is_vert {
                    self.bg_vofs[bg] = new | latch;
                } else {
                    self.bg_hofs[bg] = new | (latch & !7) | (self.bg_hofs[bg] >> 8 & 7);
                }
                self.bgofs_latch = value;
                if bg == 0 {
                    // BG1's scroll registers are Mode 7's too.
                    self.m7_latch = value;
                }
            }
            0x2115 => self.vmain = value,
            0x2116 => {
                self.vram_addr = (self.vram_addr & 0xFF00) | value as u16;
                self.vram_prefetch();
            }
            0x2117 => {
                self.vram_addr = (self.vram_addr & 0x00FF) | ((value as u16) << 8);
                self.vram_prefetch();
            }
            0x2118 => {
                // VMDATAL always writes the low byte; VMAIN.7 picks which
                // access (low or high) bumps the word address.
                let addr = self.vram_translated();
                self.vram[addr] = (self.vram[addr] & 0xFF00) | value as u16;
                self.vram_latch = value;
                if self.vmain & 0x80 == 0 {
                    self.vram_addr = self.vram_addr_step();
                }
            }
            0x2119 => {
                let addr = self.vram_translated();
                self.vram[addr] = (self.vram[addr] & 0x00FF) | ((value as u16) << 8);
                if self.vmain & 0x80 != 0 {
                    self.vram_addr = self.vram_addr_step();
                }
            }
            0x211A => self.m7_sel = value,
            0x211B => self.write_m7(0, value),
            0x211C => self.write_m7(1, value),
            0x211D => self.write_m7(2, value),
            0x211E => self.write_m7(3, value),
            0x211F => self.write_m7(4, value),
            0x2120 => self.write_m7(5, value),
            0x2121 => {
                self.cgram_addr = value;
                self.cgram_latch = 0;
            }
            0x2122 => {
                let idx = self.cgram_addr as usize & 0xFF;
                if self.cgram_latch == 0 {
                    self.cgram_low = value;
                    self.cgram_latch = 1;
                } else {
                    self.cgram[idx] =
                        self.cgram_low as u16 | ((value & 0x7F) as u16) << 8;
                    self.cgram_addr = self.cgram_addr.wrapping_add(1);
                    self.cgram_latch = 0;
                }
            }
            0x2123 => self.w12sel = value,
            0x2124 => self.w34sel = value,
            0x2125 => self.wobjsel = value,
            0x2126..=0x2129 => self.wh[(reg - 0x2126) as usize] = value,
            0x212A => self.wbglog = value,
            0x212B => self.wobjlog = value,
            0x212C => self.tm = value,
            0x212D => self.ts = value,
            0x212E => self.tmw = value,
            0x212F => self.tsw = value,
            0x2130 => self.cgws = value,
            0x2131 => self.cgadsub = value,
            0x2132 => {
                for channel in 0..3 {
                    if value & (0x20 << channel) != 0 {
                        let shift = channel * 5;
                        self.fixed_color &= !(31 << shift);
                        self.fixed_color |= ((value & 31) as u16) << shift;
                    }
                }
            }
            0x2133 => self.setini = value,
            _ => {}
        }
    }

    /// The Mode 7 registers are 16 bits wide and written low byte first,
    /// through a latch they all share.
    fn write_m7(&mut self, which: u8, value: u8) {
        self.set_m7(which, i16::from_le_bytes([self.m7_latch, value]));
        self.m7_latch = value;
    }

    fn set_m7(&mut self, which: u8, v: i16) {
        match which {
            0 => self.m7a = v,
            1 => self.m7b = v,
            2 => self.m7c = v,
            3 => self.m7d = v,
            4 => self.m7x = v,
            _ => self.m7y = v,
        }
    }

    fn vram_translated(&self) -> usize {
        let addr = self.vram_addr as usize & 0x7FFF;
        // The remapped modes rotate the low 8, 9 or 10 bits left by three, so
        // that bitmap data can be sent in order.
        let bits = match (self.vmain >> 2) & 3 {
            0 => return addr,
            n => 7 + n,
        };
        let mask = (1 << bits) - 1;
        let low = addr & mask;
        (addr & !mask) | ((low << 3 | low >> (bits - 3)) & mask)
    }

    fn vram_addr_step(&self) -> u16 {
        let step = match self.vmain & 3 {
            0 => 1,
            1 => 32,
            _ => 128,
        };
        self.vram_addr.wrapping_add(step) & 0x7FFF
    }

    fn vram_prefetch(&mut self) {
        let addr = self.vram_translated();
        self.vram_read_buf = self.vram[addr];
    }

    // ------------------------------------------------------------------
    // Colour conversion
    // ------------------------------------------------------------------

    /// CGRAM colour index (0-255) to 24-bit RGB.
    pub fn cgram_rgb(&self, index: u8) -> (u8, u8, u8) {
        let c = self.cgram[index as usize];
        (
            ((c & 0x1F) as u32 * 255 / 31) as u8,
            (((c >> 5) & 0x1F) as u32 * 255 / 31) as u8,
            (((c >> 10) & 0x1F) as u32 * 255 / 31) as u8,
        )
    }

    /// 5-bit channel -> output byte for the current master brightness, the
    /// same `v*255/31 * (bright+1) >> 4` as [`Ppu::scale`] but looked up.
    fn brightness_lut(&self) -> [u32; 32] {
        let k = self.bright as u32;
        let mut lut = [0u32; 32];
        for (v, e) in lut.iter_mut().enumerate() {
            *e = (((v * 255 / 31) as u32) * (k + 1)) >> 4;
        }
        lut
    }

    // ------------------------------------------------------------------
    // Window logic
    // ------------------------------------------------------------------

    /// Window mask for one layer over a whole line: 0xFF where the pixel is
    /// inside the combined window, 0 elsewhere. `sel` is the layer's 4-bit
    /// area field (W1 invert, W1 enable, W2 invert, W2 enable), `logic` the
    /// 2-bit OR/AND/XOR/XNOR combine. With neither window enabled nothing is
    /// inside.
    fn window_mask(&self, sel: u8, logic: u8) -> [u8; HIRES_W] {
        // Window X coordinates are counted in full pixels.
        let area = |n: usize| -> [u8; SCREEN_W] {
            let invert = if sel & (1 << (n * 2)) != 0 { 0xFF } else { 0 };
            let mut m = [invert; SCREEN_W];
            let (l, r) = (self.wh[n * 2] as usize, self.wh[n * 2 + 1] as usize);
            if l <= r {
                m[l..=r].fill(!invert);
            }
            m
        };
        let m = match (sel & 2 != 0, sel & 8 != 0) {
            (true, true) => {
                let (mut a, b) = (area(0), area(1));
                for (a, b) in a.iter_mut().zip(b) {
                    *a = match logic {
                        0 => *a | b,
                        1 => *a & b,
                        2 => *a ^ b,
                        _ => !(*a ^ b),
                    };
                }
                a
            }
            (true, false) => area(0),
            (false, true) => area(1),
            _ => [0; SCREEN_W],
        };
        let mut out = [0; HIRES_W];
        if self.true_hires() {
            // A full pixel spans two output dots.
            for (o, m) in out.as_chunks_mut::<2>().0.iter_mut().zip(m) {
                o.fill(m);
            }
        } else {
            out[..SCREEN_W].copy_from_slice(&m);
        }
        out
    }

    /// The window mask of a BG (0-3) or the sprites (4).
    fn layer_window(&self, layer: usize) -> [u8; HIRES_W] {
        let (sel, logic) = match layer {
            0 => (self.w12sel, self.wbglog),
            1 => (self.w12sel >> 4, self.wbglog >> 2),
            2 => (self.w34sel, self.wbglog >> 4),
            3 => (self.w34sel >> 4, self.wbglog >> 6),
            _ => (self.wobjsel, self.wobjlog),
        };
        self.window_mask(sel & 15, logic & 3)
    }

    /// The colour-math window mask (0xFF = inside).
    fn math_window(&self) -> [u8; HIRES_W] {
        self.window_mask(self.wobjsel >> 4, (self.wobjlog >> 2) & 3)
    }

    // ------------------------------------------------------------------
    // Rendering
    // ------------------------------------------------------------------

    /// Render one visible scanline `y` (0..223, or 238 in overscan mode) into the frame.
    pub fn render_line(&mut self, y: usize) {
        self.begin_line(y);
        let w = self.display_width();
        self.render_columns(y, 0, w);
    }

    /// Render columns `[from, to)` of visible scanline `y`, using the
    /// register state as it is right now. The machine calls this in pieces
    /// when the CPU writes a PPU register mid-scanline, so scroll splits,
    /// brightness changes and similar effects land on the right pixel.
    pub fn render_columns(&mut self, y: usize, from: usize, to: usize) {
        let true_hires = self.true_hires();
        let pseudo = self.pseudo_hires();
        if !(self.top..self.top + SCREEN_H).contains(&y) {
            return;
        }
        let base = self.frame_row(y);
        if from == 0 && self.hires() != self.wide {
            self.widen(y - self.top);
        }

        // Map output pixels to layer columns.
        let (lfrom, lto) = if true_hires {
            (from.min(HIRES_W), to.min(HIRES_W))
        } else if pseudo {
            ((from / 2).min(SCREEN_W), to.div_ceil(2).min(SCREEN_W))
        } else {
            (from.min(SCREEN_W), to.min(SCREEN_W))
        };
        if lfrom >= lto {
            return;
        }
        if self.forced_blank || self.bright == 0 {
            let scale = if self.wide && !self.hires() { 2 } else { 1 };
            let to = to.min(self.display_width());
            self.frame[base + from * scale..base + to * scale].fill(0);
            return;
        }

        let mut scratch = self.scratch.take().unwrap_or_else(|| Box::new(Scratch::new()));
        self.draw_line(y, lfrom, lto, &mut scratch);
        self.scratch = Some(scratch);
        if self.wide && !self.hires() {
            double(&mut self.frame[base..base + HIRES_W], lfrom, lto);
        }
    }

    /// The picture turns out to have hi-res lines after `y` normal ones, or
    /// has them already: make the whole of it 512 dots wide.
    fn widen(&mut self, y: usize) {
        if !self.wide {
            self.wide = true;
            for row in self.frame.as_chunks_mut::<HIRES_W>().0.iter_mut().take(y) {
                double(row, 0, SCREEN_W);
            }
        }
    }

    /// Draw layer columns `[from, to)` of line `y` into the frame.
    fn draw_line(&mut self, y: usize, from: usize, to: usize, s: &mut Scratch) {
        let true_hires = self.true_hires();
        let pseudo = self.pseudo_hires();
        let mode = self.bgmode & 7;
        let depths = Depths::new(mode, self.bgmode & 8 != 0);

        // The sub screen supplies the even half-pixels in hires modes, and
        // the colour-math source otherwise.
        let sub_bg_enable = self.cgws & 0x02 != 0;
        let sub_on = true_hires || pseudo || (sub_bg_enable && self.ts & 0x1F != 0);

        // Both screens show the same layer pixels, so draw each layer once.
        let needed = self.tm | if sub_on { self.ts } else { 0 };
        self.render_bgs(y, mode, &mut s.bg, from, to, needed, &depths);
        if needed & 0x10 != 0 {
            let first = if self.oam_reload & 0x8000 != 0 { self.oam_reload >> 1 & 127 } else { 0 };
            s.sprites.update(&self.oam, self.obsel, first as u8, self.setini & 2 != 0);
            self.render_objs(y, s.sprites.on_line(y), &mut s.obj, from, to, &depths);
        }
        self.compose(&mut s.main, &s.bg, &s.obj, mode, self.tm, self.tmw, from, to);
        if sub_on {
            self.compose(&mut s.sub, &s.bg, &s.obj, mode, self.ts, self.tsw, from, to);
        }

        let row = self.frame_row(y);
        let columns = from + PAD..to + PAD;
        let main = &s.main.color[columns.clone()];
        let sub = &s.sub.color[columns.clone()];
        if s.pal_bright != self.bright || s.pal_cgram != self.cgram {
            let lut = self.brightness_lut();
            for (i, &c) in self.cgram.iter().enumerate() {
                s.pal_math[i] = spread(c);
                s.pal[i] = output(&lut, spread(c));
            }
            s.pal_cgram = self.cgram;
            s.pal_bright = self.bright;
        }
        // Direct colour is for the 8-bit pixels of BG1.
        let direct = self.direct_colour(mode);
        let is_direct = |depth: u8| depths.math_bit[(depth >> 3) as usize] == 1;
        // Colour 0, where every layer is transparent, is the backdrop.
        let pixel = |c: u8| s.pal[c as usize];
        let math = self.cgadsub & 0x3F != 0 || self.cgws >> 6 != 0;
        if math && (true_hires || pseudo) {
            self.hires_math(row, from, to, s, &depths);
            return;
        }

        if true_hires {
            // 512-wide: even output dots come from the sub screen, odd dots
            // from the main screen.
            let out = &mut self.frame[row + from..row + to];
            for (i, (out, (&m, &sc))) in out.iter_mut().zip(main.iter().zip(sub)).enumerate() {
                *out = pixel(if (from + i) & 1 == 0 { sc } else { m });
            }
            return;
        }
        if direct && (pseudo || !math) {
            // The two cases below, for pixels that may not be in the palette.
            let lut = self.brightness_lut();
            let pixel = |screen: &Pixels, x: usize| {
                let (c, d) = (screen.color[x + PAD], screen.depth[x + PAD]);
                if is_direct(d) { output(&lut, direct_colour(c, d & 7)) } else { pixel(c) }
            };
            for x in from..to {
                if pseudo {
                    self.frame[row + x * 2] = pixel(&s.sub, x);
                    self.frame[row + x * 2 + 1] = pixel(&s.main, x);
                } else {
                    self.frame[row + x] = pixel(&s.main, x);
                }
            }
            return;
        }
        if pseudo {
            // Pseudo-hires: the 256-wide layers are split across the even
            // (sub) and odd (main) output dots.
            let out = &mut self.frame[row + from * 2..row + to * 2];
            for (out, (&m, &sc)) in out.as_chunks_mut::<2>().0.iter_mut().zip(main.iter().zip(sub)) {
                *out = [pixel(sc), pixel(m)];
            }
            return;
        }
        // The common case: no colour math and no forced black is one palette
        // lookup per pixel.
        if !math {
            let out = &mut self.frame[row + from..row + to];
            for (out, &c) in out.iter_mut().zip(main) {
                *out = s.pal[c as usize];
            }
            return;
        }

        // --- colour math ---
        let (math_in, shown_in, window) = self.math_regions();
        // CGADSUB's layer enables, by the depth of the pixel on top. Sprites
        // take part with palettes 4-7 only.
        let mask = |on: bool| if on { u32::MAX } else { 0 };
        let math_on = depths.math_bit.map(|bit| mask(self.cgadsub & bit != 0));
        let not_obj = depths.math_bit.map(|bit| mask(bit != 0x10));
        let math_in = math_in.map(mask);
        let shown_in = shown_in.map(mask);
        // Div2 is forced off on a transparent sub screen with the sub BG/OBJ
        // enable on; it stays on for the fixed backdrop.
        let half = self.cgadsub & 0x40 != 0;
        let half_sub = mask(half);
        let half_fixed = mask(half && !sub_bg_enable);
        let subtract = self.cgadsub & 0x80 != 0;
        // Transparent sub screen: the COLDATA fixed colour.
        let fixed = spread(self.fixed_color);
        let lut = self.brightness_lut();
        let window = &window[from..to];
        let depth = &s.main.depth[columns];

        // Three passes: look everything up, do the arithmetic without a
        // single branch (it vectorises), then convert to output pixels.
        let n = to - from;
        let mut top = [0u32; SCREEN_W];
        let mut other = [fixed; SCREEN_W];
        let mut on = [0u32; SCREEN_W];
        let mut halve = [half_fixed; SCREEN_W];
        let mut shown = [0u32; SCREEN_W];
        for i in 0..n {
            let (mc, d, inside) = (main[i], (depth[i] >> 3 & 15) as usize, (window[i] & 1) as usize);
            // Forced black still takes part in the math, but is not halved.
            shown[i] = shown_in[inside];
            top[i] = s.pal_math[mc as usize] & shown[i];
            on[i] = math_on[d] & math_in[inside] & (not_obj[d] | mask(mc & 0x40 != 0));
        }
        if sub_on {
            for i in 0..n {
                let sc = sub[i];
                let opaque = mask(sc != 0);
                other[i] = (s.pal_math[sc as usize] & opaque) | (fixed & !opaque);
                halve[i] = (half_sub & opaque) | (half_fixed & !opaque);
            }
        }
        if direct {
            for i in 0..n {
                if is_direct(depth[i]) {
                    top[i] = direct_colour(main[i], depth[i] & 7) & shown[i];
                }
                let d = s.sub.depth[from + PAD + i];
                if sub_on && is_direct(d) {
                    other[i] = direct_colour(sub[i], d & 7);
                }
            }
        }
        for i in 0..SCREEN_W {
            let (c, other) = (top[i], other[i]);
            let mixed = mix(c, other, subtract, halve[i] & shown[i]);
            top[i] = (mixed & on[i]) | (c & !on[i]);
        }
        let out = &mut self.frame[row + from..row + to];
        for i in 0..n {
            out[i] = output(&lut, top[i]);
        }
    }

    /// Where math is allowed (CGWSEL bits 5-4) and where the main screen is not
    /// forced black (bits 7-6), for a pixel [outside, inside] the math window,
    /// and that window.
    fn math_regions(&self) -> ([bool; 2], [bool; 2], [u8; HIRES_W]) {
        const REGION: [[bool; 2]; 4] = [[true, true], [false, true], [true, false], [false, false]];
        let math_in = REGION[((self.cgws >> 4) & 3) as usize];
        let shown_in = REGION[(self.cgws >> 6) as usize];
        let window = if math_in[0] != math_in[1] || shown_in[0] != shown_in[1] {
            self.math_window()
        } else {
            [0; HIRES_W]
        };
        (math_in, shown_in, window)
    }

    /// Colour math in hi-res, where each full pixel is a sub screen dot and
    /// then a main screen dot. The main dot mixes as in the other modes. The
    /// sub dot mixes too, but with the main pixel to its left and by that
    /// one's rules (ares `DAC::below`).
    fn hires_math(&mut self, row: usize, from: usize, to: usize, s: &Scratch, depths: &Depths) {
        // Dots per layer pixel, and the distance from a sub to its main dot.
        let (dots, main_dot) = if self.true_hires() { (2, 1) } else { (1, 0) };
        let direct = self.direct_colour(self.bgmode & 7);
        let colour = |screen: &Pixels, x: usize| {
            let (c, d) = (screen.color[x + PAD], screen.depth[x + PAD]);
            if direct && depths.math_bit[(d >> 3) as usize] == 1 {
                direct_colour(c, d & 7)
            } else {
                s.pal_math[c as usize]
            }
        };
        let (math_in, shown_in, window) = self.math_regions();
        let with_sub = self.cgws & 2 != 0;
        let half = self.cgadsub & 0x40 != 0;
        let subtract = self.cgadsub & 0x80 != 0;
        let fixed = spread(self.fixed_color);
        let lut = self.brightness_lut();

        /// What a main pixel decides for itself and the sub dot after it.
        struct Rules { main: u32, shown: u32, on: bool, with_other: bool, halve: u32 }
        let rules = |x: usize| {
            let at = x * dots + main_dot;
            let inside = usize::from(window[x * dots] & 1);
            let bit = depths.math_bit[(s.main.depth[at + PAD] >> 3) as usize];
            // Sprites take part with palettes 4-7 only.
            let takes_part = bit != 0x10 || s.main.color[at + PAD] & 0x40 != 0;
            let transparent = s.sub.depth[x * dots + PAD] == 0;
            Rules {
                main: colour(&s.main, at),
                shown: if shown_in[inside] { u32::MAX } else { 0 },
                on: self.cgadsub & bit != 0 && takes_part && math_in[inside],
                with_other: with_sub && !transparent,
                halve: if half && shown_in[inside] && !(with_sub && transparent) { u32::MAX } else { 0 },
            }
        };
        let blend = |r: &Rules, c: u32, other: u32| {
            let c = c & r.shown;
            if r.on { mix(c, if r.with_other { other } else { fixed }, subtract, r.halve) } else { c }
        };
        // Nothing is to the left of the first dot: it shows as it is.
        let (first, last) = (from / dots, to / dots);
        let mut left = match first.checked_sub(1) {
            Some(x) => rules(x),
            None => Rules { main: 0, shown: u32::MAX, on: false, with_other: false, halve: 0 },
        };
        for x in first..last {
            let sub = colour(&s.sub, x * dots);
            let here = rules(x);
            self.frame[row + x * 2] = output(&lut, blend(&left, sub, left.main));
            self.frame[row + x * 2 + 1] = output(&lut, blend(&here, here.main, sub));
            left = here;
        }
    }

    /// Merge the layers enabled in `enable` (TM/TS) into one screen, hiding
    /// what the window mask register `windowed` (TMW/TSW) masks off.
    #[allow(clippy::too_many_arguments)]
    fn compose(
        &self,
        out: &mut Pixels,
        bg: &[Pixels; 4],
        obj: &Pixels,
        mode: u8,
        enable: u8,
        windowed: u8,
        from: usize,
        to: usize,
    ) {
        // Whole blocks: the extra columns are scratch nobody reads.
        let (from, to) = (from & !15, to.next_multiple_of(16));
        out.color[from + PAD..to + PAD].fill(0);
        out.depth[from + PAD..to + PAD].fill(0);
        for (layer, src) in bg.iter().chain([obj]).enumerate() {
            if enable & (1 << layer) == 0 || (layer < 4 && !self.bg_exists(mode, layer)) {
                continue;
            }
            let window = (windowed & (1 << layer) != 0).then(|| self.layer_window(layer));
            out.merge(src, from, to, window.as_ref());
        }
    }

    /// BG1's pixels are colours themselves (CGWSEL bit 0, 8-bit modes only).
    fn direct_colour(&self, mode: u8) -> bool {
        self.cgws & 1 != 0 && matches!(mode, 3 | 4 | 7)
    }

    /// Width of BG `b`'s mosaic blocks in dots, if its mosaic is on. Blocks
    /// of one pixel still are two dots wide in hi-res.
    fn mosaic_size(&self, b: usize) -> Option<usize> {
        let size = (self.mosaic >> 4) as usize + 1;
        (self.mosaic & (1 << b) != 0).then_some(size << u8::from(self.true_hires()))
    }

    fn bg_exists(&self, mode: u8, b: usize) -> bool {
        match mode {
            0..=1 => b < 3 || (mode == 0 && b == 3),
            2..=5 => b < 2,
            6 | 7 => b == 0 || (mode == 7 && b == 1),
            _ => false,
        }
    }

    fn bg_bpp(&self, mode: u8, b: usize) -> u8 {
        match mode {
            0 => 2,
            1 => if b == 2 { 2 } else { 4 },
            2 => 4,
            3 => if b == 0 { 8 } else { 4 },
            4 => if b == 0 { 8 } else { 2 },
            5 => if b == 0 { 4 } else { 2 },
            6 => 4,
            _ => 4,
        }
    }

    /// Render the background layers selected by `enable` (TM/TS bits).
    /// Disabled layers are skipped: the compositor never looks at them.
    #[allow(clippy::too_many_arguments)]
    fn render_bgs(
        &self,
        y: usize,
        mode: u8,
        layers: &mut [Pixels; 4],
        from: usize,
        to: usize,
        enable: u8,
        depths: &Depths,
    ) {
        if mode == 7 {
            if enable & 3 != 0 {
                self.render_mode7(y, layers, from, to, depths);
            }
            return;
        }
        let vram = self.vram_array();
        // Modes 5 and 6 have twice the lines when interlaced.
        let fields = self.true_hires() && self.setini & 1 != 0;
        for (b, out) in layers.iter_mut().enumerate() {
            if !self.bg_exists(mode, b) || enable & (1 << b) == 0 {
                continue;
            }
            let mosaic = self.mosaic_size(b);
            // A block is drawn from its first dot, even if that is done.
            let from = mosaic.map_or(from, |size| from - from % size);
            let hofs = (self.bg_hofs[b] & 0x3FF) as usize;
            let vofs = (self.bg_vofs[b] & 0x3FF) as usize;
            let layer = BgLayer {
                bpp: self.bg_bpp(mode, b),
                map: Map::new(self.bg_sc[b]),
                tile_base: (self.bg_nba[b] as usize) << 12,
                palette: if mode == 0 { b as u8 * 32 } else { 0 },
                tile16: self.bgmode & (0x10 << b) != 0,
                // True hires (modes 5/6): the layer is 512 pixels wide. A map
                // cell is 16 hi-res pixels: tiles `char` and `char+1` side by
                // side (hflip swaps them), and horizontal scroll is doubled.
                hires: mode == 5 || mode == 6,
                direct: b == 0 && self.direct_colour(mode),
                depth: depths.bg[b],
            };
            let scroll = if layer.hires { hofs << 1 } else { hofs };
            // The first visible line is line 1: line 0 is never shown.
            let mut line = y + 1;
            if mosaic.is_some() {
                line -= self.mosaic_row as usize;
            }
            if fields {
                line = line * 2 + usize::from(self.field && mosaic.is_none());
            }
            let sy = (line + vofs) & 0x3FF;

            // Offset-per-tile only applies to BG1/BG2 of modes 2, 4 and 6.
            // Everywhere else the scroll is constant, so step through the
            // line one tile at a time.
            if !matches!(mode, 2 | 4 | 6) || b >= 2 {
                let mut sx = (from + scroll) & 0x3FF;
                // Buffer index of the first tile's left edge (inside PAD).
                let mut at = from + PAD - (sx & 7);
                sx &= !7;
                while at < to + PAD {
                    let (color, depth) = Self::bg_tile_row(vram, &layer, sx, sy);
                    out.put_row(at, color, depth);
                    at += 8;
                    sx = (sx + 8) & 0x3FF;
                }
                if let Some(size) = mosaic {
                    out.mosaic(from, to, size);
                }
                continue;
            }

            // Offset-per-tile: BG3's map becomes a per-column table of h/v
            // scroll offsets. Bit 13 = BG1, bit 14 = BG2, bit 15 = vertical
            // (mode 4 only). Horizontal offsets come from the row at BG3's
            // scroll position, vertical ones from the row below (ares
            // `fetchOffset`).
            let table = Map::new(self.bg_sc[2]);
            let table_x = (self.bg_hofs[2] & 0x3FF) as usize >> 3;
            let table_y = (self.bg_vofs[2] & 0x3FF) as usize;
            let valid = 1u16 << (13 + b);
            let dots = usize::from(layer.hires);
            let fine = (hofs & 7) << dots;
            let mut x = from;
            while x < to {
                let mut sx = (x + scroll) & 0x3FF;
                let mut sy = sy;
                // The leftmost tile always scrolls normally; the table starts
                // at the second.
                let column = (x + fine) >> (3 + dots);
                if let Some(at) = column.checked_sub(1) {
                    let entry = |y: usize| table.entry(vram, table_x + at, y >> 3);
                    let h_entry = entry(table_y);
                    let v_entry = if mode == 4 { h_entry } else { entry(table_y + 8) };
                    let vertical = mode == 4 && h_entry & 0x8000 != 0;
                    if h_entry & valid != 0 && !vertical {
                        sx = (x + (((h_entry & 0x3F8) as usize) << dots) + fine) & 0x3FF;
                    }
                    if v_entry & valid != 0 && (vertical || mode != 4) {
                        sy = (line + (v_entry & 0x3FF) as usize) & 0x3FF;
                    }
                }
                // Up to the next tile edge.
                let run = (8 - ((x + fine) & 7)).min(8 - (sx & 7)).min(to - x);
                let (color, depth) = Self::bg_tile_row(vram, &layer, sx, sy);
                let shift = (sx & 7) * 8;
                let (color, depth) = ((color >> shift).to_le_bytes(), (depth >> shift).to_le_bytes());
                out.color[x + PAD..x + PAD + run].copy_from_slice(&color[..run]);
                out.depth[x + PAD..x + PAD + run].copy_from_slice(&depth[..run]);
                x += run;
            }
            if let Some(size) = mosaic {
                out.mosaic(from, to, size);
            }
        }
    }

    /// VRAM as a fixed-size array, so a masked index needs no bounds check.
    #[inline(always)]
    fn vram_array(&self) -> &[u16; VRAM_WORDS] {
        self.vram.first_chunk().expect("VRAM is VRAM_WORDS long")
    }

    /// The tile row covering layer position (sx, sy): eight packed CGRAM
    /// indices and eight packed depths (0 where transparent).
    #[inline(always)]
    fn bg_tile_row(vram: &[u16; VRAM_WORDS], l: &BgLayer, sx: usize, sy: usize) -> (u64, u64) {
        // A map cell is 16 dots wide in hi-res or with 16x16 tiles, and 16
        // high with 16x16 tiles; it then shows tiles `n`, `n+1`, `n+16` and
        // `n+17`, which a flip swaps too.
        let (wide, tall) = (l.hires || l.tile16, l.tile16);
        let entry = l.map.entry(vram, sx >> (3 + usize::from(wide)), sy >> (3 + usize::from(tall)));
        let mut tile = (entry & 0x3FF) as usize;
        let hflip = entry & 0x4000 != 0;
        let vflip = entry & 0x8000 != 0;
        if wide {
            tile += ((sx >> 3) & 1) ^ usize::from(hflip);
        }
        if tall {
            tile += (((sy >> 3) & 1) ^ usize::from(vflip)) * 16;
        }
        let tile = tile & 0x3FF;
        let py = if vflip { 7 - (sy & 7) } else { sy & 7 };
        let row = Self::decode_row(vram, l.tile_base, tile, l.bpp, py);
        if row == 0 {
            return (0, 0);
        }
        let row = if hflip { row.swap_bytes() } else { row };
        let opaque = nonzero_bytes(row);
        // 8bpp tiles carry the absolute CGRAM index; 2/4bpp add the palette
        // offset, whose bits never overlap the pixel's.
        let pal = if l.bpp == 8 { 0 } else { (((entry >> 10) & 7) as u64) << l.bpp | l.palette as u64 };
        let group = if l.direct { (entry >> 10) as u8 & 7 } else { 0 };
        let depth = (l.depth[((entry >> 13) & 1) as usize] | group) as u64;
        (row | ((pal * BYTES) & opaque), (depth * BYTES) & opaque)
    }

    /// Decode one 8-pixel row of a tile into packed raw colour indices (0 =
    /// transparent), leftmost pixel in the lowest byte.
    #[inline(always)]
    fn decode_row(vram: &[u16; VRAM_WORDS], tile_base: usize, tile: usize, bpp: u8, py: usize) -> u64 {
        let word = |i: usize| vram[(tile_base + i + py) & 0x7FFF];
        // Two bitplanes to a word: the lower one is the low byte.
        let pair = |w: u16| PLANE[(w & 0xFF) as usize] | PLANE[(w >> 8) as usize] << 1;
        match bpp {
            2 => pair(word(tile * 8)),
            4 => pair(word(tile * 16)) | pair(word(tile * 16 + 8)) << 2,
            _ => {
                let mut row = 0;
                for n in 0..4 {
                    row |= pair(word(tile * 32 + n * 8)) << (n * 2);
                }
                row
            }
        }
    }

    /// BG Mode 7: affine-transformed 8bpp bitmap. Mirrors ares `runMode7`:
    /// 13-bit signed clip of the centre/offset terms, 1024-pixel wrap with
    /// M7SEL repeat modes, and per-pixel colour index with bit 7 as priority
    /// for EXTBG (BG2).
    fn render_mode7(&self, y: usize, layers: &mut [Pixels; 4], from: usize, to: usize, depths: &Depths) {
        let a = self.m7a as i32;
        let b = self.m7b as i32;
        let c = self.m7c as i32;
        let d = self.m7d as i32;
        // The centre and the scroll are 13-bit signed numbers.
        let signed = |v: u16| ((v << 3) as i16 >> 3) as i32;
        let hcenter = signed(self.m7x as u16);
        let vcenter = signed(self.m7y as u16);
        let hoffset = signed(self.bg_hofs[0]);
        let voffset = signed(self.bg_vofs[0]);
        let hflip = self.m7_sel & 1 != 0;
        let vflip = self.m7_sel & 2 != 0;
        let repeat = (self.m7_sel >> 6) & 3;
        let extbg = self.setini & 0x40 != 0;
        let vram = &self.vram[..0x4000];

        // 13-bit sign extend: bits 12..0 with bit 12 as the sign.
        let clip = |n: i32| -> i32 {
            if n & 0x2000 != 0 { n | !1023 } else { n & 1023 }
        };

        let mosaic = [self.mosaic_size(0), self.mosaic_size(1)];
        // A block is drawn from its first dot, even if that is done.
        let start = |size: Option<usize>| size.map_or(from, |size| from - from % size);
        let from = start(mosaic[0]).min(start(mosaic[1]));
        let mut yy = y as i32 + 1;
        // Both layers go by BG1's bit here.
        if mosaic[0].is_some() {
            yy -= self.mosaic_row as i32;
        }
        if vflip {
            yy = 255 - yy;
        }

        let origin_x = ((a * clip(hoffset - hcenter)) & !63)
            + ((b * clip(voffset - vcenter)) & !63)
            + ((b * yy) & !63)
            + (hcenter << 8);
        let origin_y = ((c * clip(hoffset - hcenter)) & !63)
            + ((d * clip(voffset - vcenter)) & !63)
            + ((d * yy) & !63)
            + (vcenter << 8);

        for x in from..to {
            let xx = if hflip { 255 - x as i32 } else { x as i32 };
            let pixel_x = (origin_x + a * xx) >> 8;
            let pixel_y = (origin_y + c * xx) >> 8;
            let out_of_bounds = (pixel_x | pixel_y) & !1023 != 0;

            let tile_x = (pixel_x >> 3) & 0x7F;
            let tile_y = (pixel_y >> 3) & 0x7F;
            let tile_addr = (tile_y << 7) | tile_x;
            let palette_addr = ((((pixel_y & 7) << 3) | (pixel_x & 7)) & 0x3F) as usize;

            let tile = if repeat == 3 && out_of_bounds {
                0
            } else {
                (vram[tile_addr as usize & 0x3FFF] & 0xFF) as usize
            };
            let palette = if repeat == 2 && out_of_bounds {
                0
            } else {
                (vram[(tile << 6) | palette_addr] >> 8) as u8
            };
            // BG1: full 8-bit colour index, fixed priority (ares bg1 = 2).
            let [bg1, bg2, ..] = layers;
            bg1.color[x + PAD] = palette;
            bg1.depth[x + PAD] = if palette != 0 { depths.bg[0][0] } else { 0 };
            // EXTBG (SETINI bit 6): BG2 draws the same pixel with bit 7 as
            // its priority and the low 7 bits as a 128-colour palette index.
            let c = if extbg { palette & 0x7F } else { 0 };
            bg2.color[x + PAD] = c;
            bg2.depth[x + PAD] = if c != 0 { depths.bg[1][(palette >> 7) as usize] } else { 0 };
        }
        for (layer, size) in layers.iter_mut().zip(mosaic) {
            if let Some(size) = size {
                layer.mosaic(from, to, size);
            }
        }
    }

    /// Draw the sprites in `on_line` (front to back) on line `y`.
    fn render_objs(
        &self,
        y: usize,
        on_line: &[u8],
        out: &mut Pixels,
        from: usize,
        to: usize,
        depths: &Depths,
    ) {
        out.depth[from + PAD..to + PAD].fill(0);
        let vram = self.vram_array();
        let hires = self.true_hires();
        // OBSEL bits 2-0: the first name table, in 8K-word steps; bits 4-3:
        // the gap before the second one, in 4K-word steps.
        let name_base = ((self.obsel & 7) as usize) << 13;
        let second = 0x1000 * (((self.obsel >> 3) & 3) as usize + 1);

        // The hardware fetches tiles from the back sprite to the front one
        // and stops at the limit. Drawing in that order leaves the front
        // sprite on top, whatever the BG priorities of the two are.
        let mut tiles = 0usize;
        for i in on_line.iter().rev().map(|&i| i as usize) {
            // OAM: 128 4-byte entries. Byte 0 = X low, byte 1 = Y, byte 2 =
            // tile number, byte 3 = attributes. The 32 extra bytes hold the
            // X-high bit and size bit for each OBJ, two per byte.
            let [x_low, top, name, attr] = [0, 1, 2, 3].map(|n| self.oam[i * 4 + n]);
            let high = self.oam[0x200 + i / 4] >> ((i & 3) * 2);
            // X is 9 bits, two's complement: 0-255, or -256 to -1.
            let x = x_low as i32 - (high & 1) as i32 * 256;
            let (w, h) = OBJ_SIZES[(self.obsel >> 5) as usize][usize::from(high >> 1 & 1)];
            let (w, h) = (w as usize, h as usize);
            let mut row = (y.wrapping_sub(top as usize)) & 0xFF;
            if self.setini & 2 != 0 {
                // Half as high: each field shows every other row.
                row = row * 2 + usize::from(self.field);
            }
            if attr & 0x80 != 0 {
                // The tall sizes flip each square half on its own.
                row = if w == h { h - 1 - row } else { row ^ (w - 1) };
            }
            let hflip = attr & 0x40 != 0;
            let depth = depths.obj[((attr >> 4) & 3) as usize];
            let pal = 0x80 | ((attr >> 1) & 7) << 4;
            let table = name_base + if attr & 1 != 0 { second } else { 0 };
            // Tiles form a 16x16 grid that wraps in both directions.
            let name_y = ((name as usize >> 4) + row / 8) & 15;
            for tx in 0..w / 8 {
                let left = x + tx as i32 * 8;
                if left <= -8 || left >= SCREEN_W as i32 {
                    continue;
                }
                if tiles >= MAX_OBJ_TILES {
                    return;
                }
                tiles += 1;
                let col = if hflip { w / 8 - 1 - tx } else { tx };
                let tile = name_y << 4 | ((name as usize + col) & 15);
                let row = Self::decode_row(vram, table + tile * 16, 0, 4, row % 8);
                if row == 0 {
                    continue;
                }
                let row = if hflip { row.swap_bytes() } else { row };
                for (i, c) in row.to_le_bytes().into_iter().enumerate() {
                    let px = left + i as i32;
                    if c == 0 || !(0..SCREEN_W as i32).contains(&px) {
                        continue;
                    }
                    let px = px as usize;
                    // OBJ X is counted in full pixels; in true hires each
                    // sprite pixel therefore covers two output dots.
                    let dots = if hires { px * 2..px * 2 + 2 } else { px..px + 1 };
                    for dot in dots {
                        if dot >= from && dot < to {
                            out.color[dot + PAD] = pal | c;
                            out.depth[dot + PAD] = depth;
                        }
                    }
                }
            }
        }
    }

}

// --- save states -------------------------------------------------------

impl crate::ppu::Ppu {
    /// `picture`: include the finished frame.
    pub fn save(&self, w: &mut crate::state::Writer, picture: bool) {
        w.u8(self.inidisp);
        w.u8(self.obsel);
        w.u8(self.bgmode);
        w.u8(self.mosaic);
        w.bytes(&self.bg_sc);
        w.bytes(&self.bg_nba);
        for v in self.bg_hofs { w.u16(v); }
        for v in self.bg_vofs { w.u16(v); }
        w.u8(self.vmain);
        w.u16(self.vram_addr);
        w.u16(self.vram_read_buf);
        w.u8(self.vram_latch);
        w.u8(self.cgram_addr);
        w.u8(self.cgram_latch);
        w.u8(self.cgram_low);
        w.u16(self.oam_addr);
        w.u8(self.bgofs_latch);
        w.u16(self.m7a as u16);
        w.u16(self.m7b as u16);
        w.u16(self.m7c as u16);
        w.u16(self.m7d as u16);
        w.u16(self.m7x as u16);
        w.u16(self.m7y as u16);
        w.u8(self.m7_latch);
        w.u8(self.m7_sel);
        w.bytes(&self.wh);
        w.u8(self.w12sel);
        w.u8(self.w34sel);
        w.u8(self.wobjsel);
        w.u8(self.wbglog);
        w.u8(self.wobjlog);
        w.u8(self.tm);
        w.u8(self.ts);
        w.u8(self.tmw);
        w.u8(self.tsw);
        w.u8(self.cgws);
        w.u8(self.cgadsub);
        w.u8(0); // was COLDATA; see `save_v3`
        w.u8(self.setini);
        w.u16(self.vcounter);
        w.u16(self.hcounter);
        w.bool(self.field);
        w.bool(self.nmi_flag);
        w.u16(self.ophct);
        w.u16(self.opvct);
        w.bool(self.slhv_latch);
        w.bool(self.h_latch_hi);
        w.bool(self.v_latch_hi);
        w.u8(self.bright);
        w.bool(self.forced_blank);
        w.u16s(&self.vram);
        w.u16s(&self.cgram);
        w.bytes(&self.oam);
        if picture {
            // Of an interlaced picture only the first half; see `save_v4`.
            w.u32s(&self.frame[..HIRES_W * SCREEN_H]);
        }
    }

    /// What the state holds since version 3.
    pub fn save_v3(&self, w: &mut crate::state::Writer) {
        w.u16(self.fixed_color);
        w.u16(self.oam_reload);
        w.u8(self.oam_low);
        w.bool(self.wide);
    }

    /// What the state holds since version 4.
    pub fn save_v4(&self, w: &mut crate::state::Writer, picture: bool) {
        w.u8(self.mosaic_row);
        w.u8(self.mosaic_left);
        if picture {
            w.bool(self.tall);
            if self.tall {
                w.u32s(&self.frame[HIRES_W * SCREEN_H..]);
            }
        }
    }

    pub fn load_v4(&mut self, r: &mut crate::state::Reader, picture: bool) -> Result<(), String> {
        self.mosaic_row = r.u8()? & 15;
        self.mosaic_left = r.u8()? & 15;
        if picture {
            self.tall = r.bool()?;
            if self.tall {
                for v in self.frame[HIRES_W * SCREEN_H..].iter_mut() { *v = r.u32()?; }
            }
        }
        Ok(())
    }

    pub fn load_v3(&mut self, r: &mut crate::state::Reader, picture: bool) -> Result<(), String> {
        self.fixed_color = r.u16()?;
        self.oam_reload = r.u16()?;
        self.oam_low = r.u8()?;
        let wide = r.bool()?;
        // Without a picture, the one on screen stays, and its shape with it.
        if picture {
            self.wide = wide;
        }
        Ok(())
    }

    pub fn load(&mut self, r: &mut crate::state::Reader, picture: bool) -> Result<(), String> {
        self.inidisp = r.u8()?;
        self.obsel = r.u8()?;
        self.bgmode = r.u8()?;
        self.mosaic = r.u8()?;
        self.bg_sc.copy_from_slice(r.bytes(4)?);
        self.bg_nba.copy_from_slice(r.bytes(4)?);
        for v in self.bg_hofs.iter_mut() { *v = r.u16()?; }
        for v in self.bg_vofs.iter_mut() { *v = r.u16()?; }
        self.vmain = r.u8()?;
        self.vram_addr = r.u16()?;
        self.vram_read_buf = r.u16()?;
        self.vram_latch = r.u8()?;
        self.cgram_addr = r.u8()?;
        self.cgram_latch = r.u8()?;
        self.cgram_low = r.u8()?;
        self.oam_addr = r.u16()?;
        self.bgofs_latch = r.u8()?;
        self.m7a = r.u16()? as i16;
        self.m7b = r.u16()? as i16;
        self.m7c = r.u16()? as i16;
        self.m7d = r.u16()? as i16;
        self.m7x = r.u16()? as i16;
        self.m7y = r.u16()? as i16;
        self.m7_latch = r.u8()?;
        self.m7_sel = r.u8()?;
        self.wh.copy_from_slice(r.bytes(4)?);
        self.w12sel = r.u8()?;
        self.w34sel = r.u8()?;
        self.wobjsel = r.u8()?;
        self.wbglog = r.u8()?;
        self.wobjlog = r.u8()?;
        self.tm = r.u8()?;
        self.ts = r.u8()?;
        self.tmw = r.u8()?;
        self.tsw = r.u8()?;
        self.cgws = r.u8()?;
        self.cgadsub = r.u8()?;
        // Older states kept only the last COLDATA write.
        let coldata = r.u8()?;
        self.fixed_color = 0;
        self.write_reg(0x2132, coldata);
        self.setini = r.u8()?;
        self.vcounter = r.u16()?;
        self.hcounter = r.u16()?;
        self.field = r.bool()?;
        self.nmi_flag = r.bool()?;
        self.ophct = r.u16()?;
        self.opvct = r.u16()?;
        self.slhv_latch = r.bool()?;
        self.h_latch_hi = r.bool()?;
        self.v_latch_hi = r.bool()?;
        self.bright = r.u8()?;
        self.forced_blank = r.bool()?;
        for v in self.vram.iter_mut() { *v = r.u16()?; }
        for v in self.cgram.iter_mut() { *v = r.u16()?; }
        self.oam.copy_from_slice(r.bytes(544)?);
        if picture {
            self.tall = false;
            for v in self.frame[..HIRES_W * SCREEN_H].iter_mut() { *v = r.u32()?; }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FNV-1a of every case in `random_ppu_states`, fixed before the
    /// renderer speed work started.
    // 2026-12-24: bumped after the 5-bit colour-math precision fix (the old
    // 5->8->5 round trip turned every channel value 1..30 into one less).
    // Bumped again for the sprite X sign fix; the renderer from before the
    // depth-buffer rewrite gives the same value with that fix applied.
    // Bumped for the hardware fixes found with real games (plane order,
    // windows, priorities, tile sizes and more), each of which has a test.
    // Bumped for colour math in hi-res: only cases in modes 5/6 or pseudo
    // hi-res changed.
    const RANDOM_STATE_HASH: u64 = 0x449782e594c6b267;

    #[test]
    fn colour_math_keeps_full_5bit_precision() {
        // Colour 1 in a channel must stay 1 through math, not become 0 (the
        // old round trip 5->8->5 lost one on values 1..30).
        let mut p = Ppu::new();
        p.forced_blank = false;
        p.bright = 15;
        p.bgmode = 0;
        p.tm = 1;
        p.cgws = 0x02; // sub screen BG on -> colour math can run
        p.cgadsub = 0x81; // subtract the sub screen from BG1
        p.ts = 1;
        p.bg_sc[0] = 0;
        p.bg_nba[0] = 1;
        p.vram[0] = 0; // map entry: tile 0
        for row in 0..8 {
            p.vram[0x1000 + row] = 0x00FF; // colour 1 on every pixel
        }
        p.cgram[1] = 1; // red = 1
        p.render_line(0);
        // Main and sub are the same layer: 1 - 1 = 0. Without the sub screen
        // nothing is subtracted, and red must stay 1 (old code gave 0).
        assert_eq!(p.frame[0], 0);
        p.ts = 0;
        p.render_line(0);
        let px = p.frame[0];
        assert_eq!((px >> 16) & 0xFF, 8, "red 1 of 31 -> 8 of 255");
    }

    #[test]
    fn cgram_colour_conversion() {
        let mut p = Ppu::new();
        p.cgram[0] = 0x001F; // red
        assert_eq!(p.cgram_rgb(0), (255, 0, 0));
        p.cgram[1] = 0x7FFF; // white
        assert_eq!(p.cgram_rgb(1), (255, 255, 255));
    }

    #[test]
    fn scroll_latch_two_writes() {
        let mut p = Ppu::new();
        p.write_reg(0x210D, 0x00); // BG1HOFS low
        p.write_reg(0x210D, 0x01); // BG1HOFS high
        // BG1HOFS = (1 << 8) | (0 & ~7) | (0 & 7) = 0x100
        assert_eq!(p.bg_hofs[0], 0x100);
    }

    #[test]
    fn vram_write_increment() {
        let mut p = Ppu::new();
        // High-byte-first (VMAIN.7 = 1) is the normal way to write a word:
        // 2118 writes the low byte and does not increment, 2119 writes the
        // high byte and then bumps the address.
        p.vram_addr = 0;
        p.vmain = 0x80;
        p.write_reg(0x2118, 0x12);
        p.write_reg(0x2119, 0x34);
        assert_eq!(p.vram[0], 0x3412);
        assert_eq!(p.vram_addr, 1);
        // Low-byte-first (VMAIN.7 = 0): 2118 writes the low byte and bumps
        // the address, 2119 writes the high byte of the next word.
        p.vram_addr = 2;
        p.vmain = 0x00;
        p.write_reg(0x2118, 0x56);
        p.write_reg(0x2119, 0x78);
        assert_eq!(p.vram[2], 0x0056);
        assert_eq!(p.vram[3], 0x7800);
    }

    #[test]
    fn mode0_bg_tile_pixel() {
        let mut p = Ppu::new();
        p.bgmode = 0;
        p.tm = 1;
        p.inidisp = 0x0F; // full brightness, no forced blank
        p.forced_blank = false;
        p.bright = 15;
        p.cgram[1] = 0x001F;
        // BG1 map at 0, tiles at 0x1000: map entry tile 0.
        p.bg_sc[0] = 0;
        p.bg_nba[0] = 1;
        p.vram[0] = 0;
        // Tile 0, row 1, pixel 0: plane 0 is the low byte -> colour 1. The
        // first visible line is line 1, so that is what it shows.
        p.vram[0x1001] = 0x0080;
        p.render_line(0);
        assert_eq!(p.frame[..2], [0x00FF0000, 0]);
    }
    /// Mode 5 (true 512-pixel hires): a map entry covers 16 hi-res pixels
    /// using tiles `char` and `char+1`, output dots alternate sub (even) and
    /// main (odd).
    #[test]
    fn mode5_hires_tile_pair_and_dot_interleave() {
        let mut p = Ppu::new();
        p.bgmode = 5;
        p.tm = 1; // main = BG1 only
        p.ts = 0; // sub = nothing
        p.forced_blank = false;
        p.bright = 15;
        p.cgram[1] = 0x001F; // red
        p.cgram[2] = 0x03E0; // green
        p.bg_sc[0] = 0;
        p.bg_nba[0] = 1;
        // Map entry 0 = tile 0. Tile 0 = colour 1, tile 1 = colour 2.
        p.vram[0] = 0;
        for row in 0..8 {
            // bpp4 tile: w0 holds planes 0/1, w1 planes 2/3. 0x00FF = only
            // plane 0 set -> colour 1; 0xFF00 = only plane 1 -> colour 2.
            p.vram[0x1000 + row] = 0x00FF; // tile 0 -> colour 1
            p.vram[0x1000 + 8 + row] = 0x0000;
            p.vram[0x1010 + row] = 0xFF00; // tile 1 -> colour 2
            p.vram[0x1010 + 8 + row] = 0x0000;
        }
        p.render_line(0);
        // Main screen (odd dots) shows tile 0 = colour 1; the even dots are
        // the sub screen (empty -> colour 0).
        assert_eq!(p.frame[0], 0, "even dot is the empty sub screen");
        assert_eq!(p.frame[1], 0x00FF0000, "odd dot is main BG1 colour 1");
        // A map cell is 16 hi-res pixels: dots 0..7 use tile 0 (red) and
        // dots 8..15 tile 1 (green) on the odd (main) dots.
        assert_eq!(p.frame[7], 0x00FF0000, "dot 7 still tile 0");
        assert_eq!(p.frame[9], 0x0000FF00, "dot 9 is tile 1 green");
    }

    /// Mode 7 EXTBG: BG2 draws the same pixel as BG1 with bit 7 as priority
    /// and the low 7 bits as a 128-colour palette index.
    #[test]
    fn mode7_extbg_splits_priority_by_bit7() {
        let mut p = Ppu::new();
        p.bgmode = 7;
        p.setini = 0x40; // EXTBG
        p.tm = 3; // main = BG1 | BG2
        p.ts = 0;
        p.forced_blank = false;
        p.bright = 15;
        p.m7a = 0x0100;
        p.m7d = 0x0100;
        // Word 8: high byte = pixel 0 of row 1 of tile 0 (mode 7 tiles are 64
        // bytes, one byte per pixel), which the first visible line shows. 0x81 = low 7
        // bits 1 (BG2 palette colour 1) + bit 7 set (BG2 priority 1).
        p.vram[8] = 0x8100;
        p.cgram[1] = 0x001F; // red (BG2 palette index 1)
        p.cgram[0x81] = 0x0000; // BG1's 8-bit index lands on black
        p.render_line(0);
        assert_eq!(p.frame[0], 0x00FF0000);
    }



    /// Sprite X is 9 bits, signed: with the high bit clear 0-255 is on
    /// screen, with it set the sprite starts left of the screen. Nothing
    /// wraps from one edge to the other.
    #[test]
    fn sprite_x_high_bit_moves_it_off_the_left_edge() {
        let lit = |x_low: u8, x_high: u8| -> Vec<usize> {
            let mut p = Ppu::new();
            p.bgmode = 1;
            p.tm = 0x10;
            p.forced_blank = false;
            p.bright = 15;
            p.cgram[0x81] = 0x001F;
            p.oam[..512].fill(0xF0); // everything else below the screen
            p.oam[..4].copy_from_slice(&[x_low, 10, 1, 0]);
            p.oam[512] = x_high;
            p.vram[16] = 0x00FF; // tile 1, row 0: colour 1
            p.render_line(10);
            let row = &p.frame[10 * HIRES_W..][..SCREEN_W];
            (0..SCREEN_W).filter(|&x| row[x] != 0).collect()
        };
        assert_eq!(lit(10, 0), (10..18).collect::<Vec<_>>());
        assert_eq!(lit(252, 0), (252..256).collect::<Vec<_>>(), "clipped on the right");
        assert_eq!(lit(252, 1), (0..4).collect::<Vec<_>>(), "x = -4");
        assert_eq!(lit(100, 1), [], "x = -156");
    }

    /// Offset-per-tile: two neighbouring columns that show the same map cell
    /// with a different fine vertical scroll must each get their own row.
    #[test]
    fn offset_per_tile_fine_scroll_differs_between_columns() {
        let mut p = Ppu::new();
        p.bgmode = 2;
        p.tm = 1;
        p.forced_blank = false;
        p.bright = 15;
        p.cgram[1] = 0x001F; // red
        p.bg_nba[0] = 1;
        p.bg_sc[2] = 0x10; // offset table at 0x1000 words
        // Tile 0: only row 2 has colour 1; every map cell shows tile 0.
        p.bg_nba[0] = 2;
        p.vram[0x2002] = 0x00FF;
        // The table starts at the second column: columns 1 and 2 both show
        // map column 2 (H offsets 8 and 0), with vertical offsets 0 and 1.
        p.vram[0x1000] = 0x2000 | 8;
        p.vram[0x1001] = 0x2000;
        p.vram[0x1020] = 0x2000;
        p.vram[0x1021] = 0x2000 | 1;
        p.render_line(0);
        assert_eq!(p.frame[0], 0, "the first column never moves");
        assert_eq!(p.frame[8], 0, "column 1 shows the empty row 1");
        assert_eq!(p.frame[16], 0x00FF0000, "column 2 shows row 2");
    }

    /// A lit screen in `mode` that shows the layers in `tm`, with every
    /// palette entry a different colour.
    fn screen(mode: u8, tm: u8) -> Ppu {
        let mut p = Ppu::new();
        p.write_reg(0x2100, 15);
        p.bgmode = mode;
        p.tm = tm;
        for (i, c) in p.cgram.iter_mut().enumerate() {
            *c = i as u16;
        }
        p.oam[..512].fill(0xF0); // no sprites on screen
        p
    }

    /// The palette index behind each pixel of a line drawn by [`screen`].
    fn indices(p: &mut Ppu, y: usize) -> Vec<u8> {
        let lut: Vec<u32> = (0..=255).map(|i| output(&p.brightness_lut(), spread(i))).collect();
        p.render_line(y);
        let row = &p.frame[y * HIRES_W..][..SCREEN_W];
        row.iter().map(|px| lut.iter().position(|c| c == px).unwrap() as u8).collect()
    }

    #[test]
    fn bitplanes_are_in_hardware_order() {
        // Pixel n of the row has only bitplane n set.
        for (mode, planes) in [(0, 2), (1, 4), (3, 8)] {
            let mut p = screen(mode, 1);
            p.bg_nba[0] = 1;
            for plane in 0..planes {
                p.vram[0x1001 + plane / 2 * 8] |= (0x80 >> plane) << (plane % 2 * 8);
            }
            let want: Vec<u8> = (0..planes).map(|n| 1 << n).collect();
            assert_eq!(indices(&mut p, 0)[..planes], want, "mode {mode}");
        }
    }

    #[test]
    fn mode0_layers_have_their_own_palettes() {
        for bg in 0..4 {
            let mut p = screen(0, 1 << bg);
            p.bg_nba = [1; 4];
            p.vram[0] = 2 << 10; // palette 2
            p.vram[0x1001] = 0x0080;
            assert_eq!(indices(&mut p, 0)[0], bg * 32 + 2 * 4 + 1, "BG{}", bg + 1);
        }
    }

    #[test]
    fn large_tiles_cover_two_by_two() {
        // Row 1 of tiles 0, 1, 16 and 17 is colour 1, 2, 3 and 4.
        let mut p = screen(1, 1);
        p.write_reg(0x2105, 0x11);
        p.bg_nba[0] = 1;
        for (tile, planes) in [(0, [0xFF, 0]), (1, [0xFF00, 0]), (16, [0xFFFF, 0]), (17, [0, 0xFF])] {
            p.vram[0x1001 + tile * 16] = planes[0];
            p.vram[0x1009 + tile * 16] = planes[1];
        }
        p.vram[1] = 0x4000; // the second cell is flipped
        p.vram[2..32].fill(0x3FF);
        let shown = |p: &mut Ppu, y| indices(p, y).chunks(8).take(4).map(|c| c[0]).collect::<Vec<_>>();
        assert_eq!(shown(&mut p, 0), [1, 2, 2, 1]);
        assert_eq!(shown(&mut p, 8), [3, 4, 4, 3]);
    }

    #[test]
    fn mode1_bg3_priority_bit_puts_it_on_top() {
        for (bit, top) in [(0, 1), (8, 2)] {
            let mut p = screen(1 | bit, 5);
            p.bg_nba = [1, 0, 2, 0];
            p.bg_sc[2] = 0x0C;
            p.vram[0] = 0x2000;
            p.vram[0xC00] = 0x2000;
            p.vram[0x1001] = 0x0080; // BG1: colour 1
            p.vram[0x2001] = 0x8000; // BG3: colour 2
            assert_eq!(indices(&mut p, 0)[0], top);
        }
    }

    #[test]
    fn a_window_hides_what_is_inside_it() {
        let mut p = screen(0, 1);
        p.bg_nba[0] = 1;
        p.vram[0x1001] = 0x00FF;
        p.write_reg(0x212E, 1);
        assert!(indices(&mut p, 0).iter().all(|&c| c == 1), "no window is on");
        p.write_reg(0x2123, 2);
        p.write_reg(0x2126, 10);
        p.write_reg(0x2127, 20);
        let row = indices(&mut p, 0);
        assert!((0..256).all(|x| row[x] == u8::from(!(10..=20).contains(&x))));
    }

    #[test]
    fn coldata_writes_set_one_channel_at_a_time() {
        let mut p = Ppu::new();
        for v in [0x20 | 3, 0x40 | 5, 0x80 | 7] {
            p.write_reg(0x2132, v);
        }
        assert_eq!(p.fixed_color, 3 | 5 << 5 | 7 << 10);
    }

    #[test]
    fn colour_math_on_the_backdrop_and_forced_black() {
        let mut p = screen(0, 0);
        p.cgram[0] = 4;
        p.write_reg(0x2131, 0x60); // add half to the backdrop
        p.write_reg(0x2132, 0x20 | 2);
        p.render_line(0);
        assert_eq!(p.frame[0], output(&p.brightness_lut(), 3), "(4 + 2) / 2");
        p.write_reg(0x2130, 0xC0); // the main screen is black everywhere
        p.render_line(0);
        assert_eq!(p.frame[0], output(&p.brightness_lut(), 2), "0 + 2, not halved");
    }

    #[test]
    fn mode7_registers_are_16_bit_and_multiply() {
        let mut p = Ppu::new();
        for (reg, v) in [(0x211B, 0x34), (0x211B, 0xF2), (0x211C, 0x00), (0x211C, 0x7B)] {
            p.write_reg(reg, v);
        }
        let want = (0xF234u16 as i16 as i32 * 0x7B).to_le_bytes();
        assert_eq!([0x2134, 0x2135, 0x2136].map(|reg| p.read_reg(reg)), want[..3]);
    }

    #[test]
    fn vram_address_remapping_rotates_the_low_bits() {
        let mut p = Ppu::new();
        // Bits 7-5, 8-6 or 9-7 move to the bottom.
        for (vmain, addr, want) in [(4, 0x1FA1, 0x1F0D), (8, 0x1F81, 0x1E0E), (12, 0x1F81, 0x1C0F)] {
            p.vmain = vmain;
            p.vram_addr = addr;
            assert_eq!(p.vram_translated(), want, "VMAIN {vmain:#x}");
        }
    }

    #[test]
    fn oam_is_addressed_and_written_in_words() {
        let mut p = Ppu::new();
        p.write_reg(0x2102, 3);
        p.write_reg(0x2103, 0);
        p.write_reg(0x2104, 0x11);
        assert_eq!(p.oam[6], 0, "waits for the odd byte");
        p.write_reg(0x2104, 0x22);
        assert_eq!(p.oam[6..8], [0x11, 0x22]);
        p.write_reg(0x2103, 1);
        p.write_reg(0x2104, 0x33);
        assert_eq!(p.oam[0x206], 0x33, "the high table takes single bytes");
        p.write_reg(0x2102, 3);
        p.write_reg(0x2103, 0);
        assert_eq!([p.read_reg(0x2138), p.read_reg(0x2138)], [0x11, 0x22]);
    }

    #[test]
    fn sprites_use_the_second_name_table_and_wrap_inside_it() {
        let mut p = screen(1, 0x10);
        p.write_reg(0x2101, 0x08); // 8x8 and 16x16; second table 8K words up
        p.oam[..4].copy_from_slice(&[0, 0, 0x0F, 1]);
        p.oam[512] = 2; // 16x16
        p.vram[0x2000 + 0x0F * 16] = 0x0080;
        p.vram[0x2000] = 0x8000; // column 16 is column 0 of the same row
        let row = indices(&mut p, 0);
        assert_eq!((row[0], row[8]), (0x81, 0x82), "Y 0 is the first visible line");
    }

    #[test]
    fn the_first_sprite_covers_later_ones_of_higher_priority() {
        let mut p = screen(1, 0x10);
        p.oam[..8].copy_from_slice(&[0, 0, 1, 0x00, 0, 0, 2, 0x30]);
        p.vram[16] = 0x00FF;
        p.vram[32] = 0xFF00;
        assert_eq!(indices(&mut p, 0)[0], 0x81);
        // $2103 bit 7: the addressed sprite is the first one.
        p.write_reg(0x2102, 2);
        p.write_reg(0x2103, 0x80);
        assert_eq!(indices(&mut p, 0)[0], 0x82);
    }

    #[test]
    fn a_frame_with_some_hires_lines_is_wide_throughout() {
        let mut p = screen(0, 1);
        p.bg_nba[0] = 1;
        p.vram[0x1000..0x1008].fill(0x0080);
        p.begin_frame();
        for y in 0..SCREEN_H {
            p.bgmode = if (100..150).contains(&y) { 5 } else { 0 };
            p.render_line(y);
        }
        assert_eq!(p.frame_width(), HIRES_W);
        for y in [0, 99, 150, 223] {
            let lit: Vec<bool> = p.frame[y * HIRES_W..][..HIRES_W].iter().map(|&px| px != 0).collect();
            assert!((0..HIRES_W).all(|x| lit[x] == (x % 16 < 2)), "line {y}");
        }
    }

    /// A screen of random tiles, scrolls and colours: backgrounds only,
    /// without windows or colour math.
    fn noise(mode: u8, seed: u32) -> Ppu {
        let mut n = seed;
        let mut next = move || {
            n = n.wrapping_mul(1664525).wrapping_add(1013904223);
            (n >> 15) as u16
        };
        let mut p = Ppu::new();
        (p.forced_blank, p.bright) = (false, 15);
        p.bgmode = mode | (next() as u8 & 0xF8);
        (p.tm, p.ts) = (0x0F, 0x0F);
        for b in 0..4 {
            p.bg_sc[b] = next() as u8;
            p.bg_nba[b] = next() as u8 & 7;
            (p.bg_hofs[b], p.bg_vofs[b]) = (next(), next());
        }
        (p.m7a, p.m7b, p.m7c, p.m7d) = (300, next() as i16 >> 8, -90, 200);
        p.m7_sel = next() as u8;
        p.vram.fill_with(&mut next);
        p.cgram = std::array::from_fn(|_| next() & 0x7FFF);
        p
    }

    /// Every pixel of a mosaic picture is the top left one of its block in
    /// the plain picture, also when the line is drawn in pieces. In hi-res
    /// the blocks are counted in full pixels, two dots each.
    #[test]
    fn mosaic_repeats_the_first_pixel_of_each_block() {
        for mode in 0..8 {
            for (size, setini) in [(1, 0), (2, 0x40), (5, 8), (7, 0), (16, 0)] {
                let mut p = noise(mode, mode as u32 * 77 + size as u32);
                p.setini = setini;
                p.begin_frame();
                (0..SCREEN_H).for_each(|y| p.render_line(y));
                let plain = p.frame.clone();
                p.mosaic = (size as u8 - 1) << 4 | 0x0F;
                let w = p.display_width();
                let block = size * w / SCREEN_W;
                for y in 0..SCREEN_H {
                    p.begin_line(y);
                    for (from, to) in [(0, 6), (6, 38), (38, w)] {
                        p.render_columns(y, from, to);
                    }
                    for x in 0..w {
                        let want = plain[(y - y % size) * HIRES_W + x - x % block];
                        assert_eq!(p.frame[y * HIRES_W + x], want, "mode {mode}, size {size}, ({x}, {y})");
                    }
                }
            }
        }
    }

    #[test]
    fn mosaic_is_per_layer_and_finishes_a_block_before_a_new_size() {
        let mut p = noise(1, 5);
        p.tm = 1;
        p.render_line(9);
        let plain = p.frame[9 * HIRES_W..10 * HIRES_W].to_vec();
        p.mosaic = 0xFE; // every layer but BG1
        p.render_line(9);
        assert_eq!(p.frame[9 * HIRES_W..10 * HIRES_W], plain);

        let mut p = Ppu::new();
        let mut rows = Vec::new();
        for y in 0..15 {
            match y {
                0 => p.write_reg(0x2106, 0x31), // blocks of 4
                6 => p.write_reg(0x2106, 0x11), // of 2, from line 8
                11 => p.write_reg(0x2106, 0x20), // off
                13 => p.write_reg(0x2106, 0x21), // on: a new block here
                _ => {}
            }
            p.begin_line(y);
            rows.push(p.mosaic_row);
        }
        assert_eq!(rows[..11], [0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 0]);
        assert_eq!(rows[13..], [0, 1]);
    }

    /// One 8-bit pixel value all over BG1, with tile palette 5.
    fn direct(mode: u8, pixel: u8) -> Ppu {
        let mut p = Ppu::new();
        (p.forced_blank, p.bright, p.bgmode, p.tm) = (false, 15, mode, 1);
        p.cgws = 1;
        p.m7_sel = 0xC0; // outside the map: tile 0
        p.bg_sc[0] = 0x40;
        p.vram[0x4000..0x4400].fill(5 << 10);
        for i in 0..64 {
            let plane = |n: usize| if pixel & (1 << n) != 0 { 0xFF } else { 0 };
            p.vram[i] = if mode == 7 {
                (pixel as u16) << 8
            } else {
                let pair = i / 8 % 4 * 2;
                plane(pair) | plane(pair + 1) << 8
            };
        }
        p
    }

    #[test]
    fn direct_colour_takes_the_colour_from_the_pixel() {
        let rgb = |r: u32, g: u32, b: u32| (r * 255 / 31) << 16 | (g * 255 / 31) << 8 | (b * 255 / 31);
        // Pixel BB GGG RRR = 10 011 110, palette bits b g r = 1 0 1.
        for mode in [3, 4] {
            let mut p = direct(mode, 0b10_011_110);
            let want = rgb(0b11010, 0b01100, 0b10100);
            p.render_line(0);
            assert_eq!(p.frame[7], want, "mode {mode}");
            // The same through the colour math, as the main and the sub screen.
            p.cgadsub = 1;
            p.render_line(0);
            assert_eq!(p.frame[7], want, "plus a black fixed colour");
            (p.cgws, p.ts) = (3, 1);
            p.render_line(0);
            assert_eq!(p.frame[7], rgb(31, 24, 31), "plus itself");
            // Pseudo hi-res shows the sub screen's colour too.
            (p.cgadsub, p.setini) = (0, 8);
            p.begin_frame();
            p.render_line(0);
            assert_eq!(p.frame[14..16], [want, want]);
        }
        // Mode 7 has no palette bits, and pixel 0 is transparent as ever.
        let mut p = direct(7, 0b10_011_110);
        p.render_line(0);
        assert_eq!(p.frame[7], rgb(0b11000, 0b01100, 0b10000));
        let mut p = direct(3, 0);
        p.cgram[0] = 31;
        p.render_line(0);
        assert_eq!(p.frame[7], rgb(31, 0, 0));
        // Other modes, and the other layers, keep to the palette.
        let mut p = direct(1, 0b10_011_110);
        p.cgram[0x5E] = 31 << 5;
        p.render_line(0);
        assert_eq!(p.frame[7], rgb(0, 31, 0));
        let mut p = direct(7, 0x85);
        (p.tm, p.setini) = (2, 0x40); // EXTBG's BG2
        p.cgram[5] = 31 << 10;
        p.render_line(0);
        assert_eq!(p.frame[7], rgb(0, 0, 31));
    }

    /// Every pair of channel values, in all four kinds of colour math.
    #[test]
    fn colour_math_halves_the_whole_sum() {
        for (a, b) in (0..32).flat_map(|a| (0..32).map(move |b| (a, b))) {
            // The neighbours must not leak into the middle channel.
            let c = |v: u32, other: u32| other | v << 10 | other << 20;
            let green = |c: u32| c >> 10 & 1023;
            let mixed = |subtract, halve| green(mix(c(a, 31), c(b, 31), subtract, halve));
            assert_eq!(mixed(false, 0), (a + b).min(31), "{a} + {b}");
            assert_eq!(mixed(false, u32::MAX), (a + b) / 2, "({a} + {b}) / 2");
            assert_eq!(mixed(true, 0), a.saturating_sub(b), "{a} - {b}");
            assert_eq!(mixed(true, u32::MAX), a.saturating_sub(b) / 2, "({a} - {b}) / 2");
        }
    }

    /// Hi-res colour math against a dot by dot model of it: the plain picture
    /// gives the colours, and each sub dot goes by the main pixel before it.
    #[test]
    fn hires_dots_take_part_in_colour_math() {
        type Rgb = [i32; 3];
        let unpack = |px: u32| -> Rgb { [16, 8, 0].map(|s| ((px >> s & 255) as i32 * 31 + 254) / 255) };
        let pack = |c: Rgb| c.iter().fold(0, |px, &v| px << 8 | (v * 255 / 31) as u32);
        for (n, (mode, setini)) in [(5, 0), (6, 0), (1, 8), (3, 8), (7, 8)].into_iter().cycle().take(60).enumerate() {
            let mut p = noise(mode, n as u32 + 1);
            p.setini = setini;
            (p.tm, p.ts) = ([0x0F, 1, 0][n % 3], [2, 0x0F][n / 5 % 2]);
            let backdrop = 0x7C1F; // no other colour looks like it
            p.cgram.iter_mut().for_each(|c| *c &= 0x3DEF);
            p.cgram[0] = backdrop;
            let direct = (n / 7 % 2) as u8;
            p.cgws = direct;
            p.begin_frame();
            p.render_line(50);
            let plain = p.frame[50 * HIRES_W..51 * HIRES_W].to_vec();
            p.cgws = direct | (n as u8).wrapping_mul(0x36) & 0xF2;
            // All layers take part, but the backdrop only sometimes.
            p.cgadsub = 0x1F | (n as u8 & 7) << 5;
            p.fixed_color = 0x2A4C;
            (p.wobjsel, p.wh) = (0x20, [40, 180, 0, 0]);
            for (from, to) in [(0, 6), (6, 200), (200, HIRES_W)] {
                p.render_columns(50, from, to);
            }
            let is_backdrop = |c: Rgb| c == [31, 0, 31];
            let mut left: Option<(Rgb, bool, bool, bool)> = None;
            for x in 0..SCREEN_W {
                let (sub, main) = (unpack(plain[x * 2]), unpack(plain[x * 2 + 1]));
                let inside = (40..=180).contains(&x);
                let region = |v: u8| [true, inside, !inside, false][v as usize & 3];
                let shown = region(p.cgws >> 6);
                let on = region(p.cgws >> 4) && (p.cgadsub & 0x20 != 0 || !is_backdrop(main));
                let here = (main, shown, on, is_backdrop(sub));
                let blend = |c: Rgb, other: Rgb, (_, shown, on, clear): (Rgb, bool, bool, bool)| {
                    let c = if shown { c } else { [0; 3] };
                    if !on {
                        return c;
                    }
                    let with_sub = p.cgws & 2 != 0;
                    let other = if with_sub && !clear { other } else { [12, 18, 10] };
                    let halve = p.cgadsub & 0x40 != 0 && shown && !(with_sub && clear);
                    std::array::from_fn(|i| {
                        let v = if p.cgadsub & 0x80 != 0 { (c[i] - other[i]).max(0) } else { c[i] + other[i] };
                        if halve { v.min(if p.cgadsub & 0x80 != 0 { 31 } else { 62 }) / 2 } else { v.min(31) }
                    })
                };
                let even = left.map_or(sub, |l| blend(sub, l.0, l));
                let got = &p.frame[50 * HIRES_W + x * 2..][..2];
                assert_eq!(got, [pack(even), pack(blend(main, sub, here))], "case {n}, mode {mode}, pixel {x}");
                left = Some(here);
            }
        }
    }

    /// Overscan draws 239 lines. The 224 in the middle are kept.
    #[test]
    fn overscan_keeps_the_middle_lines() {
        let draw = |overscan: bool, vofs: u16, setini: u8| {
            let mut p = noise(1, 21);
            p.setini = setini | if overscan { 4 } else { 0 };
            p.tm |= 0x10;
            for b in 0..4 {
                p.bg_vofs[b] = 30 + vofs;
            }
            p.oam[..512].as_chunks_mut::<4>().0.fill([0, 0xF0, 0, 0]);
            p.oam[..4].copy_from_slice(&[9, 217 + 8 - vofs as u8, 3, 0x30]);
            p.begin_frame();
            for y in 0..p.first_blank_line() as usize - 1 {
                if y == 108 - vofs as usize {
                    p.setini |= 8; // the lines above become wide here
                }
                p.render_line(y);
            }
            (p.frame_height(), p.frame)
        };
        for setini in [0, 1, 8] {
            assert!(draw(true, 0, setini) == draw(false, 8, setini), "setini {setini}");
        }
    }

    #[test]
    fn interlace_draws_every_other_row_and_keeps_the_rest() {
        // Mode 5: BG1 shows its 448 lines, the odd ones in the odd field.
        let mut p = noise(5, 3);
        (p.ts, p.tm, p.bgmode) = (1, 1, 5);
        let mut lines = Vec::new();
        for v in 0..TALL_H {
            // The plain picture's line 0 is the layer's line 1 + scroll.
            p.bg_vofs[0] = (v as u16).wrapping_add(100 + 1);
            p.render_line(0);
            lines.push(p.frame[..HIRES_W].to_vec());
        }
        p.bg_vofs[0] = 100;
        p.setini = 1;
        for _ in 0..2 {
            p.begin_frame();
            assert_eq!((p.frame_width(), p.frame_height()), (HIRES_W, TALL_H));
            (0..SCREEN_H).for_each(|y| p.render_line(y));
        }
        let rows = p.frame.as_chunks::<HIRES_W>().0;
        for (v, line) in lines.iter().enumerate() {
            assert!(rows[v] == line[..], "row {v}");
        }
        // Mosaic holds the even line in both fields.
        p.mosaic = 0x01;
        for _ in 0..2 {
            p.begin_frame();
            (0..SCREEN_H).for_each(|y| p.render_line(y));
        }
        let rows = p.frame.as_chunks::<HIRES_W>().0;
        for v in 0..TALL_H {
            assert!((0..HIRES_W).all(|x| rows[v][x] == lines[v & !1][x & !1]), "mosaic row {v}");
        }
    }

    /// The first interlaced frame has only one field: the other rows show the
    /// picture before it, whatever its width was.
    #[test]
    fn interlace_starts_from_the_last_picture() {
        for hires in [false, true] {
            let mut p = noise(1, 9);
            p.setini = if hires { 8 } else { 0 };
            p.begin_frame();
            (0..SCREEN_H).for_each(|y| p.render_line(y));
            let before = p.frame.clone();
            p.setini |= 1;
            p.begin_frame();
            (0..SCREEN_H).for_each(|y| p.render_line(y));
            // Nothing moved, so both fields look the same.
            for (v, row) in p.frame.as_chunks::<HIRES_W>().0.iter().enumerate() {
                for (x, &px) in row.iter().enumerate() {
                    let from = if hires { x } else { x / 2 };
                    assert_eq!(px, before[v / 2 * HIRES_W + from], "hires {hires}, ({x}, {v})");
                }
            }
            p.setini &= !1;
            p.begin_frame();
            (0..SCREEN_H).for_each(|y| p.render_line(y));
            assert_eq!(p.frame_height(), SCREEN_H);
            let w = p.frame_width();
            for v in 0..SCREEN_H {
                assert!(p.frame[v * HIRES_W..][..w] == before[v * HIRES_W..][..w], "row {v}");
            }
        }
    }

    /// SETINI bit 1: a sprite shows its even rows in one field and its odd
    /// rows in the other, so it is half as high.
    #[test]
    fn interlaced_sprites_are_half_as_high() {
        for flip in [0, 0x80] {
            let mut p = Ppu::new();
            (p.forced_blank, p.bright, p.tm, p.setini) = (false, 15, 0x10, 2);
            p.oam[..512].as_chunks_mut::<4>().0.fill([0, 0xE0, 0, 0]);
            p.oam[..4].copy_from_slice(&[0, 10, 0, flip]);
            for row in 0..8 {
                // Row n in colour n + 1.
                let plane = |bit: usize| if (row + 1) & bit != 0 { 0xFF } else { 0 };
                p.vram[row] = plane(1) | plane(2) << 8;
                p.vram[row + 8] = plane(4) | plane(8) << 8;
                p.cgram[0x81 + row] = row as u16 + 1;
            }
            for field in [true, false] {
                p.begin_frame();
                assert_eq!(p.field, field);
                for y in 0..SCREEN_H {
                    p.render_line(y);
                    let want = if (10..14).contains(&y) {
                        let row = (y - 10) * 2 + usize::from(field);
                        let row = if flip != 0 { 7 - row } else { row };
                        ((row as u32 + 1) * 255 / 31) << 16
                    } else {
                        0
                    };
                    assert_eq!(p.frame[y * HIRES_W], want, "flip {flip:#x}, field {field}, line {y}");
                }
            }
        }
    }

    /// Deterministic pseudo-random PPU states across every BG mode, rendered
    /// in full and hashed. This is the byte-parity gate for renderer speed
    /// work: any optimization must leave this hash unchanged.
    fn random_ppu_states() -> Vec<u64> {
        // xorshift64*: small, deterministic, no dependency.
        let mut seed = 0x9E3779B97F4A7C15u64;
        let mut next = move || {
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            seed.wrapping_mul(0x2545F4914F6CDD1D)
        };
        let mut hashes = Vec::new();
        for case in 0..48 {
            let mut p = Ppu::new();
            p.forced_blank = false;
            p.bright = (next() & 15) as u8;
            p.bgmode = (next() & 7) as u8;
            p.tm = (next() & 0x1F) as u8;
            p.ts = (next() & 0x1F) as u8;
            p.setini = (next() & 0x48) as u8;
            p.mosaic = 0;
            p.cgws = (next() & 0xFE) as u8;
            p.cgadsub = (next() & 0xFF) as u8;
            let coldata = (next() & 0xE0) as u8 | (next() as u8 & 0x1F);
            p.write_reg(0x2132, coldata);
            p.tmw = (next() & 0x1F) as u8;
            p.tsw = (next() & 0x1F) as u8;
            p.w12sel = next() as u8;
            p.w34sel = next() as u8;
            p.wobjsel = next() as u8;
            p.wbglog = next() as u8;
            p.wobjlog = next() as u8;
            p.wh[0] = (next() & 0xFF) as u8;
            p.wh[1] = (next() & 0xFF) as u8;
            p.wh[2] = (next() & 0xFF) as u8;
            p.wh[3] = (next() & 0xFF) as u8;
            p.bg_sc = [next() as u8, next() as u8, next() as u8, next() as u8];
            p.bg_nba = [next() as u8, next() as u8, next() as u8, next() as u8];
            for b in 0..4 {
                p.bg_hofs[b] = (next() & 0x3FF) as u16;
                p.bg_vofs[b] = (next() & 0x3FF) as u16;
            }
            p.obsel = next() as u8;
            p.m7a = (next() & 0xFFFF) as i16;
            p.m7b = (next() & 0xFFFF) as i16;
            p.m7c = (next() & 0xFFFF) as i16;
            p.m7d = (next() & 0xFFFF) as i16;
            p.m7x = (next() & 0x1FFF) as i16;
            p.m7y = (next() & 0x1FFF) as i16;
            p.m7_sel = next() as u8;
            for v in p.vram.iter_mut() {
                *v = (((next() & 1) as u16) * 0xFFFF) | (next() as u16);
            }
            for c in p.cgram.iter_mut() {
                *c = (next() as u16) & 0x7FFF;
            }
            for b in p.oam.iter_mut() {
                *b = next() as u8;
            }
            // Some cases with no objects, to hit the common path too.
            if case % 3 == 0 {
                p.obsel = 0;
                p.oam[..64].fill(0xF0);
            }
            for y in 0..SCREEN_H {
                p.render_line(y);
            }
            // FNV-1a over the active columns.
            let w = p.display_width();
            let mut h = 0xcbf29ce484222325u64;
            for y in 0..SCREEN_H {
                for x in 0..w {
                    h ^= p.frame[y * HIRES_W + x] as u64;
                    h = h.wrapping_mul(0x100000001b3);
                }
            }
            hashes.push(h);
        }
        hashes
    }

    #[test]
    fn renderer_byte_parity_across_random_states() {
        let hashes = random_ppu_states();
        // Combined hash of all cases; recomputed after any renderer change and
        // must match byte for byte.
        let mut all = 0xcbf29ce484222325u64;
        for h in &hashes {
            all ^= *h;
            all = all.wrapping_mul(0x100000001b3);
        }
        let expect = RANDOM_STATE_HASH;
        assert_eq!(all, expect, "renderer output changed: {all:#018x}");
    }


}
