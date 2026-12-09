//! Yamaha YM2151 (OPM) — 8-channel, 4-operator FM synthesizer.
//!
//! Written from the YM2151 datasheet / OPM application manual and
//! published hardware-analysis notes on Yamaha FM chips (log-sin +
//! exponential lookup, 10-bit envelope attenuation, 64 envelope rates
//! with 8-step increment patterns). No emulator source was used.
//!
//! # Structure
//! * One output sample every 64 input clocks (`clock / 64`, ~55.9 kHz
//!   on CPS-1). Timers, LFO, noise and envelopes are all stepped per
//!   output sample, so everything stays in lock-step with `generate`.
//! * Operators are stored in register order `[M1, M2, C1, C2]`
//!   (register offsets +0, +8, +16, +24). Key-on bits in reg 0x08 are
//!   in a different order: bit3 = M1, bit4 = C1, bit5 = M2, bit6 = C2.
//! * Phase: 20-bit accumulator per operator; the top 10 bits index the
//!   sine. Pitch is a linear note value `oct*768 + semitone*64 + KF`
//!   (KC note codes 0,1,2,4,5,6,8,9,10,12,13,14 = C#..C), KC 0x4A
//!   (octave 4, A) = 440 Hz at 3.579545 MHz.
//! * Sine output: 256-entry quarter-wave log-sin table + 256-entry
//!   exponential table (both generated from their defining formulas),
//!   giving a 14-bit signed operator output (±8168 max).
//! * Envelope: 10-bit attenuation (0.09375 dB/step), stepped every 3
//!   samples by the global envelope counter with the chip's 64-rate
//!   scheme (shift = 11 - rate/4, 8-step increment patterns,
//!   exponential attack `env += (!env * inc) >> 4`).
//!
//! # Output scale
//! Each carrier contributes its 14-bit output (±8168). The carrier sum
//! of every channel routed to a side is accumulated and the total is
//! clamped to the signed 16-bit range (-32768..=32767), mirroring the
//! chip's 16-bit saturating output accumulator before the YM3012 DAC.
//! A single full-volume carrier is therefore about -12 dBFS.

use std::f64::consts::PI;

const ENV_MAX: u32 = 1023;
const PHASE_MASK: u32 = (1 << 20) - 1;
/// Highest linear note value (8 octaves x 768).
const NOTE_MAX: i32 = 8 * 768 - 1;

/// Register slot order.
const M1: usize = 0;
const M2: usize = 1;
const C1: usize = 2;
const C2: usize = 3;
/// Key-on bits 3..6 map to these slots.
const KEYON_SLOT: [usize; 4] = [M1, C1, M2, C2];

/// DT1 detune in 20-bit phase-increment units, by DT1&3 and 5-bit key
/// code (datasheet detune table).
const DT1_TAB: [[u8; 32]; 4] = [
    [0; 32],
    [
        0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 8,
        8, 8,
    ],
    [
        1, 1, 1, 1, 2, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 8, 9, 10, 11, 12, 13, 14,
        16, 16, 16, 16,
    ],
    [
        2, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19,
        20, 22, 22, 22, 22,
    ],
];
/// DT2 in 1/64-semitone units: 0, +600, +781, +950 cents.
const DT2_ADD: [i32; 4] = [0, 384, 500, 608];

/// PM depth per PMS at full PMD, in tenths of 1/64-semitone units:
/// 0, ±5, ±10, ±20, ±50, ±100, ±400, ±700 cents.
const PMS_SCALE: [i32; 8] = [0, 32, 64, 128, 320, 640, 2560, 4480];

/// Envelope increment patterns, rates below 48 (gated by shift).
const EG_LO: [[u8; 8]; 4] = [
    [0, 1, 0, 1, 0, 1, 0, 1],
    [0, 1, 0, 1, 1, 1, 0, 1],
    [0, 1, 1, 1, 0, 1, 1, 1],
    [0, 1, 1, 1, 1, 1, 1, 1],
];
/// Patterns for rates 48 and up (scaled by 1 << (rate/4 - 12)).
const EG_HI: [[u8; 8]; 4] = [
    [1, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 1, 2, 1, 1, 1, 2],
    [1, 2, 1, 2, 1, 2, 1, 2],
    [1, 2, 2, 2, 1, 2, 2, 2],
];

struct Tables {
    /// -log2(sin) quarter wave, 4.8 fixed point.
    logsin: [u16; 256],
    /// (2^(i/256) - 1) * 1024.
    exp: [u16; 256],
    /// Phase increment for octave 7 over one octave in 1/64 semitones.
    note_inc: [u32; 768],
}

impl Tables {
    fn new() -> Box<Self> {
        let mut t = Box::new(Tables {
            logsin: [0; 256],
            exp: [0; 256],
            note_inc: [0; 768],
        });
        for i in 0..256 {
            let s = ((i as f64 + 0.5) * PI / 512.0).sin();
            t.logsin[i] = (-s.log2() * 256.0).round() as u16;
            t.exp[i] = (((i as f64 / 256.0).exp2() - 1.0) * 1024.0).round() as u16;
        }
        // A4 (440 Hz) at the reference 3.579545 MHz clock: the increment
        // per output sample is clock-independent (pitch scales with clock).
        let a4 = 440.0 * (1u64 << 20) as f64 * 64.0 / 3_579_545.0;
        for j in 0..768 {
            // octave 7 = 8x octave 4; A is semitone index 8 (from C#).
            t.note_inc[j] = (a4 * 8.0 * ((j as f64 - 512.0) / 768.0).exp2()).round() as u32;
        }
        t
    }

    /// Operator wave: `idx` = 10-bit phase (with modulation), `att` =
    /// total attenuation in 10-bit envelope units. Returns ±8168.
    #[inline]
    fn wave(&self, idx: u32, att: u32) -> i32 {
        let idx = idx & 0x3FF;
        let q = if idx & 0x100 != 0 {
            !idx & 0xFF
        } else {
            idx & 0xFF
        };
        let mag = self.exp_mag(self.logsin[q as usize] as u32 + (att << 2));
        if idx & 0x200 != 0 { -mag } else { mag }
    }

    /// Linear magnitude for a log attenuation (1/256 log2 units).
    #[inline]
    fn exp_mag(&self, att: u32) -> i32 {
        let shift = att >> 8;
        if shift >= 13 {
            return 0;
        }
        let mant = self.exp[(!att & 0xFF) as usize] as u32 + 1024;
        ((mant << 2) >> shift) as i32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Eg {
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone, Copy, Debug)]
struct Op {
    phase: u32,
    env: u32,
    eg: Eg,
    key_reg: bool,
    key_csm: bool,
    dt1: u8,
    mul: u8,
    tl: u8,
    ks: u8,
    ar: u8,
    am_en: bool,
    d1r: u8,
    dt2: u8,
    d2r: u8,
    d1l: u8,
    rr: u8,
}

impl Default for Op {
    fn default() -> Self {
        Op {
            phase: 0,
            env: ENV_MAX,
            eg: Eg::Release,
            key_reg: false,
            key_csm: false,
            dt1: 0,
            mul: 0,
            tl: 0,
            ks: 0,
            ar: 0,
            am_en: false,
            d1r: 0,
            dt2: 0,
            d2r: 0,
            d1l: 0,
            rr: 0,
        }
    }
}

/// 5-bit rate + key-scale -> 6-bit effective rate (0 stays 0).
#[inline]
fn eff_rate(r5: u32, ksv: u32) -> u32 {
    if r5 == 0 { 0 } else { (2 * r5 + ksv).min(63) }
}

#[inline]
fn eg_inc(rate: u32, counter: u32) -> u32 {
    if rate < 2 {
        return 0;
    }
    if rate < 48 {
        let shift = 11 - (rate >> 2);
        if counter & ((1 << shift) - 1) != 0 {
            return 0;
        }
        EG_LO[(rate & 3) as usize][((counter >> shift) & 7) as usize] as u32
    } else if rate >= 60 {
        8
    } else {
        (EG_HI[(rate & 3) as usize][(counter & 7) as usize] as u32) << ((rate >> 2) - 12)
    }
}

impl Op {
    fn keyed(&self) -> bool {
        self.key_reg || self.key_csm
    }

    fn ksv(&self, kc5: u32) -> u32 {
        kc5 >> (3 - self.ks)
    }

    fn d1l_level(&self) -> u32 {
        if self.d1l == 15 {
            31 << 5
        } else {
            (self.d1l as u32) << 5
        }
    }

    fn after_attack(&mut self) {
        self.eg = if self.d1l == 0 {
            Eg::Sustain
        } else {
            Eg::Decay
        };
    }

    fn key_on(&mut self, kc5: u32) {
        self.phase = 0;
        self.eg = Eg::Attack;
        if eff_rate(self.ar as u32, self.ksv(kc5)) >= 62 {
            self.env = 0;
        }
        if self.env == 0 {
            self.after_attack();
        }
    }

    fn set_key(&mut self, reg: Option<bool>, csm: Option<bool>, kc5: u32) {
        let was = self.keyed();
        if let Some(r) = reg {
            self.key_reg = r;
        }
        if let Some(c) = csm {
            self.key_csm = c;
        }
        let now = self.keyed();
        if !was && now {
            self.key_on(kc5);
        } else if was && !now {
            self.eg = Eg::Release;
        }
    }

    fn eg_step(&mut self, kc5: u32, counter: u32) {
        let ksv = self.ksv(kc5);
        match self.eg {
            Eg::Attack => {
                let rate = eff_rate(self.ar as u32, ksv);
                if rate >= 62 {
                    self.env = 0;
                } else {
                    let inc = eg_inc(rate, counter) as i32;
                    if inc > 0 {
                        let e = self.env as i32 + ((!(self.env as i32) * inc) >> 4);
                        self.env = e.max(0) as u32;
                    }
                }
                if self.env == 0 {
                    self.after_attack();
                }
            }
            Eg::Decay => {
                self.env =
                    (self.env + eg_inc(eff_rate(self.d1r as u32, ksv), counter)).min(ENV_MAX);
                if self.env >= self.d1l_level() {
                    self.eg = Eg::Sustain;
                }
            }
            Eg::Sustain => {
                self.env =
                    (self.env + eg_inc(eff_rate(self.d2r as u32, ksv), counter)).min(ENV_MAX);
            }
            Eg::Release => {
                let rate = (4 * self.rr as u32 + 2 + ksv).min(63);
                self.env = (self.env + eg_inc(rate, counter)).min(ENV_MAX);
            }
        }
    }

    /// Phase increment for a linear note value (KC/KF + PM).
    fn increment(&self, t: &Tables, note: i32, kc5: u32) -> u32 {
        let n = (note + DT2_ADD[self.dt2 as usize]).clamp(0, NOTE_MAX) as u32;
        let base = t.note_inc[(n % 768) as usize] >> (7 - n / 768);
        let d = DT1_TAB[(self.dt1 & 3) as usize][kc5 as usize] as u32;
        let inc = if self.dt1 & 4 != 0 {
            base.wrapping_sub(d)
        } else {
            base + d
        } & 0x1FFFF;
        if self.mul == 0 {
            inc >> 1
        } else {
            inc * self.mul as u32
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Channel {
    ops: [Op; 4],
    left: bool,
    right: bool,
    fb: u8,
    alg: u8,
    kc: u8,
    kf: u8,
    pms: u8,
    ams: u8,
    /// Last two M1 outputs (feedback).
    fb_hist: [i32; 2],
}

impl Channel {
    fn kc5(&self) -> u32 {
        (self.kc as u32 >> 2) & 0x1F
    }
    fn note(&self) -> i32 {
        let code = (self.kc & 0x0F) as i32;
        let oct = ((self.kc >> 4) & 7) as i32;
        oct * 768 + (code - code / 4) * 64 + self.kf as i32
    }
}

pub struct Ym2151 {
    clock: u32,
    tab: Box<Tables>,
    regs: [u8; 256],
    addr: u8,
    ch: [Channel; 8],

    // LFO
    lfo_phase: u32,
    lfo_pos: u32,
    lfo_rnd: u32,
    lfo_lfsr: u32,
    lfrq: u8,
    amd: u8,
    pmd: u8,
    lfo_wave: u8,
    lfo_reset: bool,

    // Noise
    noise_en: bool,
    nfrq: u8,
    noise_lfsr: u32,
    noise_acc: u32,

    // Envelope clock
    eg_div: u32,
    eg_counter: u32,

    // Timers
    na: u32,
    nb: u32,
    ta_left: u32,
    tb_left: u32,
    tb_pre: u32,
    load_a: bool,
    load_b: bool,
    irqen_a: bool,
    irqen_b: bool,
    csm: bool,
    flag_a: bool,
    flag_b: bool,
    csm_keyed: bool,

    busy: u32,
    busy_enabled: bool,
}

impl Ym2151 {
    /// `clock` in Hz (3.579545 MHz on CPS1). One output sample is
    /// produced every 64 input clocks.
    pub fn new(clock: u32) -> Self {
        Ym2151::new_uninit(clock, Tables::new(), true)
    }

    pub fn reset(&mut self) {
        let blank = Box::new(Tables {
            logsin: [0; 256],
            exp: [0; 256],
            note_inc: [0; 768],
        });
        let tab = std::mem::replace(&mut self.tab, blank);
        *self = Ym2151::new_uninit(self.clock, tab, self.busy_enabled);
    }

    fn new_uninit(clock: u32, tab: Box<Tables>, busy_enabled: bool) -> Self {
        Ym2151 {
            clock,
            tab,
            regs: [0; 256],
            addr: 0,
            ch: [Channel::default(); 8],
            lfo_phase: 0,
            lfo_pos: 0,
            lfo_rnd: 0,
            lfo_lfsr: 1,
            lfrq: 0,
            amd: 0,
            pmd: 0,
            lfo_wave: 0,
            lfo_reset: false,
            noise_en: false,
            nfrq: 0,
            noise_lfsr: 1,
            noise_acc: 0,
            eg_div: 0,
            eg_counter: 0,
            na: 0,
            nb: 0,
            ta_left: 1024,
            tb_left: 256,
            tb_pre: 0,
            load_a: false,
            load_b: false,
            irqen_a: false,
            irqen_b: false,
            csm: false,
            flag_a: false,
            flag_b: false,
            csm_keyed: false,
            busy: 0,
            busy_enabled,
        }
    }

    /// Native output rate (clock / 64).
    pub fn sample_rate(&self) -> u32 {
        self.clock / 64
    }

    /// Enable/disable the busy flag (default on). With busy emulation
    /// on, a data write reports busy until the next generated sample
    /// (64 input clocks — the chip's real busy time). Turn it off if
    /// the host generates samples in coarse slices and a driver that
    /// polls busy would otherwise spin for the whole slice.
    pub fn set_busy_enabled(&mut self, on: bool) {
        self.busy_enabled = on;
        if !on {
            self.busy = 0;
        }
    }

    /// Last value written to register `r` (debug view).
    pub fn reg(&self, r: u8) -> u8 {
        self.regs[r as usize]
    }

    /// Bus write: `port` 0 = register address latch, 1 = data.
    pub fn write(&mut self, port: u8, val: u8) {
        if port & 1 == 0 {
            self.addr = val;
            return;
        }
        if self.busy_enabled {
            self.busy = 1;
        }
        let r = self.addr;
        self.regs[r as usize] = val;
        match r {
            0x01 => {
                self.lfo_reset = val & 0x02 != 0;
                if self.lfo_reset {
                    self.lfo_phase = 0;
                    self.update_lfo_pos();
                }
            }
            0x08 => {
                let c = &mut self.ch[(val & 7) as usize];
                let kc5 = c.kc5();
                for (bit, &slot) in KEYON_SLOT.iter().enumerate() {
                    c.ops[slot].set_key(Some(val & (0x08 << bit) != 0), None, kc5);
                }
            }
            0x0F => {
                self.noise_en = val & 0x80 != 0;
                self.nfrq = val & 0x1F;
            }
            0x10 => self.na = (self.na & 3) | (val as u32) << 2,
            0x11 => self.na = (self.na & !3) | (val as u32 & 3),
            0x12 => self.nb = val as u32,
            0x14 => {
                let la = val & 0x01 != 0;
                let lb = val & 0x02 != 0;
                if la && !self.load_a {
                    self.ta_left = 1024 - self.na;
                }
                if lb && !self.load_b {
                    self.tb_left = 256 - self.nb;
                    self.tb_pre = 0;
                }
                self.load_a = la;
                self.load_b = lb;
                self.irqen_a = val & 0x04 != 0;
                self.irqen_b = val & 0x08 != 0;
                if val & 0x10 != 0 {
                    self.flag_a = false;
                }
                if val & 0x20 != 0 {
                    self.flag_b = false;
                }
                self.csm = val & 0x80 != 0;
            }
            0x18 => self.lfrq = val,
            0x19 => {
                if val & 0x80 != 0 {
                    self.pmd = val & 0x7F;
                } else {
                    self.amd = val & 0x7F;
                }
            }
            0x1B => self.lfo_wave = val & 3, // bits 6-7 = CT1/CT2 pins, ignored
            0x20..=0x27 => {
                let c = &mut self.ch[(r & 7) as usize];
                c.right = val & 0x80 != 0;
                c.left = val & 0x40 != 0;
                c.fb = (val >> 3) & 7;
                c.alg = val & 7;
            }
            0x28..=0x2F => self.ch[(r & 7) as usize].kc = val & 0x7F,
            0x30..=0x37 => self.ch[(r & 7) as usize].kf = val >> 2,
            0x38..=0x3F => {
                let c = &mut self.ch[(r & 7) as usize];
                c.pms = (val >> 4) & 7;
                c.ams = val & 3;
            }
            0x40..=0xFF => {
                let slot = ((r >> 3) & 3) as usize;
                let op = &mut self.ch[(r & 7) as usize].ops[slot];
                match r & 0xE0 {
                    0x40 => {
                        op.dt1 = (val >> 4) & 7;
                        op.mul = val & 0x0F;
                    }
                    0x60 => op.tl = val & 0x7F,
                    0x80 => {
                        op.ks = val >> 6;
                        op.ar = val & 0x1F;
                    }
                    0xA0 => {
                        op.am_en = val & 0x80 != 0;
                        op.d1r = val & 0x1F;
                    }
                    0xC0 => {
                        op.dt2 = val >> 6;
                        op.d2r = val & 0x1F;
                    }
                    _ => {
                        op.d1l = val >> 4;
                        op.rr = val & 0x0F;
                    }
                }
            }
            _ => {}
        }
    }

    /// Status read (bit7 busy, bit1 timer B overflow, bit0 timer A).
    pub fn read_status(&mut self) -> u8 {
        (if self.busy > 0 { 0x80 } else { 0 })
            | (if self.flag_b { 0x02 } else { 0 })
            | (if self.flag_a { 0x01 } else { 0 })
    }

    /// IRQ output line (timer overflow with its IRQ enabled).
    pub fn irq(&self) -> bool {
        (self.flag_a && self.irqen_a) || (self.flag_b && self.irqen_b)
    }

    fn update_lfo_pos(&mut self) {
        let pos = (self.lfo_phase >> 22) & 0xFF;
        if pos != self.lfo_pos {
            // New random value per LFO step for the noise waveform.
            for _ in 0..8 {
                let bit = (self.lfo_lfsr ^ (self.lfo_lfsr >> 3)) & 1;
                self.lfo_lfsr = (self.lfo_lfsr >> 1) | (bit << 16);
            }
            self.lfo_rnd = self.lfo_lfsr & 0xFF;
        }
        self.lfo_pos = pos;
    }

    /// (AM 0..255 scaled by AMD, PM -128..127 scaled by PMD).
    fn lfo_outputs(&self) -> (u32, i32) {
        let p = self.lfo_pos;
        let (am, pm): (u32, i32) = match self.lfo_wave {
            0 => (255 - p, p as u8 as i8 as i32),
            1 => {
                if p < 128 {
                    (255, 127)
                } else {
                    (0, -128)
                }
            }
            2 => {
                let am = if p < 128 { 255 - 2 * p } else { 2 * (p - 128) };
                let pm = match p {
                    0..=63 => 2 * p as i32,
                    64..=191 => 255 - 2 * p as i32,
                    _ => 2 * p as i32 - 512,
                };
                (am, pm.clamp(-128, 127))
            }
            _ => (self.lfo_rnd, self.lfo_rnd as u8 as i8 as i32),
        };
        ((am * self.amd as u32) >> 7, (pm * self.pmd as i32) >> 7)
    }

    fn tick_timers(&mut self) {
        if self.load_a {
            self.ta_left -= 1;
            if self.ta_left == 0 {
                self.ta_left = 1024 - self.na;
                if self.irqen_a {
                    self.flag_a = true;
                }
                if self.csm {
                    // CSM: key on every operator of every channel.
                    for c in self.ch.iter_mut() {
                        let kc5 = c.kc5();
                        for op in c.ops.iter_mut() {
                            op.set_key(None, Some(true), kc5);
                        }
                    }
                    self.csm_keyed = true;
                }
            }
        }
        if self.load_b {
            self.tb_pre += 1;
            if self.tb_pre == 16 {
                self.tb_pre = 0;
                self.tb_left -= 1;
                if self.tb_left == 0 {
                    self.tb_left = 256 - self.nb;
                    if self.irqen_b {
                        self.flag_b = true;
                    }
                }
            }
        }
    }

    /// Advance `out.len()` native samples, writing stereo (left, right)
    /// pairs. Timers advance in lock-step.
    pub fn generate(&mut self, out: &mut [(i32, i32)]) {
        for o in out.iter_mut() {
            *o = self.sample();
            self.tick_timers();
            if self.busy > 0 {
                self.busy -= 1;
            }
        }
    }

    fn sample(&mut self) -> (i32, i32) {
        // CSM key-on lasts one sample.
        if self.csm_keyed {
            self.csm_keyed = false;
            for c in self.ch.iter_mut() {
                let kc5 = c.kc5();
                for op in c.ops.iter_mut() {
                    op.set_key(None, Some(false), kc5);
                }
            }
        }

        // LFO
        if !self.lfo_reset {
            let lf = self.lfrq as u32;
            self.lfo_phase =
                self.lfo_phase.wrapping_add((16 + (lf & 15)) << (lf >> 4)) & 0x3FFF_FFFF;
            self.update_lfo_pos();
        }
        let (lfo_am, lfo_pm) = self.lfo_outputs();

        // Noise: 17-bit LFSR clocked at clock / (32 * (32 - NFRQ)).
        self.noise_acc += 2;
        let period = 32 - self.nfrq as u32;
        while self.noise_acc >= period {
            self.noise_acc -= period;
            let bit = (self.noise_lfsr ^ (self.noise_lfsr >> 3)) & 1;
            self.noise_lfsr = (self.noise_lfsr >> 1) | (bit << 16);
        }

        // Envelope clock: every 3 samples.
        self.eg_div += 1;
        let eg_tick = self.eg_div == 3;
        if eg_tick {
            self.eg_div = 0;
            self.eg_counter = self.eg_counter.wrapping_add(1) & 0xFFF_FFFF;
        }

        let t = &*self.tab;
        let (mut l, mut r) = (0i32, 0i32);
        for (ci, c) in self.ch.iter_mut().enumerate() {
            let kc5 = c.kc5();
            if eg_tick {
                for op in c.ops.iter_mut() {
                    op.eg_step(kc5, self.eg_counter);
                }
            }
            let pm = if c.pms > 0 {
                lfo_pm * PMS_SCALE[c.pms as usize] / 1280
            } else {
                0
            };
            let note = (c.note() + pm).clamp(0, NOTE_MAX);
            let am = if c.ams > 0 { lfo_am << (c.ams - 1) } else { 0 };

            let mut att = [0u32; 4];
            for (k, op) in c.ops.iter().enumerate() {
                let a = op.env + ((op.tl as u32) << 3) + if op.am_en { am } else { 0 };
                att[k] = a.min(ENV_MAX);
            }
            let ph = |op: &Op| op.phase >> 10;
            let o = &c.ops;

            let fb = if c.fb > 0 {
                (c.fb_hist[0] + c.fb_hist[1]) >> (10 - c.fb)
            } else {
                0
            };
            let m1 = t.wave(ph(&o[M1]).wrapping_add(fb as u32), att[M1]);
            let op_m = |s: usize, m: i32| t.wave(ph(&o[s]).wrapping_add((m >> 1) as u32), att[s]);
            let noise_c2 = ci == 7 && self.noise_en;
            let c2f = |m: i32| {
                if noise_c2 {
                    let mag = t.exp_mag(att[C2] << 2);
                    if self.noise_lfsr & 1 != 0 { mag } else { -mag }
                } else {
                    op_m(C2, m)
                }
            };
            let out = match c.alg {
                0 => {
                    let c1 = op_m(C1, m1);
                    let m2 = op_m(M2, c1);
                    c2f(m2)
                }
                1 => {
                    let c1 = op_m(C1, 0);
                    let m2 = op_m(M2, m1 + c1);
                    c2f(m2)
                }
                2 => {
                    let c1 = op_m(C1, 0);
                    let m2 = op_m(M2, c1);
                    c2f(m1 + m2)
                }
                3 => {
                    let c1 = op_m(C1, m1);
                    let m2 = op_m(M2, 0);
                    c2f(c1 + m2)
                }
                4 => {
                    let c1 = op_m(C1, m1);
                    let m2 = op_m(M2, 0);
                    c1 + c2f(m2)
                }
                5 => op_m(C1, m1) + op_m(M2, m1) + c2f(m1),
                6 => op_m(C1, m1) + op_m(M2, 0) + c2f(0),
                _ => m1 + op_m(C1, 0) + op_m(M2, 0) + c2f(0),
            };
            c.fb_hist = [m1, c.fb_hist[0]];

            for op in c.ops.iter_mut() {
                op.phase = (op.phase + op.increment(t, note, kc5)) & PHASE_MASK;
            }
            if c.left {
                l += out;
            }
            if c.right {
                r += out;
            }
        }
        (l.clamp(-32768, 32767), r.clamp(-32768, 32767))
    }
}

impl Ym2151 {
    /// Serialize the chip state (registers, operators, LFO, noise,
    /// envelope clock, timers). Clock and tables are construction-time.
    pub fn save(&self, w: &mut aruan_snap::Writer) {
        w.bytes(&self.regs);
        w.u8(self.addr);
        w.u32(self.lfo_phase);
        w.u32(self.lfo_pos);
        w.u32(self.lfo_rnd);
        w.u32(self.lfo_lfsr);
        w.u8(self.lfrq);
        w.u8(self.amd);
        w.u8(self.pmd);
        w.u8(self.lfo_wave);
        w.bool(self.lfo_reset);
        w.bool(self.noise_en);
        w.u8(self.nfrq);
        w.u32(self.noise_lfsr);
        w.u32(self.noise_acc);
        w.u32(self.eg_div);
        w.u32(self.eg_counter);
        w.u32(self.na);
        w.u32(self.nb);
        w.u32(self.ta_left);
        w.u32(self.tb_left);
        w.u32(self.tb_pre);
        w.bool(self.load_a);
        w.bool(self.load_b);
        w.bool(self.irqen_a);
        w.bool(self.irqen_b);
        w.bool(self.csm);
        w.bool(self.flag_a);
        w.bool(self.flag_b);
        w.bool(self.csm_keyed);
        w.u32(self.busy);
        w.bool(self.busy_enabled);
        for c in &self.ch {
            w.bool(c.left);
            w.bool(c.right);
            w.u8(c.fb);
            w.u8(c.alg);
            w.u8(c.kc);
            w.u8(c.kf);
            w.u8(c.pms);
            w.u8(c.ams);
            w.i32(c.fb_hist[0]);
            w.i32(c.fb_hist[1]);
            for o in &c.ops {
                w.u8(match o.eg {
                    Eg::Attack => 0,
                    Eg::Decay => 1,
                    Eg::Sustain => 2,
                    Eg::Release => 3,
                });
                w.u32(o.phase);
                w.u32(o.env);
                w.bool(o.key_reg);
                w.bool(o.key_csm);
                w.u8(o.dt1);
                w.u8(o.mul);
                w.u8(o.tl);
                w.u8(o.ks);
                w.u8(o.ar);
                w.bool(o.am_en);
                w.u8(o.d1r);
                w.u8(o.dt2);
                w.u8(o.d2r);
                w.u8(o.d1l);
                w.u8(o.rr);
            }
        }
    }

    /// Restore what `save` wrote.
    pub fn load(&mut self, r: &mut aruan_snap::Reader) -> aruan_snap::Result<()> {
        r.bytes_into(&mut self.regs)?;
        self.addr = r.u8()?;
        self.lfo_phase = r.u32()?;
        self.lfo_pos = r.u32()?;
        self.lfo_rnd = r.u32()?;
        self.lfo_lfsr = r.u32()?;
        self.lfrq = r.u8()?;
        self.amd = r.u8()?;
        self.pmd = r.u8()?;
        self.lfo_wave = r.u8()?;
        self.lfo_reset = r.bool()?;
        self.noise_en = r.bool()?;
        self.nfrq = r.u8()?;
        self.noise_lfsr = r.u32()?;
        self.noise_acc = r.u32()?;
        self.eg_div = r.u32()?;
        self.eg_counter = r.u32()?;
        self.na = r.u32()?;
        self.nb = r.u32()?;
        self.ta_left = r.u32()?;
        self.tb_left = r.u32()?;
        self.tb_pre = r.u32()?;
        self.load_a = r.bool()?;
        self.load_b = r.bool()?;
        self.irqen_a = r.bool()?;
        self.irqen_b = r.bool()?;
        self.csm = r.bool()?;
        self.flag_a = r.bool()?;
        self.flag_b = r.bool()?;
        self.csm_keyed = r.bool()?;
        self.busy = r.u32()?;
        self.busy_enabled = r.bool()?;
        for c in &mut self.ch {
            c.left = r.bool()?;
            c.right = r.bool()?;
            c.fb = r.u8()?;
            c.alg = r.u8()?;
            c.kc = r.u8()?;
            c.kf = r.u8()?;
            c.pms = r.u8()?;
            c.ams = r.u8()?;
            c.fb_hist[0] = r.i32()?;
            c.fb_hist[1] = r.i32()?;
            for o in &mut c.ops {
                o.eg = match r.u8()? {
                    0 => Eg::Attack,
                    1 => Eg::Decay,
                    2 => Eg::Sustain,
                    _ => Eg::Release,
                };
                o.phase = r.u32()?;
                o.env = r.u32()?;
                o.key_reg = r.bool()?;
                o.key_csm = r.bool()?;
                o.dt1 = r.u8()?;
                o.mul = r.u8()?;
                o.tl = r.u8()?;
                o.ks = r.u8()?;
                o.ar = r.u8()?;
                o.am_en = r.bool()?;
                o.d1r = r.u8()?;
                o.dt2 = r.u8()?;
                o.d2r = r.u8()?;
                o.d1l = r.u8()?;
                o.rr = r.u8()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLK: u32 = 3_579_545;

    fn w(y: &mut Ym2151, r: u8, v: u8) {
        y.write(0, r);
        y.write(1, v);
    }

    fn run(y: &mut Ym2151, n: usize) -> Vec<(i32, i32)> {
        let mut b = vec![(0, 0); n];
        y.generate(&mut b);
        b
    }

    /// Channel 0 pure sine on C2 at the given KC.
    fn sine_setup(y: &mut Ym2151, kc: u8) {
        w(y, 0x20, 0xC7); // L+R, alg 7
        w(y, 0x28, kc);
        w(y, 0x30, 0);
        for slot in 0..4u8 {
            let base = slot * 8;
            w(y, 0x40 + base, 0x01); // MUL 1
            w(y, 0x60 + base, if slot == 3 { 0 } else { 127 });
            w(y, 0x80 + base, 0x1F); // AR 31
            w(y, 0xA0 + base, 0);
            w(y, 0xC0 + base, 0);
            w(y, 0xE0 + base, 0x0F); // D1L 0, RR 15
        }
        w(y, 0x08, 0x40); // key on C2, ch 0
    }

    #[test]
    fn sample_rate_is_clock_over_64() {
        assert_eq!(Ym2151::new(CLK).sample_rate(), 55930);
    }

    #[test]
    fn tables_are_sane() {
        let t = Tables::new();
        assert_eq!(t.logsin[255], 0);
        assert!(t.logsin[0] > 2000);
        assert_eq!(t.exp[0], 0);
        assert_eq!(t.exp[255], 1018);
        assert_eq!(t.wave(0x100, 0), 8168); // peak
        assert_eq!(t.wave(0x300, 0), -8168);
    }

    #[test]
    fn timer_a_period() {
        let mut y = Ym2151::new(CLK);
        // NA = 0x200 -> 64*(1024-512)/clock s = 512 samples
        w(&mut y, 0x10, 0x80);
        w(&mut y, 0x11, 0x00);
        w(&mut y, 0x14, 0x05); // load A + IRQ enable A
        run(&mut y, 511);
        assert_eq!(y.read_status() & 1, 0);
        assert!(!y.irq());
        run(&mut y, 1);
        assert_eq!(y.read_status() & 1, 1);
        assert!(y.irq());
        // clear via 0x14 bit4, keep running
        w(&mut y, 0x14, 0x15);
        assert!(!y.irq());
        assert_eq!(y.read_status() & 3, 0);
        run(&mut y, 511);
        assert!(!y.irq());
        run(&mut y, 1);
        assert!(y.irq());
        // NA=1023 -> 1 sample
        let mut y = Ym2151::new(CLK);
        w(&mut y, 0x10, 0xFF);
        w(&mut y, 0x11, 0x03);
        w(&mut y, 0x14, 0x05);
        run(&mut y, 1);
        assert!(y.irq());
    }

    #[test]
    fn timer_b_period() {
        let mut y = Ym2151::new(CLK);
        // NB = 0xF0 -> 1024*16/clock s = 16*16 = 256 samples
        w(&mut y, 0x12, 0xF0);
        w(&mut y, 0x14, 0x0A);
        run(&mut y, 255);
        assert!(!y.irq());
        run(&mut y, 1);
        assert!(y.irq());
        assert_eq!(y.read_status() & 2, 2);
        w(&mut y, 0x14, 0x2A); // reset B flag
        assert!(!y.irq());
        run(&mut y, 256);
        assert!(y.irq());
    }

    #[test]
    fn timer_irq_disabled_sets_no_flag() {
        let mut y = Ym2151::new(CLK);
        w(&mut y, 0x10, 0xFF);
        w(&mut y, 0x11, 0x03);
        w(&mut y, 0x14, 0x01); // load only
        run(&mut y, 10);
        assert!(!y.irq());
        assert_eq!(y.read_status() & 3, 0);
        // stop timer: load bit cleared
        w(&mut y, 0x14, 0x04);
        run(&mut y, 10);
        assert!(!y.irq());
    }

    #[test]
    fn busy_flag_clears_after_one_sample() {
        let mut y = Ym2151::new(CLK);
        w(&mut y, 0x20, 0);
        assert_eq!(y.read_status() & 0x80, 0x80);
        run(&mut y, 1);
        assert_eq!(y.read_status() & 0x80, 0);
        y.set_busy_enabled(false);
        w(&mut y, 0x20, 0);
        assert_eq!(y.read_status() & 0x80, 0);
    }

    #[test]
    fn envelope_progression() {
        let mut y = Ym2151::new(CLK);
        w(&mut y, 0x28, 0x4A);
        // C2 of ch0: AR 20, D1R 10, D1L 4, D2R 0, RR 8
        w(&mut y, 0x98, 20);
        w(&mut y, 0xB8, 10);
        w(&mut y, 0xD8, 0);
        w(&mut y, 0xF8, 0x48);
        assert_eq!(y.ch[0].ops[C2].env, ENV_MAX);
        w(&mut y, 0x08, 0x40);
        assert_eq!(y.ch[0].ops[C2].eg, Eg::Attack);
        let mut last = ENV_MAX;
        let mut steps = 0;
        while y.ch[0].ops[C2].eg == Eg::Attack {
            run(&mut y, 1);
            let e = y.ch[0].ops[C2].env;
            assert!(e <= last, "attack is monotonic");
            last = e;
            steps += 1;
            assert!(steps < 100_000);
        }
        assert_eq!(y.ch[0].ops[C2].env, 0);
        assert_eq!(y.ch[0].ops[C2].eg, Eg::Decay);
        while y.ch[0].ops[C2].eg == Eg::Decay {
            run(&mut y, 1);
            steps += 1;
            assert!(steps < 1_000_000);
        }
        assert_eq!(y.ch[0].ops[C2].eg, Eg::Sustain);
        let sus = y.ch[0].ops[C2].env;
        assert!((4 << 5..(4 << 5) + 8).contains(&sus));
        run(&mut y, 2000);
        assert_eq!(y.ch[0].ops[C2].env, sus, "D2R 0 holds");
        w(&mut y, 0x08, 0x00);
        assert_eq!(y.ch[0].ops[C2].eg, Eg::Release);
        run(&mut y, 200_000);
        assert_eq!(y.ch[0].ops[C2].env, ENV_MAX);
        // Other operators were never keyed.
        assert_eq!(y.ch[0].ops[M1].env, ENV_MAX);
    }

    #[test]
    fn attack_rate_31_is_instant() {
        let mut y = Ym2151::new(CLK);
        w(&mut y, 0x80, 0x1F);
        w(&mut y, 0xE0, 0x10);
        w(&mut y, 0x08, 0x08); // M1 of ch 0
        assert_eq!(y.ch[0].ops[M1].env, 0);
        assert_eq!(y.ch[0].ops[M1].eg, Eg::Decay);
    }

    #[test]
    fn keyon_bit_order_maps_to_slots() {
        let mut y = Ym2151::new(CLK);
        w(&mut y, 0x08, 0x10 | 3); // bit4 = C1 on channel 3
        assert!(y.ch[3].ops[C1].key_reg);
        assert!(!y.ch[3].ops[M2].key_reg);
        w(&mut y, 0x08, 0x20 | 3); // bit5 = M2
        assert!(y.ch[3].ops[M2].key_reg);
        assert!(!y.ch[3].ops[C1].key_reg);
        // register slot order: 0x48 is M2's DT1/MUL, 0x50 is C1's
        w(&mut y, 0x48 + 3, 0x05);
        w(&mut y, 0x50 + 3, 0x07);
        assert_eq!(y.ch[3].ops[M2].mul, 5);
        assert_eq!(y.ch[3].ops[C1].mul, 7);
    }

    fn rising_crossings(s: &[(i32, i32)]) -> usize {
        s.windows(2).filter(|p| p[0].0 < 0 && p[1].0 >= 0).count()
    }

    #[test]
    fn sine_a4_is_440hz() {
        let mut y = Ym2151::new(CLK);
        sine_setup(&mut y, 0x4A);
        let s = run(&mut y, 55930);
        let n = rising_crossings(&s);
        assert!((438..=442).contains(&n), "got {n} Hz");
        let peak = s.iter().map(|p| p.0).max().unwrap();
        assert!((8100..=8188).contains(&peak), "peak {peak}");
        assert_eq!(s[1000].0, s[1000].1);
    }

    #[test]
    fn kc_octaves_and_kf_and_mul() {
        let mut y = Ym2151::new(CLK);
        sine_setup(&mut y, 0x5A); // A5
        assert!((878..=882).contains(&rising_crossings(&run(&mut y, 55930))));
        let mut y = Ym2151::new(CLK);
        sine_setup(&mut y, 0x4E); // C5 = 523.25
        assert!((521..=525).contains(&rising_crossings(&run(&mut y, 55930))));
        let mut y = Ym2151::new(CLK);
        sine_setup(&mut y, 0x4A);
        w(&mut y, 0x58, 0x03); // C2 MUL 3
        assert!((1317..=1323).contains(&rising_crossings(&run(&mut y, 55930))));
    }

    #[test]
    fn pan_bits() {
        let mut y = Ym2151::new(CLK);
        sine_setup(&mut y, 0x4A);
        w(&mut y, 0x20, 0x47); // left only
        let s = run(&mut y, 200);
        assert!(s.iter().any(|p| p.0 != 0));
        assert!(s.iter().all(|p| p.1 == 0));
    }

    #[test]
    fn csm_keys_on_all_operators() {
        let mut y = Ym2151::new(CLK);
        for c in 0..8u8 {
            w(&mut y, 0x98 + c, 0x1F);
            w(&mut y, 0xF8 + c, 0x0F);
        }
        w(&mut y, 0x10, 0xFF);
        w(&mut y, 0x11, 0x03);
        w(&mut y, 0x14, 0x81); // CSM + load A
        run(&mut y, 1);
        for c in 0..8 {
            assert!(y.ch[c].ops[C2].key_csm);
            assert_eq!(y.ch[c].ops[C2].env, 0);
        }
        w(&mut y, 0x14, 0x80); // stop timer
        run(&mut y, 1);
        assert!(!y.ch[0].ops[C2].key_csm);
        assert_eq!(y.ch[0].ops[C2].eg, Eg::Release);
    }

    #[test]
    fn noise_on_channel_8() {
        let mut y = Ym2151::new(CLK);
        w(&mut y, 0x27, 0xC7);
        w(&mut y, 0x9F, 0x1F);
        w(&mut y, 0xFF, 0x0F);
        w(&mut y, 0x0F, 0x80 | 0x10);
        w(&mut y, 0x08, 0x40 | 7);
        let s = run(&mut y, 2000);
        let pos = s.iter().filter(|p| p.0 > 0).count();
        assert!(pos > 400 && pos < 1600, "noise is bipolar ({pos})");
        assert!(s.iter().all(|p| p.0.abs() > 8000));
    }

    #[test]
    fn lfo_am_modulates_level() {
        let mut y = Ym2151::new(CLK);
        sine_setup(&mut y, 0x4A);
        w(&mut y, 0xB8, 0x80); // AMS-EN on C2
        w(&mut y, 0x38, 0x03); // AMS 3
        w(&mut y, 0x18, 0xC0);
        w(&mut y, 0x19, 0x7F); // AMD max
        w(&mut y, 0x1B, 0x01); // square
        let s = run(&mut y, 55930);
        let peak_of = |r: &[(i32, i32)]| r.iter().map(|p| p.0.abs()).max().unwrap();
        let mut peaks: Vec<i32> = s.chunks(500).map(peak_of).collect();
        peaks.sort();
        assert!(peaks[0] < 100 && *peaks.last().unwrap() > 8000, "{peaks:?}");
    }
}
