//! OKI MSM6295 — 4-voice ADPCM sample player.
//!
//! Written from the MSM6295 datasheet and the published OKI/Dialogic
//! ADPCM algorithm.
//!
//! * Sample space: 256 KiB (18-bit addresses). The first 1 KiB is the
//!   phrase table: 128 entries x 8 bytes, each holding an 18-bit
//!   big-endian start address (bytes 0-2) and end address (bytes 3-5);
//!   bytes 6-7 are unused. Phrase 0 is not a valid phrase.
//! * Play = two bytes: `1ppppppp` (phrase number), then `vvvvaaaa`
//!   (voice select bits 4-7 = voices 1-4, attenuation 0-8).
//! * Stop = one byte `0vvvv000` (bits 3-6 = voices 1-4).
//! * Each voice decodes one 4-bit ADPCM nibble per output sample
//!   (high nibble first), from the start byte through the end byte
//!   inclusive, into a 12-bit signal.
//!
//! Output scale: each voice produces `signal(12-bit) * volume / 64`
//! with volume 256 at 0 dB, i.e. a full-scale voice spans about ±8192
//! (14-bit); the four voices summed stay within the 16-bit range.

/// Dialogic/OKI ADPCM step sizes (49 entries).
const STEPS: [i32; 49] = [
    16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130,
    143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
    876, 963, 1060, 1166, 1282, 1411, 1552,
];
/// Step-index adjustment by the nibble's 3 magnitude bits.
const INDEX_ADJ: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// Attenuation 0..8 per datasheet: 0, -3.2, -6, -9.2, -12, -14.5,
/// -18, -24, -30 dB, as multipliers out of 256. Values 9-15 are not
/// defined by the datasheet and are clamped to 8.
const VOLUME: [i32; 9] = [256, 177, 128, 89, 64, 48, 32, 16, 8];

const ADDR_MASK: u32 = 0x3_FFFF;

/// OKI ADPCM codec state (12-bit signal + step index).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OkiAdpcm {
    pub signal: i32,
    pub step_index: i32,
}

impl OkiAdpcm {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decode one 4-bit nibble; returns the new 12-bit signal
    /// (-2048..=2047).
    pub fn decode(&mut self, nibble: u8) -> i32 {
        let step = STEPS[self.step_index as usize];
        let mut diff = step >> 3;
        if nibble & 1 != 0 {
            diff += step >> 2;
        }
        if nibble & 2 != 0 {
            diff += step >> 1;
        }
        if nibble & 4 != 0 {
            diff += step;
        }
        if nibble & 8 != 0 {
            self.signal -= diff;
        } else {
            self.signal += diff;
        }
        self.signal = self.signal.clamp(-2048, 2047);
        self.step_index = (self.step_index + INDEX_ADJ[(nibble & 7) as usize]).clamp(0, 48);
        self.signal
    }

    /// Encode one 12-bit sample to a nibble, tracking the decoder
    /// state exactly (useful for building test ROMs).
    pub fn encode(&mut self, sample: i32) -> u8 {
        let step = STEPS[self.step_index as usize];
        let mut d = sample - self.signal;
        let mut nib = 0u8;
        if d < 0 {
            nib = 8;
            d = -d;
        }
        if d >= step {
            nib |= 4;
            d -= step;
        }
        if d >= step >> 1 {
            nib |= 2;
            d -= step >> 1;
        }
        if d >= step >> 2 {
            nib |= 1;
        }
        self.decode(nib);
        nib
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Voice {
    playing: bool,
    addr: u32,
    end: u32,
    high_nibble: bool,
    volume: i32,
    adpcm: OkiAdpcm,
}

pub struct Msm6295 {
    rom: Vec<u8>,
    clock: u32,
    pin7_high: bool,
    /// Phrase number latched by the first byte of a play command.
    pending_phrase: Option<u8>,
    voices: [Voice; 4],
}

impl Msm6295 {
    /// `rom` = the chip's 256 KiB sample space (phrase table at 0).
    /// `clock` in Hz; `pin7_high` selects divider 132 (else 165).
    pub fn new(rom: Vec<u8>, clock: u32, pin7_high: bool) -> Self {
        Self {
            rom,
            clock,
            pin7_high,
            pending_phrase: None,
            voices: [Voice::default(); 4],
        }
    }

    pub fn reset(&mut self) {
        self.pending_phrase = None;
        self.voices = [Voice::default(); 4];
    }

    pub fn sample_rate(&self) -> u32 {
        self.clock / if self.pin7_high { 132 } else { 165 }
    }

    pub fn set_pin7(&mut self, high: bool) {
        self.pin7_high = high;
    }

    /// Access the sample ROM (e.g. for boards that bank it).
    pub fn rom_mut(&mut self) -> &mut Vec<u8> {
        &mut self.rom
    }

    fn rom_byte(&self, addr: u32) -> u8 {
        self.rom
            .get((addr & ADDR_MASK) as usize)
            .copied()
            .unwrap_or(0)
    }

    fn addr18(&self, at: u32) -> u32 {
        ((self.rom_byte(at) as u32) << 16
            | (self.rom_byte(at + 1) as u32) << 8
            | self.rom_byte(at + 2) as u32)
            & ADDR_MASK
    }

    /// Command byte from the CPU.
    pub fn write(&mut self, val: u8) {
        if let Some(phrase) = self.pending_phrase.take() {
            // Second byte of a play command.
            let mask = val >> 4;
            let att = ((val & 0x0F) as usize).min(8);
            if phrase == 0 {
                return; // phrase 0 is not a valid phrase
            }
            let entry = phrase as u32 * 8;
            let start = self.addr18(entry);
            let end = self.addr18(entry + 3);
            if end < start {
                return;
            }
            for (i, v) in self.voices.iter_mut().enumerate() {
                // A voice that is already playing ignores the start.
                if mask & (1 << i) != 0 && !v.playing {
                    *v = Voice {
                        playing: true,
                        addr: start,
                        end,
                        high_nibble: true,
                        volume: VOLUME[att],
                        adpcm: OkiAdpcm::new(),
                    };
                }
            }
        } else if val & 0x80 != 0 {
            self.pending_phrase = Some(val & 0x7F);
        } else {
            let mask = (val >> 3) & 0x0F;
            for (i, v) in self.voices.iter_mut().enumerate() {
                if mask & (1 << i) != 0 {
                    v.playing = false;
                }
            }
        }
    }

    /// Status: bits 0-3 = voice 1-4 playing. Unused upper bits read 1.
    pub fn read_status(&self) -> u8 {
        let mut s = 0xF0;
        for (i, v) in self.voices.iter().enumerate() {
            if v.playing {
                s |= 1 << i;
            }
        }
        s
    }

    /// Advance `out.len()` native samples (mono).
    pub fn generate(&mut self, out: &mut [i32]) {
        for o in out.iter_mut() {
            let mut acc = 0;
            for i in 0..4 {
                if !self.voices[i].playing {
                    continue;
                }
                let byte = self.rom_byte(self.voices[i].addr);
                let v = &mut self.voices[i];
                let nib = if v.high_nibble {
                    byte >> 4
                } else {
                    byte & 0x0F
                };
                let sig = v.adpcm.decode(nib);
                acc += (sig * v.volume) >> 6;
                if v.high_nibble {
                    v.high_nibble = false;
                } else {
                    v.high_nibble = true;
                    if v.addr == v.end {
                        v.playing = false;
                    } else {
                        v.addr = (v.addr + 1) & ADDR_MASK;
                    }
                }
            }
            *o = acc;
        }
    }
}

impl Msm6295 {
    /// Serialize the voice state (the sample ROM is construction-time).
    pub fn save(&self, w: &mut aruan_snap::Writer) {
        w.bool(self.pin7_high);
        w.bool(self.pending_phrase.is_some());
        w.u8(self.pending_phrase.unwrap_or(0));
        for v in &self.voices {
            w.bool(v.playing);
            w.u32(v.addr);
            w.u32(v.end);
            w.bool(v.high_nibble);
            w.i32(v.volume);
            w.i32(v.adpcm.signal);
            w.i32(v.adpcm.step_index);
        }
    }

    /// Restore what `save` wrote.
    pub fn load(&mut self, r: &mut aruan_snap::Reader) -> aruan_snap::Result<()> {
        self.pin7_high = r.bool()?;
        let some = r.bool()?;
        let p = r.u8()?;
        self.pending_phrase = some.then_some(p);
        for v in &mut self.voices {
            v.playing = r.bool()?;
            v.addr = r.u32()?;
            v.end = r.u32()?;
            v.high_nibble = r.bool()?;
            v.volume = r.i32()?;
            v.adpcm.signal = r.i32()?;
            v.adpcm.step_index = r.i32()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom_with_phrase(n: u8, start: u32, data: &[u8]) -> Vec<u8> {
        let mut rom = vec![0u8; 0x40000];
        let end = start + data.len() as u32 - 1;
        let e = n as usize * 8;
        rom[e..e + 3].copy_from_slice(&[(start >> 16) as u8, (start >> 8) as u8, start as u8]);
        rom[e + 3..e + 6].copy_from_slice(&[(end >> 16) as u8, (end >> 8) as u8, end as u8]);
        rom[start as usize..start as usize + data.len()].copy_from_slice(data);
        rom
    }

    #[test]
    fn adpcm_decodes_known_sequence() {
        let mut d = OkiAdpcm::new();
        // step 16: nibble 7 -> diff 2+4+8+16 = 30, index +8
        assert_eq!(d.decode(0x7), 30);
        assert_eq!(d.step_index, 8);
        // step 34: nibble 0 -> +4, index -1
        assert_eq!(d.decode(0x0), 34);
        assert_eq!(d.step_index, 7);
        // step 31: nibble 0xC -> -(3+31) = -34, index +2
        assert_eq!(d.decode(0xC), 0);
        assert_eq!(d.step_index, 9);
        // step 37: nibble 0xB -> -(4+9+18) = -31, index -1
        assert_eq!(d.decode(0xB), -31);
        assert_eq!(d.step_index, 8);
    }

    #[test]
    fn adpcm_clamps_to_12_bit() {
        let mut d = OkiAdpcm::new();
        for _ in 0..200 {
            d.decode(0x7);
        }
        assert_eq!(d.signal, 2047);
        assert_eq!(d.step_index, 48);
        for _ in 0..200 {
            d.decode(0xF);
        }
        assert_eq!(d.signal, -2048);
    }

    #[test]
    fn encoder_roundtrip_tracks_signal() {
        let mut e = OkiAdpcm::new();
        let mut d = OkiAdpcm::new();
        let mut last = 0;
        for i in 0..2000 {
            let s = (1500.0 * (i as f64 * 0.05).sin()) as i32;
            let n = e.encode(s);
            assert_eq!(d.decode(n), e.signal);
            last = s;
        }
        assert!((e.signal - last).abs() < 200);
    }

    #[test]
    fn sample_rate_dividers() {
        let mut c = Msm6295::new(vec![], 1_000_000, true);
        assert_eq!(c.sample_rate(), 7575);
        c.set_pin7(false);
        assert_eq!(c.sample_rate(), 6060);
    }

    #[test]
    fn phrase_plays_for_exact_length_and_sets_status() {
        let data = [0x70u8; 10]; // 20 nibbles
        let rom = rom_with_phrase(5, 0x400, &data);
        let mut c = Msm6295::new(rom, 1_000_000, true);
        assert_eq!(c.read_status() & 0x0F, 0);
        c.write(0x80 | 5);
        assert_eq!(c.read_status() & 0x0F, 0, "first byte alone does not start");
        c.write(0x20); // voice 2, 0 dB
        assert_eq!(c.read_status() & 0x0F, 0b0010);
        let mut buf = [0i32; 19];
        c.generate(&mut buf);
        assert_eq!(c.read_status() & 0x0F, 0b0010);
        assert!(buf[0] > 0);
        let mut one = [0i32; 1];
        c.generate(&mut one);
        assert_eq!(c.read_status() & 0x0F, 0, "done after 20 nibbles");
        c.generate(&mut one);
        assert_eq!(one[0], 0);
    }

    #[test]
    fn stop_command_and_busy_voice_ignore() {
        let rom = rom_with_phrase(1, 0x1000, &[0x11; 100]);
        let mut c = Msm6295::new(rom, 1_000_000, true);
        c.write(0x81);
        c.write(0x10 | 8); // voice 1, max attenuation
        c.write(0x81);
        c.write(0xF0); // all voices; voice 1 busy -> ignored there
        assert_eq!(c.read_status() & 0x0F, 0x0F);
        assert_eq!(c.voices[0].volume, VOLUME[8]);
        c.write(0x08 | 0x20); // stop voices 1 and 3
        assert_eq!(c.read_status() & 0x0F, 0b1010);
        c.write(0x78); // stop all
        assert_eq!(c.read_status() & 0x0F, 0);
    }

    #[test]
    fn attenuation_scales_output() {
        let rom = rom_with_phrase(1, 0x400, &[0x77; 4]);
        let mut a = Msm6295::new(rom.clone(), 1_000_000, true);
        let mut b = Msm6295::new(rom, 1_000_000, true);
        a.write(0x81);
        a.write(0x10);
        b.write(0x81);
        b.write(0x12); // -6 dB
        let (mut x, mut y) = ([0; 4], [0; 4]);
        a.generate(&mut x);
        b.generate(&mut y);
        assert_eq!(x[0], 30 * 4);
        assert_eq!(y[0], 30 * 2);
    }
}
