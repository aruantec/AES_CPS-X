//! The SH7604 around the CPU core: the 4 KiB cache (with its address
//! array, data array, associative purge and two-way RAM mode), the
//! interrupt controller, the division unit, the 16-bit free-running
//! timer, the watchdog timer, the two-channel DMA controller, the serial
//! interface and the bus state controller's registers. Written from the
//! SH7604 hardware manual.
//!
//! The board supplies everything outside the chip through [`Board`]:
//! memory and devices (the 29-bit external address, cache-through
//! aliases folded), the IRL interrupt level, the DREQ lines and the
//! serial line. Timing is counted in CPU clocks: an instruction's own
//! states plus the wait cycles the board reports for its accesses.

use crate::{Bus, Sh2};
use aruan_snap::{Reader, Result, Writer};

/// Everything outside the chip.
pub trait Board {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn read32(&mut self, addr: u32) -> u32;
    fn write8(&mut self, addr: u32, val: u8);
    fn write16(&mut self, addr: u32, val: u16);
    fn write32(&mut self, addr: u32, val: u32);
    /// A cache line fill: the 16 bytes at `addr` (16-byte aligned).
    fn read_line(&mut self, addr: u32, out: &mut [u32; 4]) {
        for (i, w) in out.iter_mut().enumerate() {
            *w = self.read32(addr + i as u32 * 4);
        }
    }
    /// Wait cycles the external accesses made since the last call cost
    /// beyond the instruction's own states.
    fn take_wait(&mut self) -> u32 {
        0
    }
    /// The level on the IRL pins (0 = none); IRL interrupts are
    /// auto-vectored (vector 64 + level / 2).
    fn irl(&mut self) -> u8 {
        0
    }
    /// DREQ of DMA channel `ch` is active.
    fn dreq(&mut self, ch: usize) -> bool {
        let _ = ch;
        false
    }
    /// A DREQ-requested transfer unit was made on `ch`.
    fn dack(&mut self, ch: usize) {
        let _ = ch;
    }
    /// The SCI shifted a character out.
    fn sci_out(&mut self, byte: u8) {
        let _ = byte;
    }
}

const VALID: u32 = 1;
const TAG_MASK: u32 = 0x1FFF_FC00;

/// CCR bits.
const CCR_CE: u8 = 0x01;
const CCR_ID: u8 = 0x02;
const CCR_OD: u8 = 0x04;
const CCR_TW: u8 = 0x08;
const CCR_CP: u8 = 0x10;

/// Four ways of 64 lines of 16 bytes, pseudo-LRU replacement,
/// write-through.
#[derive(Clone)]
pub struct Cache {
    /// Tag (address bits 28-10) | valid, per entry and way.
    tag: [[u32; 4]; 64],
    /// Six LRU bits per entry (manual figure 8.8).
    lru: [u8; 64],
    /// Data array laid out as the data-array space shows it: way * 1 KiB
    /// + entry * 16 + byte.
    data: Box<[u8; 4096]>,
    pub ccr: u8,
    /// Statistics: hits, misses.
    pub stats: [u64; 2],
}

impl Default for Cache {
    fn default() -> Self {
        Self::new()
    }
}

/// LRU bits written on an access to each way (mask, value).
const LRU_SET: [(u8, u8); 4] = [(0x38, 0x00), (0x26, 0x20), (0x15, 0x14), (0x0B, 0x0B)];

impl Cache {
    pub fn new() -> Cache {
        Cache {
            tag: [[0; 4]; 64],
            lru: [0; 64],
            data: Box::new([0; 4096]),
            ccr: 0,
            stats: [0; 2],
        }
    }

    #[inline]
    pub fn enabled(&self) -> bool {
        self.ccr & CCR_CE != 0
    }

    #[inline]
    fn two_way(&self) -> bool {
        self.ccr & CCR_TW != 0
    }

    pub fn purge_all(&mut self) {
        self.tag = [[0; 4]; 64];
        self.lru.fill(0);
    }

    #[inline]
    fn find(&self, addr: u32) -> Option<usize> {
        let e = &self.tag[(addr as usize >> 4) & 63];
        let t = (addr & TAG_MASK) | VALID;
        if e[0] == t {
            Some(0)
        } else if e[1] == t {
            Some(1)
        } else if e[2] == t {
            Some(2)
        } else if e[3] == t {
            Some(3)
        } else {
            None
        }
    }

    #[inline]
    fn touch(&mut self, e: usize, way: usize) {
        let (m, v) = LRU_SET[way];
        self.lru[e] = (self.lru[e] & !m) | v;
    }

    /// The way to replace in entry `e` (table 8.4; two-way mode only
    /// replaces ways 2 and 3).
    fn victim(&self, e: usize) -> usize {
        let l = self.lru[e];
        if self.two_way() {
            return if l & 1 != 0 { 2 } else { 3 };
        }
        if l & 0x38 == 0x38 {
            0
        } else if l & 0x26 == 0x06 {
            1
        } else if l & 0x15 == 0x01 {
            2
        } else if l & 0x0B == 0 {
            3
        } else {
            // A value the hardware never produces (written through the
            // address array): fall back to the oldest by bit order.
            3
        }
    }

    /// Byte offset of `addr` in the data array of `way`.
    #[inline]
    fn off(way: usize, addr: u32) -> usize {
        way * 1024 + (addr as usize & 0x3FF)
    }

    /// The line holding `addr` (filling it on a miss when replacement is
    /// allowed); None = read the external bus directly.
    #[inline]
    fn line_for(&mut self, addr: u32, inst: bool, b: &mut impl Board) -> Option<usize> {
        if let Some(w) = self.find(addr) {
            self.stats[0] += 1;
            self.touch((addr as usize >> 4) & 63, w);
            return Some(w);
        }
        self.miss(addr, inst, b)
    }

    #[cold]
    #[inline(never)]
    fn miss(&mut self, addr: u32, inst: bool, b: &mut impl Board) -> Option<usize> {
        self.stats[1] += 1;
        let no_replace = if inst {
            self.ccr & CCR_ID != 0
        } else {
            self.ccr & CCR_OD != 0
        };
        if no_replace {
            return None;
        }
        let e = (addr as usize >> 4) & 63;
        let w = self.victim(e);
        let mut line = [0u32; 4];
        b.read_line(addr & 0x1FFF_FFF0, &mut line);
        let base = w * 1024 + e * 16;
        for (i, v) in line.iter().enumerate() {
            self.data[base + i * 4..base + i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        self.tag[e][w] = (addr & TAG_MASK) | VALID;
        self.touch(e, w);
        Some(w)
    }

    fn read8(&mut self, addr: u32, b: &mut impl Board) -> u8 {
        match self.line_for(addr, false, b) {
            Some(w) => self.data[Self::off(w, addr)],
            None => b.read8(addr & 0x1FFF_FFFF),
        }
    }

    fn read16(&mut self, addr: u32, inst: bool, b: &mut impl Board) -> u16 {
        match self.line_for(addr, inst, b) {
            Some(w) => {
                let o = Self::off(w, addr);
                u16::from_be_bytes([self.data[o], self.data[o + 1]])
            }
            None => b.read16(addr & 0x1FFF_FFFF),
        }
    }

    fn read32(&mut self, addr: u32, b: &mut impl Board) -> u32 {
        match self.line_for(addr, false, b) {
            Some(w) => {
                let o = Self::off(w, addr);
                u32::from_be_bytes([
                    self.data[o],
                    self.data[o + 1],
                    self.data[o + 2],
                    self.data[o + 3],
                ])
            }
            None => b.read32(addr & 0x1FFF_FFFF),
        }
    }

    /// Write-through: a hit updates the line too.
    fn write(&mut self, addr: u32, bytes: &[u8]) {
        if let Some(w) = self.find(addr) {
            let o = Self::off(w, addr);
            self.data[o..o + bytes.len()].copy_from_slice(bytes);
            self.touch((addr as usize >> 4) & 63, w);
        }
    }

    /// Associative purge of the line holding `addr`.
    pub fn purge(&mut self, addr: u32) {
        let e = (addr as usize >> 4) & 63;
        let t = (addr & TAG_MASK) | VALID;
        for w in self.tag[e].iter_mut() {
            if *w == t {
                *w = 0;
            }
        }
    }

    /// Address array read (way from CCR W1-W0).
    fn addr_read(&self, addr: u32) -> u32 {
        let e = (addr as usize >> 4) & 63;
        let w = (self.ccr >> 6) as usize & 3;
        let t = self.tag[e][w];
        (t & TAG_MASK) | (self.lru[e] as u32 & 0x3F) << 4 | (t & VALID) << 2
    }

    /// Address array write: tag and valid bit from the address, LRU
    /// from the data.
    fn addr_write(&mut self, addr: u32, val: u32) {
        let e = (addr as usize >> 4) & 63;
        let w = (self.ccr >> 6) as usize & 3;
        self.tag[e][w] = (addr & TAG_MASK) | (addr >> 2 & 1);
        self.lru[e] = (val >> 4) as u8 & 0x3F;
    }

    pub fn write_ccr(&mut self, v: u8) {
        if v & CCR_CP != 0 {
            self.purge_all();
        }
        self.ccr = v & !(CCR_CP | 0x20);
    }

    fn save(&self, w: &mut Writer) {
        for e in &self.tag {
            w.u32s(e);
        }
        w.bytes(&self.lru);
        w.bytes(&self.data[..]);
        w.u8(self.ccr);
    }

    fn load(&mut self, r: &mut Reader) -> Result<()> {
        for e in &mut self.tag {
            let v = r.u32s()?;
            if v.len() != 4 {
                return Err("savestate cache size mismatch".into());
            }
            e.copy_from_slice(&v);
        }
        r.bytes_into(&mut self.lru)?;
        r.bytes_into(&mut self.data[..])?;
        self.ccr = r.u8()?;
        Ok(())
    }
}

// ----------------------------------------------------------------------
// On-chip modules.

/// Division unit.
#[derive(Clone, Default)]
struct Divu {
    dvsr: u32,
    dvcr: u32,
    vcrdiv: u32,
    /// Remainder (DVDNTH) and quotient (DVDNTL; DVDNT reads the same).
    dvdnth: u32,
    dvdntl: u32,
    /// Chip clock the running division ends at.
    busy_until: u64,
}

impl Divu {
    /// Signed 64 / 32 division as the unit does it; on overflow the
    /// quotient saturates (interrupt disabled) or keeps the partial
    /// value (enabled), and the remainder holds the partial value after
    /// three steps.
    fn divide(&mut self, hi: u32, lo: u32, now: u64) {
        let n = ((hi as u64) << 32 | lo as u64) as i64;
        let d = self.dvsr as i32 as i64;
        let q = if d == 0 {
            None
        } else {
            n.checked_div(d)
                .filter(|q| *q >= i32::MIN as i64 && *q <= i32::MAX as i64)
        };
        match q {
            Some(q) => {
                self.dvdntl = q as u32;
                self.dvdnth = (n - q * d) as u32;
                self.busy_until = now + 39;
            }
            None => {
                self.dvcr |= 1;
                // Three non-restoring steps on the dividend: the top
                // half shifted left three times with the divisor
                // subtracted or added (the partial remainder).
                let (mut rh, mut rl) = (hi, lo);
                let neg_d = (self.dvsr as i32) < 0;
                for _ in 0..3 {
                    let same = ((rh as i32) < 0) == neg_d;
                    rh = rh << 1 | rl >> 31;
                    rl <<= 1;
                    rh = if same {
                        rh.wrapping_sub(self.dvsr)
                    } else {
                        rh.wrapping_add(self.dvsr)
                    };
                }
                self.dvdnth = rh;
                if self.dvcr & 2 == 0 {
                    let positive = (n < 0) == (d < 0);
                    self.dvdntl = if positive { 0x7FFF_FFFF } else { 0x8000_0000 };
                } else {
                    self.dvdntl = rl;
                }
                self.busy_until = now + 6;
            }
        }
    }
}

/// 16-bit free-running timer.
#[derive(Clone)]
struct Frt {
    tier: u8,
    ftcsr: u8,
    frc: u16,
    ocra: u16,
    ocrb: u16,
    tcr: u8,
    tocr: u8,
    icr: u16,
    temp: u8,
    /// Chip clocks not yet turned into counts.
    acc: u32,
    /// Counts before the next compare match / overflow (0 = recompute).
    left: u32,
}

impl Frt {
    fn new() -> Frt {
        Frt {
            tier: 1,
            ftcsr: 0,
            frc: 0,
            ocra: 0xFFFF,
            ocrb: 0xFFFF,
            tcr: 0,
            tocr: 0xE0,
            icr: 0,
            temp: 0,
            acc: 0,
            left: 0,
        }
    }

    fn divider(&self) -> u32 {
        match self.tcr & 3 {
            0 => 8,
            1 => 32,
            2 => 128,
            // External clock: no input on the boards modelled.
            _ => 0,
        }
    }

    /// Advance by `cycles` chip clocks; true when a flag was set.
    #[inline]
    fn run(&mut self, cycles: u32) -> bool {
        let div = self.divider();
        if div == 0 {
            return false;
        }
        self.acc += cycles;
        if self.acc < div {
            return false;
        }
        // The dividers are powers of two.
        let n = self.acc >> div.trailing_zeros();
        self.acc &= div - 1;
        if n < self.left {
            self.left -= n;
            self.frc = self.frc.wrapping_add(n as u16);
            return false;
        }
        self.count(n)
    }

    /// Counts until the next compare match or overflow.
    fn until_event(&self) -> u32 {
        let f = self.frc as u32;
        let dist = |target: u16| -> u32 {
            let t = target as u32;
            if t > f { t - f } else { t + 0x10000 - f }
        };
        dist(self.ocra).min(dist(self.ocrb)).min(0x10000 - f)
    }

    fn count(&mut self, mut n: u32) -> bool {
        let mut flagged = false;
        while n > 0 {
            // Count up to the next event (compare A / B, overflow).
            let f = self.frc as u32;
            let dist = |target: u16| -> u32 {
                let t = target as u32;
                if t > f { t - f } else { t + 0x10000 - f }
            };
            let da = dist(self.ocra);
            let db = dist(self.ocrb);
            let dov = 0x10000 - f;
            let step = da.min(db).min(dov).min(n);
            n -= step;
            let v = f + step;
            self.frc = v as u16;
            if step == dov {
                self.ftcsr |= 0x02;
                flagged = true;
            }
            if step == db {
                self.ftcsr |= 0x04;
                flagged = true;
            }
            if step == da {
                self.ftcsr |= 0x08;
                flagged = true;
                if self.ftcsr & 1 != 0 {
                    self.frc = 0;
                }
            }
        }
        self.left = self.until_event();
        flagged
    }
}

/// Watchdog timer (interval mode interrupts; watchdog mode sets WOVF).
#[derive(Clone)]
struct Wdt {
    wtcsr: u8,
    wtcnt: u8,
    rstcsr: u8,
    acc: u32,
}

impl Wdt {
    fn new() -> Wdt {
        Wdt {
            wtcsr: 0x18,
            wtcnt: 0,
            rstcsr: 0x1F,
            acc: 0,
        }
    }

    fn run(&mut self, cycles: u32) -> bool {
        if self.wtcsr & 0x20 == 0 {
            return false;
        }
        const DIV: [u32; 8] = [2, 64, 128, 256, 512, 1024, 4096, 8192];
        let div = DIV[(self.wtcsr & 7) as usize];
        self.acc += cycles;
        let n = self.acc / div;
        self.acc %= div;
        if n == 0 {
            return false;
        }
        let v = self.wtcnt as u32 + n;
        self.wtcnt = v as u8;
        if v > 0xFF {
            if self.wtcsr & 0x40 == 0 {
                self.wtcsr |= 0x80;
            } else {
                self.rstcsr |= 0x80;
            }
            return true;
        }
        false
    }
}

/// Two-channel DMA controller.
#[derive(Clone, Default)]
struct Dmac {
    sar: [u32; 2],
    dar: [u32; 2],
    tcr: [u32; 2],
    chcr: [u32; 2],
    vcr: [u32; 2],
    drcr: [u8; 2],
    dmaor: u32,
    /// Bus cycles the controller may still use (it runs alongside the
    /// CPU).
    budget: i64,
    /// Round-robin: channel that goes first next.
    rr: usize,
}

impl Dmac {
    #[inline]
    fn enabled(&self, ch: usize) -> bool {
        self.dmaor & 7 == 1 && self.chcr[ch] & 3 == 1
    }
}

/// Serial communication interface.
#[derive(Clone)]
struct Sci {
    smr: u8,
    brr: u8,
    scr: u8,
    tdr: u8,
    ssr: u8,
    rdr: u8,
    /// Character being shifted out and the chip clock it is done at.
    shifting: Option<(u8, u64)>,
}

impl Sci {
    fn new() -> Sci {
        Sci {
            smr: 0,
            brr: 0xFF,
            scr: 0,
            tdr: 0xFF,
            ssr: 0x84,
            rdr: 0,
            shifting: None,
        }
    }

    /// Chip clocks one character takes on the line.
    fn char_time(&self) -> u64 {
        let n = (self.smr & 3) as u32;
        let per_bit = if self.smr & 0x80 != 0 {
            4 << (2 * n)
        } else {
            32 << (2 * n)
        };
        let bits = if self.smr & 0x80 != 0 { 8 } else { 10 };
        per_bit as u64 * (self.brr as u64 + 1) * bits
    }
}

/// The on-chip modules and their registers.
#[derive(Clone)]
pub struct OnChip {
    ipra: u16,
    iprb: u16,
    vcra: u16,
    vcrb: u16,
    vcrc: u16,
    vcrd: u16,
    vcrwdt: u16,
    icr: u16,
    divu: Divu,
    frt: Frt,
    wdt: Wdt,
    dma: Dmac,
    sci: Sci,
    /// BCR1, BCR2, WCR, MCR, RTCSR, RTCNT, RTCOR.
    bsc: [u16; 7],
    sbycr: u8,
    /// User break controller registers ($FF40-$FF7F), kept as written.
    ubc: [u8; 64],
    /// Highest pending on-chip interrupt: (level, vector).
    irq: (u8, u8),
}

impl OnChip {
    fn new(slave: bool) -> OnChip {
        OnChip {
            ipra: 0,
            iprb: 0,
            vcra: 0,
            vcrb: 0,
            vcrc: 0,
            vcrd: 0,
            vcrwdt: 0,
            // The NMI pin is held high.
            icr: 0x8000,
            divu: Divu::default(),
            frt: Frt::new(),
            wdt: Wdt::new(),
            dma: Dmac::default(),
            sci: Sci::new(),
            bsc: [0x03F0 | (slave as u16) << 15, 0x00FC, 0xAAFF, 0, 0, 0, 0],
            sbycr: 0,
            ubc: [0; 64],
            irq: (0, 0),
        }
    }

    /// Recompute the highest pending on-chip interrupt (default order:
    /// DIVU, DMAC0, DMAC1, WDT, SCI, FRT).
    fn update_irq(&mut self) {
        let mut best = (0u8, 0u8);
        let mut offer = |level: u16, vector: u32| {
            let l = (level & 15) as u8;
            if l > best.0 {
                best = (l, (vector & 0x7F) as u8);
            }
        };
        if self.divu.dvcr & 3 == 3 {
            offer(self.ipra >> 12, self.divu.vcrdiv);
        }
        for ch in 0..2 {
            if self.dma.chcr[ch] & 6 == 6 {
                offer(self.ipra >> 8, self.dma.vcr[ch]);
            }
        }
        if self.wdt.wtcsr & 0xC0 == 0x80 {
            offer(self.ipra >> 4, (self.vcrwdt >> 8) as u32);
        }
        let (scr, ssr) = (self.sci.scr, self.sci.ssr);
        if scr & 0x40 != 0 && ssr & 0x38 != 0 {
            offer(self.iprb >> 12, (self.vcra >> 8) as u32);
        } else if scr & 0x40 != 0 && ssr & 0x40 != 0 {
            offer(self.iprb >> 12, self.vcra as u32);
        } else if scr & 0x80 != 0 && ssr & 0x80 != 0 {
            offer(self.iprb >> 12, (self.vcrb >> 8) as u32);
        } else if scr & 0x04 != 0 && ssr & 0x04 != 0 {
            offer(self.iprb >> 12, self.vcrb as u32);
        }
        let (tier, f) = (self.frt.tier, self.frt.ftcsr);
        if tier & 0x80 != 0 && f & 0x80 != 0 {
            offer(self.iprb >> 8, (self.vcrc >> 8) as u32);
        } else if (tier & 0x08 != 0 && f & 0x08 != 0) || (tier & 0x04 != 0 && f & 0x04 != 0) {
            offer(self.iprb >> 8, self.vcrc as u32);
        } else if tier & 0x02 != 0 && f & 0x02 != 0 {
            offer(self.iprb >> 8, (self.vcrd >> 8) as u32);
        }
        self.irq = best;
    }

    /// Clock cycles a CPU access to the division unit waits for a
    /// running division.
    fn divu_wait(&self, now: u64) -> u32 {
        self.divu.busy_until.saturating_sub(now) as u32
    }

    fn read8(&mut self, a: u32) -> u8 {
        let a = a & 0x1FF;
        match a {
            0x000 => self.sci.smr,
            0x001 => self.sci.brr,
            0x002 => self.sci.scr,
            0x003 => self.sci.tdr,
            0x004 => self.sci.ssr,
            0x005 => self.sci.rdr,
            0x010 => self.frt.tier,
            0x011 => self.frt.ftcsr,
            0x012 => {
                self.frt.temp = self.frt.frc as u8;
                (self.frt.frc >> 8) as u8
            }
            0x013 => self.frt.temp,
            0x014 | 0x015 => {
                let v = if self.frt.tocr & 0x10 != 0 {
                    self.frt.ocrb
                } else {
                    self.frt.ocra
                };
                if a == 0x014 { (v >> 8) as u8 } else { v as u8 }
            }
            0x016 => self.frt.tcr,
            0x017 => self.frt.tocr,
            0x018 => {
                self.frt.temp = self.frt.icr as u8;
                (self.frt.icr >> 8) as u8
            }
            0x019 => self.frt.temp,
            0x071 => self.dma.drcr[0],
            0x072 => self.dma.drcr[1],
            0x080 => self.wdt.wtcsr,
            0x081 => self.wdt.wtcnt,
            0x083 => self.wdt.rstcsr,
            0x091 => self.sbycr,
            0x0E0..=0x0E5 | 0x060..=0x069 => {
                let w = self.read16(a & !1);
                if a & 1 == 0 { (w >> 8) as u8 } else { w as u8 }
            }
            0x140..=0x17F => self.ubc[a as usize - 0x140],
            0x100..=0x13F | 0x180..=0x1BF | 0x1E0..=0x1FF => {
                let l = self.read32(a & !3);
                (l >> ((3 - (a & 3)) * 8)) as u8
            }
            _ => 0,
        }
    }

    fn read16(&mut self, a: u32) -> u16 {
        let a = a & 0x1FE;
        match a {
            0x060 => self.iprb,
            0x062 => self.vcra,
            0x064 => self.vcrb,
            0x066 => self.vcrc,
            0x068 => self.vcrd,
            0x0E0 => self.icr,
            0x0E2 => self.ipra,
            0x0E4 => self.vcrwdt,
            0x1E0..=0x1FF => {
                // BSC registers: 16-bit reads at the odd half.
                self.bsc[((a - 0x1E0) / 4) as usize]
            }
            0x100..=0x13F | 0x180..=0x1BF => {
                let l = self.read32(a & !3);
                if a & 2 == 0 {
                    (l >> 16) as u16
                } else {
                    l as u16
                }
            }
            _ => (self.read8(a) as u16) << 8 | self.read8(a + 1) as u16,
        }
    }

    fn read32(&mut self, a: u32) -> u32 {
        let a = a & 0x1FC;
        match a {
            0x100..=0x13F => match a & 0x1F {
                0x00 => self.divu.dvsr,
                0x04 | 0x14 => self.divu.dvdntl,
                0x08 => self.divu.dvcr,
                0x0C => self.divu.vcrdiv,
                0x10 => self.divu.dvdnth,
                _ => self.divu.dvdntl,
            },
            0x180 => self.dma.sar[0],
            0x184 => self.dma.dar[0],
            0x188 => self.dma.tcr[0] & 0xFF_FFFF,
            0x18C => self.dma.chcr[0],
            0x190 => self.dma.sar[1],
            0x194 => self.dma.dar[1],
            0x198 => self.dma.tcr[1] & 0xFF_FFFF,
            0x19C => self.dma.chcr[1],
            0x1A0 => self.dma.vcr[0],
            0x1A8 => self.dma.vcr[1],
            0x1B0 => self.dma.dmaor,
            0x1E0..=0x1FC => self.bsc[((a - 0x1E0) / 4) as usize] as u32,
            // Registers of the 8- and 16-bit module buses.
            0x000..=0x0FF | 0x140..=0x17F => {
                let mut v = 0;
                for i in 0..4 {
                    v = v << 8 | self.read8(a + i) as u32;
                }
                v
            }
            _ => 0,
        }
    }

    fn write8(&mut self, a: u32, v: u8, now: u64) {
        let a = a & 0x1FF;
        if (0x010..=0x017).contains(&a) {
            // The counter or a compare register changes: recompute the
            // distance to the next event.
            self.frt.left = 0;
        }
        match a {
            0x000 => self.sci.smr = v,
            0x001 => self.sci.brr = v,
            0x002 => {
                self.sci.scr = v;
                if v & 0x20 == 0 {
                    // Transmitter disabled: nothing pending.
                    self.sci.ssr |= 0x84;
                    self.sci.shifting = None;
                }
            }
            0x003 => self.sci.tdr = v,
            0x004 => {
                // Flags can only be cleared; TDRE cleared = data ready.
                let keep = v | 0x07;
                let was = self.sci.ssr;
                self.sci.ssr = (self.sci.ssr & keep & 0xFE) | (v & 1);
                if was & 0x80 != 0 && self.sci.ssr & 0x80 == 0 {
                    self.sci.ssr &= !0x04;
                    self.sci_start(now);
                }
            }
            0x010 => self.frt.tier = (v & 0x8E) | 1,
            0x011 => self.frt.ftcsr = (self.frt.ftcsr & (v | 0x01) & 0x8E) | (v & 1),
            0x012 => self.frt.temp = v,
            0x013 => self.frt.frc = (self.frt.temp as u16) << 8 | v as u16,
            0x014 => self.frt.temp = v,
            0x015 => {
                let w = (self.frt.temp as u16) << 8 | v as u16;
                if self.frt.tocr & 0x10 != 0 {
                    self.frt.ocrb = w;
                } else {
                    self.frt.ocra = w;
                }
            }
            0x016 => self.frt.tcr = v & 0x83,
            0x017 => self.frt.tocr = v | 0xE0,
            0x071 => self.dma.drcr[0] = v & 3,
            0x072 => self.dma.drcr[1] = v & 3,
            0x091 => self.sbycr = v,
            0x092 => {}
            0x0E0..=0x0E5 | 0x060..=0x069 => {
                let old = self.read16(a & !1);
                let w = if a & 1 == 0 {
                    (old & 0xFF) | (v as u16) << 8
                } else {
                    (old & 0xFF00) | v as u16
                };
                self.write16(a & !1, w, now);
            }
            0x140..=0x17F => self.ubc[a as usize - 0x140] = v,
            _ => {}
        }
        self.update_irq();
    }

    fn write16(&mut self, a: u32, v: u16, now: u64) {
        let a = a & 0x1FE;
        match a {
            0x060 => self.iprb = v & 0xFF00,
            0x062 => self.vcra = v & 0x7F7F,
            0x064 => self.vcrb = v & 0x7F7F,
            0x066 => self.vcrc = v & 0x7F7F,
            0x068 => self.vcrd = v & 0x7F00,
            0x0E0 => self.icr = (self.icr & 0x8000) | (v & 0x0101),
            0x0E2 => self.ipra = v & 0xFFF0,
            0x0E4 => self.vcrwdt = v & 0x7F7F,
            0x080 => match v >> 8 {
                0x5A => self.wdt.wtcnt = v as u8,
                0xA5 => {
                    let b = v as u8;
                    self.wdt.wtcsr = (self.wdt.wtcsr & (b | 0x7F) & 0x80) | (b & 0x67) | 0x18;
                    if b & 0x20 == 0 {
                        self.wdt.wtcnt = 0;
                    }
                }
                _ => {}
            },
            0x082 => match v >> 8 {
                0xA5 if v & 0xFF == 0 => self.wdt.rstcsr &= 0x7F,
                0x5A => self.wdt.rstcsr = (self.wdt.rstcsr & 0x80) | (v as u8 & 0x60) | 0x1F,
                _ => {}
            },
            0x100..=0x13F | 0x180..=0x1BF => {
                let old = self.read32(a & !3);
                let l = if a & 2 == 0 {
                    (old & 0xFFFF) | (v as u32) << 16
                } else {
                    (old & 0xFFFF_0000) | v as u32
                };
                self.write32(a & !3, l, now);
            }
            // 16-bit writes to the bus state controller are ignored.
            0x1E0..=0x1FF => {}
            _ => {
                self.write8(a, (v >> 8) as u8, now);
                self.write8(a + 1, v as u8, now);
            }
        }
        self.update_irq();
    }

    fn write32(&mut self, a: u32, v: u32, now: u64) {
        let a = a & 0x1FC;
        match a {
            0x100..=0x13F => match a & 0x1F {
                0x00 => self.divu.dvsr = v,
                0x04 => {
                    let hi = ((v as i32) >> 31) as u32;
                    self.divu.divide(hi, v, now);
                }
                0x08 => self.divu.dvcr = (self.divu.dvcr & v & 1) | (v & 2),
                0x0C => self.divu.vcrdiv = v & 0xFFFF,
                0x10 => self.divu.dvdnth = v,
                0x14 => {
                    let hi = self.divu.dvdnth;
                    self.divu.divide(hi, v, now);
                }
                _ => {}
            },
            0x180 => self.dma.sar[0] = v,
            0x184 => self.dma.dar[0] = v,
            0x188 => self.dma.tcr[0] = v & 0xFF_FFFF,
            0x18C => self.dma.chcr[0] = (self.dma.chcr[0] & (v | !2) & 2) | (v & 0xFFFD),
            0x190 => self.dma.sar[1] = v,
            0x194 => self.dma.dar[1] = v,
            0x198 => self.dma.tcr[1] = v & 0xFF_FFFF,
            0x19C => self.dma.chcr[1] = (self.dma.chcr[1] & (v | !2) & 2) | (v & 0xFFFD),
            0x1A0 => self.dma.vcr[0] = v & 0xFF,
            0x1A8 => self.dma.vcr[1] = v & 0xFF,
            0x1B0 => self.dma.dmaor = (self.dma.dmaor & (v | !6) & 6) | (v & 9),
            0x1E0..=0x1FC => {
                if v >> 16 == 0xA55A {
                    let i = ((a - 0x1E0) / 4) as usize;
                    self.bsc[i] = if i == 0 {
                        (self.bsc[0] & 0x8000) | (v as u16 & 0x1FF7)
                    } else {
                        v as u16
                    };
                }
            }
            _ => {
                for i in 0..4 {
                    self.write8(a + i, (v >> ((3 - i) * 8)) as u8, now);
                }
            }
        }
        self.update_irq();
    }

    /// Move TDR to the shift register if it is free and data is ready.
    fn sci_start(&mut self, now: u64) {
        if self.sci.scr & 0x20 == 0 || self.sci.shifting.is_some() || self.sci.ssr & 0x80 != 0 {
            return;
        }
        let t = self.sci.char_time();
        self.sci.shifting = Some((self.sci.tdr, now + t));
        self.sci.ssr |= 0x80;
    }
}

// ----------------------------------------------------------------------
// The chip.

/// An SH7604: CPU, cache and on-chip modules.
#[derive(Clone)]
pub struct Sh7604 {
    pub cpu: Sh2,
    pub cache: Cache,
    pub io: OnChip,
    /// Chip clocks since power-on.
    pub clock: u64,
}

/// The CPU's view through the chip.
struct Mem<'a, B: Board> {
    cache: &'a mut Cache,
    io: &'a mut OnChip,
    b: &'a mut B,
    now: u64,
    /// Wait cycles from on-chip accesses (division unit).
    extra: u32,
}

impl<B: Board> Mem<'_, B> {
    #[inline]
    fn io_wait(&mut self, a: u32) {
        if (0xFFFF_FF00..0xFFFF_FF40).contains(&a) {
            let w = self.io.divu_wait(self.now + self.extra as u64);
            self.extra += w;
        }
    }

    fn data_array(&self, a: u32) -> usize {
        a as usize & 0xFFF
    }
}

impl<B: Board> Bus for Mem<'_, B> {
    #[inline]
    fn read8(&mut self, a: u32) -> u8 {
        match a >> 29 {
            0 if self.cache.enabled() => self.cache.read8(a, self.b),
            0 | 1 => self.b.read8(a & 0x1FFF_FFFF),
            6 => self.cache.data[self.data_array(a)],
            7 if a == 0xFFFF_FE92 => self.cache.ccr,
            7 if a >= 0xFFFF_FE00 => {
                self.io_wait(a);
                self.io.read8(a)
            }
            _ => 0,
        }
    }

    #[inline]
    fn read16(&mut self, a: u32) -> u16 {
        match a >> 29 {
            0 if self.cache.enabled() => self.cache.read16(a, false, self.b),
            0 | 1 => self.b.read16(a & 0x1FFF_FFFF),
            6 => {
                let o = self.data_array(a);
                u16::from_be_bytes([self.cache.data[o], self.cache.data[o + 1]])
            }
            7 if a & !1 == 0xFFFF_FE92 => self.cache.ccr as u16,
            7 if a >= 0xFFFF_FE00 => {
                self.io_wait(a);
                self.io.read16(a)
            }
            _ => 0,
        }
    }

    #[inline]
    fn read32(&mut self, a: u32) -> u32 {
        match a >> 29 {
            0 if self.cache.enabled() => self.cache.read32(a, self.b),
            0 | 1 => self.b.read32(a & 0x1FFF_FFFF),
            3 => self.cache.addr_read(a),
            6 => {
                let o = self.data_array(a);
                let d = &self.cache.data;
                u32::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
            }
            7 if a >= 0xFFFF_FE00 => {
                self.io_wait(a);
                self.io.read32(a)
            }
            _ => 0,
        }
    }

    #[inline]
    fn write8(&mut self, a: u32, v: u8) {
        match a >> 29 {
            0 | 1 => {
                if a >> 29 == 0 {
                    self.cache.write(a, &[v]);
                }
                self.b.write8(a & 0x1FFF_FFFF, v);
            }
            2 => self.cache.purge(a),
            6 => {
                let o = self.data_array(a);
                self.cache.data[o] = v;
            }
            7 if a >= 0xFFFF_FE00 => {
                if a == 0xFFFF_FE92 {
                    self.cache.write_ccr(v);
                } else {
                    self.io_wait(a);
                    self.io.write8(a, v, self.now + self.extra as u64);
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn write16(&mut self, a: u32, v: u16) {
        match a >> 29 {
            0 | 1 => {
                if a >> 29 == 0 {
                    self.cache.write(a, &v.to_be_bytes());
                }
                self.b.write16(a & 0x1FFF_FFFF, v);
            }
            2 => self.cache.purge(a),
            6 => {
                let o = self.data_array(a);
                self.cache.data[o..o + 2].copy_from_slice(&v.to_be_bytes());
            }
            7 if a >= 0xFFFF_FE00 => {
                if a & !1 == 0xFFFF_FE92 {
                    self.cache.write_ccr(v as u8);
                } else {
                    self.io_wait(a);
                    self.io.write16(a, v, self.now + self.extra as u64);
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn write32(&mut self, a: u32, v: u32) {
        match a >> 29 {
            0 | 1 => {
                if a >> 29 == 0 {
                    self.cache.write(a, &v.to_be_bytes());
                }
                self.b.write32(a & 0x1FFF_FFFF, v);
            }
            2 => self.cache.purge(a),
            3 => self.cache.addr_write(a, v),
            6 => {
                let o = self.data_array(a);
                self.cache.data[o..o + 4].copy_from_slice(&v.to_be_bytes());
            }
            7 if a >= 0xFFFF_FE00 => {
                self.io_wait(a);
                self.io.write32(a, v, self.now + self.extra as u64);
            }
            _ => {}
        }
    }

    #[inline]
    fn fetch16(&mut self, a: u32) -> u16 {
        match a >> 29 {
            0 if self.cache.enabled() => self.cache.read16(a, true, self.b),
            0 | 1 => self.b.read16(a & 0x1FFF_FFFF),
            6 => {
                let o = self.data_array(a);
                u16::from_be_bytes([self.cache.data[o], self.cache.data[o + 1]])
            }
            _ => self.read16(a),
        }
    }
}

impl Sh7604 {
    /// `slave` sets BCR1's MASTER bit as the mode pins would.
    pub fn new(slave: bool) -> Sh7604 {
        Sh7604 {
            cpu: Sh2::new(),
            cache: Cache::new(),
            io: OnChip::new(slave),
            clock: 0,
        }
    }

    /// Power-on reset: on-chip modules to their initial values, the
    /// cache disabled, PC / SP from the vector table at 0.
    pub fn reset(&mut self, b: &mut impl Board) {
        let slave = self.io.bsc[0] & 0x8000 != 0;
        let data = std::mem::replace(&mut self.cache.data, Box::new([0; 4096]));
        // Cache memory is not initialized by a reset.
        self.cache.ccr = 0;
        self.cache.data = data;
        self.io = OnChip::new(slave);
        let mut m = Mem {
            cache: &mut self.cache,
            io: &mut self.io,
            b,
            now: self.clock,
            extra: 0,
        };
        self.cpu.reset(&mut m);
        self.cpu.irq_level = 0;
        self.cpu.irq_vector = None;
        b.take_wait();
    }

    pub fn sleeping(&self) -> bool {
        self.cpu.sleeping
    }

    /// Level of the highest pending on-chip interrupt (0 = none).
    pub fn onchip_irq_level(&self) -> u8 {
        self.io.irq.0
    }

    /// The interrupt the chip would present to the CPU now: (level,
    /// on-chip vector or None for an IRL auto-vector).
    #[inline]
    fn pending(&self, irl: u8) -> (u8, Option<u8>) {
        let (l, v) = self.io.irq;
        // An IRL request wins over an on-chip one of the same level.
        if l > irl { (l, Some(v)) } else { (irl, None) }
    }

    /// Execute one instruction (or take an interrupt) and run the
    /// on-chip modules for the time it took. Returns chip clocks.
    pub fn step(&mut self, b: &mut impl Board) -> u32 {
        let irl = b.irl();
        let (level, vector) = self.pending(irl);
        self.cpu.irq_level = level;
        self.cpu.irq_vector = vector;
        let mut m = Mem {
            cache: &mut self.cache,
            io: &mut self.io,
            b,
            now: self.clock,
            extra: 0,
        };
        let c = self.cpu.step(&mut m);
        let extra = m.extra;
        let total = c + extra + b.take_wait();
        self.clock += total as u64;
        self.run_modules(total, b);
        total
    }

    /// Run instructions for at least `budget` clocks (stopping early if
    /// the CPU goes to sleep); the on-chip timers, DMA and serial port
    /// advance once for the whole run. Interrupts are still checked
    /// before every instruction. Returns the clocks used.
    pub fn run(&mut self, b: &mut impl Board, budget: u32) -> u32 {
        let mut used = 0u32;
        {
            let Sh7604 {
                cpu,
                cache,
                io,
                clock,
            } = self;
            let mut m = Mem {
                cache,
                io,
                b,
                now: *clock,
                extra: 0,
            };
            while used < budget {
                let irl = m.b.irl();
                let (l, v) = m.io.irq;
                let (level, vector) = if l > irl { (l, Some(v)) } else { (irl, None) };
                cpu.irq_level = level;
                cpu.irq_vector = vector;
                let c = cpu.step(&mut m);
                let t = c + std::mem::take(&mut m.extra) + m.b.take_wait();
                used += t;
                m.now += t as u64;
                if cpu.sleeping {
                    break;
                }
            }
        }
        self.clock += used as u64;
        self.run_modules(used, b);
        used
    }

    /// Advance the chip `cycles` clocks without the CPU (it sleeps or
    /// the board fast-forwards an idle loop).
    pub fn idle(&mut self, cycles: u32, b: &mut impl Board) {
        self.clock += cycles as u64;
        self.run_modules(cycles, b);
    }

    /// Clocks until a timer can next change the interrupt state (for
    /// skipping ahead while the CPU sleeps); None = no timer running.
    pub fn next_timer_event(&self) -> Option<u64> {
        let mut best: Option<u64> = None;
        let mut take = |v: u64| best = Some(best.map_or(v, |b| b.min(v)));
        let f = &self.io.frt;
        let div = f.divider() as u64;
        if div != 0 {
            let cur = f.frc as u64;
            let dist = |t: u16| -> u64 {
                let t = t as u64;
                if t > cur { t - cur } else { t + 0x10000 - cur }
            };
            let n = dist(f.ocra).min(dist(f.ocrb)).min(0x10000 - cur);
            take((n * div).saturating_sub(f.acc as u64));
        }
        let w = &self.io.wdt;
        if w.wtcsr & 0x20 != 0 {
            const DIV: [u64; 8] = [2, 64, 128, 256, 512, 1024, 4096, 8192];
            let d = DIV[(w.wtcsr & 7) as usize];
            take(((0x100 - w.wtcnt as u64) * d).saturating_sub(w.acc as u64));
        }
        if let Some((_, end)) = self.io.sci.shifting {
            take(end.saturating_sub(self.clock));
        }
        best
    }

    fn run_modules(&mut self, cycles: u32, b: &mut impl Board) {
        let io = &mut self.io;
        let mut changed = false;
        if io.frt.tcr & 3 != 3 {
            changed |= io.frt.run(cycles);
        }
        if io.wdt.wtcsr & 0x20 != 0 {
            changed |= io.wdt.run(cycles);
        }
        if let Some((byte, end)) = io.sci.shifting {
            if self.clock >= end {
                io.sci.shifting = None;
                b.sci_out(byte);
                if io.sci.ssr & 0x80 == 0 {
                    io.sci_start(self.clock);
                } else {
                    io.sci.ssr |= 0x04;
                }
                changed = true;
            }
        }
        if io.dma.dmaor & 1 != 0 && (io.dma.chcr[0] | io.dma.chcr[1]) & 1 != 0 {
            io.dma.budget += cycles as i64;
            changed |= self.run_dma(b);
        } else {
            io.dma.budget = 0;
        }
        if changed {
            self.io.update_irq();
        }
    }

    /// A character arrived on the serial line.
    pub fn sci_in(&mut self, byte: u8) {
        let s = &mut self.io.sci;
        if s.scr & 0x10 == 0 {
            return;
        }
        if s.ssr & 0x40 != 0 {
            s.ssr |= 0x20;
        } else {
            s.rdr = byte;
            s.ssr |= 0x40;
        }
        self.io.update_irq();
    }

    /// Has a request for channel `ch`.
    fn dma_requested(&self, ch: usize, b: &mut impl Board) -> bool {
        let d = &self.io.dma;
        if d.chcr[ch] & 0x200 != 0 {
            return true;
        }
        match d.drcr[ch] {
            0 => b.dreq(ch),
            1 => self.io.sci.ssr & 0x40 != 0,
            2 => self.io.sci.ssr & 0x80 != 0,
            _ => false,
        }
    }

    /// Run DMA transfers while the budget lasts. True if a channel ended.
    fn run_dma(&mut self, b: &mut impl Board) -> bool {
        let mut ended = false;
        // Drop wait cycles the CPU left behind.
        b.take_wait();
        while self.io.dma.budget > 0 {
            let order = if self.io.dma.dmaor & 8 != 0 {
                [self.io.dma.rr, 1 - self.io.dma.rr]
            } else {
                [0, 1]
            };
            let mut did = false;
            for ch in order {
                if !self.io.dma.enabled(ch) || !self.dma_requested(ch, b) {
                    continue;
                }
                let cost = self.dma_unit(ch, b);
                self.io.dma.budget -= cost as i64;
                self.io.dma.rr = 1 - ch;
                did = true;
                if self.io.dma.chcr[ch] & 2 != 0 {
                    ended = true;
                }
                break;
            }
            if !did {
                break;
            }
        }
        if !self.io.dma.enabled(0) && !self.io.dma.enabled(1) {
            self.io.dma.budget = 0;
        }
        ended
    }

    fn dma_read(&mut self, a: u32, size: u32, b: &mut impl Board) -> u32 {
        if a >= 0xFFFF_FE00 {
            let v = match size {
                1 => self.io.read8(a) as u32,
                2 => self.io.read16(a) as u32,
                _ => self.io.read32(a),
            };
            if a == 0xFFFF_FE05 {
                self.io.sci.ssr &= !0x40;
            }
            return v;
        }
        let a = a & 0x1FFF_FFFF;
        match size {
            1 => b.read8(a) as u32,
            2 => b.read16(a) as u32,
            _ => b.read32(a),
        }
    }

    fn dma_write(&mut self, a: u32, size: u32, v: u32, b: &mut impl Board) {
        if a >= 0xFFFF_FE00 {
            let now = self.clock;
            match size {
                1 => self.io.write8(a, v as u8, now),
                2 => self.io.write16(a, v as u16, now),
                _ => self.io.write32(a, v, now),
            }
            if a == 0xFFFF_FE03 {
                self.io.sci.ssr &= !0x84;
                self.io.sci_start(now);
            }
            return;
        }
        let a = a & 0x1FFF_FFFF;
        match size {
            1 => b.write8(a, v as u8),
            2 => b.write16(a, v as u16),
            _ => b.write32(a, v),
        }
    }

    /// One transfer unit on `ch`; returns the bus cycles it took.
    fn dma_unit(&mut self, ch: usize, b: &mut impl Board) -> u32 {
        let chcr = self.io.dma.chcr[ch];
        let ts = (chcr >> 10) & 3;
        let size = [1u32, 2, 4, 16][ts as usize];
        let step = |mode: u32, sz: u32| -> u32 {
            match mode {
                1 => sz,
                2 => sz.wrapping_neg(),
                _ => 0,
            }
        };
        let (mut src, mut dst) = (self.io.dma.sar[ch], self.io.dma.dar[ch]);
        let mut cycles = 0u32;
        if size == 16 {
            for _ in 0..4 {
                let v = self.dma_read(src, 4, b);
                self.dma_write(dst, 4, v, b);
                src = src.wrapping_add(4);
                dst = dst.wrapping_add(step((chcr >> 14) & 3, 4));
                cycles += 2;
            }
            // 16-byte units always step the source by 16.
            self.io.dma.sar[ch] = self.io.dma.sar[ch].wrapping_add(16);
            self.io.dma.dar[ch] = dst;
        } else {
            let v = self.dma_read(src, size, b);
            self.dma_write(dst, size, v, b);
            self.io.dma.sar[ch] = src.wrapping_add(step((chcr >> 12) & 3, size));
            self.io.dma.dar[ch] = dst.wrapping_add(step((chcr >> 14) & 3, size));
            cycles += 2;
        }
        cycles += b.take_wait();
        if chcr & 0x200 == 0 && self.io.dma.drcr[ch] == 0 {
            b.dack(ch);
        }
        let dec = if size == 16 { 4 } else { 1 };
        let left = self.io.dma.tcr[ch].wrapping_sub(dec) & 0xFF_FFFF;
        self.io.dma.tcr[ch] = left;
        if left == 0 || (size == 16 && left > 0xFF_FFF0) {
            self.io.dma.tcr[ch] = 0;
            self.io.dma.chcr[ch] |= 2;
        }
        cycles
    }

    pub fn save(&self, w: &mut Writer) {
        self.cpu.save(w);
        w.u32(self.cpu.irq_level as u32);
        self.cache.save(w);
        w.u64(self.clock);
        let io = &self.io;
        for v in [
            io.ipra, io.iprb, io.vcra, io.vcrb, io.vcrc, io.vcrd, io.vcrwdt, io.icr,
        ] {
            w.u16(v);
        }
        let d = &io.divu;
        for v in [d.dvsr, d.dvcr, d.vcrdiv, d.dvdnth, d.dvdntl] {
            w.u32(v);
        }
        w.u64(d.busy_until);
        let f = &io.frt;
        for v in [f.tier, f.ftcsr, f.tcr, f.tocr, f.temp] {
            w.u8(v);
        }
        for v in [f.frc, f.ocra, f.ocrb, f.icr] {
            w.u16(v);
        }
        w.u32(f.acc);
        w.u8(io.wdt.wtcsr);
        w.u8(io.wdt.wtcnt);
        w.u8(io.wdt.rstcsr);
        w.u32(io.wdt.acc);
        let m = &io.dma;
        for ch in 0..2 {
            for v in [m.sar[ch], m.dar[ch], m.tcr[ch], m.chcr[ch], m.vcr[ch]] {
                w.u32(v);
            }
            w.u8(m.drcr[ch]);
        }
        w.u32(m.dmaor);
        w.u64(m.budget as u64);
        w.u8(m.rr as u8);
        let s = &io.sci;
        for v in [s.smr, s.brr, s.scr, s.tdr, s.ssr, s.rdr] {
            w.u8(v);
        }
        w.bool(s.shifting.is_some());
        let (sb, st) = s.shifting.unwrap_or((0, 0));
        w.u8(sb);
        w.u64(st);
        w.u16s(&io.bsc);
        w.u8(io.sbycr);
        w.bytes(&io.ubc);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        self.cpu.load(r)?;
        self.cpu.irq_level = r.u32()? as u8;
        self.cache.load(r)?;
        self.clock = r.u64()?;
        let io = &mut self.io;
        for v in [
            &mut io.ipra,
            &mut io.iprb,
            &mut io.vcra,
            &mut io.vcrb,
            &mut io.vcrc,
            &mut io.vcrd,
            &mut io.vcrwdt,
            &mut io.icr,
        ] {
            *v = r.u16()?;
        }
        let d = &mut io.divu;
        for v in [
            &mut d.dvsr,
            &mut d.dvcr,
            &mut d.vcrdiv,
            &mut d.dvdnth,
            &mut d.dvdntl,
        ] {
            *v = r.u32()?;
        }
        d.busy_until = r.u64()?;
        let f = &mut io.frt;
        for v in [
            &mut f.tier,
            &mut f.ftcsr,
            &mut f.tcr,
            &mut f.tocr,
            &mut f.temp,
        ] {
            *v = r.u8()?;
        }
        for v in [&mut f.frc, &mut f.ocra, &mut f.ocrb, &mut f.icr] {
            *v = r.u16()?;
        }
        f.acc = r.u32()?;
        io.wdt.wtcsr = r.u8()?;
        io.wdt.wtcnt = r.u8()?;
        io.wdt.rstcsr = r.u8()?;
        io.wdt.acc = r.u32()?;
        let m = &mut io.dma;
        for ch in 0..2 {
            for v in [
                &mut m.sar[ch],
                &mut m.dar[ch],
                &mut m.tcr[ch],
                &mut m.chcr[ch],
                &mut m.vcr[ch],
            ] {
                *v = r.u32()?;
            }
            m.drcr[ch] = r.u8()?;
        }
        m.dmaor = r.u32()?;
        m.budget = r.u64()? as i64;
        m.rr = r.u8()? as usize & 1;
        let s = &mut io.sci;
        for v in [
            &mut s.smr, &mut s.brr, &mut s.scr, &mut s.tdr, &mut s.ssr, &mut s.rdr,
        ] {
            *v = r.u8()?;
        }
        let shifting = r.bool()?;
        let sb = r.u8()?;
        let st = r.u64()?;
        s.shifting = shifting.then_some((sb, st));
        r.u16s_into(&mut io.bsc)?;
        io.sbycr = r.u8()?;
        r.bytes_into(&mut io.ubc)?;
        io.update_irq();
        Ok(())
    }

    /// One-line summary of the on-chip state for debug reports.
    pub fn debug_line(&self) -> String {
        let io = &self.io;
        format!(
            "ccr {:02X} cache hit/miss {}/{} | ipra {:04X} iprb {:04X} onchip irq {:?} | frt frc {:04X} ocra {:04X} tcsr {:02X} tier {:02X} | wdt {:02X}/{:02X} | dma or {:X} ch0 {:08X}->{:08X} n {:X} cr {:04X} ch1 {:08X}->{:08X} n {:X} cr {:04X} | divu {:08X}/{:08X} cr {:X}",
            self.cache.ccr,
            self.cache.stats[0],
            self.cache.stats[1],
            io.ipra,
            io.iprb,
            io.irq,
            io.frt.frc,
            io.frt.ocra,
            io.frt.ftcsr,
            io.frt.tier,
            io.wdt.wtcsr,
            io.wdt.wtcnt,
            io.dma.dmaor,
            io.dma.sar[0],
            io.dma.dar[0],
            io.dma.tcr[0],
            io.dma.chcr[0],
            io.dma.sar[1],
            io.dma.dar[1],
            io.dma.tcr[1],
            io.dma.chcr[1],
            io.divu.dvdntl,
            io.divu.dvdnth,
            io.divu.dvcr
        )
    }
}

#[cfg(test)]
#[path = "soc_tests.rs"]
mod tests;
