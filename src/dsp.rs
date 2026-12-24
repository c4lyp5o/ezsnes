//! The S-DSP (Sony CXD1222Q-1): 8 BRR sample voices, Gaussian interpolation,
//! ADSR/GAIN envelopes, pitch modulation, noise, and the echo/FIR loop.
//!
//! Ported from the ares `ares/sfc/dsp` implementation (dsp.cpp, voice.cpp,
//! brr.cpp, envelope.cpp, gaussian.cpp, echo.cpp, memory.cpp, misc.cpp): the
//! 32-tick-per-sample schedule, the 12-sample voice buffer, the IIR BRR
//! filters, the envelope counter rates and the echo FIR are all as there.
//!
//! One DSP sample is produced every 32 SPC700 cycles (768 DSP clocks / 24),
//! at 32040 Hz. Samples accumulate in `samples` (interleaved L, R, i16) for
//! the frontend to drain.

/// One output sample pair.
pub const SAMPLE_RATE: u32 = 32040;

const RATE: [u16; 32] = [
    0, 2048, 1536, 1280, 1024, 768, 640, 512, 384, 320, 256, 192, 160, 128, 96, 80, 64, 48, 40, 32,
    24, 20, 16, 12, 10, 8, 6, 5, 4, 3, 2, 1,
];
const OFFSET: [u16; 32] = [
    0, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0,
    1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 0, 0,
];

const ENV_RELEASE: u8 = 0;
const ENV_ATTACK: u8 = 1;
const ENV_DECAY: u8 = 2;
const ENV_SUSTAIN: u8 = 3;

#[derive(Clone, Copy, Default)]
struct Voice {
    volume: [i8; 2],
    pitch: u16,
    source: u8,
    adsr0: u8,
    adsr1: u8,
    gain: u8,
    envx: u8,
    keyon: bool,
    keyoff: bool,
    modulate: bool,
    noise: bool,
    echo: bool,
    end: bool,
    buffer: [i16; 12],
    buffer_offset: usize,
    gaussian_offset: u16,
    brr_address: u16,
    brr_offset: u8,
    keyon_delay: u8,
    envelope_mode: u8,
    envelope: u16,
    _envelope: i32,
    _keylatch: bool,
    _keyon: bool,
    _keyoff: bool,
    _modulate: bool,
    _noise: bool,
    _echo: bool,
    _end: bool,
    _looped: bool,
}

#[derive(Clone, Copy, Default)]
struct Echo {
    feedback: i8,
    volume: [i8; 2],
    fir: [i8; 8],
    history: [[i16; 8]; 2],
    page: u8,
    delay: u8,
    readonly: bool,
    input: [i32; 2],
    output: [i32; 2],
    _page: u8,
    _readonly: bool,
    _address: u16,
    _offset: u16,
    _length: u16,
    _history_offset: usize,
}

#[derive(Clone, Copy, Default)]
struct Brr {
    bank: u8,
    _bank: u8,
    _source: u8,
    _address: u16,
    _next_address: u16,
    _header: u8,
    _byte: u8,
}

#[derive(Clone, Copy, Default)]
struct Latch {
    adsr0: u8,
    envx: u8,
    outx: u8,
    pitch: u16,
    output: i16,
}

#[derive(Clone, Copy, Default)]
struct MainVol {
    reset: bool,
    mute: bool,
    volume: [i8; 2],
    output: [i32; 2],
}

impl MainVol {
    fn new() -> Self {
        Self { reset: true, mute: true, volume: [0; 2], output: [0; 2] }
    }
}

pub struct Dsp {
    pub registers: [u8; 128],
    voice: [Voice; 8],
    echo: Echo,
    noise_freq: u8,
    noise_lfsr: u16,
    brr: Brr,
    latch: Latch,
    mainvol: MainVol,
    counter: u16,
    sample_clock: bool,
    /// Ticks of the current sample done. Not in save states: between frames
    /// it follows from the SPC700's clock.
    pub ticks: u32,
    gaussian: [i16; 512],
    /// Interleaved stereo samples, drained by the frontend.
    pub samples: Vec<i16>,
}

impl Default for Dsp {
    fn default() -> Self {
        Self::new()
    }
}

impl Dsp {
    pub fn new() -> Self {
        let mut d = Dsp {
            registers: [0; 128],
            voice: [Voice::default(); 8],
            echo: Echo::default(),
            noise_freq: 0,
            noise_lfsr: 0x4000,
            brr: Brr::default(),
            latch: Latch::default(),
            mainvol: MainVol::new(),
            counter: 0,
            sample_clock: true,
            ticks: 0,
            gaussian: [0; 512],
            samples: Vec::new(),
        };
        d.construct_gaussian();
        for v in d.voice.iter_mut() {
            v.brr_offset = 1;
        }
        d.echo.readonly = true;
        d
    }

    pub fn power(&mut self, reset: bool) {
        let samples = std::mem::take(&mut self.samples);
        *self = Self::new();
        self.samples = samples;
        if !reset {
            // Registers start at 0; the apuram contents are left to the APU.
        }
    }

    fn construct_gaussian(&mut self) {
        let mut table = [0.0f64; 512];
        for n in 0..512 {
            let k = 0.5 + n as f64;
            let s = (std::f64::consts::PI * k * 1.280 / 1024.0).sin();
            let t = ((std::f64::consts::PI * k * 2.0 / 1023.0).cos() - 1.0) * 0.50;
            let u = ((std::f64::consts::PI * k * 4.0 / 1023.0).cos() - 1.0) * 0.08;
            let r = s * (t + u + 1.0) / k;
            table[511 - n] = r;
        }
        for phase in 0..128 {
            let mut sum = 0.0;
            sum += table[phase];
            sum += table[phase + 256];
            sum += table[511 - phase];
            sum += table[255 - phase];
            let scale = 2048.0 / sum;
            self.gaussian[phase] = (table[phase] * scale + 0.5) as i16;
            self.gaussian[phase + 256] = (table[phase + 256] * scale + 0.5) as i16;
            self.gaussian[511 - phase] = (table[511 - phase] * scale + 0.5) as i16;
            self.gaussian[255 - phase] = (table[255 - phase] * scale + 0.5) as i16;
        }
    }

    // ------------------------------------------------------------------
    // Register interface
    // ------------------------------------------------------------------

    pub fn read(&self, addr: u8) -> u8 {
        self.registers[(addr & 0x7F) as usize]
    }

    pub fn write(&mut self, addr: u8, data: u8) {
        let addr = addr & 0x7F;
        self.registers[addr as usize] = data;

        match addr {
            0x0C => self.mainvol.volume[0] = data as i8,
            0x1C => self.mainvol.volume[1] = data as i8,
            0x2C => self.echo.volume[0] = data as i8,
            0x3C => self.echo.volume[1] = data as i8,
            0x4C => {
                for (n, voice) in self.voice.iter_mut().enumerate() {
                    voice.keyon = data & (1 << n) != 0;
                    voice._keylatch = data & (1 << n) != 0;
                }
            }
            0x5C => {
                for (n, voice) in self.voice.iter_mut().enumerate() {
                    voice.keyoff = data & (1 << n) != 0;
                }
            }
            0x6C => {
                self.noise_freq = data & 0x1F;
                self.echo.readonly = data & 0x20 != 0;
                self.mainvol.mute = data & 0x40 != 0;
                self.mainvol.reset = data & 0x80 != 0;
            }
            0x7C => {
                // ENDX: always cleared on write.
                for voice in &mut self.voice {
                    voice._end = false;
                }
                self.registers[0x7C] = 0;
            }
            0x0D => self.echo.feedback = data as i8,
            0x2D => {
                for (n, voice) in self.voice.iter_mut().enumerate() {
                    voice.modulate = data & (1 << n) != 0;
                }
                self.voice[0].modulate = false;
            }
            0x3D => {
                for (n, voice) in self.voice.iter_mut().enumerate() {
                    voice.noise = data & (1 << n) != 0;
                }
            }
            0x4D => {
                for (n, voice) in self.voice.iter_mut().enumerate() {
                    voice.echo = data & (1 << n) != 0;
                }
            }
            0x5D => self.brr.bank = data,
            0x6D => self.echo.page = data,
            0x7D => self.echo.delay = data & 0x0F,
            _ => {}
        }

        let n = ((addr >> 4) & 7) as usize;
        match addr & 0x0F {
            0x00 => self.voice[n].volume[0] = data as i8,
            0x01 => self.voice[n].volume[1] = data as i8,
            0x02 => self.voice[n].pitch = (self.voice[n].pitch & 0x3F00) | data as u16,
            0x03 => self.voice[n].pitch = (self.voice[n].pitch & 0x00FF) | (((data & 0x3F) as u16) << 8),
            0x04 => self.voice[n].source = data,
            0x05 => self.voice[n].adsr0 = data,
            0x06 => self.voice[n].adsr1 = data,
            0x07 => self.voice[n].gain = data,
            0x08 => self.latch.envx = data,
            0x09 => self.latch.outx = data,
            0x0F => self.echo.fir[n] = data as i8,
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Timing helpers
    // ------------------------------------------------------------------

    fn counter_tick(&mut self) {
        if self.counter == 0 {
            self.counter = 2048 * 5 * 3;
        }
        self.counter -= 1;
    }

    fn counter_poll(&self, rate: u32) -> bool {
        if rate == 0 {
            return false;
        }
        let r = rate as usize;
        (self.counter as u32 + OFFSET[r] as u32).is_multiple_of(RATE[r] as u32)
    }

    /// Work through the current sample up to tick `to` of its 32. A sample is
    /// ready at tick 27; past 32, the next one starts.
    ///
    /// The SPC700 runs whole instructions ahead of this, so [`crate::apu`]
    /// calls it before each register access: a change must count from its own
    /// tick on, or voices started together drift apart.
    pub fn run_to(&mut self, apuram: &mut [u8; 0x10000], to: u32) {
        while self.ticks < to {
            self.tick(apuram, self.ticks % 32);
            self.ticks += 1;
        }
    }

    /// Finish the current sample.
    pub fn sample(&mut self, apuram: &mut [u8; 0x10000]) {
        if self.ticks == 0 {
            // Nearly always. Spelled out, each tick compiles to its own work.
            macro_rules! ticks {
                ($($t:literal)*) => { $(self.tick(apuram, $t);)* };
            }
            ticks!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31);
        } else {
            self.run_to(apuram, 32);
            self.ticks -= 32;
        }
    }

    /// One tick, an SPC700 cycle long.
    #[inline(always)]
    fn tick(&mut self, apuram: &mut [u8; 0x10000], t: u32) {
        match t {
            0 => {
                self.voice5(0);
                self.voice2(apuram, 1);
            }
            1 => {
                self.voice6(0);
                self.voice3(apuram, 1);
            }
            2 => {
                self.voice7(0);
                self.voice4(apuram, 1);
                self.voice1(3);
            }
            3 => {
                self.voice8(0);
                self.voice5(1);
                self.voice2(apuram, 2);
            }
            4 => {
                self.voice9(0);
                self.voice6(1);
                self.voice3(apuram, 2);
            }
            5 => {
                self.voice7(1);
                self.voice4(apuram, 2);
                self.voice1(4);
            }
            6 => {
                self.voice8(1);
                self.voice5(2);
                self.voice2(apuram, 3);
            }
            7 => {
                self.voice9(1);
                self.voice6(2);
                self.voice3(apuram, 3);
            }
            8 => {
                self.voice7(2);
                self.voice4(apuram, 3);
                self.voice1(5);
            }
            9 => {
                self.voice8(2);
                self.voice5(3);
                self.voice2(apuram, 4);
            }
            10 => {
                self.voice9(2);
                self.voice6(3);
                self.voice3(apuram, 4);
            }
            11 => {
                self.voice7(3);
                self.voice4(apuram, 4);
                self.voice1(6);
            }
            12 => {
                self.voice8(3);
                self.voice5(4);
                self.voice2(apuram, 5);
            }
            13 => {
                self.voice9(3);
                self.voice6(4);
                self.voice3(apuram, 5);
            }
            14 => {
                self.voice7(4);
                self.voice4(apuram, 5);
                self.voice1(7);
            }
            15 => {
                self.voice8(4);
                self.voice5(5);
                self.voice2(apuram, 6);
            }
            16 => {
                self.voice9(4);
                self.voice6(5);
                self.voice3(apuram, 6);
            }
            17 => {
                self.voice1(0);
                self.voice7(5);
                self.voice4(apuram, 6);
            }
            18 => {
                self.voice8(5);
                self.voice5(6);
                self.voice2(apuram, 7);
            }
            19 => {
                self.voice9(5);
                self.voice6(6);
                self.voice3(apuram, 7);
            }
            20 => {
                self.voice1(1);
                self.voice7(6);
                self.voice4(apuram, 7);
            }
            21 => {
                self.voice8(6);
                self.voice5(7);
                self.voice2(apuram, 0);
            }
            22 => {
                self.voice3a(0);
                self.voice9(6);
                self.voice6(7);
                self.echo22(apuram);
            }
            23 => {
                self.voice7(7);
                self.echo23(apuram);
            }
            24 => {
                self.voice8(7);
                self.echo24();
            }
            25 => {
                self.voice3b(apuram, 0);
                self.voice9(7);
                self.echo25();
            }
            26 => {
                self.echo26();
            }
            27 => {
                self.misc27();
                self.echo27();
            }
            28 => {
                self.misc28();
                self.echo28();
            }
            29 => {
                self.misc29();
                self.echo29(apuram);
            }
            30 => {
                self.misc30();
                self.voice3c(0);
                self.echo30(apuram);
            }
            _ => {
                self.voice4(apuram, 0);
                self.voice1(2);
            }
        }
    }

    // ------------------------------------------------------------------
    // Voice pipeline
    // ------------------------------------------------------------------

    fn voice_output(&mut self, v: usize, channel: usize) {
        let amp = (self.latch.output as i32 * self.voice[v].volume[channel] as i32) >> 7;
        self.mainvol.output[channel] = clamp16(self.mainvol.output[channel] + amp);
        if self.voice[v]._echo {
            self.echo.output[channel] = clamp16(self.echo.output[channel] + amp);
        }
    }

    fn voice1(&mut self, v: usize) {
        self.brr._address = ((self.brr._bank as u16) << 8).wrapping_add((self.brr._source as u16) << 2);
        self.brr._source = self.voice[v].source;
    }

    fn voice2(&mut self, apuram: &[u8; 0x10000], v: usize) {
        let mut address = self.brr._address;
        if self.voice[v].keyon_delay == 0 {
            address = address.wrapping_add(2);
        }
        self.brr._next_address = apuram[address as usize] as u16
            | ((apuram[address.wrapping_add(1) as usize] as u16) << 8);
        self.latch.adsr0 = self.voice[v].adsr0;
        self.latch.pitch = self.voice[v].pitch & 0xFF;
    }

    fn voice3(&mut self, apuram: &mut [u8; 0x10000], v: usize) {
        self.voice3a(v);
        self.voice3b(apuram, v);
        self.voice3c(v);
    }

    fn voice3a(&mut self, v: usize) {
        self.latch.pitch = ((self.latch.pitch & 0xFF) | (self.voice[v].pitch & !0xFF)) & 0x7FFF;
    }

    fn voice3b(&mut self, apuram: &[u8; 0x10000], v: usize) {
        let addr = self.voice[v].brr_address.wrapping_add(self.voice[v].brr_offset as u16);
        self.brr._byte = apuram[addr as usize];
        self.brr._header = apuram[self.voice[v].brr_address as usize];
    }

    fn voice3c(&mut self, v: usize) {
        if self.voice[v]._modulate {
            let out = self.latch.output as i32;
            let p = self.latch.pitch as i32;
            let sum = self.latch.pitch as i32 + (((out >> 5) * p) >> 10);
            self.latch.pitch = (sum as u16) & 0x7FFF;
        }

        if self.voice[v].keyon_delay != 0 {
            if self.voice[v].keyon_delay == 5 {
                self.voice[v].brr_address = self.brr._next_address;
                self.voice[v].brr_offset = 1;
                self.voice[v].buffer_offset = 0;
                self.brr._header = 0;
            }
            self.voice[v].envelope = 0;
            self.voice[v]._envelope = 0;
            self.voice[v].gaussian_offset = 0;
            self.voice[v].keyon_delay -= 1;
            if self.voice[v].keyon_delay & 3 != 0 {
                self.voice[v].gaussian_offset = 0x4000;
            }
            self.latch.pitch = 0;
        }

        // The envelope scales the output, so a silent voice needs no sample.
        let output = if self.voice[v].envelope == 0 {
            0
        } else if self.voice[v]._noise {
            (self.noise_lfsr.wrapping_shl(1)) as i16 as i32
        } else {
            self.gaussian_interpolate(v)
        };

        self.latch.output = ((output * self.voice[v].envelope as i32) >> 11 & !1) as i16;
        self.voice[v].envx = (self.voice[v].envelope >> 4) as u8;

        if self.mainvol.reset || (self.brr._header & 3) == 1 {
            self.voice[v].envelope_mode = ENV_RELEASE;
            self.voice[v].envelope = 0;
        }

        if self.sample_clock {
            if self.voice[v]._keyoff {
                self.voice[v].envelope_mode = ENV_RELEASE;
            }
            if self.voice[v]._keyon {
                self.voice[v].keyon_delay = 5;
                self.voice[v].envelope_mode = ENV_ATTACK;
            }
        }

        if self.voice[v].keyon_delay == 0 {
            self.envelope_run(v);
        }

    }

    fn voice4(&mut self, apuram: &[u8; 0x10000], v: usize) {
        self.voice[v]._looped = false;
        if self.voice[v].gaussian_offset >= 0x4000 {
            self.brr_decode(apuram, v);
            self.voice[v].brr_offset += 2;
            if self.voice[v].brr_offset >= 9 {
                self.voice[v].brr_address = self.voice[v].brr_address.wrapping_add(9);
                if self.brr._header & 1 != 0 {
                    self.voice[v].brr_address = self.brr._next_address;
                    self.voice[v]._looped = true;
                }
                self.voice[v].brr_offset = 1;
            }
        }

        self.voice[v].gaussian_offset = (self.voice[v].gaussian_offset & 0x3FFF)
            .wrapping_add(self.latch.pitch);
        if self.voice[v].gaussian_offset > 0x7FFF {
            self.voice[v].gaussian_offset = 0x7FFF;
        }

        self.voice_output(v, 0);
    }

    fn voice5(&mut self, v: usize) {
        self.voice_output(v, 1);
        self.voice[v]._end |= self.voice[v]._looped;
        if self.voice[v].keyon_delay == 5 {
            self.voice[v]._end = false;
        }
    }

    fn voice6(&mut self, v: usize) {
        self.latch.outx = (self.latch.output >> 8) as u8;
        let _ = v;
    }

    fn voice7(&mut self, v: usize) {
        let mut endx = 0;
        for (n, voice) in self.voice.iter().enumerate() {
            endx |= u8::from(voice._end) << n;
        }
        self.registers[0x7C] = endx;
        self.latch.envx = self.voice[v].envx;
    }

    fn voice8(&mut self, v: usize) {
        self.registers[(v << 4) | 0x09] = self.latch.outx;
    }

    fn voice9(&mut self, v: usize) {
        self.registers[(v << 4) | 0x08] = self.latch.envx;
    }

    // ------------------------------------------------------------------
    // BRR decode
    // ------------------------------------------------------------------

    fn brr_decode(&mut self, apuram: &[u8; 0x10000], v: usize) {
        let addr = self
            .voice[v]
            .brr_address
            .wrapping_add(self.voice[v].brr_offset as u16) as usize;
        let second = apuram[addr.wrapping_add(1) & 0xFFFF];
        let mut nybbles = ((self.brr._byte as i32) << 8) | second as i32;

        let filter = (self.brr._header >> 2) & 3;
        let scale = (self.brr._header >> 4) & 0xF;

        for _ in 0..4 {
            let mut s = (nybbles as i16 >> 12) as i32;
            nybbles <<= 4;

            if scale <= 12 {
                s <<= scale;
                s >>= 1;
            } else {
                s &= !0x7FF;
            }

            let mut offset = self.voice[v].buffer_offset as i32;
            offset -= 1;
            if offset < 0 {
                offset = 11;
            }
            let p1 = self.voice[v].buffer[offset as usize] as i32;
            offset -= 1;
            if offset < 0 {
                offset = 11;
            }
            let p2 = (self.voice[v].buffer[offset as usize] as i32) >> 1;

            match filter {
                0 => {}
                1 => {
                    s += p1 >> 1;
                    s += (-p1) >> 5;
                }
                2 => {
                    s += p1;
                    s -= p2;
                    s += p2 >> 4;
                    s += (p1 * -3) >> 6;
                }
                _ => {
                    s += p1;
                    s -= p2;
                    s += (p1 * -13) >> 7;
                    s += (p2 * 3) >> 4;
                }
            }

            s = clamp16(s);
            s = (s as i16 as i32) << 1;
            let bo = self.voice[v].buffer_offset;
            self.voice[v].buffer[bo] = s as i16;
            self.voice[v].buffer_offset += 1;
            if self.voice[v].buffer_offset >= 12 {
                self.voice[v].buffer_offset = 0;
            }
        }
    }

    fn gaussian_interpolate(&self, v: usize) -> i32 {
        let g = &self.gaussian;
        let ve = &self.voice[v];
        let mut offset = (ve.gaussian_offset >> 4) as usize & 0xFF;
        let forward = 255usize.wrapping_sub(offset);
        let reverse = offset;

        offset = ((ve.buffer_offset as u32 + (ve.gaussian_offset as u32 >> 12)) % 12) as usize;
        let mut output: i32 = (g[forward] as i32 * ve.buffer[offset] as i32) >> 11;

        offset += 1;
        if offset >= 12 {
            offset = 0;
        }
        output += (g[forward + 256] as i32 * ve.buffer[offset] as i32) >> 11;

        offset += 1;
        if offset >= 12 {
            offset = 0;
        }
        output += (g[reverse + 256] as i32 * ve.buffer[offset] as i32) >> 11;
        output = output as i16 as i32;

        offset += 1;
        if offset >= 12 {
            offset = 0;
        }
        output += (g[reverse] as i32 * ve.buffer[offset] as i32) >> 11;

        clamp16(output) & !1
    }

    // ------------------------------------------------------------------
    // Envelope
    // ------------------------------------------------------------------

    fn envelope_run(&mut self, v: usize) {
        let mut envelope = self.voice[v].envelope as i32;

        if self.voice[v].envelope_mode == ENV_RELEASE {
            envelope -= 8;
            if envelope < 0 {
                envelope = 0;
            }
            self.voice[v].envelope = envelope as u16;
            return;
        }

        let mut rate: u32;
        let mut envelope_data = self.voice[v].adsr1 as i32;
        if self.latch.adsr0 & 0x80 != 0 {
            // ADSR
            if self.voice[v].envelope_mode >= ENV_DECAY {
                envelope -= 1;
                envelope -= envelope >> 8;
                rate = (envelope_data & 0x1F) as u32;
                if self.voice[v].envelope_mode == ENV_DECAY {
                    rate = ((self.latch.adsr0 >> 4) & 7) as u32 * 2 + 16;
                }
            } else {
                rate = ((self.latch.adsr0 & 0x0F) as u32) * 2 + 1;
                envelope += if rate < 31 { 0x20 } else { 0x400 };
            }
        } else {
            // GAIN
            envelope_data = self.voice[v].gain as i32;
            let mode = envelope_data >> 5;
            if mode < 4 {
                envelope = envelope_data << 4;
                rate = 31;
            } else {
                rate = (envelope_data & 0x1F) as u32;
                if mode == 4 {
                    envelope -= 0x20;
                } else if mode < 6 {
                    envelope -= 1;
                    envelope -= envelope >> 8;
                } else {
                    envelope += 0x20;
                    if mode > 6 && self.voice[v]._envelope >= 0x600 {
                        envelope += 8 - 0x20;
                    }
                }
            }
        }

        if (envelope >> 8) == (envelope_data >> 5) && self.voice[v].envelope_mode == ENV_DECAY {
            self.voice[v].envelope_mode = ENV_SUSTAIN;
        }
        self.voice[v]._envelope = envelope;

        if (envelope as u32) > 0x7FF {
            envelope = if envelope < 0 { 0 } else { 0x7FF };
            if self.voice[v].envelope_mode == ENV_ATTACK {
                self.voice[v].envelope_mode = ENV_DECAY;
            }
        }

        // Compare first: a steady envelope then skips the poll's division.
        if self.voice[v].envelope != envelope as u16 && self.counter_poll(rate) {
            self.voice[v].envelope = envelope as u16;
        }
    }

    // ------------------------------------------------------------------
    // Echo / FIR
    // ------------------------------------------------------------------

    fn calculate_fir(&self, channel: usize, index: usize) -> i32 {
        let h = self.echo.history[channel]
            [(self.echo._history_offset.wrapping_add(index).wrapping_add(1)) & 7];
        (h as i32 * self.echo.fir[index] as i32) >> 6
    }

    fn echo_output(&self, channel: usize) -> i16 {
        let main_out =
            ((self.mainvol.output[channel] * self.mainvol.volume[channel] as i32) >> 7) as i16;
        let echo_out = ((self.echo.input[channel] * self.echo.volume[channel] as i32) >> 7) as i16;
        clamp16(main_out as i32 + echo_out as i32) as i16
    }

    fn echo_read(&mut self, apuram: &[u8; 0x10000], channel: usize) {
        let address = self.echo._address.wrapping_add(channel as u16 * 2) as usize;
        let lo = apuram[address & 0xFFFF];
        let hi = apuram[(address + 1) & 0xFFFF];
        let s = ((hi as i32) << 8) + lo as i32;
        let s = s as i16 as i32;
        self.echo.history[channel][self.echo._history_offset] = (s >> 1) as i16;
    }

    fn echo_write(&mut self, apuram: &mut [u8; 0x10000], channel: usize) {
        if !self.echo._readonly {
            let address = self.echo._address.wrapping_add(channel as u16 * 2) as usize;
            let sample = self.echo.output[channel];
            apuram[address & 0xFFFF] = sample as u8;
            apuram[(address + 1) & 0xFFFF] = (sample >> 8) as u8;
        }
        self.echo.output[channel] = 0;
    }

    fn echo22(&mut self, apuram: &[u8; 0x10000]) {
        self.echo._history_offset = (self.echo._history_offset + 1) & 7;
        self.echo._address = ((self.echo._page as u16) << 8).wrapping_add(self.echo._offset);
        self.echo_read(apuram, 0);

        let l = self.calculate_fir(0, 0);
        let r = self.calculate_fir(1, 0);
        self.echo.input[0] = l;
        self.echo.input[1] = r;
    }

    fn echo23(&mut self, apuram: &[u8; 0x10000]) {
        let l = self.calculate_fir(0, 1) + self.calculate_fir(0, 2);
        let r = self.calculate_fir(1, 1) + self.calculate_fir(1, 2);
        self.echo.input[0] += l;
        self.echo.input[1] += r;
        self.echo_read(apuram, 1);
    }

    fn echo24(&mut self) {
        let l = self.calculate_fir(0, 3) + self.calculate_fir(0, 4) + self.calculate_fir(0, 5);
        let r = self.calculate_fir(1, 3) + self.calculate_fir(1, 4) + self.calculate_fir(1, 5);
        self.echo.input[0] += l;
        self.echo.input[1] += r;
    }

    fn echo25(&mut self) {
        let mut l = self.echo.input[0] + self.calculate_fir(0, 6);
        let mut r = self.echo.input[1] + self.calculate_fir(1, 6);
        l = l as i16 as i32;
        r = r as i16 as i32;
        l += self.calculate_fir(0, 7) as i16 as i32;
        r += self.calculate_fir(1, 7) as i16 as i32;
        self.echo.input[0] = clamp16(l) & !1;
        self.echo.input[1] = clamp16(r) & !1;
    }

    fn echo26(&mut self) {
        self.mainvol.output[0] = self.echo_output(0) as i32;

        let l = self.echo.output[0]
            + ((self.echo.input[0] * self.echo.feedback as i32) >> 7) as i16 as i32;
        let r = self.echo.output[1]
            + ((self.echo.input[1] * self.echo.feedback as i32) >> 7) as i16 as i32;

        self.echo.output[0] = clamp16(l) & !1;
        self.echo.output[1] = clamp16(r) & !1;
    }

    fn echo27(&mut self) {
        let mut outl = self.mainvol.output[0];
        let mut outr = self.echo_output(1) as i32;
        self.mainvol.output[0] = 0;
        self.mainvol.output[1] = 0;

        if self.mainvol.mute {
            outl = 0;
            outr = 0;
        }

        self.samples.push(clamp16(outl) as i16);
        self.samples.push(clamp16(outr) as i16);
    }

    fn echo28(&mut self) {
        self.echo._readonly = self.echo.readonly;
    }

    fn echo29(&mut self, apuram: &mut [u8; 0x10000]) {
        self.echo._page = self.echo.page;

        if self.echo._offset == 0 {
            self.echo._length = (self.echo.delay as u16) << 11;
        }

        self.echo._offset = self.echo._offset.wrapping_add(4);
        if self.echo._offset >= self.echo._length {
            self.echo._offset = 0;
        }

        self.echo_write(apuram, 0);
        self.echo._readonly = self.echo.readonly;
    }

    fn echo30(&mut self, apuram: &mut [u8; 0x10000]) {
        self.echo_write(apuram, 1);
    }

    // ------------------------------------------------------------------
    // misc
    // ------------------------------------------------------------------

    fn misc27(&mut self) {
        for v in self.voice.iter_mut() {
            v._modulate = v.modulate;
        }
    }

    fn misc28(&mut self) {
        for v in self.voice.iter_mut() {
            v._noise = v.noise;
            v._echo = v.echo;
        }
        self.brr._bank = self.brr.bank;
    }

    fn misc29(&mut self) {
        self.sample_clock = !self.sample_clock;
        if self.sample_clock {
            for v in self.voice.iter_mut() {
                v._keylatch &= !v._keyon;
            }
        }
    }

    fn misc30(&mut self) {
        if self.sample_clock {
            for v in self.voice.iter_mut() {
                v._keyon = v._keylatch;
                v._keyoff = v.keyoff;
            }
        }

        self.counter_tick();

        if self.counter_poll(self.noise_freq as u32) {
            let lfsr = self.noise_lfsr as i32;
            let feedback = ((lfsr << 13) ^ (lfsr << 14)) & 0x4000 | (lfsr >> 1);
            self.noise_lfsr = feedback as u16 & 0x7FFF;
        }
    }
}

fn clamp16(v: i32) -> i32 {
    v.clamp(-32768, 32767)
}

// --- save states ---------------------------------------------------------

impl Dsp {
    pub fn save(&self, w: &mut crate::state::Writer) {
        w.bytes(&self.registers);
        for v in &self.voice {
            w.bytes(&[v.volume[0] as u8, v.volume[1] as u8]);
            w.u16(v.pitch);
            w.u8(v.source);
            w.u8(v.adsr0);
            w.u8(v.adsr1);
            w.u8(v.gain);
            w.u8(v.envx);
            w.bool(v.keyon);
            w.bool(v.keyoff);
            w.bool(v.modulate);
            w.bool(v.noise);
            w.bool(v.echo);
            w.bool(v.end);
            for b in v.buffer {
                w.u16(b as u16);
            }
            w.u8(v.buffer_offset as u8);
            w.u16(v.gaussian_offset);
            w.u16(v.brr_address);
            w.u8(v.brr_offset);
            w.u8(v.keyon_delay);
            w.u8(v.envelope_mode);
            w.u16(v.envelope);
            w.u32(v._envelope as u32);
            w.bool(v._keylatch);
            w.bool(v._keyon);
            w.bool(v._keyoff);
            w.bool(v._modulate);
            w.bool(v._noise);
            w.bool(v._echo);
            w.bool(v._end);
            w.bool(v._looped);
        }
        let e = &self.echo;
        w.u8(e.feedback as u8);
        w.bytes(&[e.volume[0] as u8, e.volume[1] as u8]);
        for f in e.fir {
            w.u8(f as u8);
        }
        for ch in e.history {
            for h in ch {
                w.u16(h as u16);
            }
        }
        w.u8(e.page);
        w.u8(e.delay);
        w.bool(e.readonly);
        w.u32(e.input[0] as u32);
        w.u32(e.input[1] as u32);
        w.u32(e.output[0] as u32);
        w.u32(e.output[1] as u32);
        w.u8(e._page);
        w.bool(e._readonly);
        w.u16(e._address);
        w.u16(e._offset);
        w.u16(e._length);
        w.u8(e._history_offset as u8);
        w.u8(self.noise_freq);
        w.u16(self.noise_lfsr);
        let b = &self.brr;
        w.u8(b.bank);
        w.u8(b._bank);
        w.u8(b._source);
        w.u16(b._address);
        w.u16(b._next_address);
        w.u8(b._header);
        w.u8(b._byte);
        w.u8(self.latch.adsr0);
        w.u8(self.latch.envx);
        w.u8(self.latch.outx);
        w.u16(self.latch.pitch);
        w.u16(self.latch.output as u16);
        w.bool(self.mainvol.reset);
        w.bool(self.mainvol.mute);
        w.bytes(&[self.mainvol.volume[0] as u8, self.mainvol.volume[1] as u8]);
        w.u32(self.mainvol.output[0] as u32);
        w.u32(self.mainvol.output[1] as u32);
        w.u16(self.counter);
        w.bool(self.sample_clock);
    }

    pub fn load(&mut self, r: &mut crate::state::Reader) -> Result<(), String> {
        self.registers.copy_from_slice(r.bytes(128)?);
        for v in self.voice.iter_mut() {
            let vol = r.bytes(2)?;
            v.volume[0] = vol[0] as i8;
            v.volume[1] = vol[1] as i8;
            v.pitch = r.u16()?;
            v.source = r.u8()?;
            v.adsr0 = r.u8()?;
            v.adsr1 = r.u8()?;
            v.gain = r.u8()?;
            v.envx = r.u8()?;
            v.keyon = r.bool()?;
            v.keyoff = r.bool()?;
            v.modulate = r.bool()?;
            v.noise = r.bool()?;
            v.echo = r.bool()?;
            v.end = r.bool()?;
            for b in v.buffer.iter_mut() {
                *b = r.u16()? as i16;
            }
            v.buffer_offset = r.u8()? as usize;
            v.gaussian_offset = r.u16()?;
            v.brr_address = r.u16()?;
            v.brr_offset = r.u8()?;
            v.keyon_delay = r.u8()?;
            v.envelope_mode = r.u8()?;
            v.envelope = r.u16()?;
            v._envelope = r.u32()? as i32;
            v._keylatch = r.bool()?;
            v._keyon = r.bool()?;
            v._keyoff = r.bool()?;
            v._modulate = r.bool()?;
            v._noise = r.bool()?;
            v._echo = r.bool()?;
            v._end = r.bool()?;
            v._looped = r.bool()?;
        }
        self.echo.feedback = r.u8()? as i8;
        let ev = r.bytes(2)?;
        self.echo.volume[0] = ev[0] as i8;
        self.echo.volume[1] = ev[1] as i8;
        for f in self.echo.fir.iter_mut() {
            *f = r.u8()? as i8;
        }
        for ch in self.echo.history.iter_mut() {
            for h in ch.iter_mut() {
                *h = r.u16()? as i16;
            }
        }
        self.echo.page = r.u8()?;
        self.echo.delay = r.u8()?;
        self.echo.readonly = r.bool()?;
        self.echo.input[0] = r.u32()? as i32;
        self.echo.input[1] = r.u32()? as i32;
        self.echo.output[0] = r.u32()? as i32;
        self.echo.output[1] = r.u32()? as i32;
        self.echo._page = r.u8()?;
        self.echo._readonly = r.bool()?;
        self.echo._address = r.u16()?;
        self.echo._offset = r.u16()?;
        self.echo._length = r.u16()?;
        self.echo._history_offset = r.u8()? as usize;
        self.noise_freq = r.u8()?;
        self.noise_lfsr = r.u16()?;
        self.brr.bank = r.u8()?;
        self.brr._bank = r.u8()?;
        self.brr._source = r.u8()?;
        self.brr._address = r.u16()?;
        self.brr._next_address = r.u16()?;
        self.brr._header = r.u8()?;
        self.brr._byte = r.u8()?;
        self.latch.adsr0 = r.u8()?;
        self.latch.envx = r.u8()?;
        self.latch.outx = r.u8()?;
        self.latch.pitch = r.u16()?;
        self.latch.output = r.u16()? as i16;
        self.mainvol.reset = r.bool()?;
        self.mainvol.mute = r.bool()?;
        let mv = r.bytes(2)?;
        self.mainvol.volume[0] = mv[0] as i8;
        self.mainvol.volume[1] = mv[1] as i8;
        self.mainvol.output[0] = r.u32()? as i32;
        self.mainvol.output[1] = r.u32()? as i32;
        self.counter = r.u16()?;
        self.sample_clock = r.bool()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A short BRR sample: one block of 4 samples, end flag set, filter 0.
    fn build_dsp() -> (Dsp, Box<[u8; 0x10000]>) {
        let mut ram = Box::new([0u8; 0x10000]);
        let mut d = Dsp::new();
        // DIR = 0x00: sample directory entry 0 at 0x0000 points to 0x0200.
        ram[0x0000] = 0x00;
        ram[0x0001] = 0x02;
        // BRR at 0x0200: header 0xE3 (end=1, loop=1, filter=0, range=14?)
        // Use header with range 12 -> scale <= 12 path. 0xC3: scale=12,end,loop.
        ram[0x0200] = 0xC3;
        // 4 samples: each nybble is a 4-bit signed value; 0x77 = both +7.
        for i in 0..4 {
            ram[0x0201 + i * 2] = 0x77;
            ram[0x0202 + i * 2] = 0x70;
        }
        d.write(0x5D, 0x00); // DIR
        d.write(0x04, 0x00); // V0SRCN = 0
        d.write(0x05, 0xFF); // V0ADSR0: ADSR enabled, fast attack
        d.write(0x06, 0xED); // V0ADSR1
        d.write(0x07, 0xF0); // V0GAIN (ignored, ADSR on)
        d.write(0x00, 0x7F); // V0VOLL
        d.write(0x01, 0x7F); // V0VOLR
        d.write(0x02, 0x00); // pitch low
        d.write(0x03, 0x10); // pitch high -> 0x1000 = 1.0
        d.write(0x0C, 0x7F); // MVOLL
        d.write(0x1C, 0x7F); // MVOLR
        d.write(0x6C, 0x20); // FLG: no mute, no reset, no echo over the RAM above
        d.write(0x4C, 0x01); // KON voice 0
        (d, ram)
    }

    #[test]
    fn keyed_on_voice_produces_audio() {
        let (mut d, mut ram) = build_dsp();
        for _ in 0..2000 {
            d.sample(&mut ram);
        }
        assert!(d.samples.len() >= 4000, "DSP produced samples");
        let peak = d.samples.iter().max().unwrap().abs().max(
            d.samples.iter().min().unwrap().abs(),
        );
        assert!(peak > 0, "samples are not silent; peak = {peak}");
    }

    #[test]
    fn muted_dsp_is_silent() {
        let mut d = Dsp::new();
        let mut ram = Box::new([0u8; 0x10000]);
        // mainvol.mute defaults true at power-on.
        for _ in 0..200 {
            d.sample(&mut ram);
        }
        assert!(d.samples.iter().all(|&s| s == 0), "muted output is silence");
    }

    #[test]
    fn a_register_counts_from_its_own_tick() {
        let (mut d, mut ram) = build_dsp();
        ram[0x0003] = 0x02; // Loop.
        (0..200).for_each(|_| d.sample(&mut ram));
        // The left side of a sample is mixed at tick 26, the right at 27.
        d.run_to(&mut ram, 27);
        assert_eq!(d.samples.len(), 400);
        d.write(0x0C, 0);
        d.write(0x1C, 0);
        d.sample(&mut ram);
        let [.., left, right] = d.samples[..] else { panic!() };
        assert!(left != 0 && right == 0, "{left} {right}");
        assert_eq!(d.samples.len(), 402);
        // In pieces or whole, a sample is the same.
        let ((mut a, mut ram_a), (mut b, mut ram_b)) = (build_dsp(), build_dsp());
        for n in 0..200 {
            a.sample(&mut ram_a);
            b.run_to(&mut ram_b, n % 40);
            b.sample(&mut ram_b);
        }
        assert!(a.samples[..390] == b.samples[..390]);
    }

    #[test]
    fn writing_endx_clears_it() {
        let (mut d, mut ram) = build_dsp();
        ram[0x0003] = 0x03; // Loop to a block without an end.
        (0..200).for_each(|_| d.sample(&mut ram));
        assert_eq!(d.read(0x7C), 1);
        d.write(0x7C, 0xFF);
        d.sample(&mut ram);
        assert_eq!(d.read(0x7C), 0);
    }

    #[test]
    fn the_loudest_volumes_wrap_like_the_chip() {
        let mut d = Dsp::new();
        (d.mainvol.output[0], d.mainvol.volume[0]) = (-32768, -128);
        assert_eq!(d.echo_output(0), -32768);
        (d.echo.input[1], d.echo.volume[1]) = (-32768, -128);
        assert_eq!(d.echo_output(1), -32768);
        // Addresses past the end of memory start over.
        let mut ram = Box::new([0u8; 0x10000]);
        (d.echo.page, d.echo.delay, d.brr.bank) = (0xFF, 15, 0xFF);
        (0..8).for_each(|n| d.voice[n].source = 0xFF);
        (0..200).for_each(|_| d.sample(&mut ram));
    }
}
