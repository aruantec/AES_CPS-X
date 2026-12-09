//! CPS-3 sound: 16 voices of signed 8-bit PCM read straight from the
//! data SIMMs, mixed to stereo.
//!
//! Registers at 0x040E0000, read back as written: voice n at n * 0x20,
//! sixteen 16-bit words —
//! - 2 / 3: start address (low / high),
//! - 6: pitch, 0x1000 = one sample per chip tick,
//! - 7 / 9: loop address (low / high),
//! - 10 / 11 (and 12 / 13, always equal in the games): end address,
//! - 14 / 15: left / right volume, signed (0x7FFF full).
//!
//! Word 0x200 is the key mask: bit n plays voice n; a rising bit
//! restarts it from its start address — seen per WRITE by the bus
//! (`key_written`): the games retrigger with off + on in one frame.
//! A voice past its end jumps back to its loop address when that lies
//! before the end, else stops.
//!
//! Addresses are bytes in a view 4 MiB below the first data SIMM, low
//! byte of each 16-bit word first — the order in which sample starts
//! read as silence then a smooth attack (any other order is noise).

use aruan_snap::{Reader, Result, Writer};

/// The chip's output rate: 42.9545 MHz / 3 / 384.
pub const CHIP_HZ: f64 = 42_954_500.0 / 3.0 / 384.0;

#[derive(Clone, Copy, Default)]
struct Voice {
    /// Position in bytes, 16.16 fixed point relative to address 0.
    pos: u64,
    playing: bool,
}

#[derive(Clone)]
pub struct Sound {
    voices: [Voice; 16],
    key: u16,
    /// Output rate and fractional sample debt per frame.
    out_hz: f64,
    debt: f64,
    pub out: Vec<i16>,
}

impl Sound {
    pub fn new(out_hz: u32) -> Self {
        Self { voices: [Voice::default(); 16], key: 0, out_hz: f64::from(out_hz), debt: 0.0, out: Vec::new() }
    }

    fn sample(gfx: &[u8], addr: u64) -> i32 {
        let i = (addr as usize).wrapping_sub(0x40_0000) ^ 1;
        i32::from(gfx.get(i).copied().unwrap_or(0) as i8)
    }

    /// Generate one frame (`1 / frame_hz` s) of stereo samples into
    /// `out` from the register block `regs`; `keyed` voices were keyed
    /// on during the frame, from `starts`.
    pub fn run(&mut self, regs: &[u8], gfx: &[u8], frame_hz: f64, keyed: u16, starts: &[u32; 16]) {
        let w = |v: usize, i: usize| u16::from_be_bytes([regs[v * 0x20 + i * 2], regs[v * 0x20 + i * 2 + 1]]);
        let key = u16::from_be_bytes([regs[0x200], regs[0x201]]);
        self.key = key;
        for v in 0..16 {
            if keyed & (1 << v) != 0 {
                self.voices[v] = Voice { pos: u64::from(starts[v]) << 16, playing: true };
            }
            if key & (1 << v) == 0 {
                self.voices[v].playing = false;
            }
        }
        self.debt += self.out_hz / frame_hz;
        let n = self.debt as usize;
        self.debt -= n as f64;
        let ratio = CHIP_HZ / self.out_hz;
        for _ in 0..n {
            let (mut l, mut r) = (0i32, 0i32);
            for v in 0..16 {
                let vo = &mut self.voices[v];
                if !vo.playing {
                    continue;
                }
                let s = Self::sample(gfx, vo.pos >> 16);
                l += s * i32::from(w(v, 14) as i16) >> 7;
                r += s * i32::from(w(v, 15) as i16) >> 7;
                let step = (f64::from(w(v, 6)) / 4096.0 * ratio * 65536.0) as u64;
                vo.pos += step;
                let end = u64::from(u32::from(w(v, 11)) << 16 | u32::from(w(v, 10)));
                let lp = u64::from(u32::from(w(v, 9)) << 16 | u32::from(w(v, 7)));
                if vo.pos >> 16 >= end {
                    if lp < end {
                        vo.pos = (lp << 16) + (vo.pos - (end << 16)) % ((end - lp) << 16).max(1);
                    } else {
                        vo.playing = false;
                    }
                }
            }
            self.out.push((l >> 2).clamp(-32768, 32767) as i16);
            self.out.push((r >> 2).clamp(-32768, 32767) as i16);
        }
    }

    pub fn save(&self, wr: &mut Writer) {
        for v in &self.voices {
            wr.u64(v.pos);
            wr.bool(v.playing);
        }
        wr.u16(self.key);
        wr.f64(self.debt);
    }

    pub fn load(&mut self, rd: &mut Reader) -> Result<()> {
        for v in &mut self.voices {
            v.pos = rd.u64()?;
            v.playing = rd.bool()?;
        }
        self.key = rd.u16()?;
        self.debt = rd.f64()?;
        Ok(())
    }
}
