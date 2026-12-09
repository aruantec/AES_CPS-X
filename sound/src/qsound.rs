//! Capcom QSound (DL-1425) — 16-voice 8-bit PCM sample player with
//! stereo panning, as seen from its register interface.
//!
//! The chip is a DSP running a fixed program; the sound CPU writes
//! 16-bit values into numbered registers. This module models what
//! those registers do (observed from the games' sound drivers), not
//! the DSP program:
//!
//! * Voice `v` (0..16) owns registers `8v..8v+7`: `+1` current
//!   address, `+2` rate (4.12 fixed point: input samples per output
//!   sample), `+3` phase (16-bit fraction of the address), `+4` loop
//!   length, `+5` end address, `+6` volume. `+0` is a bank register —
//!   but it sets the bank of voice `v+1` (the driver writes a voice's
//!   bank through its predecessor). Voices never stop: past the end
//!   address they jump back by the loop length (drivers end one-shot
//!   samples with a short silent loop), and rate 0 holds still. A
//!   note-on is rate 0, address, phase, volume, then the new rate.
//! * `0x80 + v`: pan of voice `v` (0x110 left … 0x120 centre … 0x130
//!   right).
//! * `0xBA + v`: echo send of voice `v`; `0x93` echo feedback, `0xD9`
//!   echo delay (samples).
//! * Addresses are 16-bit offsets inside a 64 KiB bank (bank register
//!   bits 0-6); samples are signed 8-bit.

/// Output sample rate (DSP clock 60 MHz / 2496 per sample).
pub const RATE: u32 = 24_038;

#[derive(Clone, Copy, Default, Debug)]
struct Voice {
    bank: u32,
    addr: u16,
    phase: u16,
}

/// Longest echo delay the driver can program.
const ECHO_LEN: usize = 0x2000;

pub struct QSound {
    samples: Vec<u8>,
    pub regs: [u16; 256],
    voices: [Voice; 16],
    echo: Vec<i32>,
    echo_pos: usize,
    /// Debug: register writes since the last `take_log`.
    pub log: Option<Vec<(u8, u16)>>,
}

impl QSound {
    pub fn new(samples: Vec<u8>) -> Self {
        Self { samples, regs: [0; 256], voices: [Voice::default(); 16], echo: vec![0; ECHO_LEN], echo_pos: 0, log: None }
    }

    pub fn sample_rate(&self) -> u32 {
        RATE
    }

    /// Status read: bit 7 set = ready for the next register write.
    pub fn status(&self) -> u8 {
        0x80
    }

    pub fn write(&mut self, reg: u8, value: u16) {
        if let Some(l) = self.log.as_mut() {
            if l.len() < 1 << 20 {
                l.push((reg, value));
            }
        }
        self.regs[reg as usize] = value;
        if reg < 0x80 {
            let v = (reg >> 3) as usize;
            match reg & 7 {
                0 => self.voices[(v + 1) & 15].bank = u32::from(value & 0x7F) << 16,
                1 => self.voices[v].addr = value,
                3 => self.voices[v].phase = value,
                _ => {}
            }
        }
    }

    /// Left/right gains (×256) for pan register value `p`: 0x110 hard
    /// left, 0x120 centre (both sides at -3 dB), 0x130 hard right;
    /// constant power in between.
    fn pan_gains(p: u16) -> (i32, i32) {
        let x = (f64::from(p.clamp(0x110, 0x130)) - 272.0) / 32.0;
        let a = x * std::f64::consts::FRAC_PI_2;
        ((a.cos() * 256.0) as i32, (a.sin() * 256.0) as i32)
    }

    /// Render `out.len()` stereo samples at `RATE`.
    pub fn generate(&mut self, out: &mut [(i32, i32)]) {
        if self.samples.is_empty() {
            out.fill((0, 0));
            return;
        }
        let gains: [(i32, i32); 16] = std::array::from_fn(|v| Self::pan_gains(self.regs[0x80 + v]));
        let delay = (usize::from(self.regs[0xD9]) + 1).min(ECHO_LEN);
        let feedback = i32::from(self.regs[0x93] as i16);
        for o in out.iter_mut() {
            let (mut l, mut r, mut send) = (0i32, 0i32, 0i32);
            for v in 0..16 {
                let base = 8 * v;
                let vol = i32::from(self.regs[base + 6]);
                let voice = &mut self.voices[v];
                // Linear interpolation between this and the next
                // sample by the phase.
                let len = self.samples.len();
                let i = (voice.bank + u32::from(voice.addr)) as usize % len;
                let j = (voice.bank + u32::from(voice.addr.wrapping_add(1))) as usize % len;
                let (a, b) = (i32::from(self.samples[i] as i8), i32::from(self.samples[j] as i8));
                let s = (a << 8) + ((b - a) * i32::from(voice.phase >> 8));
                let x = s * vol >> 14;
                l += x * gains[v].0 >> 8;
                r += x * gains[v].1 >> 8;
                send += x * i32::from(self.regs[0xBA + v] as i16) >> 15;
                // Advance: rate is 4.12, phase the 16-bit fraction.
                let step = u32::from(self.regs[base + 2]) << 4;
                let pos = (u32::from(voice.addr) << 16 | u32::from(voice.phase)) + step;
                let (mut addr, phase) = ((pos >> 16) as u16, pos as u16);
                let end = self.regs[base + 5];
                if pos >> 16 > 0xFFFF || addr >= end {
                    addr = addr.wrapping_sub(self.regs[base + 4]);
                }
                voice.addr = addr;
                voice.phase = phase;
            }
            // Echo: one delay line fed by the voices' sends.
            let back = self.echo[(self.echo_pos + ECHO_LEN - delay) % ECHO_LEN];
            self.echo[self.echo_pos] = send + (back * feedback >> 15);
            self.echo_pos = (self.echo_pos + 1) % ECHO_LEN;
            *o = (l + back, r + back);
        }
    }

    pub fn save(&self, w: &mut aruan_snap::Writer) {
        w.u16s(&self.regs);
        for v in &self.voices {
            w.u32(v.bank);
            w.u16(v.addr);
            w.u16(v.phase);
        }
    }

    pub fn load(&mut self, r: &mut aruan_snap::Reader) -> aruan_snap::Result<()> {
        r.u16s_into(&mut self.regs)?;
        for v in &mut self.voices {
            v.bank = r.u32()?;
            v.addr = r.u16()?;
            v.phase = r.u16()?;
        }
        self.echo.fill(0);
        self.echo_pos = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rate 0x1000 steps one sample per output sample; past the end
    /// address the voice jumps back by the loop length; a voice's bank
    /// is set through its predecessor's bank register.
    #[test]
    fn voice_steps_loops_and_banks() {
        let mut samples = vec![0u8; 0x20000];
        for (i, s) in samples[0x10000..0x10010].iter_mut().enumerate() {
            *s = (i as u8 + 1) * 4;
        }
        let mut q = QSound::new(samples);
        q.write(0x80 + 1, 0x110); // voice 1 hard left
        q.write(0x00, 0x0001); // voice 0's bank register → voice 1 bank 1
        q.write(0x08 + 1, 0); // address 0
        q.write(0x08 + 3, 0); // phase 0
        q.write(0x08 + 5, 8); // end
        q.write(0x08 + 4, 4); // loop length
        q.write(0x08 + 6, 0x4000); // volume
        q.write(0x08 + 2, 0x1000); // rate 1.0
        let mut out = vec![(0, 0); 12];
        q.generate(&mut out);
        let left: Vec<i32> = out.iter().map(|o| o.0).collect();
        // Samples 1..8 (×4), then back by 4: 5..8 again.
        let unit = left[0] / 4;
        let want: Vec<i32> = [1, 2, 3, 4, 5, 6, 7, 8, 5, 6, 7, 8].iter().map(|n| n * 4 * unit).collect();
        assert!(unit > 0);
        assert_eq!(left, want);
        assert!(out.iter().all(|o| o.1.abs() <= 1), "hard left leaks right: {out:?}");
    }
}
