//! The CPS-2 board: a 68000 whose instruction fetches are deciphered
//! (`cps2crypt`), the CPS-1 video chips (CPS-A/CPS-B scroll layers and
//! palette — `cps1::video`), separate object RAM for sprites, and the
//! QSound sound side with an unencrypted Z80.
//!
//! Work in progress: the memory map below is being established from
//! what the games' own code reads and writes (`unmapped` records the
//! rest).

use std::collections::BTreeMap;

use crate::cps1::video::{self, Video};
use crate::cps1::eeprom::Eeprom;
use crate::cps1::{QsSide, QsZ80Bus};

/// Player / system inputs, active high (the board inverts them).
#[derive(Clone, Copy, Default, Debug)]
pub struct Inputs {
    /// bit 0 right, 1 left, 2 down, 3 up, 4..9 buttons 1..6.
    pub p1: u16,
    pub p2: u16,
    /// bit 0 coin 1, 1 coin 2, 2 service, 4 start 1, 5 start 2.
    pub system: u8,
}
use crate::cps2rom::Cps2Roms;
use crate::m68k::{self, M68000};
use crate::z80::Z80;

const CPU_HZ: u32 = 11_800_000;
const LINES: u32 = 262;
const VBLANK_LINE: u32 = 240;
const FRAME_HZ: f64 = 59.637;
const QS_Z80_HZ: u32 = 8_000_000;
const QS_IRQ_HZ: u32 = 250;

const STATE_MAGIC: &[u8; 8] = b"ACPS2ST\0";
/// Version 3 appends the presented frame (a load shows exactly what
/// was on screen); older states re-render instead.
const STATE_VERSION: u32 = 3;

/// An access outside the mapped space: first PC, count.
#[derive(Clone, Copy, Debug, Default)]
pub struct Unmapped {
    pub pc: u32,
    pub reads: u32,
    pub writes: u32,
    pub last_write: u16,
}

pub struct Bus2 {
    pub program: Vec<u8>,
    pub opcodes: Vec<u8>,
    pub ram: Vec<u8>,
    /// Graphics RAM 0x900000-0x92FFFF.
    pub vram: Vec<u16>,
    /// The two object RAM banks, 0x2000 bytes each. The 68000's window
    /// (0x700000-0x70FFFF, games use 0x708000) reaches bank `obj_bank`,
    /// selected by 0x8040E0 bit 0; the object chip shows the other one.
    pub objram: [Vec<u16>; 2],
    pub obj_bank: usize,
    /// CPS-2 object/output registers 0x400000-0x40000F.
    pub oregs: [u16; 8],
    pub video: Video,
    pub inputs: Inputs,
    /// 0: RAM shared with the Z80 (68000 0x618000-0x619FFF odd bytes,
    /// Z80 0xC000-0xCFFF); 1: the Z80's own RAM at 0xF000.
    pub qram: [Vec<u8>; 2],
    /// 64 × 16 serial EEPROM: pins at 0x804040 (bit 14 chip select,
    /// 13 clock, 12 data in — read off the games' own bit-bang
    /// routine), data out on bit 0 of 0x804020.
    pub eeprom: Eeprom,
    /// Last value written to the output port 0x804040.
    pub out_port: u16,
    irq_acked: bool,
    pub cur_pc: u32,
    pub unmapped: BTreeMap<u32, Unmapped>,
    pub watch: Option<(u32, u32)>,
    pub watch_hits: Vec<(u32, u32, u16, u16)>,
    /// Raster counters (CPS-B registers 7-9): reloaded from the game's
    /// last write at the top of each frame, counted down once per
    /// scanline; the line where one is zero raises interrupt level 4.
    /// The games read the fired counter back (HSF2's handler checks for
    /// -3..0) and rewrite scroll registers mid-frame.
    pub raster: [i32; 3],
    /// What the game last wrote to each counter: reloaded every frame.
    pub raster_reload: [u16; 3],
    raster_irq: bool,
    /// Pending interrupt levels (bit n = level n): VBLANK 2, raster 4.
    pub irq_pending: u8,
    /// Current scanline (debug / raster logging).
    pub line: u32,
    /// Debug: when set, (line, address, value) of every CPS-A/CPS-B
    /// register write.
    pub reg_log: Option<Vec<(u32, u32, u16)>>,
    /// Debug: raw active-low value for the system port 0x804020 (bit 0
    /// still reads the EEPROM).
    pub sys_override: Option<u16>,
}

/// The CPS-A/CPS-B registers answer at 0x800100-0x80017F and again at
/// 0x804100-0x80417F (D&D Tower of Doom, Marvel Super Heroes … use the
/// second window).
fn cps_window(a: u32) -> u32 {
    if (0x804100..0x804180).contains(&a) { a - 0x4000 } else { a }
}

impl Bus2 {
    /// Advance the raster counters to `line`; true if one fires there.
    /// Counters reload at the top of every frame, so a value is the line
    /// its interrupt fires on (HSF2: 0x94 → line 148, where the Dee Jay
    /// stage's sand strip switches to the floor's scroll; 0x106 = 262
    /// never fires). Without it the strip showed its blank rows: a black
    /// band under the sand and a black box behind the dancers' feet.
    /// 0 = off (HSF2 leaves counter 1 at 0; firing it at line 0 every
    /// frame threw MSH, X-Men COTA … into their level-4 code — black
    /// backgrounds, Eco Fighters rebooted).
    pub fn raster_line(&mut self, line: u32) -> bool {
        self.line = line;
        if line == 0 {
            for (c, &r) in self.raster.iter_mut().zip(&self.raster_reload) {
                *c = if r == 0 { i32::MIN } else { i32::from(r) };
            }
        }
        let mut fired = false;
        for c in self.raster.iter_mut() {
            fired |= *c == 0;
            if *c > -64 && *c != i32::MIN {
                *c -= 1;
            }
        }
        fired
    }

    fn note(&mut self, a: u32, write: Option<u16>) {
        if self.unmapped.len() >= 512 && !self.unmapped.contains_key(&a) {
            return;
        }
        let e = self.unmapped.entry(a).or_insert(Unmapped { pc: self.cur_pc, ..Default::default() });
        match write {
            Some(v) => {
                e.writes += 1;
                e.last_write = v;
            }
            None => e.reads += 1,
        }
    }

    fn read_word(&mut self, addr: u32) -> u16 {
        let a = cps_window(addr & 0xFF_FFFE);
        match a {
            0x000000..=0x3FFFFF if (a as usize) + 1 < self.program.len() => u16::from_be_bytes([self.program[a as usize], self.program[a as usize + 1]]),
            0x400000..=0x40000F => self.oregs[((a - 0x400000) / 2) as usize],
            0x618000..=0x619FFF => 0xFF00 | u16::from(self.qram[0][((a - 0x618000) / 2) as usize]),
            0x700000..=0x70FFFF => self.objram[self.obj_bank][((a & 0x1FFF) / 2) as usize],
            0x800100..=0x80013F => self.video.a[((a - 0x800100) / 2) as usize],
            0x80014E..=0x800153 => self.raster[((a - 0x80014E) / 2) as usize] as u16,
            0x800140..=0x80017F => self.video.b.read(((a - 0x800140) / 2) as usize),
            0x900000..=0x92FFFF => self.vram[((a - 0x900000) / 2) as usize],
            0xFF0000..=0xFFFFFF => {
                let i = (a & 0xFFFF) as usize;
                u16::from_be_bytes([self.ram[i], self.ram[i + 1]])
            }
            // Read off the games' input routine (SFA 0x161C-0x1680):
            // 0x804000 low byte P1, high byte P2 — stick in bits 0-3,
            // buttons 1-3 in bits 4-6; 0x804010 low byte P1 buttons
            // 4-6 (bits 0-2) and P2 buttons 4-5 (bits 4-5); P2 button 6
            // is bit 14 of 0x804020.
            0x804000 => {
                let (p1, p2) = (self.inputs.p1, self.inputs.p2);
                !(((p2 & 0x7F) << 8) | (p1 & 0x7F))
            }
            0x804010 => {
                let (p1, p2) = (self.inputs.p1, self.inputs.p2);
                !(((p1 >> 7) & 7) | ((p2 >> 7) & 3) << 4)
            }
            // System port (active low), found by pulsing each bit in
            // SFA's attract mode: bit 1 test, 2 service, 8/9 start 1/2,
            // 12/13 coin 1/2, 14 P2 button 6; bit 0 the EEPROM's output.
            0x804020 => {
                let s = self.inputs.system;
                let bit = |on: bool, b: u32| u16::from(on) << b;
                let active = bit(s & 0x04 != 0, 2)
                    | bit(s & 0x10 != 0, 8)
                    | bit(s & 0x20 != 0, 9)
                    | bit(s & 0x01 != 0, 12)
                    | bit(s & 0x02 != 0, 13)
                    | bit(self.inputs.p2 >> 9 & 1 != 0, 14);
                let v = self.sys_override.unwrap_or(!active);
                v & 0xFFFE | self.eeprom.dout as u16
            }
            _ => {
                self.note(a, None);
                0xFFFF
            }
        }
    }

    fn write_word(&mut self, addr: u32, v: u16, mask: u16) {
        let a = cps_window(addr & 0xFF_FFFE);
        if let Some((lo, hi)) = self.watch {
            if (lo..hi).contains(&a) && self.watch_hits.len() < 4096 {
                self.watch_hits.push((self.cur_pc, a, v, mask));
            }
        }
        let merge = |old: u16| (old & !mask) | (v & mask);
        if (0x800100..0x800180).contains(&a) {
            let line = self.line;
            if let Some(l) = self.reg_log.as_mut() {
                l.push((line, a, v));
            }
        }
        match a {
            0x400000..=0x40000F => {
                let r = ((a - 0x400000) / 2) as usize;
                self.oregs[r] = merge(self.oregs[r]);
            }
            0x618000..=0x619FFF if mask & 0xFF != 0 => self.qram[0][((a - 0x618000) / 2) as usize] = v as u8,
            0x700000..=0x70FFFF => {
                let i = ((a & 0x1FFF) / 2) as usize;
                let b = self.obj_bank;
                self.objram[b][i] = merge(self.objram[b][i]);
            }
            0x8040E0 => {
                self.note(a, Some(v));
                self.obj_bank = (merge(self.obj_bank as u16) & 1) as usize;
            }
            0x800100..=0x80013F => {
                let r = ((a - 0x800100) / 2) as usize;
                self.video.a[r] = merge(self.video.a[r]);
                if r == video::a::PALETTE_BASE {
                    self.video.load_palette(&self.vram);
                }
            }
            0x80014E..=0x800153 => {
                let r = ((a - 0x80014E) / 2) as usize;
                self.raster_reload[r] = merge(self.raster_reload[r]) & 0x1FF;
                // The value names a line of the frame; 0 = off.
                self.raster[r] = if self.raster_reload[r] == 0 { i32::MIN } else { i32::from(self.raster_reload[r]) - self.line as i32 };
            }
            0x800140..=0x80017F => {
                let r = ((a - 0x800140) / 2) as usize;
                let nv = merge(self.video.b.regs[r]);
                self.video.b.observe_write(r, nv);
            }
            0x900000..=0x92FFFF => {
                let i = ((a - 0x900000) / 2) as usize;
                self.vram[i] = merge(self.vram[i]);
            }
            0x804040 => {
                self.note(a, Some(v));
                self.out_port = merge(self.out_port);
                let o = self.out_port;
                self.eeprom.set_pins(o & 0x4000 != 0, o & 0x2000 != 0, o & 0x1000 != 0);
            }
            0xFF0000..=0xFFFFFF => {
                let i = (a & 0xFFFF) as usize;
                let old = u16::from_be_bytes([self.ram[i], self.ram[i + 1]]);
                let [h, l] = merge(old).to_be_bytes();
                self.ram[i] = h;
                self.ram[i + 1] = l;
            }
            _ => self.note(a, Some(v)),
        }
    }
}

impl m68k::Bus for Bus2 {
    fn read8(&mut self, addr: u32) -> u8 {
        let w = self.read_word(addr);
        if addr & 1 == 0 { (w >> 8) as u8 } else { w as u8 }
    }
    fn read16(&mut self, addr: u32) -> u16 {
        self.read_word(addr)
    }
    fn fetch16(&mut self, addr: u32) -> u16 {
        let i = (addr & 0xFF_FFFE) as usize;
        if i + 1 < self.opcodes.len() { u16::from_be_bytes([self.opcodes[i], self.opcodes[i + 1]]) } else { self.read_word(addr) }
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
    fn int_ack(&mut self, level: u8) -> Option<u8> {
        self.irq_pending &= !(1 << level);
        self.irq_acked = true;
        None
    }
}

pub struct Cps2 {
    pub cpu: M68000,
    pub bus: Bus2,
    pub z80: Z80,
    pub qsound: QsSide,
    gfx: Vec<u8>,
    frame: Vec<u32>,
    frames: u64,
    cpu_debt: f64,
    z80_debt: f64,
    qs_irq_debt: f64,
    z80_was_running: bool,
    /// Accumulated `Video::text_votes` (horizontal, vertical).
    text_votes: (u32, u32),
    /// Sound output (`enable_sound`): DSP samples resampled to
    /// `cps1::AUDIO_HZ`, interleaved stereo.
    sound_on: bool,
    qs_buf: Vec<(i32, i32)>,
    qs_frac: f64,
    out_frac: f64,
    audio: Vec<i16>,
    pub log: Vec<String>,
    /// Debug: when set, every executed PC is appended.
    pub trace: Option<Vec<u32>>,
}

impl Cps2 {
    pub fn new(roms: Cps2Roms) -> Self {
        let mut bus = Bus2 {
            program: roms.program,
            opcodes: roms.opcodes,
            ram: vec![0; 0x10000],
            vram: vec![0; 0x30000 / 2],
            objram: [vec![0; 0x1000], vec![0; 0x1000]],
            obj_bank: 0,
            oregs: [0; 8],
            video: Video::new(),
            inputs: Inputs::default(),
            qram: [vec![0; 0x1000], vec![0; 0x1000]],
            eeprom: Eeprom::new(6),
            out_port: 0,
            irq_acked: false,
            cur_pc: 0,
            unmapped: BTreeMap::new(),
            watch: None,
            watch_hits: Vec::new(),
            sys_override: None,
            raster: [0; 3],
            raster_reload: [0; 3],
            raster_irq: false,
            irq_pending: 0,
            line: 0,
            reg_log: None,
        };
        bus.video.cps2_scroll_base = Some(0x800000);
        // The CPS-2 CPS-B is one fixed chip: factors in registers 0 / 1,
        // product low / high in 2 / 3 (Armored Warriors' text writer
        // multiplies through 0x804140-0x804144).
        bus.video.b.map.mul = Some((0, 1, 3, 2));
        // No CPS-1 sprites: CPS-2 objects live in object RAM.
        bus.video.obj_latch.fill(0xFF00);
        let mut cpu = M68000::new();
        cpu.reset(&mut bus);
        let window = roms.z80[..0x8000.min(roms.z80.len())].to_vec();
        let qsound = QsSide::new(window.clone(), window, roms.z80.clone(), roms.qsound);
        Self {
            cpu,
            bus,
            z80: Z80::new(),
            qsound,
            gfx: roms.gfx,
            frame: vec![0; video::WIDTH * video::HEIGHT],
            frames: 0,
            cpu_debt: 0.0,
            z80_debt: 0.0,
            qs_irq_debt: 0.0,
            z80_was_running: false,
            text_votes: (0, 0),
            sound_on: false,
            qs_buf: Vec::new(),
            qs_frac: 0.0,
            out_frac: 0.0,
            audio: Vec::new(),
            log: roms.log,
            trace: None,
        }
    }

    /// Start producing audio (`take_audio`); off by default so headless
    /// runs don't accumulate it.
    pub fn enable_sound(&mut self) {
        self.sound_on = true;
    }

    /// Interleaved stereo at `cps1::AUDIO_HZ` since the last call.
    pub fn take_audio(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.audio)
    }

    pub fn refresh_rate(&self) -> f64 {
        FRAME_HZ
    }

    /// The EEPROM contents (settings, high scores): 64 big-endian words.
    pub fn nvram(&self) -> Vec<u8> {
        self.bus.eeprom.words.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    /// Restore what `nvram` returned (ignored if the size differs).
    pub fn set_nvram(&mut self, data: &[u8]) {
        if data.len() == self.bus.eeprom.words.len() * 2 {
            for (w, b) in self.bus.eeprom.words.iter_mut().zip(data.chunks_exact(2)) {
                *w = u16::from_be_bytes([b[0], b[1]]);
            }
        }
    }

    pub fn save_state(&self) -> Vec<u8> {
        let mut w = aruan_snap::Writer::new();
        w.buf.extend_from_slice(STATE_MAGIC);
        w.u32(STATE_VERSION);
        w.u32(crc32fast::hash(&self.bus.program));
        self.cpu.save(&mut w);
        w.bytes(&self.bus.ram);
        w.u16s(&self.bus.vram);
        w.u16s(&self.bus.objram[0]);
        w.u16s(&self.bus.objram[1]);
        w.u8(self.bus.obj_bank as u8);
        w.u16s(&self.bus.oregs);
        w.u16(self.bus.out_port);
        self.bus.video.save(&mut w);
        w.bytes(&self.bus.qram[0]);
        w.bytes(&self.bus.qram[1]);
        self.bus.eeprom.save(&mut w);
        w.bool(self.bus.irq_acked);
        self.z80.save(&mut w);
        self.qsound.save(&mut w);
        w.u64(self.frames);
        w.f64(self.cpu_debt);
        w.f64(self.z80_debt);
        w.f64(self.qs_irq_debt);
        w.bool(self.z80_was_running);
        for c in self.bus.raster {
            w.i32(c);
        }
        w.u16s(&self.bus.raster_reload);
        w.u8(self.bus.irq_pending);
        w.u32s(&self.frame);
        w.buf
    }

    /// Restore a `save_state` blob (the machine may be partly
    /// overwritten on error).
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() < STATE_MAGIC.len() || &data[..STATE_MAGIC.len()] != STATE_MAGIC {
            return Err("not a CPS-2 savestate".into());
        }
        let mut r = aruan_snap::Reader::new(&data[STATE_MAGIC.len()..]);
        // Version 1 (before raster interrupts) lacks the trailing
        // raster counters and pending levels.
        let version = r.u32()?;
        if !(1..=STATE_VERSION).contains(&version) {
            return Err("savestate from an incompatible version".into());
        }
        if r.u32()? != crc32fast::hash(&self.bus.program) {
            return Err("savestate belongs to a different game".into());
        }
        self.cpu.load(&mut r)?;
        r.bytes_into(&mut self.bus.ram)?;
        r.u16s_into(&mut self.bus.vram)?;
        r.u16s_into(&mut self.bus.objram[0])?;
        r.u16s_into(&mut self.bus.objram[1])?;
        self.bus.obj_bank = r.u8()? as usize & 1;
        r.u16s_into(&mut self.bus.oregs)?;
        self.bus.out_port = r.u16()?;
        self.bus.video.load(&mut r)?;
        r.bytes_into(&mut self.bus.qram[0])?;
        r.bytes_into(&mut self.bus.qram[1])?;
        self.bus.eeprom.load(&mut r)?;
        self.bus.irq_acked = r.bool()?;
        self.z80.load(&mut r)?;
        self.qsound.load(&mut r)?;
        self.frames = r.u64()?;
        self.cpu_debt = r.f64()?;
        self.z80_debt = r.f64()?;
        self.qs_irq_debt = r.f64()?;
        self.z80_was_running = r.bool()?;
        self.bus.raster = [0; 3];
        self.bus.irq_pending = 0;
        if version >= 2 {
            for c in self.bus.raster.iter_mut() {
                *c = r.i32()?;
            }
            r.u16s_into(&mut self.bus.raster_reload)?;
            self.bus.irq_pending = r.u8()?;
        } else {
            // Version 1 kept the counters' last writes in the CPS-B
            // register file.
            for k in 0..3 {
                let v = self.bus.video.b.regs[7 + k];
                self.bus.raster_reload[k] = if v == 0xFFFF { 0 } else { v & 0x1FF };
            }
        }
        self.audio.clear();
        self.latch_objects();
        if version >= 3 {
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

    pub fn set_inputs(&mut self, i: Inputs) {
        self.bus.inputs = i;
    }

    pub fn frame_count(&self) -> u64 {
        self.frames
    }

    pub fn framebuffer(&self) -> &[u32] {
        &self.frame
    }

    pub fn gfx(&self) -> &[u8] {
        &self.gfx
    }

    pub fn render_layers(&self, show: u8) -> Vec<u32> {
        let mut out = vec![0; video::WIDTH * video::HEIGHT];
        self.bus.video.render_with(&self.bus.vram, &self.gfx, &mut out, !show & 0x0F);
        out
    }

    pub fn run_frame(&mut self) {
        let cpu_line = CPU_HZ as f64 / FRAME_HZ / LINES as f64;
        let mut lines: Vec<[u16; 6]> = Vec::with_capacity(video::HEIGHT);
        for line in 0..LINES {
            self.bus.line = line;
            if self.bus.raster_line(line) {
                self.bus.raster_irq = true;
            }
            if self.bus.raster_irq {
                self.bus.raster_irq = false;
                self.bus.irq_pending |= 1 << 4;
            }
            // Scroll registers as this visible line sees them.
            if (16..16 + video::HEIGHT as u32).contains(&line) {
                let mut l = [0u16; 6];
                l.copy_from_slice(&self.bus.video.a[video::a::SCROLL1_X..video::a::SCROLL1_X + 6]);
                lines.push(l);
            }
            if line == VBLANK_LINE {
                self.bus.video.line_scroll = std::mem::take(&mut lines);
                self.latch_objects();
                self.bus.video.render(&self.bus.vram, &self.gfx, &mut self.frame);
                self.bus.irq_pending |= 1 << 2;
            }
            self.cpu_debt += cpu_line;
            while self.cpu_debt > 0.0 {
                let p = self.bus.irq_pending;
                self.cpu.set_irq(if p == 0 { 0 } else { 7 - p.leading_zeros() as u8 });
                self.bus.cur_pc = self.cpu.pc;
                if let Some(t) = self.trace.as_mut() {
                    t.push(self.cpu.pc);
                }
                let c = self.cpu.step(&mut self.bus);
                self.cpu_debt -= c.max(1) as f64;
                self.bus.irq_acked = false;
            }
            self.sound_line();
        }
        self.frames += 1;
        if self.frames % 30 == 0 && self.vertical().is_none() {
            let (h, v) = self.bus.video.text_votes(&self.bus.vram, &self.gfx);
            self.text_votes.0 += h;
            self.text_votes.1 += v;
        }
    }

    /// Whether the game is drawn for a rotated (vertical) monitor, from
    /// which way its text runs (as on CPS-1); `None` until decided.
    pub fn vertical(&self) -> Option<bool> {
        let (h, v) = self.text_votes;
        (h + v >= 60).then_some(v * 2 > h + v)
    }

    /// Diagnostics for debug dumps.
    pub fn debug_report(&self) -> String {
        use std::fmt::Write;
        let v = &self.bus.video;
        let mut r = String::new();
        let _ = writeln!(r, "CPS-2 | frame {} | 68000 pc {:06x} sr {:04x} | z80 pc {:04x}", self.frames, self.cpu.pc, self.cpu.sr, self.z80.pc);
        let _ = writeln!(r, "program crc {:08x}, gfx {} KiB", crc32fast::hash(&self.bus.program), self.gfx.len() / 1024);
        for l in &self.log {
            let _ = writeln!(r, "loader: {l}");
        }
        let _ = writeln!(r, "CPS-A regs: {:04x?}", &v.a[..0x12]);
        let _ = writeln!(r, "CPS-B regs: {:04x?}", v.b.regs);
        let _ = writeln!(r, "CPS-B map: {:?}", v.b.map);
        let _ = writeln!(r, "layer order bottom->top: {:?}; enable {}", v.b.layer_order(), v.b.enable_report());
        let _ = writeln!(r, "object regs 0x400000: {:04x?}; bank {}; out port {:04x}", self.bus.oregs, self.bus.obj_bank, self.bus.out_port);
        let objs = v.cps2_objs.as_deref().unwrap_or(&[]);
        let _ = writeln!(r, "objects ({}):", objs.len());
        for (i, e) in objs.iter().enumerate().take(256) {
            let _ = writeln!(r, "  {i:3}: {:04x} {:04x} {:04x} {:04x}", e[0], e[1], e[2], e[3]);
        }
        for (a, u) in &self.bus.unmapped {
            let _ = writeln!(r, "unmapped {a:06x}: pc {:06x} r {} w {} last {:04x}", u.pc, u.reads, u.writes, u.last_write);
        }
        r
    }

    /// The displayed bank's list up to its end marker (word 1 bit 15),
    /// and the object origin.
    fn latch_objects(&mut self) {
        let shown = &self.bus.objram[self.bus.obj_bank ^ 1];
        let list: Vec<[u16; 4]> = shown.chunks_exact(4).take_while(|e| e[1] & 0x8000 == 0).map(|e| [e[0], e[1], e[2], e[3]]).collect();
        self.bus.video.cps2_objs = Some(list);
        self.bus.video.cps2_origin = (self.bus.oregs[4] as i32, self.bus.oregs[5] as i32);
        self.bus.video.cps2_pri = self.bus.oregs[2];
    }

    /// One scanline of the Z80 with its 250 Hz timer interrupt. The
    /// 68000 holds the Z80 in reset until it sets bit 3 of the output
    /// port 0x804040 (1944 does so right before polling the Z80's
    /// ready flag, which the Z80 writes first thing after reset — run
    /// from power-on, the flag was wiped by the 68000's RAM test).
    fn sound_line(&mut self) {
        let running = self.bus.out_port & 0x0008 != 0;
        if running && !self.z80_was_running {
            self.z80 = Z80::new();
            self.z80_debt = 0.0;
        }
        self.z80_was_running = running;
        let line_s = 1.0 / FRAME_HZ / LINES as f64;
        if running {
            let irq_every = (QS_Z80_HZ / QS_IRQ_HZ) as f64;
            self.z80_debt += QS_Z80_HZ as f64 * line_s;
            let mut bus = QsZ80Bus { q: &mut self.qsound, shared: &mut self.bus.qram };
            while self.z80_debt > 0.0 {
                self.z80.set_irq(bus.q.irq());
                let c = self.z80.step(&mut bus).max(1) as f64;
                self.z80_debt -= c;
                self.qs_irq_debt += c;
                if self.qs_irq_debt >= irq_every {
                    self.qs_irq_debt -= irq_every;
                    bus.q.raise_irq();
                }
            }
        }
        if !self.sound_on {
            return;
        }
        let q = &mut self.qsound;
        self.qs_frac += q.dsp.sample_rate() as f64 * line_s;
        let n = self.qs_frac as usize;
        self.qs_frac -= n as f64;
        self.qs_buf.resize(n, (0, 0));
        q.dsp.generate(&mut self.qs_buf);
        self.out_frac += crate::cps1::AUDIO_HZ as f64 * line_s;
        let k = self.out_frac as usize;
        self.out_frac -= k as f64;
        for i in 0..k {
            let (l, r) = if n == 0 { (0, 0) } else { self.qs_buf[i * n / k.max(1)] };
            self.audio.push(l.clamp(-32768, 32767) as i16);
            self.audio.push(r.clamp(-32768, 32767) as i16);
        }
    }
}
