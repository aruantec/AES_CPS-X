//! The CPS-1 board: 68000 main CPU, Z80 sound CPU with YM2151 + OKI
//! MSM6295 (or, on QSound boards, a Kabuki-encrypted Z80 driving the
//! QSound DSP), CPS-A/CPS-B video.

pub mod eeprom;
pub mod video;

use crate::m68k::{self, M68000};
use crate::rom::Cps1Roms;
use crate::sound::okim6295::Msm6295;
use crate::sound::qsound::QSound;
use crate::sound::ym2151::Ym2151;
use crate::z80::{self, Z80};
use video::Video;

const CPU_HZ: u32 = 10_000_000;
const Z80_HZ: u32 = 3_579_545;
const LINES: u32 = 262;
/// First vblank line (visible lines are 16..240).
const VBLANK_LINE: u32 = 240;
const FRAME_HZ: f64 = 59.637;
/// Host audio rate of `take_audio`.
pub const AUDIO_HZ: u32 = 48_000;

const STATE_MAGIC: &[u8; 8] = b"ACPS1ST\0";
/// Version 4 appends the presented frame (a load shows exactly what
/// was on screen); version 3 states still load and re-render instead.
const STATE_VERSION: u32 = 4;
/// QSound board sound CPU clock and its timer interrupt rate.
const QS_Z80_HZ: u32 = 8_000_000;
const QS_IRQ_HZ: u32 = 250;

/// Player / system inputs, active high (the board inverts them).
#[derive(Clone, Copy, Default, Debug)]
pub struct Inputs {
    /// bit 0 right, 1 left, 2 down, 3 up, 4..6 buttons 1..3.
    pub p1: u8,
    pub p2: u8,
    /// bit 0 coin 1, 1 coin 2, 2 service, 4 start 1, 5 start 2.
    pub system: u8,
}

/// An 8-bit port's value on both halves of the 16-bit data bus.
fn both_lanes(v: u8) -> u16 {
    u16::from(v) << 8 | u16::from(v)
}

/// Everything the 68000 sees.
pub struct MainBus {
    pub program: Vec<u8>,
    pub ram: Vec<u8>,
    /// Graphics RAM 0x900000-0x92FFFF as big-endian words.
    pub vram: Vec<u16>,
    pub video: Video,
    pub inputs: Inputs,
    pub dips: [u8; 3],
    /// Sound command latches (68000 → Z80).
    pub latch: [u8; 2],
    irq_acked: bool,
    /// CPS-B reads of registers the game never wrote (ID / protection
    /// probes), for diagnostics.
    pub cpsb_probe_reads: Vec<(usize, u16)>,
    /// Debug: record writes into this address range.
    pub watch: Option<(u32, u32)>,
    pub watch_hits: Vec<(u32, u32, u16, u16)>,
    /// PC of the instruction being executed (for `watch`).
    pub cur_pc: u32,
    /// QSound boards: the two RAMs shared with the sound CPU (68000
    /// 0xF18000/0xF1E000, odd bytes; Z80 0xC000/0xF000). Empty
    /// otherwise.
    pub qram: [Vec<u8>; 2],
    /// QSound boards: the sound CPU's ROM as stored (encrypted), which
    /// the 68000 can read at 0xF00000 (odd bytes). Slammasters
    /// checksums part of it and builds a table pointer from the sum.
    pub qs_rom: Vec<u8>,
    pub eeprom: eeprom::Eeprom,
    /// Address of the bit-banged EEPROM port (`eeprom::find_eeprom`):
    /// 0xF1C006 on QSound boards, a CPS-B register (0x80017A) on
    /// Pang! 3. Bit 7 chip select, bit 6 clock, bit 0 data in/out.
    pub eeprom_port: Option<u32>,
    /// Debug: (pc, addr) of reads from unmapped space.
    pub unmapped: std::collections::BTreeMap<u32, (u32, u32)>,
}

impl MainBus {
    fn read_word(&mut self, addr: u32) -> u16 {
        let a = addr & 0xFF_FFFE;
        if self.eeprom_port == Some(a) {
            return 0xFFFE | self.eeprom.dout as u16;
        }
        match a {
            0x000000..=0x3FFFFF => {
                let i = a as usize;
                if i + 1 < self.program.len() {
                    u16::from_be_bytes([self.program[i], self.program[i + 1]])
                } else {
                    if self.unmapped.len() < 256 {
                        self.unmapped.entry(a & !0xFF).or_insert((self.cur_pc, a)).0 = self.cur_pc;
                    }
                    0xFFFF
                }
            }
            0x800000 => !((self.inputs.p2 as u16) << 8 | self.inputs.p1 as u16),
            // 8-bit ports: games byte-read the EVEN address (the high
            // lane on the big-endian bus), so drive both lanes.
            0x800018 => both_lanes(!self.inputs.system),
            0x80001A => both_lanes(self.dips[0]),
            0x80001C => both_lanes(self.dips[1]),
            0x80001E => both_lanes(self.dips[2]),
            0x800140..=0x80017F => {
                let r = ((a - 0x800140) / 2) as usize;
                let v = self.video.b.read(r);
                if self.cpsb_probe_reads.len() < 64 && !self.cpsb_probe_reads.iter().any(|p| p.0 == r) {
                    self.cpsb_probe_reads.push((r, v));
                }
                v
            }
            0x900000..=0x92FFFF => self.vram[((a - 0x900000) / 2) as usize],
            0xFF0000..=0xFFFFFF => {
                let i = (a & 0xFFFF) as usize;
                u16::from_be_bytes([self.ram[i], self.ram[i + 1]])
            }
            0xF00000..=0xF0FFFF if !self.qs_rom.is_empty() => 0xFF00 | u16::from(self.qs_rom[((a - 0xF00000) / 2) as usize % self.qs_rom.len()]),
            0xF18000..=0xF19FFF if !self.qram[0].is_empty() => 0xFF00 | u16::from(self.qram[0][((a - 0xF18000) / 2) as usize]),
            0xF1E000..=0xF1FFFF if !self.qram[1].is_empty() => 0xFF00 | u16::from(self.qram[1][((a - 0xF1E000) / 2) as usize]),
            // Extra player ports (not wired) and the EEPROM data out.
            0xF1C000..=0xF1C005 if !self.qram[0].is_empty() => 0xFFFF,
            _ => {
                if self.unmapped.len() < 256 {
                    self.unmapped.entry(a & !0xFF).or_insert((self.cur_pc, a)).0 = self.cur_pc;
                }
                0xFFFF
            }
        }
    }

    fn write_word(&mut self, addr: u32, v: u16, mask: u16) {
        let a = addr & 0xFF_FFFE;
        if let Some((lo, hi)) = self.watch {
            if (lo..hi).contains(&a) {
                if self.watch_hits.len() < 4096 {
                    self.watch_hits.push((self.cur_pc, a, v, mask));
                }
            }
        }
        let merge = |old: u16| (old & !mask) | (v & mask);
        if self.eeprom_port == Some(a) && mask & 0xFF != 0 {
            self.eeprom.set_pins(v & 0x80 != 0, v & 0x40 != 0, v & 1 != 0);
            return;
        }
        match a {
            0x800100..=0x80013F => {
                let r = ((a - 0x800100) / 2) as usize;
                self.video.a[r] = merge(self.video.a[r]);
                if r == video::a::PALETTE_BASE {
                    self.video.load_palette(&self.vram);
                }
            }
            0x800140..=0x80017F => {
                let r = ((a - 0x800140) / 2) as usize;
                let nv = merge(self.video.b.regs[r]);
                self.video.b.observe_write(r, nv);
            }
            0x800180..=0x800187 => {
                if mask & 0xFF != 0 {
                    self.latch[0] = v as u8;
                }
            }
            0x800188..=0x80018F => {
                if mask & 0xFF != 0 {
                    self.latch[1] = v as u8;
                }
            }
            0x900000..=0x92FFFF => {
                let i = ((a - 0x900000) / 2) as usize;
                self.vram[i] = merge(self.vram[i]);
            }
            0xF18000..=0xF19FFF if !self.qram[0].is_empty() && mask & 0xFF != 0 => {
                self.qram[0][((a - 0xF18000) / 2) as usize] = v as u8;
            }
            0xF1E000..=0xF1FFFF if !self.qram[1].is_empty() && mask & 0xFF != 0 => {
                self.qram[1][((a - 0xF1E000) / 2) as usize] = v as u8;
            }
            0xFF0000..=0xFFFFFF => {
                let i = (a & 0xFFFF) as usize;
                let old = u16::from_be_bytes([self.ram[i], self.ram[i + 1]]);
                let [h, l] = merge(old).to_be_bytes();
                self.ram[i] = h;
                self.ram[i + 1] = l;
            }
            _ => {}
        }
    }
}

impl m68k::Bus for MainBus {
    fn read8(&mut self, addr: u32) -> u8 {
        let w = self.read_word(addr);
        if addr & 1 == 0 { (w >> 8) as u8 } else { w as u8 }
    }
    fn read16(&mut self, addr: u32) -> u16 {
        self.read_word(addr)
    }
    fn write8(&mut self, addr: u32, val: u8) {
        if addr & 1 == 0 {
            self.write_word(addr, (val as u16) << 8, 0xFF00);
        } else {
            self.write_word(addr, val as u16, 0x00FF);
        }
    }
    fn write16(&mut self, addr: u32, val: u16) {
        self.write_word(addr, val, 0xFFFF);
    }
    fn int_ack(&mut self, _level: u8) -> Option<u8> {
        self.irq_acked = true;
        None
    }
}

/// The sound side: Z80 + YM2151 + MSM6295.
pub struct SoundBus {
    pub rom: Vec<u8>,
    pub ram: Vec<u8>,
    pub bank: u8,
    pub latch: [u8; 2],
    pub ym: Ym2151,
    pub oki: Msm6295,
}

impl z80::Bus for SoundBus {
    fn read(&mut self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7FFF => self.rom[addr as usize],
            0x8000..=0xBFFF => {
                let i = 0x8000 + self.bank as usize * 0x4000 + (addr as usize - 0x8000);
                self.rom.get(i % self.rom.len()).copied().unwrap_or(0xFF)
            }
            0xD000..=0xD7FF => self.ram[(addr - 0xD000) as usize],
            0xF001 => self.ym.read_status(),
            0xF002 => self.oki.read_status(),
            0xF008 => self.latch[0],
            0xF00A => self.latch[1],
            _ => 0xFF,
        }
    }
    fn write(&mut self, addr: u16, val: u8) {
        match addr {
            0xD000..=0xD7FF => self.ram[(addr - 0xD000) as usize] = val,
            0xF000 => self.ym.write(0, val),
            0xF001 => self.ym.write(1, val),
            0xF002 => self.oki.write(val),
            0xF004 => self.bank = val & 0x0F,
            0xF006 => self.oki.set_pin7(val & 1 != 0),
            _ => {}
        }
    }
    fn port_in(&mut self, _port: u16) -> u8 {
        0xFF
    }
    fn port_out(&mut self, _port: u16, _val: u8) {}
}

/// The QSound board's sound side: the decrypted Z80 program, banked
/// data ROM, and the DSP.
pub struct QsSide {
    /// Opcode and data views of the encrypted 0x0000-0x7FFF window.
    ops: Vec<u8>,
    data: Vec<u8>,
    /// The whole sound ROM (banked window 0x8000-0xBFFF reads it).
    rom: Vec<u8>,
    pub bank: u8,
    /// Data latch for the next DSP register write (high, low).
    latch: [u8; 2],
    pub dsp: QSound,
    /// Timer interrupt pending (held until the Z80 takes it).
    irq: bool,
}

impl QsSide {
    /// A sound side from opcode/data views of the 0x0000-0x7FFF window
    /// (equal when the program isn't enciphered), the whole sound ROM
    /// and the sample ROM.
    pub(crate) fn new(ops: Vec<u8>, data: Vec<u8>, rom: Vec<u8>, samples: Vec<u8>) -> Self {
        QsSide { ops, data, rom, bank: 0, latch: [0; 2], dsp: QSound::new(samples), irq: false }
    }

    pub(crate) fn save(&self, w: &mut aruan_snap::Writer) {
        w.u8(self.bank);
        w.bytes(&self.latch);
        w.bool(self.irq);
        self.dsp.save(w);
    }

    pub(crate) fn load(&mut self, r: &mut aruan_snap::Reader) -> aruan_snap::Result<()> {
        self.bank = r.u8()?;
        r.bytes_into(&mut self.latch)?;
        self.irq = r.bool()?;
        self.dsp.load(r)
    }

    pub(crate) fn raise_irq(&mut self) {
        self.irq = true;
    }

    pub(crate) fn irq(&self) -> bool {
        self.irq
    }
}

/// The Z80's view while it runs: its side plus the RAMs at 0xC000 and
/// 0xF000 (both shared with the 68000 on CPS-1; on CPS-2 only the
/// first is, the second is the Z80's own).
pub(crate) struct QsZ80Bus<'a> {
    pub(crate) q: &'a mut QsSide,
    pub(crate) shared: &'a mut [Vec<u8>; 2],
}

impl z80::Bus for QsZ80Bus<'_> {
    fn read(&mut self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7FFF => self.q.data[addr as usize],
            0x8000..=0xBFFF => {
                let i = 0x8000 + usize::from(self.q.bank & 0x0F) * 0x4000 + (addr as usize - 0x8000);
                self.q.rom.get(i).copied().unwrap_or(0xFF)
            }
            0xC000..=0xCFFF => self.shared[0][(addr - 0xC000) as usize],
            0xD007 => self.q.dsp.status(),
            0xF000..=0xFFFF => self.shared[1][(addr - 0xF000) as usize],
            _ => 0xFF,
        }
    }
    fn fetch(&mut self, addr: u16) -> u8 {
        if addr < 0x8000 { self.q.ops[addr as usize] } else { self.read(addr) }
    }
    fn write(&mut self, addr: u16, val: u8) {
        match addr {
            0xC000..=0xCFFF => self.shared[0][(addr - 0xC000) as usize] = val,
            0xD000 => self.q.latch[0] = val,
            0xD001 => self.q.latch[1] = val,
            0xD002 => self.q.dsp.write(val, u16::from_be_bytes(self.q.latch)),
            0xD003 => self.q.bank = val,
            0xF000..=0xFFFF => self.shared[1][(addr - 0xF000) as usize] = val,
            _ => {}
        }
    }
    fn port_in(&mut self, _port: u16) -> u8 {
        0xFF
    }
    fn port_out(&mut self, _port: u16, _val: u8) {}
    fn int_ack(&mut self) {
        self.q.irq = false;
    }
}

pub struct Cps1 {
    pub cpu: M68000,
    pub bus: MainBus,
    pub z80: Z80,
    pub sound: Option<SoundBus>,
    gfx: Vec<u8>,
    frame: Vec<u32>,
    frames: u64,
    /// Fractional CPU cycles carried between lines.
    cpu_debt: f64,
    z80_debt: f64,
    /// Sound ROMs, kept until `enable_sound`.
    sound_roms: Option<(Vec<u8>, Vec<u8>)>,
    /// Native-rate sound mixing state.
    ym_buf: Vec<(i32, i32)>,
    oki_buf: Vec<i32>,
    ym_frac: f64,
    oki_frac: f64,
    out_frac: f64,
    last_oki: i32,
    audio: Vec<i16>,
    /// Accumulated `Video::text_votes` (horizontal, vertical).
    text_votes: (u32, u32),
    /// QSound boards: the sound side (always running — the 68000 waits
    /// for the sound CPU at boot) and whether its audio is wanted.
    pub qsound: Option<QsSide>,
    qs_audio: bool,
    qs_irq_debt: f64,
    qs_buf: Vec<(i32, i32)>,
    qs_frac: f64,
    kabuki: Option<crate::kabuki::Key>,
    /// Debug: stop recording when the 68000 reaches this PC; the hit
    /// holds the previous instruction's PC and the registers then.
    pub break_at: Option<u32>,
    pub break_hit: Option<(u32, [u32; 8], [u32; 8])>,
    /// Stop at any of these PCs (records `break_hit` like `break_at`).
    pub break_set: Vec<u32>,
    /// Debug: the last PCs executed while `break_at` is armed.
    pub trail: std::collections::VecDeque<u32>,
}

impl Cps1Roms {
    /// Whether an encrypted program block still waits for its key.
    pub fn cipher_pending(&self) -> bool {
        self.encrypted.iter().any(|b| b.key.is_none())
    }

    /// The settled keys, block order — for callers caching them
    /// (`lowcipher::encode_key`). Empty unless every block is settled.
    pub fn cipher_keys(&self) -> Vec<[u8; 256]> {
        self.encrypted.iter().map(|b| b.key).collect::<Option<Vec<_>>>().unwrap_or_default()
    }

    /// Decrypt with cached keys (one per encrypted block); false, with
    /// nothing changed, on a count mismatch.
    pub fn set_cipher_keys(&mut self, keys: &[[u8; 256]]) -> bool {
        if keys.len() != self.encrypted.len() {
            return false;
        }
        for (b, k) in self.encrypted.iter_mut().zip(keys) {
            b.settle(&mut self.program, *k);
        }
        true
    }

    /// Recover the low-byte cipher keys from the blocks themselves.
    /// Structure alone can leave near-ties between candidate maps, so
    /// each is settled by booting a copy: a wrong key throws the 68000
    /// into an error exception (bus/address error, illegal instruction,
    /// CHK…) within a few hundred frames; the first that doesn't wins.
    /// Progress 0..=1 (search ~85 %, boot checks the rest); `progress`
    /// returning false cancels (false, nothing settled).
    pub fn recover_cipher(&mut self, progress: &dyn Fn(f32) -> bool) -> bool {
        let pending: Vec<usize> = (0..self.encrypted.len()).filter(|&i| self.encrypted[i].key.is_none()).collect();
        let span = 1.0 / pending.len().max(1) as f32;
        for (n, &bi) in pending.iter().enumerate() {
            let base = n as f32 * span;
            let cands = {
                let b = &self.encrypted[bi];
                match crate::lowcipher::candidates_with_progress(&b.cipher, 12, &|p| progress(base + p * 0.85 * span)) {
                    Some(c) => c,
                    None => return false,
                }
            };
            if cands.is_empty() {
                continue;
            }
            let mut chosen = 0;
            if cands.len() > 1 {
                for (k, inv) in cands.iter().enumerate() {
                    if !progress(base + (0.85 + 0.15 * k as f32 / cands.len() as f32) * span) {
                        return false;
                    }
                    let mut trial = self.clone();
                    trial.encrypted[bi].settle(&mut trial.program, *inv);
                    if Cps1::boots_cleanly(trial) {
                        chosen = k;
                        break;
                    }
                }
            }
            self.encrypted[bi].candidates = cands;
            let inv = self.encrypted[bi].candidates[chosen];
            self.encrypted[bi].settle(&mut self.program, inv);
        }
        progress(1.0);
        !self.cipher_pending()
    }
}

impl Cps1 {
    pub fn new(mut roms: Cps1Roms) -> Self {
        if roms.cipher_pending() {
            roms.recover_cipher(&|_| true);
        }
        Self::build(roms)
    }

    /// Runs `roms` headless for a while; false if the 68000 entered one
    /// of its error-exception handlers (vectors 2-8, line A/F 10-11).
    pub(crate) fn boots_cleanly(roms: Cps1Roms) -> bool {
        let p = &roms.program;
        let handlers: Vec<u32> = (2..=8).chain(10..=11).map(|v| u32::from_be_bytes([p[v * 4], p[v * 4 + 1], p[v * 4 + 2], p[v * 4 + 3]])).collect();
        let mut m = Self::build(roms);
        m.break_set = handlers;
        for _ in 0..650 {
            m.run_frame();
            if m.break_hit.is_some() {
                return false;
            }
        }
        true
    }

    fn build(roms: Cps1Roms) -> Self {
        let qsound = roms.is_qsound();
        let mut bus = MainBus {
            program: roms.program,
            ram: vec![0; 0x10000],
            vram: vec![0; 0x30000 / 2],
            video: Video::new(),
            inputs: Inputs::default(),
            // All switches off except DSW C bit 5 (active-low "demo
            // sounds"): measured on 18 sets, clearing it gives attract
            // audio in 12 and costs it only in Strider.
            dips: [0xFF, 0xFF, 0xDF],
            latch: [0; 2],
            irq_acked: false,
            cpsb_probe_reads: Vec::new(),
            watch: None,
            watch_hits: Vec::new(),
            cur_pc: 0,
            qram: if qsound { [vec![0; 0x1000], vec![0; 0x1000]] } else { [Vec::new(), Vec::new()] },
            qs_rom: if qsound { roms.z80.clone() } else { Vec::new() },
            eeprom: eeprom::Eeprom::default(),
            eeprom_port: None,
            unmapped: Default::default(),
        };
        // The EEPROM's port and organisation come from the program's own
        // access routine; QSound boards without a recognised routine
        // keep their usual port.
        match eeprom::find_eeprom(&bus.program) {
            Some((port, bits)) => {
                bus.eeprom = eeprom::Eeprom::new(bits);
                bus.eeprom_port = Some(port);
            }
            None if qsound => bus.eeprom_port = Some(0xF1C006),
            None => {}
        }
        bus.video.b.map.mul = video::find_multiplier(&bus.program);
        let products: Vec<usize> = bus.video.b.map.mul.map_or(vec![], |(_, _, hi, lo)| vec![hi, lo]);
        bus.video.b.map.id = video::find_id_check(&bus.program, &products);
        bus.video.b.map.prio = video::find_priority_masks(&bus.program);
        bus.video.set_regions(crate::rom::classify_gfx(&roms.gfx));
        let mut cpu = M68000::new();
        cpu.reset(&mut bus);
        let kabuki = if qsound { roms.kabuki.or_else(|| crate::kabuki::recover(&roms.z80)) } else { None };
        let qs = kabuki.map(|key| {
            let (ops, data) = key.decode(&roms.z80);
            QsSide::new(ops, data, roms.z80.clone(), roms.qsound.clone())
        });
        let sound_roms = (!qsound).then_some((roms.z80, roms.oki));
        Self {
            cpu,
            bus,
            z80: Z80::new(),
            sound: None,
            sound_roms,
            gfx: roms.gfx,
            frame: vec![0; video::WIDTH * video::HEIGHT],
            frames: 0,
            cpu_debt: 0.0,
            z80_debt: 0.0,
            ym_buf: Vec::new(),
            oki_buf: Vec::new(),
            ym_frac: 0.0,
            oki_frac: 0.0,
            out_frac: 0.0,
            last_oki: 0,
            audio: Vec::new(),
            text_votes: (0, 0),
            qsound: qs,
            qs_audio: false,
            qs_irq_debt: 0.0,
            qs_buf: Vec::new(),
            qs_frac: 0.0,
            kabuki,
            break_at: None,
            break_hit: None,
            trail: Default::default(),
            break_set: Vec::new(),
        }
    }

    /// Debug: the current picture with only the layers in `show`
    /// (bit n = layer n: 0 sprites, 1-3 scroll layers), from the live
    /// VRAM and registers.
    pub fn render_layers(&self, show: u8) -> Vec<u32> {
        let mut out = vec![0; video::WIDTH * video::HEIGHT];
        self.bus.video.render_with(&self.bus.vram, &self.gfx, &mut out, !show & 0x0F);
        out
    }

    /// Debug: a text report of the video state — CPS-A/CPS-B registers,
    /// what the board map learned, layer order/enables, priority masks,
    /// tile routing, and the sprite list.
    pub fn debug_report(&self) -> String {
        use std::fmt::Write as _;
        let v = &self.bus.video;
        let mut r = String::new();
        let _ = writeln!(r, "frame {} | 68000 pc {:06x} sr {:04x} | z80 pc {:04x}", self.frames, self.cpu.pc, self.cpu.sr, self.z80.pc);
        let _ = writeln!(r, "program crc {:08x}, gfx {} KiB, qsound {}", crc32fast::hash(&self.bus.program), self.gfx.len() >> 10, self.qsound.is_some());
        let _ = writeln!(r, "
CPS-A regs 00-1F: {:04x?}", &v.a);
        let _ = writeln!(r, "CPS-B regs 00-1F: {:04x?}", &v.b.regs);
        let _ = writeln!(r, "CPS-B map: {:?}", v.b.map);
        let _ = writeln!(r, "layer order bottom->top (0 spr, 1-3 scroll): {:?}", v.b.layer_order());
        let _ = writeln!(r, "scroll enabled: 1 {} 2 {} 3 {}", v.b.scroll_enabled(1), v.b.scroll_enabled(2), v.b.scroll_enabled(3));
        let _ = writeln!(r, "enable bits: {}", v.b.enable_report());
        let _ = writeln!(r, "priority masks g0-g3: {:04x?}", [0, 1, 2, 3].map(|g| v.b.priority_mask(g)));
        let _ = writeln!(r, "palette pages: {:02x}", v.b.palette_pages());
        let kinds = crate::rom::classify_gfx(&self.gfx);
        let line: String = kinds.iter().map(|k| match k {
            crate::rom::GfxKind::Tile8 => '8',
            crate::rom::GfxKind::Tile16 => 'B',
            crate::rom::GfxKind::Sprite16 => 'S',
            crate::rom::GfxKind::Tile32 => 'L',
            crate::rom::GfxKind::Unknown => '.',
        }).collect();
        let _ = writeln!(r, "gfx regions (64 KiB each): {line}");
        for layer in 0..4u8 {
            let routes: Vec<String> = (0..self.gfx.len().div_ceil(0x200000))
                .map(|g| format!("{g}->{:x?}", v.tile_addr(g * 0x200000, layer).map(|a| a >> 21)))
                .collect();
            let _ = writeln!(r, "layer {layer} bank routes: {}", routes.join(" "));
        }
        r += &v.route_votes_report();
        let _ = writeln!(r, "
sprites (x y code attr):");
        for (i, e) in v.obj_latch.chunks(4).enumerate().take_while(|(_, e)| e[3] & 0xFF00 != 0xFF00) {
            let _ = writeln!(r, "  {i:3}: {:3} {:3} {:04x} {:04x}", e[0] & 0x1FF, e[1] & 0x1FF, e[2], e[3]);
        }
        r
    }

    /// Settings storage to persist between runs: the board's EEPROM
    /// contents (QSound boards, Pang! 3); None without one. Byte
    /// organisation = one byte per address, word = two (big-endian).
    pub fn nvram(&self) -> Option<Vec<u8>> {
        self.bus.eeprom_port?;
        let wide = self.bus.eeprom.words.len() < 128;
        Some(self.bus.eeprom.words.iter().flat_map(|&w| if wide { w.to_be_bytes().to_vec() } else { vec![w as u8] }).collect())
    }

    /// Restore what `nvram` returned (ignored if the size differs).
    pub fn set_nvram(&mut self, data: &[u8]) {
        if self.bus.eeprom_port.is_none() {
            return;
        }
        let wide = self.bus.eeprom.words.len() < 128;
        let n = self.bus.eeprom.words.len();
        if wide && data.len() == n * 2 {
            for (w, b) in self.bus.eeprom.words.iter_mut().zip(data.chunks_exact(2)) {
                *w = u16::from_be_bytes([b[0], b[1]]);
            }
        } else if !wide && data.len() == n {
            for (w, &b) in self.bus.eeprom.words.iter_mut().zip(data) {
                *w = u16::from(b);
            }
        }
    }

    /// The QSound sound CPU's Kabuki key (recovered or supplied), so a
    /// frontend can cache it — recovery takes seconds.
    pub fn kabuki_key(&self) -> Option<crate::kabuki::Key> {
        self.kabuki
    }

    pub fn set_inputs(&mut self, i: Inputs) {
        self.bus.inputs = i;
    }

    pub fn refresh_rate(&self) -> f64 {
        FRAME_HZ
    }

    pub fn frame_count(&self) -> u64 {
        self.frames
    }

    /// Run one video frame (262 lines).
    pub fn run_frame(&mut self) {
        let cpu_line = CPU_HZ as f64 / FRAME_HZ / LINES as f64;
        let z80_line = Z80_HZ as f64 / FRAME_HZ / LINES as f64;
        for line in 0..LINES {
            if line == VBLANK_LINE {
                self.bus.video.latch_objects(&self.bus.vram);
                self.bus.video.render(&self.bus.vram, &self.gfx, &mut self.frame);
                self.cpu.set_irq(2);
            }
            // Main CPU.
            self.cpu_debt += cpu_line;
            while self.cpu_debt > 0.0 {
                if !self.break_set.is_empty() && self.break_hit.is_none() && self.break_set.contains(&self.cpu.pc) {
                    self.break_hit = Some((self.bus.cur_pc, self.cpu.d, self.cpu.a));
                }
                if let Some(b) = self.break_at {
                    if self.break_hit.is_none() {
                        if self.cpu.pc == b {
                            self.break_hit = Some((self.bus.cur_pc, self.cpu.d, self.cpu.a));
                        } else {
                            self.trail.push_back(self.cpu.pc);
                            if self.trail.len() > 64 {
                                self.trail.pop_front();
                            }
                        }
                    }
                }
                self.bus.cur_pc = self.cpu.pc;
                let c = self.cpu.step(&mut self.bus);
                self.cpu_debt -= c.max(1) as f64;
                if self.bus.irq_acked {
                    self.bus.irq_acked = false;
                    self.cpu.set_irq(0);
                }
            }
            // Sound CPU + chips, one line's worth.
            if let Some(snd) = self.sound.as_mut() {
                snd.latch = self.bus.latch;
                self.z80_debt += z80_line;
                while self.z80_debt > 0.0 {
                    self.z80.set_irq(snd.ym.irq());
                    let c = self.z80.step(snd);
                    self.z80_debt -= c.max(1) as f64;
                }
                Self::mix_line(snd, &mut self.ym_buf, &mut self.oki_buf, &mut self.ym_frac, &mut self.oki_frac, &mut self.out_frac, &mut self.last_oki, &mut self.audio);
            }
            if self.qsound.is_some() {
                self.qsound_line();
            }
        }
        self.frames += 1;
        // Scroll2 bank routes from the game's own tilemap.
        if self.frames % 15 == 0 {
            self.bus.video.vote_routes(&self.bus.vram, &self.gfx);
        }
                // Monitor orientation: sample the text layer twice a second
        // until there's enough evidence to decide.
        if self.frames % 30 == 0 && self.vertical().is_none() {
            let (h, v) = self.bus.video.text_votes(&self.bus.vram, &self.gfx);
            self.text_votes.0 += h;
            self.text_votes.1 += v;
        }
    }

    /// One scanline of the QSound side: the Z80 (with its 250 Hz
    /// timer interrupt) and, when audio is on, the DSP's output
    /// resampled to `AUDIO_HZ`.
    fn qsound_line(&mut self) {
        let Some(q) = self.qsound.as_mut() else { return };
        let line_s = 1.0 / FRAME_HZ / LINES as f64;
        let z80_line = QS_Z80_HZ as f64 * line_s;
        let irq_every = (QS_Z80_HZ / QS_IRQ_HZ) as f64;
        self.z80_debt += z80_line;
        let mut bus = QsZ80Bus { q, shared: &mut self.bus.qram };
        while self.z80_debt > 0.0 {
            self.z80.set_irq(bus.q.irq);
            let c = self.z80.step(&mut bus).max(1) as f64;
            self.z80_debt -= c;
            self.qs_irq_debt += c;
            if self.qs_irq_debt >= irq_every {
                self.qs_irq_debt -= irq_every;
                bus.q.irq = true;
            }
        }
        if !self.qs_audio {
            return;
        }
        self.qs_frac += q.dsp.sample_rate() as f64 * line_s;
        let n = self.qs_frac as usize;
        self.qs_frac -= n as f64;
        self.qs_buf.resize(n, (0, 0));
        q.dsp.generate(&mut self.qs_buf);
        self.out_frac += AUDIO_HZ as f64 * line_s;
        let k = self.out_frac as usize;
        self.out_frac -= k as f64;
        for i in 0..k {
            let (l, r) = if n == 0 { (0, 0) } else { self.qs_buf[i * n / k.max(1)] };
            self.audio.push(l.clamp(-32768, 32767) as i16);
            self.audio.push(r.clamp(-32768, 32767) as i16);
        }
    }

    /// Whether the game is drawn for a rotated (vertical) monitor —
    /// decided from which way its text lines run (`Video::text_votes`).
    /// `None` until enough text has been seen (usually a few seconds
    /// of attract mode; games with no 8×8 text never decide). Measured:
    /// vertical games 87-99% vertical votes, horizontal ones <=13%.
    /// The picture then needs a 90° counter-clockwise turn.
    pub fn vertical(&self) -> Option<bool> {
        let (h, v) = self.text_votes;
        (h + v >= 60).then_some(v * 2 > h + v)
    }

    #[allow(clippy::too_many_arguments)]
    fn mix_line(
        snd: &mut SoundBus,
        ym_buf: &mut Vec<(i32, i32)>,
        oki_buf: &mut Vec<i32>,
        ym_frac: &mut f64,
        oki_frac: &mut f64,
        out_frac: &mut f64,
        last_oki: &mut i32,
        audio: &mut Vec<i16>,
    ) {
        let line_s = 1.0 / FRAME_HZ / LINES as f64;
        *ym_frac += snd.ym.sample_rate() as f64 * line_s;
        let n = *ym_frac as usize;
        *ym_frac -= n as f64;
        ym_buf.resize(n, (0, 0));
        snd.ym.generate(ym_buf);
        *oki_frac += snd.oki.sample_rate() as f64 * line_s;
        let m = *oki_frac as usize;
        *oki_frac -= m as f64;
        oki_buf.resize(m, 0);
        snd.oki.generate(oki_buf);
        if let Some(&v) = oki_buf.last() {
            *last_oki = v;
        }
        // Resample the line to the host rate (nearest-sample; both
        // sources are band-limited by their own DACs anyway).
        *out_frac += AUDIO_HZ as f64 * line_s;
        let k = *out_frac as usize;
        *out_frac -= k as f64;
        for i in 0..k {
            let (l, r) = if n == 0 { (0, 0) } else { ym_buf[i * n / k.max(1)] };
            let o = if m == 0 { *last_oki } else { oki_buf[i * m / k.max(1)] };
            // FM and ADPCM each peak near full scale on their own
            // (measured: YM ~32K in 1941, OKI ~23K in Final Fight), so
            // they mix at equal weight, halved to leave headroom.
            audio.push(((l + o) >> 1).clamp(-32768, 32767) as i16);
            audio.push(((r + o) >> 1).clamp(-32768, 32767) as i16);
        }
    }

    /// Serialize the whole machine (CPUs, RAM, video, sound) into a
    /// self-describing blob. ROM contents aren't included; the header
    /// carries the program's CRC so a state only loads into the set
    /// it came from.
    pub fn save_state(&self) -> Vec<u8> {
        let mut w = aruan_snap::Writer::new();
        w.buf.extend_from_slice(STATE_MAGIC);
        w.u32(STATE_VERSION);
        w.u32(crc32fast::hash(&self.bus.program));
        self.cpu.save(&mut w);
        w.bytes(&self.bus.ram);
        w.u16s(&self.bus.vram);
        self.bus.video.save(&mut w);
        w.bytes(&self.bus.dips);
        w.bytes(&self.bus.latch);
        w.bool(self.bus.irq_acked);
        self.z80.save(&mut w);
        w.bool(self.sound.is_some());
        if let Some(snd) = &self.sound {
            w.bytes(&snd.ram);
            w.u8(snd.bank);
            w.bytes(&snd.latch);
            snd.ym.save(&mut w);
            snd.oki.save(&mut w);
        }
        w.bool(self.qsound.is_some());
        if let Some(q) = &self.qsound {
            w.bytes(&self.bus.qram[0]);
            w.bytes(&self.bus.qram[1]);
            self.bus.eeprom.save(&mut w);
            w.u8(q.bank);
            w.bytes(&q.latch);
            w.bool(q.irq);
            q.dsp.save(&mut w);
            w.f64(self.qs_irq_debt);
            w.f64(self.qs_frac);
        }
        w.u64(self.frames);
        w.f64(self.cpu_debt);
        w.f64(self.z80_debt);
        w.f64(self.ym_frac);
        w.f64(self.oki_frac);
        w.f64(self.out_frac);
        w.i32(self.last_oki);
        // Trailing, optional: the EEPROM of boards without QSound
        // (Pang! 3) — older states simply end here.
        if self.qsound.is_none() && self.bus.eeprom_port.is_some() {
            self.bus.eeprom.save(&mut w);
        }
        w.u32s(&self.frame);
        w.buf
    }

    /// Restore a `save_state` blob. On error the machine may be
    /// partially overwritten — callers keep their own copy (or
    /// re-save first) if they need to roll back.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() < STATE_MAGIC.len() || &data[..STATE_MAGIC.len()] != STATE_MAGIC {
            return Err("not a CPS-1 savestate".into());
        }
        let mut r = aruan_snap::Reader::new(&data[STATE_MAGIC.len()..]);
        let version = r.u32()?;
        if !(3..=STATE_VERSION).contains(&version) {
            return Err("savestate from an incompatible version".into());
        }
        if r.u32()? != crc32fast::hash(&self.bus.program) {
            return Err("savestate belongs to a different game".into());
        }
        self.cpu.load(&mut r)?;
        r.bytes_into(&mut self.bus.ram)?;
        r.u16s_into(&mut self.bus.vram)?;
        self.bus.video.load(&mut r)?;
        r.bytes_into(&mut self.bus.dips)?;
        r.bytes_into(&mut self.bus.latch)?;
        self.bus.irq_acked = r.bool()?;
        self.z80.load(&mut r)?;
        if r.bool()? {
            self.enable_sound();
            let snd = self.sound.as_mut().ok_or("savestate has sound, this set has none")?;
            r.bytes_into(&mut snd.ram)?;
            snd.bank = r.u8()?;
            r.bytes_into(&mut snd.latch)?;
            snd.ym.load(&mut r)?;
            snd.oki.load(&mut r)?;
        }
        if r.bool()? {
            let q = self.qsound.as_mut().ok_or("savestate has QSound, this set has none")?;
            r.bytes_into(&mut self.bus.qram[0])?;
            r.bytes_into(&mut self.bus.qram[1])?;
            self.bus.eeprom.load(&mut r)?;
            q.bank = r.u8()?;
            r.bytes_into(&mut q.latch)?;
            q.irq = r.bool()?;
            q.dsp.load(&mut r)?;
            self.qs_irq_debt = r.f64()?;
            self.qs_frac = r.f64()?;
        }
        self.frames = r.u64()?;
        self.cpu_debt = r.f64()?;
        self.z80_debt = r.f64()?;
        self.ym_frac = r.f64()?;
        self.oki_frac = r.f64()?;
        self.out_frac = r.f64()?;
        self.last_oki = r.i32()?;
        if self.qsound.is_none() && self.bus.eeprom_port.is_some() && (version >= 4 || r.remaining() > 0) {
            self.bus.eeprom.load(&mut r)?;
        }
        self.audio.clear();
        if version >= 4 {
            let frame = r.u32s()?;
            if frame.len() != self.frame.len() {
                return Err("savestate size mismatch".into());
            }
            self.frame = frame;
        } else {
            // Older states carry no picture: redraw from the restored VRAM.
            self.bus.video.render(&self.bus.vram, &self.gfx, &mut self.frame);
        }
        Ok(())
    }

    /// Interleaved stereo i16 at `AUDIO_HZ` produced since the last call.
    pub fn take_audio(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.audio)
    }

    /// The last rendered frame (`video::WIDTH`×`video::HEIGHT`,
    /// 0x00RRGGBB).
    pub fn framebuffer(&self) -> &[u32] {
        &self.frame
    }

    /// Assembled graphics ROM (debug views).
    pub fn gfx(&self) -> &[u8] {
        &self.gfx
    }

    /// Start the sound side (Z80 + YM2151 + MSM6295). QSound boards
    /// have no OKI/YM side; they stay silent for now.
    pub fn enable_sound(&mut self) {
        self.qs_audio = self.qsound.is_some();
        if let Some((z80, oki)) = self.sound_roms.take() {
            self.sound = Some(SoundBus {
                rom: z80,
                ram: vec![0; 0x800],
                bank: 0,
                latch: [0; 2],
                ym: Ym2151::new(Z80_HZ),
                oki: Msm6295::new(oki, 1_000_000, true),
            });
            self.z80.reset();
        }
    }
}
