//! The CPS-3 board (work in progress): an SH-2 running the deciphered
//! BIOS and cartridge program, with the SH7604's on-chip DMA controller
//! and divider. Board hardware is being mapped from what the BIOS and
//! games access (`unmapped` records the rest).

pub mod eeprom;
pub mod scsi;
pub mod sound;
pub mod video;

use std::collections::BTreeMap;

use crate::cps3crypt::{self, Key};
use crate::cps3rom::Cps3Roms;
use crate::sh2::{Bus, Sh2};

/// Refresh rate (262-line frames).
pub const FRAME_HZ: f64 = 59.6;
/// Visible screen of every CPS-3 game (CRTC 0x6F-0x1EF x 0x15-0xF5).
pub const WIDTH: usize = 384;
pub const HEIGHT: usize = 224;
/// SH-2 clock (25 MHz) per frame.
const CYCLES_PER_FRAME: u32 = (25_000_000.0 / FRAME_HZ) as u32;
const STATE_MAGIC: &[u8] = b"AruanCPS3";
/// About how long the BIOS checks take before the game starts.
const BOOT_FRAMES: f32 = 830.0;
/// Version 2 appends the presented frame (a load shows exactly what
/// was on screen); version 1 states still load and re-render instead.
const STATE_VERSION: u32 = 2;

#[derive(Clone, Copy, Debug, Default)]
pub struct Access {
    pub pc: u32,
    pub reads: u32,
    pub writes: u32,
    pub last: u32,
}

/// Command state of a SIMM's flash chips (all lanes move together).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Flash {
    #[default]
    Read,
    /// After AA at chip address 0x555.
    Unlock1,
    /// After 55 at 0x2AA.
    Unlock2,
    /// Manufacturer / device ID reads (command 90).
    Autoselect,
}

/// Fujitsu 29F016 (2 MiB, 8-bit): manufacturer and device ID.
const FLASH_ID: [u8; 2] = [0x04, 0xAD];

pub struct Bus3 {
    /// The SCSI controller at 0x05140000.
    pub scsi: scsi::Wd33c93,
    /// The cartridge settings EEPROM at 0x05001000.
    pub eeprom: eeprom::CartEeprom,
    /// Program SIMMs 1 and 2 command states.
    pub flash: [Flash; 2],
    /// Data SIMMs 3-6 as the character DMA sees them (`gfx_linear`):
    /// 16 MiB per module, each 4 MiB quarter one chip pair as
    /// big-endian 16-bit words (even chip the high byte).
    pub gfx: Vec<u8>,
    /// Chips per data SIMM present (0 = module absent).
    pub simm_chips: [usize; 4],
    /// Character DMA: the decompression table's byte address in `gfx`
    /// (set by a type-4 list entry).
    pub dma_table: usize,
    /// Cycles until the running character DMA raises level 10.
    pub char_dma_irq: Option<u32>,
    /// Debug: (source byte, colour index, count, fade) of each palette DMA.
    pub pal_dma_log: Vec<(u32, u32, u32, u32)>,
    /// Debug: (list offset, entries) of each character DMA list run.
    pub char_dma_log: Vec<(u32, u32)>,
    /// Command state per data-SIMM chip pair (simm - 3, pair).
    pub pair_flash: BTreeMap<(usize, usize), Flash>,
    pub bios: Vec<u8>,
    /// Program flash, deciphered (0x06000000-0x06FFFFFF).
    pub program: Vec<u8>,
    /// Instruction view of the program when only opcodes are enciphered
    /// (`opcode_only_cipher`); `program` then holds the plain data.
    pub program_ops: Option<Vec<u8>>,
    pub ram: Vec<u8>,
    /// Sprite/object RAM 0x04000000 (512 KiB).
    pub objram: Vec<u8>,
    /// Palette RAM 0x04080000 (256 KiB).
    pub palram: Vec<u8>,
    /// Video registers 0x040C0000.
    pub vregs: Vec<u8>,
    /// Sound chip registers 0x040E0000 (voices at 0x20 bytes each from
    /// 0x000, key control at 0x200): read back as written.
    pub sound: Vec<u8>,
    /// Character RAM 0x04100000 (1 MiB).
    pub charram: Vec<u8>,
    /// The fixed "SS" text layer RAM 0x05040000 (64 KiB) and its
    /// registers 0x05050000.
    pub ssram: Vec<u8>,
    pub ssregs: Vec<u8>,
    /// The SH-2 cache used as RAM (0xC0000000, 4 KiB): instruction
    /// fetches there are deciphered with the address mask.
    pub cache: Vec<u8>,
    /// On-chip registers 0xFFFFFE00-0xFFFFFFFF.
    pub onchip: Vec<u8>,
    pub key: Key,
    pub pc: u32,
    pub unmapped: BTreeMap<u32, Access>,
    /// On-chip interrupt requested by a peripheral: (level, vector).
    pub onchip_irq: Option<(u8, u8)>,
    /// External interrupt levels pending (bit n = level n), held until
    /// the handler writes the level's acknowledge register (read off the
    /// BIOS handlers: 0x05100000 level 12, 0x05110000 level 10,
    /// 0x05120000 level 14, 0x05130000 level 6).
    pub irq_pending: u16,
    /// Sound voices keyed on since the sound last ran, and their start
    /// addresses at that moment (`key_written`).
    pub key_on: u16,
    pub key_start: [u32; 16],
    /// Input ports 0x05000000 / 02 / 04 / 06, active low.
    pub inputs: [u16; 4],
    /// Debug: record writes into [lo, hi) as (pc, address, value).
    pub watch: Option<(u32, u32)>,
    pub watch_hits: Vec<(u32, u32, u32)>,
    /// Debug: a 32-bit write of `.1` to `.0` stores `.2` instead.
    pub force: Option<(u32, u32, u32)>,
    /// Debug: data-SIMM window reads.
    pub window_reads: u64,
    /// Debug: (pc, src, dst, count, unit size, chcr) of each DMA run.
    pub dma_log: Vec<(u32, u32, u32, u32, u32, u32)>,
}

/// Character RAM: 8 MiB (the DMA's reach; the CPU sees the first MiB
/// at 0x04100000).
pub const CHAR_RAM: usize = 0x80_0000;

/// SH-2 cycles from a character DMA kick to its completion interrupt.
const CHAR_DMA_CYCLES: u32 = 2000;

/// The data SIMMs (3-6) laid out as the character DMA addresses them:
/// each module 16 MiB, each 4 MiB quarter the chip pair (2q, 2q + 1)
/// as big-endian 16-bit words (chip 2q the high byte) — the order that
/// decompresses the games' UI frames and fonts cleanly and reads the
/// palette data as xRGB555.
pub fn gfx_linear(simms: &[(u32, Vec<Vec<u8>>)]) -> (Vec<u8>, [usize; 4]) {
    let top = simms.iter().map(|s| s.0).filter(|m| (3..=6).contains(m)).max().unwrap_or(2);
    let mut g = vec![0xFF; (top as usize).saturating_sub(2) * 0x100_0000];
    let mut chips = [0; 4];
    for (m, cs) in simms.iter().filter(|s| (3..=6).contains(&s.0)) {
        let base = (*m as usize - 3) * 0x100_0000;
        chips[*m as usize - 3] = cs.len();
        for (k, c) in cs.iter().enumerate().take(8) {
            let q = base + (k / 2) * 0x40_0000 + k % 2;
            for (i, b) in c.iter().enumerate().take(0x20_0000) {
                g[q + 2 * i] = *b;
            }
        }
    }
    (g, chips)
}

/// A palette DMA colour through the fade registers (0x040C00A8 = red
/// << 8 | green, 0x040C00AA = blue): zero copies the colour as stored;
/// otherwise each channel scales by its low 6 bits / 32 (the games fade
/// in from 0x40 = black to 0x5F, about full; 0x60+ brightens).
fn fade_colour(c: u16, fade: (u32, u32)) -> u16 {
    if fade == (0, 0) {
        return c;
    }
    let (fr, fg, fb) = (fade.0 >> 8 & 0x3F, fade.0 & 0x3F, fade.1 & 0x3F);
    let ch = |v: u16, f: u32| ((u32::from(v) * f) >> 5).min(31) as u16;
    // Colours are xBGR555. The games always fade the three channels
    // alike, so which register byte is which channel is unconfirmed.
    let (r, g, b) = (c & 31, c >> 5 & 31, c >> 10 & 31);
    (c & 0x8000) | ch(b, fb) << 10 | ch(g, fg) << 5 | ch(r, fr)
}

/// Where an address lands after the SH-2's area decoding: cache-through
/// (0x2…) mirrors cached space (0x0…).
fn area(a: u32) -> u32 {
    if a < 0x4000_0000 { a & 0x1FFF_FFFF } else { a }
}

fn rd32(m: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([m[i], m[i + 1], m[i + 2], m[i + 3]])
}

impl Bus3 {
    /// A write into flash space (0x05xxxxxx-0x07xxxxxx above the known
    /// RAM/registers): logged, never stored. Flash command emulation
    /// comes next.
    fn flash_write(&mut self, a: u32, v: u32) -> bool {
        let x = area(a);
        if !(0x0600_0000..0x0700_0000).contains(&x) {
            if (0x0700_0000..0x0800_0000).contains(&x) {
                self.note(a, Some(v));
                return true;
            }
            return false;
        }
        let simm = ((x - 0x0600_0000) >> 23) as usize;
        // Each chip sees the 32-bit bus address / 4; commands use the
        // low 11 (x8 mode) or 15 bits.
        let chip_addr = ((x & 0x7F_FFFF) >> 2) & 0x7FFF;
        let cmd = v as u8;
        let st = self.flash[simm];
        let next = match (st, cmd, chip_addr & 0x7FF) {
            (_, 0xF0, _) => Some(Flash::Read),
            (Flash::Read | Flash::Autoselect, 0xAA, 0x555) => Some(Flash::Unlock1),
            (Flash::Unlock1, 0x55, 0x2AA) => Some(Flash::Unlock2),
            (Flash::Unlock2, 0x90, 0x555) => Some(Flash::Autoselect),
            _ => None,
        };
        self.flash[simm] = match next {
            Some(n) => n,
            None => {
                self.note(a, Some(v));
                if st == Flash::Autoselect { Flash::Autoselect } else { Flash::Read }
            }
        };
        true
    }

    /// The data-SIMM chip pair the window at 0x04200000 shows: video
    /// register 0x88 holds a bank (the BIOS's probe writes (slot-3)*8+2
    /// for slots 3-6 and +2 for the next pair) → SIMM 3 + (bank-2)/8,
    /// pair ((bank-2) % 8) / 2. Each window halfword is the pair's two
    /// 8-bit chips side by side at chip address offset / 2 (the probe
    /// reads 0x0404ADAD: both manufacturer IDs, then both device IDs).
    fn window_pair(&self) -> Option<(usize, usize)> {
        let bank = u16::from_be_bytes([self.vregs[0x88], self.vregs[0x89]]) as usize;
        if bank < 2 {
            return None;
        }
        let (s, p) = ((bank - 2) / 8, ((bank - 2) % 8) / 2);
        (s < 4 && 2 * p + 1 < self.simm_chips[s]).then_some((s, p))
    }

    /// A halfword of the data-SIMM window.
    fn window_read16(&mut self, off: u32) -> u16 {
        self.window_reads += 1;
        let Some((s, p)) = self.window_pair() else { return 0xFFFF };
        let ca = (off / 2) as usize;
        if self.pair_flash.get(&(s, p)).copied().unwrap_or_default() == Flash::Autoselect {
            let id = FLASH_ID[ca & 1];
            return u16::from_be_bytes([id, id]);
        }
        let i = s * 0x100_0000 + p * 0x40_0000 + 2 * ca;
        if ca >= 0x20_0000 {
            return 0xFFFF;
        }
        u16::from_be_bytes([self.gfx[i], self.gfx[i + 1]])
    }

    /// A command write into the data-SIMM window.
    fn window_write16(&mut self, off: u32, v: u16) {
        let Some(key) = self.window_pair() else { return };
        let ca = (off / 2) & 0x7FF;
        let st = self.pair_flash.get(&key).copied().unwrap_or_default();
        let next = match (st, v as u8, ca) {
            (_, 0xF0, _) => Flash::Read,
            (Flash::Read | Flash::Autoselect, 0xAA, 0x555) => Flash::Unlock1,
            (Flash::Unlock1, 0x55, 0x2AA) => Flash::Unlock2,
            (Flash::Unlock2, 0x90, 0x555) => Flash::Autoselect,
            (Flash::Autoselect, _, _) => Flash::Autoselect,
            _ => Flash::Read,
        };
        self.pair_flash.insert(key, next);
    }

    /// A read of program flash in autoselect mode: the chips' IDs.
    fn flash_id(&self, a: u32) -> Option<u32> {
        let x = area(a);
        if !(0x0600_0000..0x0700_0000).contains(&x) {
            return None;
        }
        let simm = ((x - 0x0600_0000) >> 23) as usize;
        if self.flash[simm] != Flash::Autoselect || ((x - 0x0600_0000) as usize & 0x7F_FFFF) >= self.program.len().saturating_sub(simm * 0x80_0000) {
            return None;
        }
        let id = FLASH_ID[((x >> 2) & 1) as usize];
        Some(u32::from_ne_bytes([id; 4]))
    }

    /// After a write into the video registers: 0x040C0098 with bit 6 set
    /// starts the character DMA (list address in 0x96 / 0x98).
    fn vreg_written(&mut self, a: u32) {
        if (0x040C_0098..0x040C_009A).contains(&area(a)) && self.vregs[0x99] & 0x40 != 0 {
            self.char_dma();
        }
        if (0x040C_00AE..0x040C_00B0).contains(&area(a)) && self.vregs[0xAF] & 2 != 0 {
            self.palette_dma();
        }
    }

    /// The sound key mask (0x040E0200).
    fn sound_key(&self) -> u16 {
        u16::from_be_bytes([self.sound[0x200], self.sound[0x201]])
    }

    /// After any write: voices whose key bit just went on start NOW,
    /// from the start address they have now. The games retrigger a
    /// voice by clearing and setting its bit within one frame, so key
    /// edges must be seen per write, not per frame (missed retriggers
    /// left attack sounds dead and, once every voice had run out, the
    /// whole game silent).
    fn key_written(&mut self, before: u16) {
        let on = self.sound_key() & !before;
        if on == 0 {
            return;
        }
        for v in 0..16 {
            if on & (1 << v) != 0 {
                let w = |i: usize| u32::from(u16::from_be_bytes([self.sound[v * 0x20 + i * 2], self.sound[v * 0x20 + i * 2 + 1]]));
                self.key_start[v] = w(3) << 16 | w(2);
            }
        }
        self.key_on |= on;
    }

    fn vreg16(&self, off: usize) -> u32 {
        u32::from(u16::from_be_bytes([self.vregs[off], self.vregs[off + 1]]))
    }

    /// The palette DMA (registers 0x040C00A0-0xAE, started by bit 1 of
    /// 0xAE): copies colours from the data SIMMs into palette RAM —
    /// source a 16-bit word address like the character DMA's (0xA0:0xA2),
    /// destination a colour index (0xA4 bit 0 : 0xA6), count in colours
    /// (0xAE bit 0 : 0xAC). Colours are big-endian words in `gfx`. 0xA8 /
    /// 0xAA carry a fade (zero = copy as is). Completes with level 10.
    pub fn palette_dma(&mut self) {
        let src = ((self.vreg16(0xA0) & 0x7FF) << 16 | self.vreg16(0xA2)) as usize;
        let src = (src * 2).wrapping_sub(0x40_0000);
        let dst = ((self.vreg16(0xA4) & 1) << 16 | self.vreg16(0xA6)) as usize;
        let n = ((self.vreg16(0xAE) & 1) << 16 | self.vreg16(0xAC)) as usize;
        let fade = (self.vreg16(0xA8), self.vreg16(0xAA));
        for k in 0..n {
            let i = src + 2 * k;
            let c = u16::from(self.gfx.get(i).copied().unwrap_or(0)) << 8 | u16::from(self.gfx.get(i + 1).copied().unwrap_or(0));
            let c = fade_colour(c, fade);
            let d = ((dst + k) & 0x1_FFFF) * 2;
            self.palram[d..d + 2].copy_from_slice(&c.to_be_bytes());
        }
        if self.pal_dma_log.len() < 4096 {
            self.pal_dma_log.push((src as u32, dst as u32, n as u32, fade.0 << 16 | fade.1));
        }
        self.char_dma_irq = Some(CHAR_DMA_CYCLES);
    }

    /// The character DMA: walks the 12-byte transfer list in character
    /// RAM at ((0x98 & 0x3F) << 16 | 0x96) * 4 — entries (control, dest,
    /// source), control bits 21-23 the kind, bit 24 the end marker —
    /// then raises interrupt level 10. Sources are 16-bit word addresses
    /// in the data SIMMs, 4 MiB below the first module; destinations
    /// count 8 bytes, lengths (low 21 bits + 1) 8 bytes as well.
    pub fn char_dma(&mut self) {
        let lo = u32::from(u16::from_be_bytes([self.vregs[0x96], self.vregs[0x97]]));
        let hi = u32::from(self.vregs[0x99] & 0x3F);
        let start = (hi << 16 | lo) << 2;
        let mut off = start as usize;
        let mut n = 0;
        while n < 0x2000 {
            let at = |i: usize| rd32(&self.charram, (off + i) & (CHAR_RAM - 1));
            let (ctl, dst, src) = (at(0), at(4), at(8));
            if ctl & 0x0100_0000 != 0 {
                break;
            }
            let src = (src as usize * 2).wrapping_sub(0x40_0000);
            let dst = (dst as usize & 0x1F_FFFF) << 3;
            let len = ((ctl as usize & 0x1F_FFFF) + 1) << 3;
            match ctl >> 21 & 7 {
                4 => self.dma_table = src,
                2 => self.unpack(src, dst, len),
                0 => {}
                k => self.note(0x0D00_0000 | k, Some(ctl)),
            }
            off += 12;
            n += 1;
        }
        if self.char_dma_log.len() < 4096 {
            self.char_dma_log.push((start, n));
        }
        // Completion (level 10) after the transfer time, not at once:
        // the game marks the DMA in flight only after the kick write.
        self.char_dma_irq = Some(CHAR_DMA_CYCLES);
    }

    /// Decompress one character DMA transfer into character RAM. Stream
    /// bytes 0x00-0x3F are pixels, 0x40-0x7F repeat the last pixel
    /// (low 6 bits + 1) times, 0x80-0xFF name a pair of codes in the
    /// table (index * 2) — each of those a pixel or a repeat in turn.
    fn unpack(&mut self, mut src: usize, mut dst: usize, len: usize) {
        let end = dst + len;
        let mut last = 0u8;
        let byte = |gfx: &[u8], i: usize| gfx.get(i).copied().unwrap_or(0);
        while dst < end {
            let b = byte(&self.gfx, src);
            src += 1;
            let codes = if b & 0x80 != 0 {
                let t = self.dma_table + usize::from(b & 0x7F) * 2;
                [Some(byte(&self.gfx, t)), Some(byte(&self.gfx, t + 1))]
            } else {
                [Some(b), None]
            };
            for c in codes.into_iter().flatten() {
                if dst >= end {
                    break;
                }
                if c & 0x40 != 0 {
                    for _ in 0..=(c & 0x3F) {
                        if dst >= end {
                            break;
                        }
                        self.charram[dst & (CHAR_RAM - 1)] = last;
                        dst += 1;
                    }
                } else {
                    last = c;
                    self.charram[dst & (CHAR_RAM - 1)] = c;
                    dst += 1;
                }
            }
        }
    }

    /// An interrupt acknowledge write: clears that level.
    fn ack(&mut self, a: u32) -> bool {
        let level = match area(a) {
            0x0510_0000 => 12,
            0x0511_0000 => 10,
            0x0512_0000 => 14,
            0x0513_0000 => 6,
            _ => return false,
        };
        self.irq_pending &= !(1 << level);
        true
    }

    /// Idle value of an unmapped read: the input ports (0x05000000-
    /// 0x05000AFF, active low — the BIOS inverts every one) read all
    /// ones with nothing pressed; anything else 0.
    fn idle(&self, a: u32) -> u32 {
        let x = area(a);
        if (0x0500_0000..0x0500_0008).contains(&x) {
            let i = ((x - 0x0500_0000) / 2) as usize;
            let hi = self.inputs[i & 3];
            let lo = self.inputs[(i + 1) & 3];
            // A 32-bit read spans two ports; narrower reads take the top.
            return u32::from(hi) << 16 | u32::from(lo);
        }
        if (0x0500_0000..0x0500_0B00).contains(&x) { 0xFFFF_FFFF } else { 0 }
    }

    fn note(&mut self, a: u32, w: Option<u32>) {
        if self.unmapped.len() >= 1 << 18 && !self.unmapped.contains_key(&a) {
            return;
        }
        let e = self.unmapped.entry(a).or_insert(Access { pc: self.pc, ..Default::default() });
        match w {
            Some(v) => {
                e.writes += 1;
                e.last = v;
            }
            None => e.reads += 1,
        }
    }

    /// Plain memory for an address: (buffer, index).
    fn mem(&mut self, a: u32) -> Option<(&mut Vec<u8>, usize)> {
        if a >= 0xFFFF_FE00 {
            return Some((&mut self.onchip, (a - 0xFFFF_FE00) as usize));
        }
        if (0xC000_0000..0xC000_1000).contains(&a) {
            return Some((&mut self.cache, (a - 0xC000_0000) as usize));
        }
        let a = area(a);
        match a {
            0x0000_0000..=0x0007_FFFF => Some((&mut self.bios, a as usize)),
            0x0200_0000..=0x0207_FFFF => Some((&mut self.ram, (a - 0x0200_0000) as usize)),
            0x0400_0000..=0x0407_FFFF => Some((&mut self.objram, (a - 0x0400_0000) as usize)),
            0x0408_0000..=0x040B_FFFF => Some((&mut self.palram, (a - 0x0408_0000) as usize)),
            0x040C_0000..=0x040C_00FF => Some((&mut self.vregs, (a - 0x040C_0000) as usize)),
            0x040E_0000..=0x040E_03FF => Some((&mut self.sound, (a - 0x040E_0000) as usize)),
            // Register 0x040C0086 banks which MiB of character RAM the CPU
            // sees (JoJo builds its DMA list in bank 7, at 0x7FE000).
            0x0410_0000..=0x041F_FFFF => {
                let bank = (self.vregs[0x87] & 7) as usize;
                Some((&mut self.charram, bank << 20 | (a - 0x0410_0000) as usize))
            }
            0x0504_0000..=0x0504_FFFF => Some((&mut self.ssram, (a - 0x0504_0000) as usize)),
            0x0505_0000..=0x0505_00FF => Some((&mut self.ssregs, (a - 0x0505_0000) as usize)),
            0x0600_0000..=0x06FF_FFFF if ((a - 0x0600_0000) as usize) < self.program.len() => Some((&mut self.program, (a - 0x0600_0000) as usize)),
            _ => None,
        }
    }

    fn onchip32(&self, off: u32) -> u32 {
        rd32(&self.onchip, (off - 0xFFFF_FE00) as usize)
    }
    fn set_onchip32(&mut self, off: u32, v: u32) {
        let i = (off - 0xFFFF_FE00) as usize;
        self.onchip[i..i + 4].copy_from_slice(&v.to_be_bytes());
    }

    /// After a write to on-chip register space.
    fn onchip_written(&mut self, a: u32) {
        match a & !3 {
            // Divider: DVDNT (32/32) or DVDNTL (64/32), signed.
            0xFFFF_FF04 | 0xFFFF_FF24 => {
                let d = self.onchip32(0xFFFF_FF00) as i32;
                let n = self.onchip32(0xFFFF_FF04) as i32;
                if d != 0 {
                    let (q, r) = (n.wrapping_div(d), n.wrapping_rem(d));
                    self.set_onchip32(0xFFFF_FF14, q as u32);
                    self.set_onchip32(0xFFFF_FF04, q as u32);
                    self.set_onchip32(0xFFFF_FF10, r as u32);
                }
            }
            0xFFFF_FF14 | 0xFFFF_FF34 => {
                let d = self.onchip32(0xFFFF_FF00) as i32 as i64;
                let n = ((self.onchip32(0xFFFF_FF10) as u64) << 32 | self.onchip32(0xFFFF_FF14) as u64) as i64;
                if d != 0 {
                    let (q, r) = (n.wrapping_div(d), n.wrapping_rem(d));
                    self.set_onchip32(0xFFFF_FF14, q as u32);
                    self.set_onchip32(0xFFFF_FF04, q as u32);
                    self.set_onchip32(0xFFFF_FF10, r as u32);
                }
            }
            0xFFFF_FF8C | 0xFFFF_FF9C | 0xFFFF_FFB0 => {
                self.dma(0);
                self.dma(1);
            }
            _ => {}
        }
    }

    /// SH7604 DMA channel `ch`: auto-request transfers run at once.
    fn dma(&mut self, ch: u32) {
        let base = 0xFFFF_FF80 + ch * 0x10;
        let chcr = self.onchip32(base + 0xC);
        let dmaor = self.onchip32(0xFFFF_FFB0);
        if dmaor & 1 == 0 || chcr & 1 == 0 || chcr & 2 != 0 {
            return;
        }
        let mut src = self.onchip32(base);
        let mut dst = self.onchip32(base + 4);
        let mut count = self.onchip32(base + 8) & 0xFF_FFFF;
        if count == 0 {
            count = 0x100_0000;
        }
        let size: u32 = [1, 2, 4, 16][(chcr >> 10 & 3) as usize];
        let step = |mode: u32, unit: u32| -> i64 {
            match mode {
                1 => unit as i64,
                2 => -(unit as i64),
                _ => 0,
            }
        };
        let (sm, dm) = (chcr >> 12 & 3, chcr >> 14 & 3);
        if self.dma_log.len() < 4096 {
            self.dma_log.push((self.pc, src, dst, count, size, chcr));
        }
        for _ in 0..count {
            if size == 16 {
                for k in 0..4 {
                    let v = self.read32(src.wrapping_add(k * 4));
                    self.write32(dst.wrapping_add(k * 4), v);
                }
            } else {
                match size {
                    1 => {
                        let v = self.read8(src);
                        self.write8(dst, v);
                    }
                    2 => {
                        let v = self.read16(src);
                        self.write16(dst, v);
                    }
                    _ => {
                        let v = self.read32(src);
                        self.write32(dst, v);
                    }
                }
            }
            src = (src as i64 + step(sm, size)) as u32;
            dst = (dst as i64 + step(dm, size)) as u32;
        }
        self.set_onchip32(base, src);
        self.set_onchip32(base + 4, dst);
        self.set_onchip32(base + 8, 0);
        self.set_onchip32(base + 0xC, chcr | 2);
        if chcr & 4 != 0 {
            let vec = self.onchip32(0xFFFF_FFA0 + ch * 8) as u8;
            let ipra = u16::from_be_bytes([self.onchip[0xE2], self.onchip[0xE3]]);
            let level = ((ipra >> 8) & 0xF) as u8;
            if level > 0 {
                self.onchip_irq = Some((level, vec));
            }
        }
    }
}

impl Bus for Bus3 {
    fn read8(&mut self, a: u32) -> u8 {
        match area(a) {
            0x0514_0000 | 0x0514_0001 => return self.scsi.status(),
            0x0514_0002 | 0x0514_0003 => return self.scsi.read_data(),
            _ => {}
        }
        if let Some(id) = self.flash_id(a) {
            return id as u8;
        }
        if (0x0420_0000..0x0460_0000).contains(&area(a)) {
            let o = area(a) - 0x0420_0000;
            let h = self.window_read16(o & !1);
            return if o & 1 == 0 { (h >> 8) as u8 } else { h as u8 };
        }
        match self.mem(a) {
            Some((m, i)) => m[i],
            None => {
                self.note(a, None);
                {
                    let w = (self.idle(a) >> 16) as u16;
                    if a & 1 == 0 { (w >> 8) as u8 } else { w as u8 }
                }
            }
        }
    }
    fn read16(&mut self, a: u32) -> u16 {
        match area(a) {
            0x0514_0000 => return self.scsi.status() as u16,
            0x0514_0002 => return self.scsi.read_data() as u16,
            e @ eeprom::BASE..eeprom::END => return self.eeprom.read(e),
            // Status (write side: a window register): bit 0 = the DMA
            // kicked through 0x040C0082 still running. Transfers finish
            // at once here.
            0x040C_000C => return 0,
            _ => {}
        }
        if let Some(id) = self.flash_id(a) {
            return id as u16;
        }
        if (0x0420_0000..0x0460_0000).contains(&area(a)) {
            return self.window_read16(area(a) - 0x0420_0000);
        }
        match self.mem(a) {
            Some((m, i)) => u16::from_be_bytes([m[i], m[i + 1]]),
            None => {
                self.note(a, None);
                (self.idle(a) >> 16) as u16
            }
        }
    }
    fn read32(&mut self, a: u32) -> u32 {
        if let Some(id) = self.flash_id(a) {
            return id;
        }
        if (0x0420_0000..0x0460_0000).contains(&area(a)) {
            let o = area(a) - 0x0420_0000;
            return u32::from(self.window_read16(o)) << 16 | u32::from(self.window_read16(o + 2));
        }
        match self.mem(a) {
            Some((m, i)) => rd32(m, i),
            None => {
                self.note(a, None);
                self.idle(a)
            }
        }
    }
    fn write8(&mut self, a: u32, v: u8) {
        match area(a) {
            0x0514_0000 | 0x0514_0001 => return self.scsi.write_addr(v),
            0x0514_0002 | 0x0514_0003 => return self.scsi.write_data(v),
            _ => {}
        }
        if let Some((lo, hi)) = self.watch {
            if (lo..hi).contains(&area(a)) && self.watch_hits.len() < 4096 {
                self.watch_hits.push((self.pc, area(a), v as u32));
            }
        }
        if a < 0x0008_0000 || self.ack(a) || self.flash_write(a, v as u32) {
            return;
        }
        let key = self.sound_key();
        match self.mem(a) {
            Some((m, i)) => m[i] = v,
            None => self.note(a, Some(v as u32)),
        }
        self.key_written(key);
        if a >= 0xFFFF_FE00 {
            self.onchip_written(a);
        }
        self.vreg_written(a);
    }
    fn write16(&mut self, a: u32, v: u16) {
        match area(a) {
            0x0514_0000 => return self.scsi.write_addr(v as u8),
            0x0514_0002 => return self.scsi.write_data(v as u8),
            e @ eeprom::BASE..eeprom::END => return self.eeprom.write(e, v),
            _ => {}
        }
        if let Some((lo, hi)) = self.watch {
            if (lo..hi).contains(&area(a)) && self.watch_hits.len() < 4096 {
                self.watch_hits.push((self.pc, area(a), v as u32));
            }
        }
        if a < 0x0008_0000 || self.ack(a) || self.flash_write(a, v as u32) {
            return;
        }
        if (0x0420_0000..0x0460_0000).contains(&area(a)) {
            self.window_write16(area(a) - 0x0420_0000, v);
            return;
        }
        let key = self.sound_key();
        match self.mem(a) {
            Some((m, i)) => m[i..i + 2].copy_from_slice(&v.to_be_bytes()),
            None => self.note(a, Some(v as u32)),
        }
        self.key_written(key);
        if a >= 0xFFFF_FE00 {
            self.onchip_written(a);
        }
        self.vreg_written(a);
    }
    fn write32(&mut self, a: u32, v: u32) {
        let v = match self.force {
            Some((fa, from, to)) if area(a) == fa && v == from => to,
            _ => v,
        };
        if let Some((lo, hi)) = self.watch {
            if (lo..hi).contains(&area(a)) && self.watch_hits.len() < 4096 {
                self.watch_hits.push((self.pc, area(a), v));
            }
        }
        if a < 0x0008_0000 || self.ack(a) || self.flash_write(a, v) {
            return;
        }
        let key = self.sound_key();
        match self.mem(a) {
            Some((m, i)) => m[i..i + 4].copy_from_slice(&v.to_be_bytes()),
            None => self.note(a, Some(v)),
        }
        self.key_written(key);
        if a >= 0xFFFF_FE00 {
            self.onchip_written(a);
        }
        self.vreg_written(a);
    }
    fn fetch16(&mut self, a: u32) -> u16 {
        if (0xC000_0000..0xC000_1000).contains(&a) {
            let i = (a & 0xFFC) as usize;
            let w = rd32(&self.cache, i) ^ cps3crypt::mask(a & !3, self.key);
            return if a & 2 == 0 { (w >> 16) as u16 } else { w as u16 };
        }
        if let Some(ops) = &self.program_ops {
            let o = (area(a) as usize).wrapping_sub(0x0600_0000);
            if o + 1 < ops.len() {
                return u16::from_be_bytes([ops[o], ops[o + 1]]);
            }
        }
        self.read16(a)
    }
}

/// Some program flashes (SFIII 2nd Impact) hold enciphered instructions
/// but plain data — literal pools, the vector table, the ID trailer and
/// blank padding read as-is. Told apart by the raw vector table: an
/// entry PC in program space and a stack in work RAM need no deciphering.
pub fn opcode_only_cipher(raw_program: &[u8]) -> bool {
    if raw_program.len() < 8 {
        return false;
    }
    let pc = rd32(raw_program, 0);
    let sp = rd32(raw_program, 4);
    (0x0600_0000..0x0700_0000).contains(&pc) && pc & 1 == 0 && (0x0200_0000..0x0208_0001).contains(&sp)
}

pub struct Cps3 {
    pub cpu: Sh2,
    pub bus: Bus3,
    frames: u64,
    pub log: Vec<String>,
    /// Debug: when set, every executed PC is appended.
    pub trace: Option<Vec<u32>>,
    /// Debug: record (frame, pr, r4, r5) each time this PC executes.
    pub break_at: Option<u32>,
    pub break_hits: Vec<(u64, u32, u32, u32)>,
    /// Set once the program SIMM has been entered (`boot_program`).
    pub booted: bool,
    /// The last rendered picture (WIDTH x HEIGHT) and its scratch.
    frame: Vec<u32>,
    scratch: Vec<u32>,
    snd: sound::Sound,
    sound_on: bool,
}

/// The game disc's ID from the program flash's trailer at 0x067FFFE0
/// ("CAP-WZD-5" for Red Earth) — the CD games check the disc's volume
/// ID against it.
fn disc_id(program: &[u8]) -> Vec<u8> {
    let t = program.get(0x7F_FFE0..0x80_0000).unwrap_or(&[]);
    t.iter().take_while(|b| b.is_ascii_graphic()).copied().collect()
}

impl Cps3 {
    pub fn new(roms: Cps3Roms) -> Self {
        let deciphered = cps3crypt::decrypt(&roms.program, 0x0600_0000, roms.key);
        let (program, program_ops) = if opcode_only_cipher(&roms.program) {
            (roms.program.clone(), Some(deciphered))
        } else {
            (deciphered, None)
        };
        let (gfx, simm_chips) = gfx_linear(&roms.data_simms);
        let scsi = scsi::Wd33c93 { disc_id: disc_id(&program), ..Default::default() };
        let mut bus = Bus3 {
            scsi,
            eeprom: eeprom::CartEeprom::default(),
            flash: [Flash::Read; 2],
            gfx,
            simm_chips,
            dma_table: 0,
            char_dma_irq: None,
            char_dma_log: Vec::new(),
            pal_dma_log: Vec::new(),
            pair_flash: BTreeMap::new(),
            bios: roms.bios,
            program,
            program_ops,
            ram: vec![0; 0x80000],
            objram: vec![0; 0x80000],
            palram: vec![0; 0x40000],
            vregs: vec![0; 0x100],
            sound: vec![0; 0x400],
            charram: vec![0; CHAR_RAM],
            ssram: vec![0; 0x10000],
            ssregs: vec![0; 0x100],
            cache: vec![0; 0x1000],
            onchip: vec![0; 0x200],
            key: roms.key,
            pc: 0,
            unmapped: BTreeMap::new(),
            onchip_irq: None,
            irq_pending: 0,
            inputs: [0xFFFF; 4],
            key_on: 0,
            key_start: [0; 16],
            dma_log: Vec::new(),
            watch: None,
            watch_hits: Vec::new(),
            force: None,
            window_reads: 0,
        };
        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        Self {
            cpu,
            bus,
            frames: 0,
            log: roms.log,
            trace: None,
            break_at: None,
            break_hits: Vec::new(),
            booted: false,
            frame: vec![0; WIDTH * HEIGHT],
            scratch: vec![0; 512 * 256],
            snd: sound::Sound::new(crate::cps1::AUDIO_HZ),
            sound_on: false,
        }
    }

    /// Enter the installed program the way the BIOS's own boot state does
    /// once the disc checks pass: clear the text layer, then SR = 0xF0,
    /// VBR = 0x06000000, PC / SP from the program's vector table, every
    /// other register zero. Called when the BIOS selects its first SCSI
    /// target — its hardware setup and SIMM checks are done and it is
    /// about to start the CD stage, which needs the game disc (not part
    /// of the romsets). The flash already holds the installed game, so
    /// this is a no-CD boot.
    pub fn boot_program(&mut self) {
        for c in self.bus.ssram[..0x4000].chunks_mut(4) {
            c.copy_from_slice(&[0, 0x20, 0, 0]);
        }
        let disc_id = std::mem::take(&mut self.bus.scsi.disc_id);
        self.bus.scsi = scsi::Wd33c93 { disc_id, selections: 1, ..Default::default() };
        let vbr = 0x0600_0000;
        self.cpu.r = [0; 16];
        self.cpu.mach = 0;
        self.cpu.macl = 0;
        self.cpu.sr = 0xF0;
        self.cpu.vbr = vbr;
        self.cpu.pc = self.bus.read32(vbr);
        self.cpu.pr = self.cpu.pc;
        self.cpu.r[15] = self.bus.read32(vbr + 4);
        self.booted = true;
        // Debug logs restart with the program.
        self.bus.watch_hits.clear();
        self.bus.window_reads = 0;
        self.log.push(format!("boot: program entry {:08x}, sp {:08x}", self.cpu.pc, self.cpu.r[15]));
    }

    /// Draw the current frame into `px` (at least 512 x 256): returns
    /// the visible width and height.
    pub fn render(&self, px: &mut [u32]) -> (usize, usize) {
        video::render(&self.bus, px)
    }

    pub fn frame_count(&self) -> u64 {
        self.frames
    }

    pub fn run_frame(&mut self) {
        let mut cycles = 0;
        // The frame interrupt (level 12) at the start of vblank.
        self.bus.irq_pending |= 1 << 12;
        while cycles < CYCLES_PER_FRAME {
            let ext = 15 - self.bus.irq_pending.leading_zeros().min(15) as u8;
            let ext = if self.bus.irq_pending == 0 { 0 } else { ext };
            match self.bus.onchip_irq {
                Some((level, vec)) if level >= ext => self.cpu.set_irq(level, Some(vec)),
                _ => self.cpu.set_irq(ext, None),
            }
            self.bus.pc = self.cpu.pc;
            if let Some(t) = self.trace.as_mut() {
                t.push(self.cpu.pc);
            }
            if self.break_at == Some(self.cpu.pc) && self.break_hits.len() < 64 {
                self.break_hits.push((self.frames, self.cpu.pr, self.cpu.r[4], self.cpu.r[5]));
            }
            let pc = self.cpu.pc;
            let spent = self.cpu.step(&mut self.bus);
            cycles += spent;
            if let Some(n) = self.bus.char_dma_irq {
                if n <= spent {
                    self.bus.char_dma_irq = None;
                    self.bus.irq_pending |= 1 << 10;
                } else {
                    self.bus.char_dma_irq = Some(n - spent);
                }
            }
            if !self.booted && self.bus.scsi.selections > 0 {
                self.boot_program();
            }
            // An on-chip request is taken once (edge); external levels
            // wait for their acknowledge write.
            if let Some((level, _)) = self.bus.onchip_irq {
                if self.cpu.pc != pc.wrapping_add(2) && (self.cpu.sr >> 4) & 0xF == u32::from(level) {
                    self.bus.onchip_irq = None;
                }
            }
        }
        self.frames += 1;
        let keyed = std::mem::take(&mut self.bus.key_on);
        if self.sound_on {
            self.snd.run(&self.bus.sound, &self.bus.gfx, FRAME_HZ, keyed, &self.bus.key_start);
        }
        if !self.booted {
            // The BIOS's hardware checks: nothing worth drawing.
            return;
        }
        self.redraw();
    }

    /// Render the current video state into the published frame.
    fn redraw(&mut self) {
        let (w, h) = video::render(&self.bus, &mut self.scratch);
        self.frame.fill(0);
        for y in 0..h.min(HEIGHT) {
            let n = w.min(WIDTH);
            self.frame[y * WIDTH..y * WIDTH + n].copy_from_slice(&self.scratch[y * w..y * w + n]);
        }
    }

    /// While the BIOS runs its checks before handing over to the game
    /// (`boot_program`, ~830 frames): rough progress 0..1, for hosts that
    /// fast-forward it. `None` once the game runs.
    pub fn booting(&self) -> Option<f32> {
        (!self.booted).then(|| (self.frames as f32 / BOOT_FRAMES).min(0.99))
    }

    /// The last frame, WIDTH x HEIGHT, 0x00RRGGBB.
    pub fn framebuffer(&self) -> &[u32] {
        &self.frame
    }

    pub fn enable_sound(&mut self) {
        self.sound_on = true;
    }

    /// Stereo samples (L, R interleaved) at `cps1::AUDIO_HZ` since the
    /// last call.
    pub fn take_audio(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.snd.out)
    }

    pub fn refresh_rate(&self) -> f64 {
        FRAME_HZ
    }

    /// Panel inputs in the CPS-2 layout (bit 0 right, 1 left, 2 down,
    /// 3 up, 4-9 buttons 1-6; system: coin 1 / 2 bits 0 / 1, service 2,
    /// start 1 / 2 bits 4 / 5) onto the CPS-3 ports, read off the
    /// games' INPUT TEST screen (all active low):
    /// - 0x05000000: service 0, test 1, coin 1 / 2 8 / 9, start 1 / 2
    ///   12 / 13, P2 button 6 10;
    /// - 0x05000002: P1 up / down / left / right 0-3, buttons 1-3 4-6;
    ///   P2 the same at 8-14;
    /// - 0x05000004: P1 buttons 4 / 5 / 6 at 3 / 2 / 1, P2 buttons 4 / 5
    ///   at 4 / 5.
    pub fn set_inputs(&mut self, i: crate::cps2::Inputs) {
        let set = |v: &mut u16, on: bool, bit: u32| {
            if on {
                *v &= !(1 << bit);
            }
        };
        let mut p = [0xFFFFu16; 4];
        let sys = i.system;
        set(&mut p[0], sys & 0x04 != 0, 0);
        set(&mut p[0], sys & 0x01 != 0, 8);
        set(&mut p[0], sys & 0x02 != 0, 9);
        set(&mut p[0], sys & 0x10 != 0, 12);
        set(&mut p[0], sys & 0x20 != 0, 13);
        for (pl, base) in [(i.p1, 0u32), (i.p2, 8)] {
            set(&mut p[1], pl & 0x08 != 0, base);
            set(&mut p[1], pl & 0x04 != 0, base + 1);
            set(&mut p[1], pl & 0x02 != 0, base + 2);
            set(&mut p[1], pl & 0x01 != 0, base + 3);
            for b in 0..3 {
                set(&mut p[1], pl & (0x10 << b) != 0, base + 4 + b);
            }
        }
        set(&mut p[2], i.p1 & 0x80 != 0, 3);
        set(&mut p[2], i.p1 & 0x100 != 0, 2);
        set(&mut p[2], i.p1 & 0x200 != 0, 1);
        set(&mut p[2], i.p2 & 0x80 != 0, 4);
        set(&mut p[2], i.p2 & 0x100 != 0, 5);
        set(&mut p[0], i.p2 & 0x200 != 0, 10);
        self.bus.inputs = p;
    }

    /// The cartridge EEPROM (settings, high scores), 128 bytes.
    pub fn nvram(&self) -> Vec<u8> {
        self.bus.eeprom.to_bytes()
    }

    pub fn set_nvram(&mut self, data: &[u8]) {
        self.bus.eeprom.load_bytes(data);
    }

    /// The machine state: CPU, every RAM, the video / sound / DMA
    /// registers and the EEPROM. Character RAM makes it ~9 MiB.
    pub fn save_state(&self) -> Vec<u8> {
        let mut w = aruan_snap::Writer::new();
        w.buf.extend_from_slice(STATE_MAGIC);
        w.u32(STATE_VERSION);
        w.u32(crc32fast::hash(&self.bus.program[..self.bus.program.len().min(0x10000)]));
        self.cpu.save(&mut w);
        let b = &self.bus;
        for m in [&b.ram, &b.objram, &b.palram, &b.vregs, &b.sound, &b.charram, &b.ssram, &b.ssregs, &b.cache, &b.onchip] {
            w.bytes(m);
        }
        w.u16s(&b.eeprom.words);
        w.u16(b.irq_pending);
        w.opt(b.onchip_irq.map(|(l, v)| usize::from(l) << 8 | usize::from(v)));
        w.opt(b.char_dma_irq.map(|n| n as usize));
        w.u64(b.dma_table as u64);
        w.u64(self.frames);
        w.bool(self.booted);
        self.snd.save(&mut w);
        w.u32s(&self.frame);
        w.buf
    }

    /// Restore a `save_state` blob (the machine may be partly
    /// overwritten on error).
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() < STATE_MAGIC.len() || &data[..STATE_MAGIC.len()] != STATE_MAGIC {
            return Err("not a CPS-3 savestate".into());
        }
        let mut r = aruan_snap::Reader::new(&data[STATE_MAGIC.len()..]);
        let e = |e: String| e;
        let version = r.u32().map_err(e)?;
        if !(1..=STATE_VERSION).contains(&version) {
            return Err("unsupported CPS-3 savestate version".into());
        }
        if r.u32().map_err(e)? != crc32fast::hash(&self.bus.program[..self.bus.program.len().min(0x10000)]) {
            return Err("savestate is from another game".into());
        }
        self.cpu.load(&mut r).map_err(e)?;
        let b = &mut self.bus;
        for m in [&mut b.ram, &mut b.objram, &mut b.palram, &mut b.vregs, &mut b.sound, &mut b.charram, &mut b.ssram, &mut b.ssregs, &mut b.cache, &mut b.onchip] {
            r.bytes_into(m).map_err(e)?;
        }
        r.u16s_into(&mut b.eeprom.words).map_err(e)?;
        b.irq_pending = r.u16().map_err(e)?;
        b.onchip_irq = r.opt().map_err(e)?.map(|x| ((x >> 8) as u8, x as u8));
        b.char_dma_irq = r.opt().map_err(e)?.map(|n| n as u32);
        b.dma_table = r.u64().map_err(e)? as usize;
        self.frames = r.u64().map_err(e)?;
        self.booted = r.bool().map_err(e)?;
        self.snd.load(&mut r).map_err(e)?;
        if version >= 2 {
            let frame = r.u32s().map_err(e)?;
            if frame.len() != self.frame.len() {
                return Err("savestate size mismatch".into());
            }
            self.frame = frame;
        } else {
            // Version 1 carries no picture: redraw from the restored RAM.
            self.redraw();
        }
        Ok(())
    }

    /// A summary for debug dumps: CPU, interrupt and DMA state, the
    /// object list's master entries.
    pub fn debug_report(&self) -> String {
        let mut s = format!(
            "CPS-3 frame {} pc {:08x} sr {:03x} irq pending {:04x}\nvregs {:02x?}\n",
            self.frames, self.cpu.pc, self.cpu.sr, self.bus.irq_pending, &self.bus.vregs[..0xB0]
        );
        for m in 0..0x200 {
            let e = m * 16;
            let w0 = u32::from_be_bytes(self.bus.objram[e..e + 4].try_into().unwrap());
            if w0 >> 28 == 8 {
                break;
            }
            let w1 = u32::from_be_bytes(self.bus.objram[e + 4..e + 8].try_into().unwrap());
            let w2 = u32::from_be_bytes(self.bus.objram[e + 8..e + 12].try_into().unwrap());
            if w0 >> 16 & 0x1FF != 0 {
                s += &format!("master {m:3}: {w0:08x} {w1:08x} {w2:08x}\n");
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A machine over blank ROMs with one data SIMM of `chips`.
    fn blank(chips: Vec<Vec<u8>>) -> Cps3 {
        Cps3::new(Cps3Roms {
            bios: vec![0; 0x80000],
            program: vec![0xFF; 0x1000],
            data_simms: vec![(3, chips)],
            key: Key { k1: 0, k2: 0 },
            log: Vec::new(),
        })
    }

    /// A savestate carries the picture on screen when it was taken: a
    /// load shows that frame (version 1 states had none, and a load
    /// kept whatever was drawn last).
    #[test]
    fn savestate_restores_the_saved_frame() {
        let mut m = blank(vec![]);
        for (i, p) in m.frame.iter_mut().enumerate() {
            *p = i as u32 * 7;
        }
        let shown = m.frame.clone();
        let state = m.save_state();
        m.frame.fill(0x00FF_00FF);
        m.load_state(&state).unwrap();
        assert!(m.frame == shown);
    }

    /// Each 4 MiB quarter of a data SIMM is a chip pair as big-endian
    /// 16-bit words, even chip high.
    #[test]
    fn gfx_view_interleaves_chip_pairs() {
        let chips: Vec<Vec<u8>> = (0..8u8).map(|k| vec![0x10 * k, 0x10 * k + 1]).collect();
        let (g, n) = gfx_linear(&[(3, chips)]);
        assert_eq!(n, [8, 0, 0, 0]);
        assert_eq!(&g[..4], &[0x00, 0x10, 0x01, 0x11]);
        assert_eq!(&g[0x40_0000..0x40_0004], &[0x20, 0x30, 0x21, 0x31]);
        assert_eq!(&g[0xC0_0000..0xC0_0002], &[0x60, 0x70]);
    }

    /// The character DMA's decompressor: pixels, repeats of the last
    /// pixel, table pairs (each a pixel or a repeat), then level 10.
    #[test]
    fn char_dma_unpacks_into_char_ram() {
        let mut m = blank(vec![vec![0; 0x20_0000]; 8]);
        // Table at gfx 0x1000, stream at 0x1100 (source words = (byte +
        // 4 MiB) / 2).
        m.bus.gfx[0x1000 + 2 * 3] = 0x07;
        m.bus.gfx[0x1000 + 2 * 3 + 1] = 0x41; // 7, then 2 more 7s
        m.bus.gfx[0x1100..0x1104].copy_from_slice(&[0x05, 0x42, 0x83, 0x09]);
        let w = |a: u32| (a + 0x40_0000) / 2;
        let list: [u32; 9] = [4 << 21 | 127, 0, w(0x1000), 2 << 21 | 1, 0x20, w(0x1100), 0x0100_0000, 0, 0];
        for (i, v) in list.iter().enumerate() {
            m.bus.charram[0x1000 + 4 * i..0x1004 + 4 * i].copy_from_slice(&v.to_be_bytes());
        }
        // List at 0x1000: 0x96 = 0x400, 0x98 = 0x40 (start).
        m.bus.write16(0x040C_0096, 0x400);
        m.bus.write16(0x040C_0098, 0x40);
        // 16 bytes at char RAM 0x100: 5 5 5 5 7 7 7 9, then untouched.
        assert_eq!(&m.bus.charram[0x100..0x108], &[5, 5, 5, 5, 7, 7, 7, 9]);
        assert_eq!(m.bus.char_dma_log, vec![(0x1000, 2)]);
        assert_eq!(m.bus.char_dma_irq, Some(CHAR_DMA_CYCLES));
    }

    /// The palette DMA copies big-endian colours; a fade scales each
    /// channel by its low six bits / 32.
    #[test]
    fn palette_dma_copies_and_fades() {
        let mut m = blank(vec![vec![0; 0x20_0000]; 8]);
        m.bus.gfx[0x2000..0x2004].copy_from_slice(&[0x7F, 0xFF, 0x00, 0x1F]);
        let src = (0x2000 + 0x40_0000) / 2;
        let regs = |m: &mut Cps3, fade: (u16, u16)| {
            m.bus.write16(0x040C_00A0, (src >> 16) as u16);
            m.bus.write16(0x040C_00A2, src as u16);
            m.bus.write16(0x040C_00A4, 0);
            m.bus.write16(0x040C_00A6, 0x10);
            m.bus.write16(0x040C_00A8, fade.0);
            m.bus.write16(0x040C_00AA, fade.1);
            m.bus.write16(0x040C_00AC, 2);
            m.bus.write16(0x040C_00AE, 2);
        };
        regs(&mut m, (0, 0));
        assert_eq!(&m.bus.palram[0x20..0x24], &[0x7F, 0xFF, 0x00, 0x1F]);
        // Half brightness (0x50 = enable + 16/32).
        regs(&mut m, (0x5050, 0x0050));
        assert_eq!(u16::from_be_bytes([m.bus.palram[0x20], m.bus.palram[0x21]]), 0x3DEF);
    }

    /// Sprite placement: a sub-entry's position is its centre less 8 in
    /// a y-up space, so a 16x16 sprite at (100, -116) covers screen
    /// (100..116, 100..116).
    #[test]
    fn sprite_lands_where_the_list_says() {
        let mut m = blank(vec![vec![0; 0x20_0000]; 8]);
        let put = |m: &mut Cps3, at: usize, v: u32| m.bus.objram[at..at + 4].copy_from_slice(&v.to_be_bytes());
        put(&mut m, 0x00, 1 << 16 | 1 << 4); // 1 sprite at 0x100
        put(&mut m, 0x10, 0x8000_0000);
        put(&mut m, 0x100, 1 << 17); // tile 1, palette 0, 8-bit
        put(&mut m, 0x104, 100 << 16 | (-116i32 as u32 & 0x3FF));
        put(&mut m, 0x108, 15 << 24 | 15 << 16 | 1 << 2 | 1); // 16x16, 1x1 tile
        m.bus.charram[256..512].fill(3);
        m.bus.palram[6..8].copy_from_slice(&0x001Fu16.to_be_bytes()); // red
        // The CRTC window (384 x 224).
        m.bus.vregs[0x62..0x66].copy_from_slice(&[0x00, 0x6F, 0x01, 0xEF]);
        m.bus.vregs[0x72..0x76].copy_from_slice(&[0x00, 0x15, 0x00, 0xF5]);
        // Zoom 1:1 (the BIOS's setting).
        m.bus.vregs[0x6E..0x70].copy_from_slice(&[0x00, 0x40]);
        m.bus.vregs[0x7E..0x80].copy_from_slice(&[0x00, 0x40]);
        let mut px = vec![0; 512 * 256];
        let (w, _) = m.render(&mut px);
        assert_eq!(w, 384);
        assert_eq!(px[100 * w + 100], 0xFF0000);
        assert_eq!(px[115 * w + 115], 0xFF0000);
        assert_eq!(px[99 * w + 100], 0);
        assert_eq!(px[100 * w + 116], 0);
    }

    /// The text layer's window follows its scroll register: fights set
    /// 0xFFE8 (HUD rows 0-27 visible), attract 0xFEE8 (rows 32-59) —
    /// fixing the window put a fight's black mask rows over the screen.
    #[test]
    fn text_layer_window_follows_its_scroll() {
        let mut m = blank(vec![]);
        m.bus.vregs[0x62..0x66].copy_from_slice(&[0x00, 0x6F, 0x01, 0xEF]);
        m.bus.vregs[0x72..0x76].copy_from_slice(&[0x00, 0x15, 0x00, 0xF5]);
        // Zoom 1:1 (the BIOS's setting).
        m.bus.vregs[0x6E..0x70].copy_from_slice(&[0x00, 0x40]);
        m.bus.vregs[0x7E..0x80].copy_from_slice(&[0x00, 0x40]);
        // Cell (row 0, col 0) and (row 32, col 0): tile 1, solid pixel 1,
        // in palettes 0 and 1 (red, green).
        m.bus.ssram[0..4].copy_from_slice(&[0, 1, 0, 0]);
        m.bus.ssram[32 * 64 * 4..32 * 64 * 4 + 4].copy_from_slice(&[0, 1, 0, 2]);
        for i in 0..32 {
            m.bus.ssram[0x8000 + 64 + 2 * i + 1] = 0x11;
        }
        let pal = |m: &mut Cps3, n: usize, c: u16| {
            let i = ((0x1FE0 + n) * 16 + 1) * 2;
            m.bus.palram[i..i + 2].copy_from_slice(&c.to_be_bytes());
        };
        pal(&mut m, 0, 0x001F);
        pal(&mut m, 1, 0x03E0);
        let mut px = vec![0; 512 * 256];
        m.bus.ssregs[0x20..0x22].copy_from_slice(&0xFFE8u16.to_be_bytes());
        m.bus.ssregs[0x24..0x26].copy_from_slice(&0x00FFu16.to_be_bytes());
        assert_eq!(video::text_line0(&m.bus), 0);
        m.render(&mut px);
        assert_eq!(px[0], 0xFF0000);
        m.bus.ssregs[0x20..0x22].copy_from_slice(&0xFEE8u16.to_be_bytes());
        assert_eq!(video::text_line0(&m.bus), 256);
        m.render(&mut px);
        assert_eq!(px[0], 0x00FF00);
        // Attribute bit 7 mirrors the cell: a pixel only in column 0
        // shows in column 7.
        for i in 0..32 {
            m.bus.ssram[0x8000 + 64 + 2 * i + 1] = if i % 4 == 0 { 0x01 } else { 0 };
        }
        m.bus.ssram[32 * 64 * 4 + 3] = 0x82;
        m.render(&mut px);
        assert_eq!((px[0], px[7]), (0, 0x00FF00));
    }

    /// The text layer's palette bank is register 0x05050024 (× 512
    /// colours): 3rd Strike sets 0xFF, JoJo's Venture 0xBF — a fixed
    /// 0xFF bank drew JoJo's whole HUD (health bars, timer) black.
    #[test]
    fn text_layer_palette_follows_its_bank_register() {
        let mut m = blank(vec![]);
        m.bus.vregs[0x62..0x66].copy_from_slice(&[0x00, 0x6F, 0x01, 0xEF]);
        m.bus.vregs[0x72..0x76].copy_from_slice(&[0x00, 0x15, 0x00, 0xF5]);
        m.bus.vregs[0x6E..0x70].copy_from_slice(&[0x00, 0x40]);
        m.bus.vregs[0x7E..0x80].copy_from_slice(&[0x00, 0x40]);
        m.bus.ssram[0..4].copy_from_slice(&[0, 1, 0, 0]);
        for i in 0..32 {
            m.bus.ssram[0x8000 + 64 + 2 * i + 1] = 0x11;
        }
        m.bus.ssregs[0x20..0x22].copy_from_slice(&0xFFE8u16.to_be_bytes());
        m.bus.ssregs[0x24..0x26].copy_from_slice(&0x00BFu16.to_be_bytes());
        let i = (0xBF * 512 + 1) * 2;
        m.bus.palram[i..i + 2].copy_from_slice(&0x001Fu16.to_be_bytes());
        assert_eq!(video::text_pal(&m.bus), 0x17E0);
        let mut px = vec![0; 512 * 256];
        m.render(&mut px);
        assert_eq!(px[0], 0xFF0000);
    }

    /// A voice retriggered by key off + on inside one frame restarts:
    /// the edge is caught per write, with the start address of that
    /// moment — per-frame edges missed every retrigger (dead attack
    /// sounds, then silence once all voices had ended).
    #[test]
    fn sound_key_retrigger_within_a_frame_restarts_the_voice() {
        let mut m = blank(vec![vec![0x40; 0x20_0000]; 8]);
        m.enable_sound();
        // Voice 3: start 0x400100, end 0x400180, loop = end (one-shot),
        // pitch 1.0, full volume.
        let w = |m: &mut Cps3, i: usize, v: u16| m.bus.write16(0x040E_0000 + 3 * 0x20 + 2 * i as u32, v);
        w(&mut m, 2, 0x0100);
        w(&mut m, 3, 0x0040);
        w(&mut m, 6, 0x1000);
        w(&mut m, 7, 0x0180);
        w(&mut m, 9, 0x0040);
        w(&mut m, 10, 0x0180);
        w(&mut m, 11, 0x0040);
        w(&mut m, 14, 0x7FFF);
        w(&mut m, 15, 0x7FFF);
        m.bus.write16(0x040E_0200, 1 << 3);
        assert_eq!((m.bus.key_on, m.bus.key_start[3]), (1 << 3, 0x40_0100));
        let loud = |m: &mut Cps3| {
            m.run_frame();
            m.take_audio().iter().any(|&s| s != 0)
        };
        assert!(loud(&mut m));
        // 0x80 samples are long gone: the key bit alone stays silent…
        assert!(!loud(&mut m));
        // …until the game clears and sets it again in one frame.
        m.bus.write16(0x040E_0200, 0);
        m.bus.write16(0x040E_0200, 1 << 3);
        assert!(loud(&mut m));
    }

    /// Full-screen zoom (CRTC 0x6E / 0x7E, 0x40 = 1:1) scales the
    /// object picture from the screen's left edge and 16 lines above its
    /// top: at 0x20 the sprite at (100..116, 100..116) doubles to cover
    /// (200..232, 216..248 − clipped at 224); the text layer stays 1:1.
    #[test]
    fn full_screen_zoom_scales_objects() {
        let mut m = blank(vec![vec![0; 0x20_0000]; 8]);
        let put = |m: &mut Cps3, at: usize, v: u32| m.bus.objram[at..at + 4].copy_from_slice(&v.to_be_bytes());
        put(&mut m, 0x00, 1 << 16 | 1 << 4);
        put(&mut m, 0x10, 0x8000_0000);
        put(&mut m, 0x100, 1 << 17);
        put(&mut m, 0x104, 100 << 16 | (-116i32 as u32 & 0x3FF));
        put(&mut m, 0x108, 15 << 24 | 15 << 16 | 1 << 2 | 1);
        m.bus.charram[256..512].fill(3);
        m.bus.palram[6..8].copy_from_slice(&0x001Fu16.to_be_bytes());
        m.bus.vregs[0x62..0x66].copy_from_slice(&[0x00, 0x6F, 0x01, 0xEF]);
        m.bus.vregs[0x72..0x76].copy_from_slice(&[0x00, 0x15, 0x00, 0xF5]);
        m.bus.vregs[0x6E..0x70].copy_from_slice(&[0x00, 0x20]);
        m.bus.vregs[0x7E..0x80].copy_from_slice(&[0x00, 0x20]);
        let mut px = vec![0; 512 * 256];
        let (w, _) = m.render(&mut px);
        // Screen x shows source x / 2; screen y shows (y + 16) / 2 - 16.
        assert_eq!(px[216 * w + 200], 0xFF0000);
        assert_eq!(px[223 * w + 231], 0xFF0000);
        assert_eq!(px[215 * w + 200], 0);
        assert_eq!(px[216 * w + 199], 0);
        assert_eq!(px[216 * w + 232], 0);
    }

    fn crtc_1to1(m: &mut Cps3) {
        m.bus.vregs[0x62..0x66].copy_from_slice(&[0x00, 0x6F, 0x01, 0xEF]);
        m.bus.vregs[0x72..0x76].copy_from_slice(&[0x00, 0x15, 0x00, 0xF5]);
        m.bus.vregs[0x6E..0x70].copy_from_slice(&[0x00, 0x40]);
        m.bus.vregs[0x7E..0x80].copy_from_slice(&[0x00, 0x40]);
    }

    /// The group flip (master word 2 bit 28) turns each sprite's pixels
    /// around and keeps its place: a P1 fighter (the art faces left)
    /// faces right. Mirroring the places as well left him facing away.
    #[test]
    fn group_flip_turns_pixels_and_keeps_places() {
        let mut m = blank(vec![vec![0; 0x20_0000]; 8]);
        crtc_1to1(&mut m);
        let put = |m: &mut Cps3, at: usize, v: u32| m.bus.objram[at..at + 4].copy_from_slice(&v.to_be_bytes());
        put(&mut m, 0x00, 1 << 16 | 1 << 4);
        put(&mut m, 0x08, 0x1000_0000); // flip the group
        put(&mut m, 0x10, 0x8000_0000);
        put(&mut m, 0x100, 1 << 17);
        put(&mut m, 0x104, 100 << 16 | (-116i32 as u32 & 0x3FF));
        put(&mut m, 0x108, 15 << 24 | 15 << 16 | 1 << 2 | 1);
        // Tile 1: left column colour 1 (red), the rest colour 2 (green).
        for y in 0..16 {
            m.bus.charram[256 + y * 16] = 1;
            m.bus.charram[256 + y * 16 + 1..256 + y * 16 + 16].fill(2);
        }
        m.bus.palram[2..4].copy_from_slice(&0x001Fu16.to_be_bytes());
        m.bus.palram[4..6].copy_from_slice(&0x03E0u16.to_be_bytes());
        let mut px = vec![0; 512 * 256];
        let (w, _) = m.render(&mut px);
        // Same place (100..116), red now on the right.
        assert_eq!(px[100 * w + 115], 0xFF0000);
        assert_eq!(px[100 * w + 100], 0x00FF00);
        assert_eq!(px[100 * w + 99], 0);
    }

    /// Tilemap rows count from 4 lines above the screen: scroll 0x2FC
    /// puts map row 0x300 on the top line, so a picture parked above
    /// it (3rd Strike's title) stays hidden.
    #[test]
    fn tilemap_scroll_starts_four_lines_up() {
        let mut m = blank(vec![vec![0; 0x20_0000]; 8]);
        crtc_1to1(&mut m);
        let put = |m: &mut Cps3, at: usize, v: u32| m.bus.objram[at..at + 4].copy_from_slice(&v.to_be_bytes());
        // One band of layer 0 over screen rows 0..128 (y = 0, h 128).
        put(&mut m, 0x00, 1 << 16 | 1 << 4);
        put(&mut m, 0x10, 0x8000_0000);
        put(&mut m, 0x104, 0);
        put(&mut m, 0x108, 0x7F << 24 | 0x0C);
        // Layer 0: scroll (0, 0x2FC), on, map at 0x30000.
        m.bus.vregs[0x20..0x24].copy_from_slice(&0x0000_02FCu32.to_be_bytes());
        m.bus.vregs[0x24..0x28].copy_from_slice(&0x8000u32.to_be_bytes());
        m.bus.vregs[0x28..0x2C].copy_from_slice(&0x0030_0000u32.to_be_bytes());
        // Cell rows 47 (lines 752-767) and 48 (768-783), column 0:
        // tiles 1 (red) and 2 (green).
        put(&mut m, 0x30000 + 47 * 64 * 4, 1 << 17);
        put(&mut m, 0x30000 + 48 * 64 * 4, 2 << 17);
        m.bus.charram[256..512].fill(1);
        m.bus.charram[512..768].fill(2);
        m.bus.palram[2..4].copy_from_slice(&0x001Fu16.to_be_bytes());
        m.bus.palram[4..6].copy_from_slice(&0x03E0u16.to_be_bytes());
        let mut px = vec![0; 512 * 256];
        m.render(&mut px);
        assert_eq!(px[0], 0x00FF00);
        assert_eq!(px[15 * 384], 0x00FF00);
    }

    /// The panel layout onto the active-low ports.
    #[test]
    fn inputs_map_to_ports() {
        let mut m = blank(vec![]);
        m.set_inputs(crate::cps2::Inputs { p1: 0x08 | 0x10 | 0x80, p2: 0x01 | 0x200, system: 0x11 });
        assert_eq!(m.bus.inputs[0], !(1 << 8 | 1 << 12 | 1 << 10));
        assert_eq!(m.bus.inputs[1], !(1 << 0 | 1 << 4 | 1 << 11));
        assert_eq!(m.bus.inputs[2], !(1 << 3));
        // 16-bit reads see each port; a 32-bit read spans two.
        assert_eq!(m.bus.read16(0x0500_0002), m.bus.inputs[1]);
        assert_eq!(m.bus.read32(0x0500_0000), u32::from(m.bus.inputs[0]) << 16 | u32::from(m.bus.inputs[1]));
    }
}
