//! Zilog Z80 interpreter — written from the Z80 CPU User Manual plus
//! the documented undocumented behavior (flags 3/5, MEMPTR/WZ, Q).
//!
//! Instruction-granular: [`Z80::step`] runs one whole instruction (a
//! prefix chain such as `DD CB d op` is one instruction) or one
//! interrupt acceptance and returns the T-states it took.

mod exec;
mod flags;

pub trait Bus {
    fn read(&mut self, addr: u16) -> u8;
    /// M1 opcode fetch (opcode and prefix bytes). Defaults to `read`;
    /// boards with an encrypted CPU (Kabuki) decode opcodes
    /// differently from data.
    fn fetch(&mut self, addr: u16) -> u8 {
        self.read(addr)
    }
    fn write(&mut self, addr: u16, val: u8);
    fn port_in(&mut self, port: u16) -> u8;
    fn port_out(&mut self, port: u16, val: u8);
    /// Data bus value during an IM0/IM2 interrupt acknowledge.
    fn int_vector(&mut self) -> u8 {
        0xFF
    }
    /// A maskable interrupt was accepted (any mode) — boards whose
    /// interrupt source holds the line until acknowledged drop it here.
    fn int_ack(&mut self) {}
}

pub struct Z80 {
    pub a: u8, pub f: u8, pub b: u8, pub c: u8, pub d: u8, pub e: u8, pub h: u8, pub l: u8,
    pub a_: u8, pub f_: u8, pub b_: u8, pub c_: u8, pub d_: u8, pub e_: u8, pub h_: u8, pub l_: u8,
    pub ix: u16, pub iy: u16, pub sp: u16, pub pc: u16,
    pub i: u8, pub r: u8,
    pub wz: u16,
    pub iff1: bool, pub iff2: bool,
    pub im: u8,
    pub halted: bool,
    /// Level-sensitive maskable interrupt line.
    pub irq_line: bool,
    /// Edge-triggered NMI latch.
    pub nmi_pending: bool,
    /// Internal "Q" latch: the F value written by the previous
    /// instruction, or 0 if it did not write flags. SCF/CCF derive
    /// their X/Y bits from it.
    pub q: u8,
    /// The previous instruction was `LD A,I` / `LD A,R`. If a maskable
    /// interrupt is accepted right after it, P/V is cleared (NMOS bug).
    pub p: bool,
    /// The previous instruction was `EI`: interrupts are not sampled
    /// until the instruction after it has executed.
    pub ei_delay: bool,
    /// Set by flag-writing ops during the current instruction.
    pub(crate) fw: bool,
}

pub(crate) const CF: u8 = 0x01;
pub(crate) const NF: u8 = 0x02;
pub(crate) const PF: u8 = 0x04;
pub(crate) const XF: u8 = 0x08;
pub(crate) const HF: u8 = 0x10;
pub(crate) const YF: u8 = 0x20;
pub(crate) const ZF: u8 = 0x40;
pub(crate) const SF: u8 = 0x80;

impl Z80 {
    pub fn new() -> Self {
        let mut z = Z80 {
            a: 0xFF, f: 0xFF, b: 0, c: 0, d: 0, e: 0, h: 0, l: 0,
            a_: 0, f_: 0, b_: 0, c_: 0, d_: 0, e_: 0, h_: 0, l_: 0,
            ix: 0, iy: 0, sp: 0xFFFF, pc: 0,
            i: 0, r: 0, wz: 0,
            iff1: false, iff2: false, im: 0,
            halted: false, irq_line: false, nmi_pending: false,
            q: 0, p: false, ei_delay: false, fw: false,
        };
        z.reset();
        z
    }

    /// /RESET: PC, I, R, IFFs and IM cleared; AF/SP forced to FFFF
    /// (the documented power-on values); other registers keep their
    /// contents as on real silicon.
    pub fn reset(&mut self) {
        self.pc = 0;
        self.i = 0;
        self.r = 0;
        self.iff1 = false;
        self.iff2 = false;
        self.im = 0;
        self.halted = false;
        self.a = 0xFF;
        self.f = 0xFF;
        self.sp = 0xFFFF;
        self.wz = 0;
        self.q = 0;
        self.p = false;
        self.ei_delay = false;
        self.nmi_pending = false;
        self.fw = false;
    }

    /// Execute one instruction (or accept an interrupt) and return
    /// T-states consumed.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        if !self.ei_delay {
            if self.nmi_pending {
                self.nmi_pending = false;
                return self.accept_nmi(bus);
            }
            if self.irq_line && self.iff1 {
                return self.accept_int(bus);
            }
        }
        self.ei_delay = false;
        self.p = false;
        self.fw = false;
        let cyc = if self.halted {
            // HALT executes internal NOPs: M1 cycles with refresh.
            self.inc_r();
            4
        } else {
            self.exec(bus)
        };
        self.q = if self.fw { self.f } else { 0 };
        cyc
    }

    /// Run until at least `cycles` T-states have elapsed; returns the
    /// T-states actually executed.
    pub fn run(&mut self, bus: &mut impl Bus, cycles: u32) -> u32 {
        let mut done = 0;
        while done < cycles {
            done += self.step(bus);
        }
        done
    }

    pub fn set_irq(&mut self, asserted: bool) {
        self.irq_line = asserted;
    }
    pub fn nmi(&mut self) {
        self.nmi_pending = true;
    }

    // --- 16-bit register pairs -------------------------------------
    #[inline] pub fn af(&self) -> u16 { (self.a as u16) << 8 | self.f as u16 }
    #[inline] pub fn bc(&self) -> u16 { (self.b as u16) << 8 | self.c as u16 }
    #[inline] pub fn de(&self) -> u16 { (self.d as u16) << 8 | self.e as u16 }
    #[inline] pub fn hl(&self) -> u16 { (self.h as u16) << 8 | self.l as u16 }
    #[inline] pub fn set_af(&mut self, v: u16) { self.a = (v >> 8) as u8; self.f = v as u8; }
    #[inline] pub fn set_bc(&mut self, v: u16) { self.b = (v >> 8) as u8; self.c = v as u8; }
    #[inline] pub fn set_de(&mut self, v: u16) { self.d = (v >> 8) as u8; self.e = v as u8; }
    #[inline] pub fn set_hl(&mut self, v: u16) { self.h = (v >> 8) as u8; self.l = v as u8; }

    #[inline]
    pub(crate) fn inc_r(&mut self) {
        self.r = (self.r & 0x80) | (self.r.wrapping_add(1) & 0x7F);
    }

    #[inline]
    pub(crate) fn push(&mut self, bus: &mut impl Bus, v: u16) {
        self.sp = self.sp.wrapping_sub(1);
        bus.write(self.sp, (v >> 8) as u8);
        self.sp = self.sp.wrapping_sub(1);
        bus.write(self.sp, v as u8);
    }

    #[inline]
    pub(crate) fn pop(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = bus.read(self.sp) as u16;
        self.sp = self.sp.wrapping_add(1);
        let hi = bus.read(self.sp) as u16;
        self.sp = self.sp.wrapping_add(1);
        hi << 8 | lo
    }

    fn accept_nmi(&mut self, bus: &mut impl Bus) -> u32 {
        // 11 T: 5 T M1 (fetched opcode discarded) + two 3 T stack writes.
        self.halted = false;
        self.inc_r();
        self.iff1 = false;
        self.p = false;
        self.q = 0;
        let pc = self.pc;
        self.push(bus, pc);
        self.pc = 0x0066;
        self.wz = 0x0066;
        11
    }

    fn accept_int(&mut self, bus: &mut impl Bus) -> u32 {
        self.halted = false;
        self.inc_r();
        if self.p {
            // NMOS: an LD A,I/R interrupted right here reads IFF2 as 0.
            self.f &= !PF;
        }
        self.p = false;
        self.q = 0;
        self.iff1 = false;
        self.iff2 = false;
        bus.int_ack();
        let pc = self.pc;
        match self.im {
            2 => {
                // 19 T: 7 T acknowledge M1, 2x3 T push, 2x3 T vector read.
                let vec = bus.int_vector();
                self.push(bus, pc);
                let addr = (self.i as u16) << 8 | vec as u16;
                let lo = bus.read(addr) as u16;
                let hi = bus.read(addr.wrapping_add(1)) as u16;
                self.pc = hi << 8 | lo;
                self.wz = self.pc;
                19
            }
            1 => {
                // 13 T: 7 T acknowledge M1 + 2x3 T push.
                self.push(bus, pc);
                self.pc = 0x0038;
                self.wz = 0x0038;
                13
            }
            _ => {
                // IM 0: the data-bus byte is executed. Only RST n is
                // supported (the universal case); anything else is
                // treated as RST 38h (what a floating FF bus gives).
                let op = bus.int_vector();
                let target = if op & 0xC7 == 0xC7 { (op & 0x38) as u16 } else { 0x38 };
                self.push(bus, pc);
                self.pc = target;
                self.wz = target;
                13
            }
        }
    }
}

impl Default for Z80 {
    fn default() -> Self {
        Self::new()
    }
}

impl Z80 {
    /// Serialize every register and internal latch.
    pub fn save(&self, w: &mut aruan_snap::Writer) {
        w.u8(self.a);
        w.u8(self.f);
        w.u8(self.b);
        w.u8(self.c);
        w.u8(self.d);
        w.u8(self.e);
        w.u8(self.h);
        w.u8(self.l);
        w.u8(self.a_);
        w.u8(self.f_);
        w.u8(self.b_);
        w.u8(self.c_);
        w.u8(self.d_);
        w.u8(self.e_);
        w.u8(self.h_);
        w.u8(self.l_);
        w.u8(self.i);
        w.u8(self.r);
        w.u8(self.im);
        w.u8(self.q);
        w.u16(self.ix);
        w.u16(self.iy);
        w.u16(self.sp);
        w.u16(self.pc);
        w.u16(self.wz);
        w.bool(self.iff1);
        w.bool(self.iff2);
        w.bool(self.halted);
        w.bool(self.irq_line);
        w.bool(self.nmi_pending);
        w.bool(self.p);
        w.bool(self.ei_delay);
        w.bool(self.fw);
    }

    /// Restore what `save` wrote.
    pub fn load(&mut self, r: &mut aruan_snap::Reader) -> aruan_snap::Result<()> {
        self.a = r.u8()?;
        self.f = r.u8()?;
        self.b = r.u8()?;
        self.c = r.u8()?;
        self.d = r.u8()?;
        self.e = r.u8()?;
        self.h = r.u8()?;
        self.l = r.u8()?;
        self.a_ = r.u8()?;
        self.f_ = r.u8()?;
        self.b_ = r.u8()?;
        self.c_ = r.u8()?;
        self.d_ = r.u8()?;
        self.e_ = r.u8()?;
        self.h_ = r.u8()?;
        self.l_ = r.u8()?;
        self.i = r.u8()?;
        self.r = r.u8()?;
        self.im = r.u8()?;
        self.q = r.u8()?;
        self.ix = r.u16()?;
        self.iy = r.u16()?;
        self.sp = r.u16()?;
        self.pc = r.u16()?;
        self.wz = r.u16()?;
        self.iff1 = r.bool()?;
        self.iff2 = r.bool()?;
        self.halted = r.bool()?;
        self.irq_line = r.bool()?;
        self.nmi_pending = r.bool()?;
        self.p = r.bool()?;
        self.ei_delay = r.bool()?;
        self.fw = r.bool()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
