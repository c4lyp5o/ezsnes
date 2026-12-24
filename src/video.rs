//! Picture filters: upscale the 256x224 (or hi-res 512x224, or
//! interlaced 512x448) picture for display.
//!
//! Every filter takes `0x00RRGGBB` pixels and an integer scale factor and
//! produces an image `factor` times larger in each direction. They run on the
//! CPU (the front end has no GPU pipeline), split across threads when the
//! work is heavy enough.
//!
//! - **Nearest**: hard square pixels.
//! - **Scale2x**: the EPX/AdvMAME2x rule set, applied repeatedly for 4x.
//! - **xBR**: Hyllian's xBR edge-directed scaler (level 2, 2x; applied twice
//!   for 4x), implemented here from the published algorithm.
//! - **FSR 1**: AMD FidelityFX Super Resolution 1.0, EASU (edge-adaptive
//!   upscale) followed by RCAS (sharpening), ported to the CPU from AMD's
//!   MIT-licensed shader. Copyright (c) 2021 Advanced Micro Devices, Inc.;
//!   see `THIRD_PARTY.md`.
//! - **CRT**: scanlines with a brightness-dependent beam width, a horizontal
//!   beam blur and an aperture-grille mask, mixed in linear light.

use std::thread;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    Nearest,
    Scale2x,
    Xbr,
    Fsr,
    Crt,
    Ntsc,
}

impl Filter {
    pub const ALL: [Filter; 6] =
        [Filter::Nearest, Filter::Scale2x, Filter::Xbr, Filter::Fsr, Filter::Crt, Filter::Ntsc];

    /// Name used in settings files and on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Filter::Nearest => "nearest",
            Filter::Scale2x => "scale2x",
            Filter::Xbr => "xbr",
            Filter::Fsr => "fsr",
            Filter::Crt => "crt",
            Filter::Ntsc => "ntsc",
        }
    }

    /// Name shown in menus.
    pub fn label(self) -> &'static str {
        match self {
            Filter::Nearest => "Sharp pixels",
            Filter::Scale2x => "Scale2x",
            Filter::Xbr => "xBR smooth",
            Filter::Fsr => "FSR 1 (AMD)",
            Filter::Crt => "CRT",
            Filter::Ntsc => "NTSC composite",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.name().eq_ignore_ascii_case(name))
    }

    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

/// Upscales with one filter, reusing its buffers from frame to frame.
#[derive(Clone, Debug, Default)]
pub struct Scaler {
    pub filter: Filter,
    out: Vec<u32>,
    tmp: Vec<u32>,
    /// The frame without its stride (see [`Scaler::run_frame`]).
    src: Vec<u32>,
}

impl Scaler {
    pub fn new(filter: Filter) -> Self {
        Self { filter, ..Self::default() }
    }

    /// Upscale `src` (`w` x `h`) by `factor` (1 to 8) and return the
    /// `w * factor` x `h * factor` result. The doubling filters (Scale2x and
    /// xBR) double up to the largest power of two that fits, then resize the
    /// rest of the way nearest-neighbour.
    pub fn run(&mut self, src: &[u32], w: usize, h: usize, factor: usize) -> &[u32] {
        assert_eq!(src.len(), w * h, "source is not {w}x{h}");
        assert!((1..=8).contains(&factor), "unsupported scale factor {factor}");
        let (ow, oh) = (w * factor, h * factor);
        self.out.resize(ow * oh, 0);
        match (self.filter, factor) {
            (_, 1) => self.out.copy_from_slice(src),
            (Filter::Nearest, _) => nearest(src, w, h, factor, &mut self.out),
            (Filter::Scale2x, _) => self.doubling(src, w, h, factor, scale2x),
            (Filter::Xbr, _) => self.doubling(src, w, h, factor, xbr2x),
            (Filter::Fsr, _) => {
                easu(src, w, h, factor, &mut self.tmp);
                rcas(&self.tmp, ow, oh, 0.25, &mut self.out);
            }
            (Filter::Crt, _) => crt(src, w, h, factor, &mut self.out),
            (Filter::Ntsc, _) => ntsc(src, w, h, factor, &mut self.out),
        }
        &self.out
    }

    /// Upscale a frame as the PPU keeps it: rows `HIRES_W` apart, of which
    /// `width` (256 or 512) pixels count. The result is `256 * factor` wide
    /// either way: hi-res pixels are half as wide, so each pair of output
    /// pixels is averaged. An interlaced frame, 512x448, comes out the same
    /// size too.
    pub fn run_frame(&mut self, frame: &[u32], width: usize, factor: usize) -> &[u32] {
        let mut src = std::mem::take(&mut self.src);
        src.clear();
        for row in frame.as_chunks::<{ crate::ppu::HIRES_W }>().0 {
            src.extend_from_slice(&row[..width]);
        }
        let height = src.len() / width;
        let tall = height > crate::frame::HEIGHT;
        if tall && factor.is_multiple_of(2) {
            // Twice the size in both directions already.
            self.run(&src, width, height, factor / 2);
            self.src = src;
            return &self.out;
        }
        self.run(&src, width, height, factor);
        self.src = src;
        if tall {
            // Average each pair of rows, then of columns.
            let w = width * factor;
            for y in 0..height * factor / 2 {
                for x in 0..w {
                    self.out[y * w + x] = average(self.out[2 * y * w + x], self.out[(2 * y + 1) * w + x]);
                }
            }
            self.out.truncate(w * height * factor / 2);
        }
        if width > crate::frame::WIDTH {
            let half = self.out.len() / 2;
            for i in 0..half {
                self.out[i] = average(self.out[2 * i], self.out[2 * i + 1]);
            }
            self.out.truncate(half);
        }
        &self.out
    }

    /// The image from the last [`Scaler::run`].
    pub fn output(&self) -> &[u32] {
        &self.out
    }

    /// Apply a 2x filter while the result still fits `factor`, then make up
    /// any remainder (factors 3, 5, 6, 7) nearest-neighbour.
    fn doubling(&mut self, src: &[u32], w: usize, h: usize, factor: usize, pass: fn(&[u32], usize, usize, &mut [u32])) {
        let mut cur = src.to_vec();
        let (mut cw, mut ch) = (w, h);
        let mut f = 1;
        while f * 2 <= factor {
            self.tmp.resize(cw * 2 * ch * 2, 0);
            pass(&cur, cw, ch, &mut self.tmp);
            std::mem::swap(&mut cur, &mut self.tmp);
            cw *= 2;
            ch *= 2;
            f *= 2;
        }
        if f == factor {
            self.out.copy_from_slice(&cur);
        } else {
            resize_nearest(&cur, cw, ch, w * factor, h * factor, &mut self.out);
        }
    }
}

/// Run `f(y, row)` for every `width`-pixel row of `out`, on several threads
/// when the image is large enough to be worth it.
fn par_rows(out: &mut [u32], width: usize, f: impl Fn(usize, &mut [u32]) + Sync) {
    let rows = out.len() / width;
    let threads = thread::available_parallelism().map_or(1, |n| n.get()).min(16);
    if threads <= 1 || out.len() < 64 * 1024 {
        for (y, row) in out.chunks_mut(width).enumerate() {
            f(y, row);
        }
        return;
    }
    // Threads take bands of rows from a shared counter, so a slow or busy
    // core does not hold the others up.
    let band = rows.div_ceil(threads * 8).max(1);
    let bands: Vec<(usize, &mut [u32])> = out.chunks_mut(band * width).enumerate().collect();
    let queue = std::sync::Mutex::new(bands.into_iter());
    thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let next = queue.lock().unwrap().next();
                    let Some((i, chunk)) = next else { break };
                    for (j, row) in chunk.chunks_mut(width).enumerate() {
                        f(i * band + j, row);
                    }
                }
            });
        }
    });
}

/// The colour halfway between two.
#[inline]
fn average(a: u32, b: u32) -> u32 {
    (a & b) + (((a ^ b) & 0xfe_fe_fe) >> 1)
}

#[inline]
fn rgb(c: u32) -> [u32; 3] {
    [(c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff]
}

#[inline]
fn pack(r: u32, g: u32, b: u32) -> u32 {
    (r.min(255) << 16) | (g.min(255) << 8) | b.min(255)
}

// ---------------------------------------------------------------- nearest

fn nearest(src: &[u32], w: usize, h: usize, factor: usize, out: &mut [u32]) {
    let ow = w * factor;
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let first = &mut out[y * factor * ow..(y * factor + 1) * ow];
        for (x, &p) in row.iter().enumerate() {
            first[x * factor..(x + 1) * factor].fill(p);
        }
        for k in 1..factor {
            out.copy_within(y * factor * ow..(y * factor + 1) * ow, (y * factor + k) * ow);
        }
    }
}

/// Nearest-neighbour resize to any size.
fn resize_nearest(src: &[u32], sw: usize, sh: usize, dw: usize, dh: usize, out: &mut [u32]) {
    let cols: Vec<usize> = (0..dw).map(|x| x * sw / dw).collect();
    for (y, row) in out.chunks_exact_mut(dw).enumerate() {
        let line = &src[y * sh / dh * sw..][..sw];
        for (d, &c) in row.iter_mut().zip(&cols) {
            *d = line[c];
        }
    }
}

// ---------------------------------------------------------------- Scale2x

/// EPX / AdvMAME2x: each pixel becomes four, copying a neighbour into a
/// corner when the two neighbours around that corner agree.
fn scale2x(src: &[u32], w: usize, h: usize, out: &mut [u32]) {
    let ow = w * 2;
    par_rows(out, ow, |oy, row| {
        let y = oy / 2;
        let bottom = oy % 2 == 1;
        let at = |x: usize, y: usize| src[y * w + x];
        for x in 0..w {
            let e = at(x, y);
            let b = at(x, y.saturating_sub(1));
            let hh = at(x, (y + 1).min(h - 1));
            let d = at(x.saturating_sub(1), y);
            let f = at((x + 1).min(w - 1), y);
            let (l, r) = if b != hh && d != f {
                if bottom {
                    (if d == hh { d } else { e }, if hh == f { f } else { e })
                } else {
                    (if d == b { d } else { e }, if b == f { f } else { e })
                }
            } else {
                (e, e)
            };
            row[x * 2] = l;
            row[x * 2 + 1] = r;
        }
    });
}

// ---------------------------------------------------------------- xBR

#[inline]
fn blend(dst: u32, src: u32, alpha: u32) -> u32 {
    let [r1, g1, b1] = rgb(dst);
    let [r2, g2, b2] = rgb(src);
    let mix = |a: u32, b: u32| (a * (256 - alpha) + b * alpha) >> 8;
    pack(mix(r1, r2), mix(g1, g2), mix(b1, b2))
}

/// Offsets in the 5x5 window (index = (dy + 2) * 5 + dx + 2) of the twelve
/// neighbours xBR reads, for each of the four corner orientations: the
/// bottom-right corner as written, then rotated by 90, 180 and 270 degrees.
/// Order: E I H F G C D B H5 I5 F4 I4.
const XBR_TAPS: [[usize; 12]; 4] = {
    const BASE: [(i32, i32); 12] =
        [(0, 0), (1, 1), (0, 1), (1, 0), (-1, 1), (1, -1), (-1, 0), (0, -1), (0, 2), (1, 2), (2, 0), (2, 1)];
    let mut out = [[0; 12]; 4];
    let mut r = 0;
    while r < 4 {
        let mut i = 0;
        while i < 12 {
            let (mut x, mut y) = BASE[i];
            let mut k = 0;
            while k < r {
                (x, y) = (-y, x);
                k += 1;
            }
            out[r][i] = ((y + 2) * 5 + x + 2) as usize;
            i += 1;
        }
        r += 1;
    }
    out
};

/// Sub-pixel slots (index into the 2x2 block: TL TR BL BR) of the corner and
/// its two edge neighbours for each orientation, in the same rotation order.
const XBR_SLOTS: [[usize; 3]; 4] = [
    // corner, along the bottom edge, along the right edge
    [3, 2, 1],
    [2, 0, 3],
    [0, 1, 2],
    [1, 3, 0],
];

/// xBR level 2, 2x (Hyllian). For each source pixel `E` and each of its four
/// corners, compare the weighted colour distances across and along the
/// corner; on an edge, blend the corner (and, for shallow or steep lines, the
/// sub-pixel next to it) toward the nearer of the two colours forming it.
fn xbr2x(src: &[u32], w: usize, h: usize, out: &mut [u32]) {
    let ow = w * 2;
    // Hyllian's weighted YUV distance, 48|dY| + 7|dU| + 6|dV|; its terms are
    // linear, so each pixel's Y, U and V are computed once.
    let yuv: Vec<[i32; 3]> = src
        .iter()
        .map(|&c| {
            let [r, g, b] = rgb(c).map(|v| v as i32);
            [r * 299 + g * 587 + b * 114, r * -169 + g * -331 + b * 500, r * 500 + g * -419 + b * -81]
        })
        .collect();
    par_rows(out, ow * 2, |y, rows| {
        let (top, bottom) = rows.split_at_mut(ow);
        let rows_at: [usize; 5] = std::array::from_fn(|i| (y as isize + i as isize - 2).clamp(0, h as isize - 1) as usize * w);
        for x in 0..w {
            let cols: [usize; 5] = std::array::from_fn(|i| (x as isize + i as isize - 2).clamp(0, w as isize - 1) as usize);
            let at: [usize; 25] = std::array::from_fn(|i| rows_at[i / 5] + cols[i % 5]);
            let e = src[at[12]];
            let mut block = [e; 4];
            // Flat 3x3 neighbourhood: no edges to smooth.
            let flat = [6, 7, 8, 11, 13, 16, 17, 18].iter().all(|&i| src[at[i]] == e);
            if !flat {
                let d = |a: usize, b: usize| {
                    let (p, q) = (yuv[at[a]], yuv[at[b]]);
                    (48 * (p[0] - q[0]).abs() + 7 * (p[1] - q[1]).abs() + 6 * (p[2] - q[2]).abs()) as u32
                };
                for (taps, slots) in XBR_TAPS.iter().zip(XBR_SLOTS) {
                    let [te, ti, th, tf, tg, tc, td, tb, th5, ti5, tf4, ti4] = *taps;
                    let c = |t: usize| src[at[t]];
                    let (pe, pi, ph, pf, pg, pc, pd, pb) = (c(te), c(ti), c(th), c(tf), c(tg), c(tc), c(td), c(tb));
                    if pe == ph || pe == pf {
                        continue;
                    }
                    let wd_edge = d(te, tc) + d(te, tg) + d(ti, th5) + d(ti, tf4) + (d(th, tf) << 2);
                    let wd_none = d(th, td) + d(th, ti5) + d(tf, ti4) + d(tf, tb) + (d(te, ti) << 2);
                    let new = if d(te, tf) <= d(te, th) { pf } else { ph };
                    let [corner, along_h, along_f] = slots;
                    let (pi4, pi5) = (c(ti4), c(ti5));
                    if wd_edge < wd_none
                        && ((pf != pb && ph != pd) || (pe == pi && pf != pi4 && ph != pi5) || pe == pg || pe == pc)
                    {
                        let ke = d(tf, tg);
                        let ki = d(th, tc);
                        let ex2 = pe != pc && pb != pc;
                        let ex3 = pe != pg && pd != pg;
                        let shallow = (ke << 1) <= ki && ex3;
                        let steep = ke >= (ki << 1) && ex2;
                        if shallow && steep {
                            block[corner] = blend(block[corner], new, 224);
                            block[along_h] = blend(block[along_h], new, 64);
                            block[along_f] = blend(block[along_f], new, 64);
                        } else if shallow {
                            block[corner] = blend(block[corner], new, 192);
                            block[along_h] = blend(block[along_h], new, 64);
                        } else if steep {
                            block[corner] = blend(block[corner], new, 192);
                            block[along_f] = blend(block[along_f], new, 64);
                        } else {
                            block[corner] = blend(block[corner], new, 128);
                        }
                    } else if wd_edge <= wd_none {
                        block[corner] = blend(block[corner], new, 128);
                    }
                }
            }
            top[x * 2] = block[0];
            top[x * 2 + 1] = block[1];
            bottom[x * 2] = block[2];
            bottom[x * 2 + 1] = block[3];
        }
    });
}

// ---------------------------------------------------------------- FSR 1

#[inline]
fn from_f(c: [f32; 3]) -> u32 {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    pack(q(c[0]), q(c[1]), q(c[2]))
}

/// EASU's edge analysis for one 2x2 quad `f g / j k`: the direction and
/// length contributions of each of the four texels, which every output pixel
/// inside the quad then weights bilinearly.
#[derive(Clone, Copy, Default)]
struct QuadDir {
    dir: [[f32; 2]; 4],
    len: [f32; 4],
}

fn easu_analyse(luma: &[f32], w: usize, h: usize, ix: isize, iy: isize) -> QuadDir {
    let l = |dx: isize, dy: isize| {
        luma[(iy + dy).clamp(0, h as isize - 1) as usize * w + (ix + dx).clamp(0, w as isize - 1) as usize]
    };
    //   a
    // b c d
    //   e
    let one = |a: f32, b: f32, c: f32, d: f32, e: f32| {
        let rcp = |v: f32| if v > 1e-8 { 1.0 / v } else { 0.0 };
        let dir_x = d - b;
        let len_x = (dir_x.abs() * rcp((d - c).abs().max((c - b).abs()))).clamp(0.0, 1.0);
        let dir_y = e - a;
        let len_y = (dir_y.abs() * rcp((e - c).abs().max((c - a).abs()))).clamp(0.0, 1.0);
        ([dir_x, dir_y], len_x * len_x + len_y * len_y)
    };
    let (d0, l0) = one(l(0, -1), l(-1, 0), l(0, 0), l(1, 0), l(0, 1));
    let (d1, l1) = one(l(1, -1), l(0, 0), l(1, 0), l(2, 0), l(1, 1));
    let (d2, l2) = one(l(0, 0), l(-1, 1), l(0, 1), l(1, 1), l(0, 2));
    let (d3, l3) = one(l(1, 0), l(0, 1), l(1, 1), l(2, 1), l(1, 2));
    QuadDir { dir: [d0, d1, d2, d3], len: [l0, l1, l2, l3] }
}

/// EASU: edge-adaptive spatial upsampling. A 12-tap Lanczos-like kernel is
/// stretched along the local edge direction found from luma gradients in the
/// four nearest texels, then clamped to their range to avoid ringing.
fn easu(src: &[u32], w: usize, h: usize, factor: usize, out: &mut Vec<u32>) {
    let (ow, oh) = (w * factor, h * factor);
    out.resize(ow * oh, 0);
    let col: Vec<[f32; 3]> = src.iter().map(|&c| rgb(c).map(|v| v as f32 * (1.0 / 255.0))).collect();
    // FSR's cheap luma: 0.5 R + G + 0.5 B.
    let luma: Vec<f32> = col.iter().map(|c| c[0] * 0.5 + c[1] + c[2] * 0.5).collect();
    // Quads start one texel up and left of the image so every output pixel
    // has one; quad (qx, qy) has its `f` texel at (qx - 1, qy - 1).
    let (qw, qh) = (w + 1, h + 1);
    let mut quads = vec![QuadDir::default(); qw * qh];
    for (i, q) in quads.iter_mut().enumerate() {
        *q = easu_analyse(&luma, w, h, (i % qw) as isize - 1, (i / qw) as isize - 1);
    }
    // Output position (o + 0.5) / factor - 0.5 in source texels, as the
    // texel to its upper left and the fraction past it; the same for every
    // row, so worked out once per column.
    let place = |o: usize| {
        let p = (o as f32 + 0.5) / factor as f32 - 0.5;
        let i = (2 * o as isize + 1 - factor as isize).div_euclid(2 * factor as isize);
        (i, p - i as f32)
    };
    let columns: Vec<(isize, f32, [usize; 4])> = (0..ow)
        .map(|ox| {
            let (ix, ppx) = place(ox);
            (ix, ppx, std::array::from_fn(|i| (ix + i as isize - 1).clamp(0, w as isize - 1) as usize))
        })
        .collect();
    let (col, quads, columns) = (&col[..], &quads[..], &columns[..]);
    par_rows(out, ow, |oy, row| {
        let (iy, ppy) = place(oy);
        let ry: [usize; 4] = std::array::from_fn(|i| (iy + i as isize - 1).clamp(0, h as isize - 1) as usize * w);
        for (&(ix, ppx, cx), dst) in columns.iter().zip(row.iter_mut()) {
            //    b c
            //  e f g h
            //  i j k l
            //    n o
            let (f, g, j, k) = (ry[1] + cx[1], ry[1] + cx[2], ry[2] + cx[1], ry[2] + cx[2]);
            let s = src[f];
            // With the four nearest texels equal, deringing clamps the result
            // to exactly their colour.
            if src[g] == s && src[j] == s && src[k] == s {
                *dst = s;
                continue;
            }
            // The 12 taps, kept as arrays (structure of arrays) so the per-tap
            // arithmetic vectorises.
            let idx = [
                ry[0] + cx[1], ry[0] + cx[2],
                ry[1] + cx[0], f, g, ry[1] + cx[3],
                ry[2] + cx[0], j, k, ry[2] + cx[3],
                ry[3] + cx[1], ry[3] + cx[2],
            ];
            const TX: [f32; 12] = [0.0, 1.0, -1.0, 0.0, 1.0, 2.0, -1.0, 0.0, 1.0, 2.0, 0.0, 1.0];
            const TY: [f32; 12] = [-1.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 2.0, 2.0];
            let q = &quads[(iy + 1) as usize * qw + (ix + 1) as usize];
            let wq = [(1.0 - ppx) * (1.0 - ppy), ppx * (1.0 - ppy), (1.0 - ppx) * ppy, ppx * ppy];
            let mut dir = [0.0f32; 2];
            let mut len = 0.0f32;
            for ((qd, ql), wt) in q.dir.iter().zip(q.len).zip(wq) {
                dir[0] += qd[0] * wt;
                dir[1] += qd[1] * wt;
                len += ql * wt;
            }
            let dir2 = dir[0] * dir[0] + dir[1] * dir[1];
            let (dx, dy) = if dir2 < 1.0 / 32768.0 {
                (1.0, 0.0)
            } else {
                let r = dir2.sqrt().recip();
                (dir[0] * r, dir[1] * r)
            };
            let len = {
                let l = len * 0.5;
                l * l
            };
            // Stretch the kernel along the edge (1 on axes, sqrt(2) on diagonals).
            let stretch = 1.0 / dx.abs().max(dy.abs());
            let (len_x, len_y) = (1.0 + (stretch - 1.0) * len, 1.0 - 0.5 * len);
            let lob = 0.5 + ((1.0 / 4.0 - 0.04) - 0.5) * len;
            let clp = 1.0 / lob;
            let mut wgt = [0.0f32; 12];
            for t in 0..12 {
                let (ox, oy) = (TX[t] - ppx, TY[t] - ppy);
                let vx = (ox * dx + oy * dy) * len_x;
                let vy = (ox * -dy + oy * dx) * len_y;
                let d2 = (vx * vx + vy * vy).min(clp);
                // Lanczos-2 approximated as a polynomial, windowed by the lobe.
                let wb = 2.0 / 5.0 * d2 - 1.0;
                let wa = lob * d2 - 1.0;
                wgt[t] = (25.0 / 16.0 * wb * wb - (25.0 / 16.0 - 1.0)) * (wa * wa);
            }
            let acc_w: f32 = wgt.iter().sum();
            let mut acc = [0.0f32; 3];
            for t in 0..12 {
                let c = col[idx[t]];
                acc[0] += c[0] * wgt[t];
                acc[1] += c[1] * wgt[t];
                acc[2] += c[2] * wgt[t];
            }
            // Deringing: clamp to the range of the four nearest texels.
            let rw = if acc_w.abs() > 1e-8 { 1.0 / acc_w } else { 0.0 };
            let mut res = [0.0f32; 3];
            for ch in 0..3 {
                let qv = [col[f][ch], col[g][ch], col[j][ch], col[k][ch]];
                let mn = qv[0].min(qv[1]).min(qv[2]).min(qv[3]);
                let mx = qv[0].max(qv[1]).max(qv[2]).max(qv[3]);
                res[ch] = if rw == 0.0 { col[f][ch] } else { (acc[ch] * rw).clamp(mn, mx) };
            }
            *dst = from_f(res);
        }
    });
}

/// RCAS: robust contrast-adaptive sharpening. `stops` 0 is the strongest;
/// each stop halves the sharpening.
fn rcas(src: &[u32], w: usize, h: usize, stops: f32, out: &mut [u32]) {
    const LIMIT: f32 = 0.25 - 1.0 / 16.0;
    let sharp = (-stops).exp2();
    par_rows(out, w, |y, row| {
        let (up, mid, down) = (y.saturating_sub(1) * w, y * w, (y + 1).min(h - 1) * w);
        for (x, dst) in row.iter_mut().enumerate() {
            //   b
            // d e f
            //   h
            let e = src[mid + x];
            let (b, hh) = (src[up + x], src[down + x]);
            let (d, f) = (src[mid + x.saturating_sub(1)], src[mid + (x + 1).min(w - 1)]);
            if b == e && hh == e && d == e && f == e {
                *dst = e;
                continue;
            }
            let [e, b, d, f, hh] = [e, b, d, f, hh].map(|c| rgb(c).map(|v| v as f32 * (1.0 / 255.0)));
            let mut lobe = f32::NEG_INFINITY;
            for c in 0..3 {
                let mn4 = b[c].min(d[c]).min(f[c]).min(hh[c]);
                let mx4 = b[c].max(d[c]).max(f[c]).max(hh[c]);
                let hit_min = mn4.min(e[c]) / (4.0 * mx4).max(1e-6);
                let denom = 4.0 * mn4.min(e[c]) - 4.0;
                let hit_max = if denom.abs() > 1e-6 { (1.0 - mx4.max(e[c])) / denom } else { 0.0 };
                lobe = lobe.max((-hit_min).max(hit_max));
            }
            let lobe = lobe.clamp(-LIMIT, 0.0) * sharp;
            let rcp = 1.0 / (4.0 * lobe + 1.0);
            let mut px = [0.0f32; 3];
            for c in 0..3 {
                px[c] = (lobe * (b[c] + d[c] + f[c] + hh[c]) + e[c]) * rcp;
            }
            *dst = from_f(px);
        }
    });
}

// ---------------------------------------------------------------- CRT

/// Entries in the linear-to-display table.
const ENCODE_STEPS: usize = 4096;

/// Composite samples per pixel (256 across), and per colour subcarrier cycle:
/// the PPU's dot is 4 master clocks and the subcarrier 6, sampled at twice
/// the master clock.
const NTSC_PER_PIXEL: usize = 8;
const NTSC_PER_CYCLE: usize = 12;
/// Each 341-dot line is 2728 samples, 4 past a whole number of cycles, so
/// the subcarrier phase moves this far from line to line.
const NTSC_LINE_SHIFT: usize = 2728 % NTSC_PER_CYCLE;

/// NTSC composite: each pixel's colour as luma plus a phase-modulated
/// chroma subcarrier, decoded again the way a TV does (luma averaged
/// over one subcarrier cycle, chroma over two). Flat areas come back as
/// they went in; edges soften, colours bleed, and fine detail picks up
/// the cross-colour fringes the artists of the time drew for.
fn ntsc(src: &[u32], w: usize, h: usize, factor: usize, out: &mut [u32]) {
    // Chroma is averaged over this many samples (three cycles), luma over
    // one cycle.
    const CHROMA: usize = NTSC_PER_CYCLE * 3;
    const PAD: usize = CHROMA;
    // Hi-res pixels go by twice as fast.
    let per_pixel = if w > crate::frame::WIDTH { NTSC_PER_PIXEL / 2 } else { NTSC_PER_PIXEL };
    let ow = w * factor;
    // cos/sin of each subcarrier phase, doubled for demodulation.
    let carrier: [(f32, f32); NTSC_PER_CYCLE] = std::array::from_fn(|p| {
        let a = std::f32::consts::TAU * p as f32 / NTSC_PER_CYCLE as f32;
        (a.cos(), a.sin())
    });
    let yiq = |p: u32| {
        let (r, g, b) = (((p >> 16) & 0xff) as f32, ((p >> 8) & 0xff) as f32, (p & 0xff) as f32);
        [
            0.299 * r + 0.587 * g + 0.114 * b,
            0.595_716 * r - 0.274_453 * g - 0.321_263 * b,
            0.211_456 * r - 0.522_591 * g + 0.311_135 * b,
        ]
    };
    // Sample position (from the line's first sample, after the padding)
    // at the centre of each output column.
    let centres: Vec<usize> = (0..ow).map(|x| PAD + (2 * x + 1) * per_pixel / (2 * factor)).collect();
    par_rows(out, ow, |oy, row| {
        let y = oy / factor;
        if oy % factor != 0 {
            // Filled from the line's first row below.
            return;
        }
        let line = &src[y * w..(y + 1) * w];
        let phase0 = y * NTSC_LINE_SHIFT;
        // Running sums of the signal and of it times each carrier.
        let n = w * per_pixel + 2 * PAD;
        let mut sum = vec![[0f32; 3]; n + 1];
        let mut acc = [0f32; 3];
        for s in 0..n {
            let (c, si) = carrier[(phase0 + s) % NTSC_PER_CYCLE];
            let px = s.wrapping_sub(PAD) / per_pixel;
            let v = match line.get(px) {
                Some(&p) if s >= PAD => {
                    let [yy, i, q] = yiq(p);
                    yy + i * c + q * si
                }
                _ => 0.0,
            };
            acc[0] += v;
            acc[1] += v * 2.0 * c;
            acc[2] += v * 2.0 * si;
            sum[s + 1] = acc;
        }
        let half = NTSC_PER_CYCLE / 2;
        for (o, &c) in row.iter_mut().zip(&centres) {
            let yy = (sum[c + half][0] - sum[c - half][0]) / NTSC_PER_CYCLE as f32;
            let (lo, hi) = (c - CHROMA / 2, c + CHROMA / 2);
            let i = (sum[hi][1] - sum[lo][1]) / CHROMA as f32;
            let q = (sum[hi][2] - sum[lo][2]) / CHROMA as f32;
            let r = yy + 0.956_296 * i + 0.621_024 * q;
            let g = yy - 0.272_122 * i - 0.647_381 * q;
            let b = yy - 1.106_989 * i + 1.704_615 * q;
            let to8 = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u32;
            *o = to8(r) << 16 | to8(g) << 8 | to8(b);
        }
    });
    // Each line's other rows repeat its first.
    for y in 0..h {
        let first = y * factor * ow;
        for k in 1..factor {
            out.copy_within(first..first + ow, first + k * ow);
        }
    }
}

fn crt(src: &[u32], w: usize, h: usize, factor: usize, out: &mut [u32]) {
    let ow = w * factor;
    // The mask needs a few output pixels per source pixel to read as a
    // texture rather than a tint.
    let mask_strength = if factor >= 4 { 0.25 } else { 0.15 };
    let boost = 1.0 / (1.0 - mask_strength * 2.0 / 3.0) * 1.15;
    let decode: [f32; 256] = std::array::from_fn(|i| (i as f32 / 255.0).powf(2.4));
    let encode: Vec<u8> = (0..=ENCODE_STEPS)
        .map(|i| ((i as f32 / ENCODE_STEPS as f32).powf(1.0 / 2.4) * 255.0 + 0.5) as u8)
        .collect();
    // Each source row is a Gaussian beam whose width grows with brightness.
    // For each output row offset within a line (`factor` of them, at two
    // distances: from the row above and the row below) and each 8-bit
    // level, the beam's linear intensity.
    let inv = 1.0 / factor as f32;
    let beam = |v: f32, dist: f32| {
        let sigma = 0.28 + 0.22 * v.sqrt();
        v * (-(dist * dist) / (2.0 * sigma * sigma)).exp()
    };
    let tables: Vec<[[f32; 256]; 2]> = (0..factor)
        .map(|k| {
            let sy = (k as f32 + 0.5) * inv - 0.5;
            let fy = sy - sy.floor();
            [
                std::array::from_fn(|i| beam(decode[i], fy)),
                std::array::from_fn(|i| beam(decode[i], 1.0 - fy)),
            ]
        })
        .collect();
    // Horizontal smoothstep weights for each output column phase.
    let hw: Vec<(isize, f32)> = (0..factor)
        .map(|k| {
            let sx = (k as f32 + 0.5) * inv - 0.5;
            let t = sx - sx.floor();
            (sx.floor() as isize, t * t * (3.0 - 2.0 * t))
        })
        .collect();
    let gain: [[f32; 3]; 3] = std::array::from_fn(|ph| {
        std::array::from_fn(|c| if c == ph { boost } else { (1.0 - mask_strength) * boost })
    });
    let scale = ENCODE_STEPS as f32;
    par_rows(out, ow, |oy, row| {
        let sy = (oy as f32 + 0.5) * inv - 0.5;
        let y0 = sy.floor() as isize;
        let r0 = y0.clamp(0, h as isize - 1) as usize * w;
        let r1 = (y0 + 1).clamp(0, h as isize - 1) as usize * w;
        let [t0, t1] = &tables[oy % factor];
        // This output row's beam intensity at each source column.
        let line: Vec<[f32; 3]> = (0..w)
            .map(|x| {
                let [a, b] = [src[r0 + x], src[r1 + x]].map(rgb);
                std::array::from_fn(|c| t0[a[c] as usize] + t1[b[c] as usize])
            })
            .collect();
        // Aperture grille: each output column favours one phosphor.
        let mut phosphor = 0;
        for (x, cells) in row.chunks_exact_mut(factor).enumerate() {
            for (&(dx, t), dst) in hw.iter().zip(cells) {
                let x0 = x as isize + dx;
                let a = line[x0.clamp(0, w as isize - 1) as usize];
                let b = line[(x0 + 1).clamp(0, w as isize - 1) as usize];
                let g = &gain[phosphor];
                phosphor = if phosphor == 2 { 0 } else { phosphor + 1 };
                let q = |c: usize| {
                    let v = (a[c] + (b[c] - a[c]) * t) * g[c];
                    encode[((v * scale) as usize).min(ENCODE_STEPS)] as u32
                };
                *dst = (q(0) << 16) | (q(1) << 8) | q(2);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(w: usize, h: usize) -> Vec<u32> {
        (0..w * h).map(|i| if (i % w + i / w).is_multiple_of(2) { 0xff_ffff } else { 0x20_4080 }).collect()
    }

    #[test]
    fn every_filter_produces_the_scaled_size() {
        let src = checker(16, 12);
        for filter in Filter::ALL {
            for factor in 1..=8 {
                let out = Scaler::new(filter).run(&src, 16, 12, factor).len();
                assert_eq!(out, 16 * factor * 12 * factor, "{filter:?} x{factor}");
            }
        }
    }

    #[test]
    fn flat_images_stay_flat_except_crt() {
        let src = vec![0x33_66_99; 20 * 10];
        for filter in [Filter::Nearest, Filter::Scale2x, Filter::Xbr, Filter::Fsr] {
            for factor in [2, 4] {
                let mut s = Scaler::new(filter);
                assert!(s.run(&src, 20, 10, factor).iter().all(|&p| p == 0x33_66_99), "{filter:?} x{factor}");
            }
        }
    }

    #[test]
    fn ntsc_keeps_flat_colours_and_fringes_edges() {
        let channels = |p: u32| [(p >> 16) & 0xff, (p >> 8) & 0xff, p & 0xff].map(|c| c as i32);
        // Flat: every colour of the image comes back within one level,
        // away from the black border at the picture's edges.
        for colour in [0x33_66_99, 0xf8_b8_00, 0x00_00_fc, 0xfc_fc_fc] {
            let src = vec![colour; 32 * 4];
            let mut s = Scaler::new(Filter::Ntsc);
            let out = s.run(&src, 32, 4, 2);
            for &p in &out[16..48] {
                let (a, b) = (channels(p), channels(colour));
                assert!(a.iter().zip(&b).all(|(x, y)| (x - y).abs() <= 1), "{colour:06x} -> {p:06x}");
            }
        }
        // A black-to-white edge picks up colour (cross-colour) and softens.
        let src: Vec<u32> = (0..32 * 2).map(|i| if i % 32 < 16 { 0 } else { 0xff_ff_ff }).collect();
        let mut s = Scaler::new(Filter::Ntsc);
        let out = s.run(&src, 32, 2, 4);
        let near = &out[14 * 4..18 * 4];
        assert!(near.iter().any(|&p| {
            let [r, g, b] = channels(p);
            r.max(g).max(b) - r.min(g).min(b) > 8
        }));
        assert!(near.iter().any(|&p| p != 0 && p != 0xff_ff_ff));
    }

    /// Hi-res frames come out the size of normal ones, and a picture drawn
    /// with doubled pixels looks the same in either width.
    #[test]
    fn hires_frames_fill_the_same_picture() {
        let stride = crate::ppu::HIRES_W;
        let mut normal = vec![9; stride * 8];
        let mut hires = vec![9; stride * 8];
        for y in 0..8 {
            for x in 0..256 {
                let p = if (x / 5 + y) % 3 == 0 { 0xf0_a0_30 } else { 0x10_30_60 };
                normal[y * stride + x] = p;
                hires[y * stride + 2 * x..][..2].fill(p);
            }
        }
        for filter in Filter::ALL {
            for factor in [1, 2, 4] {
                let mut s = Scaler::new(filter);
                let a = s.run_frame(&normal, 256, factor).to_vec();
                assert_eq!(a.len(), 256 * factor * 8 * factor, "{filter:?} x{factor}");
                let b = s.run_frame(&hires, 512, factor);
                assert_eq!(a.len(), b.len(), "{filter:?} x{factor}");
                if filter == Filter::Nearest {
                    assert_eq!(a, b);
                }
            }
        }
    }

    /// An interlaced frame of doubled rows looks like the frame it doubles.
    #[test]
    fn interlaced_frames_fill_the_same_picture() {
        let stride = crate::ppu::HIRES_W;
        let height = crate::frame::HEIGHT;
        let frame: Vec<u32> = (0..stride * height).map(|i| (i as u32 / 6 * 0x03_05_07) & 0xff_ff_ff).collect();
        let tall: Vec<u32> = frame.chunks(stride).flat_map(|row| [row, row].concat()).collect();
        for filter in Filter::ALL {
            for factor in 1..=4 {
                let mut s = Scaler::new(filter);
                let a = s.run_frame(&frame, 512, factor).to_vec();
                let b = s.run_frame(&tall, 512, factor);
                assert_eq!(a.len(), b.len(), "{filter:?} x{factor}");
                if filter == Filter::Nearest && factor == 1 {
                    assert!(a == b);
                }
                if filter == Filter::Nearest && factor == 2 {
                    assert!(b == tall, "every pixel of the frame has its own place");
                }
            }
        }
    }

    #[test]
    fn nearest_replicates_pixels() {
        let src = [1, 2, 3, 4];
        let mut s = Scaler::new(Filter::Nearest);
        assert_eq!(s.run(&src, 2, 2, 2), &[1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4]);
    }

    #[test]
    fn scale2x_rounds_a_diagonal_corner() {
        // A = 0, B = 1:   . X        the bottom-left pixel's top-right corner
        //                 X X        stays its own colour; the top-left pixel's
        // bottom-right corner copies X since its right and lower neighbours agree.
        let (o, x) = (0u32, 0xffffff);
        let src = [o, x, x, x];
        let mut s = Scaler::new(Filter::Scale2x);
        let out = s.run(&src, 2, 2, 2).to_vec();
        assert_eq!(out[0], o);
        assert_eq!(out[4 + 1], x, "corner toward the agreeing neighbours fills in");
    }

    #[test]
    fn xbr_smooths_a_diagonal_edge() {
        // A hard diagonal: xBR must produce colours between the two.
        let w = 8;
        let src: Vec<u32> = (0..w * w).map(|i| if i % w > i / w { 0xffffff } else { 0 }).collect();
        let mut s = Scaler::new(Filter::Xbr);
        let out = s.run(&src, w, w, 2);
        assert!(out.iter().any(|&p| p != 0 && p != 0xffffff));
    }

    #[test]
    fn fsr_stays_within_the_source_range_and_is_smooth() {
        let src = checker(16, 16);
        // EASU's deringing keeps it within the two input colours per channel
        // (RCAS may then sharpen past them), and in-between values appear.
        let mut out = Vec::new();
        easu(&src, 16, 16, 2, &mut out);
        for &p in &out {
            let [r, g, b] = rgb(p);
            assert!(r >= 0x1c && g >= 0x3c && b >= 0x7c, "{p:06x}");
        }
        assert!(out.iter().any(|&p| p != 0xff_ffff && p != 0x20_4080));
    }

    #[test]
    fn crt_darkens_between_scanlines() {
        let src = vec![0xc0_c0_c0; 8 * 8];
        let mut s = Scaler::new(Filter::Crt);
        let out = s.run(&src, 8, 8, 4).to_vec();
        let lum = |y: usize| (0..32).map(|x| rgb(out[y * 32 + x]).iter().sum::<u32>()).sum::<u32>();
        // Row 1 or 2 sits on the beam centre of source row 0; row 4 on the
        // boundary between rows 0 and 1... check centre vs edge of a line.
        assert!(lum(1) + lum(2) > lum(0) + lum(3) || lum(5) + lum(6) > lum(4) + lum(7));
    }

    #[test]
    fn names_round_trip() {
        for f in Filter::ALL {
            assert_eq!(Filter::from_name(f.name()), Some(f));
        }
        assert_eq!(Filter::Crt.next(), Filter::Ntsc);
        assert_eq!(Filter::Ntsc.next(), Filter::Nearest);
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    /// `cargo test --release --lib video::bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn filter_timings() {
        let src: Vec<u32> = (0..256 * 224u32).map(|i| i.wrapping_mul(2654435761) >> 8 & 0xe0e0e0).collect();
        for filter in Filter::ALL {
            for factor in [2, 4] {
                let mut s = Scaler::new(filter);
                let mut best = f64::MAX;
                for _ in 0..20 {
                    let t = std::time::Instant::now();
                    s.run(&src, 256, 224, factor);
                    best = best.min(t.elapsed().as_secs_f64() * 1000.0);
                }
                println!("{:>8} x{factor}: {best:6.2} ms", filter.name());
                if filter == Filter::Fsr {
                    let mut tmp = Vec::new();
                    let mut best = f64::MAX;
                    for _ in 0..20 {
                        let t = std::time::Instant::now();
                        easu(&src, 256, 224, factor, &mut tmp);
                        best = best.min(t.elapsed().as_secs_f64() * 1000.0);
                    }
                    let edges = tmp.len();
                    println!("    easu x{factor}: {best:6.2} ms ({edges} px)");
                }
            }
        }
    }
}
