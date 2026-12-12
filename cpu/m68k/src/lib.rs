//! Motorola 68000 interpreter — written from the M68000 Programmer's
//! Reference Manual / M68000 User's Manual.
//!
//! Model notes:
//! - `pc` is the architectural PC: the address of the next instruction
//!   to execute. The two-word prefetch queue is not kept as state;
//!   instruction words are read from the bus when consumed. Cycle
//!   counting charges 4 cycles per consumed program word, which sums to
//!   the same totals as the real prefetch pipeline.
//! - Cycles are accumulated from the bus accesses an instruction makes
//!   (4 per word access) plus the internal cycles from the timing tables.
//! - Interrupts are sampled at the start of `step`, before the next
//!   instruction. Level 7 is edge-triggered (taken once per rising edge
//!   to 7, regardless of the mask).
//! - A trace exception requested by an instruction executed with T=1 is
//!   taken at the start of the following `step`.
//! - Address errors (odd word/long accesses, odd jump targets) abort the
//!   instruction and build the 14-byte group-0 frame. Register side
//!   effects, partially-updated flags, and the stacked PC/IR follow the
//!   real microcode's ordering (where the prefetch ran relative to the
//!   faulting access), validated against the SingleStepTests vectors.
//! - 24-bit address bus: every bus address is masked to 24 bits; `pc`
//!   and address registers keep all 32 bits.

mod decode;
mod ops;

use decode::Op;

/// The CPU's view of the system. All accesses are big-endian; word
/// and long accesses are always even-aligned by the caller (odd word
/// accesses raise an address error inside the core, never reach here).
pub trait Bus {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn write8(&mut self, addr: u32, val: u8);
    fn write16(&mut self, addr: u32, val: u16);
    /// An instruction-stream word (opcode, extension word, immediate,
    /// reset vector): the 68000's program function code. Boards that
    /// encipher their code (CPS-2) decode here; data reads of the same
    /// address go through `read16` and see the ROM as stored.
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.read16(addr)
    }
    /// Interrupt acknowledge for `level` (1..=7). `None` = autovector
    /// (vector 24 + level), `Some(v)` = vectored.
    fn int_ack(&mut self, level: u8) -> Option<u8> {
        let _ = level;
        None
    }
    /// RESET instruction asserted the external reset line.
    fn reset_devices(&mut self) {}
    /// Called right before each data access (operand reads and writes,
    /// not instruction fetches) with the cycles the current `step` has
    /// used so far, so a bus can place the access in time (video
    /// counters, mid-line register writes). Default: nothing.
    #[inline]
    fn access_at(&mut self, cycles: u32) {
        let _ = cycles;
    }
    /// Whether the write cycle of TAS to memory takes effect. Boards
    /// whose bus arbiter does not support the read-modify-write cycle
    /// (the Sega Mega Drive) return false: flags are set from the read,
    /// the memory keeps its value.
    #[inline]
    fn tas_writes_back(&mut self) -> bool {
        true
    }
}

pub(crate) const AMASK: u32 = 0x00FF_FFFF;

pub(crate) const CF: u16 = 0x01;
pub(crate) const VF: u16 = 0x02;
pub(crate) const ZF: u16 = 0x04;
pub(crate) const NF: u16 = 0x08;
pub(crate) const XF: u16 = 0x10;
pub(crate) const SF: u16 = 0x2000;
pub(crate) const TF: u16 = 0x8000;

/// A pending address error: raised by an odd word/long access, it
/// aborts the current instruction and becomes a group-0 exception.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AddrErr {
    /// Faulting (unmasked) access address.
    pub addr: u32,
    /// Low 5 bits of the special status word: R/W (bit 4), I/N (bit 3),
    /// function code (bits 2..0).
    pub status: u16,
    /// PC value stacked in the frame.
    pub pc: u32,
    /// Instruction register value stacked in the frame (normally the
    /// current opcode; the next opcode when the final prefetch already
    /// ran before the faulting access).
    pub ir: u16,
}

pub(crate) type R<T> = Result<T, AddrErr>;

pub struct M68000 {
    pub d: [u32; 8],
    /// A0..A7; `a[7]` is the active stack pointer.
    pub a: [u32; 8],
    pub pc: u32,
    pub sr: u16,
    /// The inactive stack pointer (USP while supervisor, SSP while user).
    pub other_sp: u32,
    /// Pending interrupt level from the system (0 = none).
    pub irq_level: u8,
    pub stopped: bool,
    pub halted: bool,

    /// Cycles accumulated during the current `step`.
    pub(crate) cycles: u32,
    /// Opcode of the instruction being executed.
    pub(crate) ir: u16,
    /// Address of the instruction being executed.
    pub(crate) inst_pc: u32,
    /// Offset applied to `pc` when stacking an address-error frame: the
    /// real CPU's prefetch runs ahead of or behind the logical PC
    /// depending on the addressing mode of the faulting access.
    pub(crate) pc_adj: u32,
    /// Trace exception due before the next instruction.
    trace_pending: bool,
    /// Cleared by exceptions that suppress tracing of the instruction
    /// (illegal, privilege violation, line A/F).
    pub(crate) trace_ok: bool,
    /// Last observed interrupt level (for level-7 edge detection).
    last_irq: u8,
    nmi_pending: bool,
    table: &'static [Op; 65536],
}

#[inline]
pub(crate) fn sz_mask(sz: u32) -> u32 {
    match sz {
        1 => 0xFF,
        2 => 0xFFFF,
        _ => 0xFFFF_FFFF,
    }
}

#[inline]
pub(crate) fn sz_msb(sz: u32) -> u32 {
    match sz {
        1 => 0x80,
        2 => 0x8000,
        _ => 0x8000_0000,
    }
}

#[inline]
pub(crate) fn sext(v: u32, sz: u32) -> u32 {
    match sz {
        1 => v as u8 as i8 as i32 as u32,
        2 => v as u16 as i16 as i32 as u32,
        _ => v,
    }
}

impl M68000 {
    pub fn new() -> Self {
        M68000 {
            d: [0; 8],
            a: [0; 8],
            pc: 0,
            sr: 0x2700,
            other_sp: 0,
            irq_level: 0,
            stopped: false,
            halted: false,
            cycles: 0,
            ir: 0,
            inst_pc: 0,
            pc_adj: 0,
            trace_pending: false,
            trace_ok: true,
            last_irq: 0,
            nmi_pending: false,
            table: decode::table(),
        }
    }

    /// Reset: SSP from 0x000000, PC from 0x000004, supervisor, IPL 7.
    pub fn reset(&mut self, bus: &mut impl Bus) {
        if self.sr & SF == 0 {
            std::mem::swap(&mut self.a[7], &mut self.other_sp);
        }
        self.sr = 0x2700;
        self.stopped = false;
        self.halted = false;
        self.trace_pending = false;
        self.nmi_pending = false;
        self.last_irq = self.irq_level;
        let hi = bus.fetch16(0) as u32;
        let lo = bus.fetch16(2) as u32;
        self.a[7] = hi << 16 | lo;
        let hi = bus.fetch16(4) as u32;
        let lo = bus.fetch16(6) as u32;
        self.pc = hi << 16 | lo;
    }

    /// Execute one instruction (or take a pending interrupt/exception)
    /// and return the cycles consumed. Stopped/halted: returns a small
    /// idle cycle count.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        self.cycles = 0;
        if self.halted {
            return 4;
        }
        if self.irq_level >= 7 && self.last_irq < 7 {
            self.nmi_pending = true;
        }
        self.last_irq = self.irq_level;

        if self.trace_pending {
            self.trace_pending = false;
            self.stopped = false;
            self.inst_pc = self.pc;
            self.exception(bus, 9);
            self.cycles += 4; // trace: 34 total including the refill
            self.check_irq(bus);
            return self.cycles;
        }
        if self.check_irq(bus) {
            return self.cycles;
        }
        if self.stopped {
            return 4;
        }

        let tracing = self.sr & TF != 0;
        self.trace_ok = true;
        self.inst_pc = self.pc;
        self.pc_adj = 0;
        if let Err(e) = self.execute(bus) {
            self.address_error(bus, e);
        } else if tracing && self.trace_ok {
            self.trace_pending = true;
        }
        self.cycles
    }

    /// Level-sensitive interrupt input (0 = none, 7 = NMI-like).
    pub fn set_irq(&mut self, level: u8) {
        self.irq_level = level;
    }

    /// Current interrupt priority mask (SR bits 8..10).
    pub fn int_mask(&self) -> u8 {
        ((self.sr >> 8) & 7) as u8
    }

    /// User stack pointer, regardless of the current mode.
    pub fn usp(&self) -> u32 {
        if self.sr & SF != 0 {
            self.other_sp
        } else {
            self.a[7]
        }
    }

    /// Supervisor stack pointer, regardless of the current mode.
    pub fn ssp(&self) -> u32 {
        if self.sr & SF != 0 {
            self.a[7]
        } else {
            self.other_sp
        }
    }

    /// Write SR, swapping the stack pointers when S changes.
    #[inline]
    pub fn set_sr(&mut self, v: u16) {
        let v = v & 0xA71F;
        if (v ^ self.sr) & SF != 0 {
            std::mem::swap(&mut self.a[7], &mut self.other_sp);
        }
        self.sr = v;
    }

    #[inline]
    fn execute<B: Bus>(&mut self, bus: &mut B) -> R<()> {
        let op = self.fetch(bus)?;
        self.ir = op as u16;
        self.dispatch(bus, op)
    }

    // ---------------------------------------------------------------
    // Bus access helpers (cycle-counting, alignment-checking).
    // ---------------------------------------------------------------

    #[inline]
    pub(crate) fn fc(&self, prog: bool) -> u16 {
        (if self.sr & SF != 0 { 4 } else { 0 }) | if prog { 2 } else { 1 }
    }

    #[inline]
    pub(crate) fn ae(&self, addr: u32, read: bool, prog: bool) -> AddrErr {
        AddrErr {
            addr,
            status: (if read { 0x10 } else { 0 }) | self.fc(prog),
            pc: self.pc.wrapping_add(self.pc_adj),
            ir: self.ir,
        }
    }

    /// Consume the next program word.
    #[inline]
    pub(crate) fn fetch<B: Bus>(&mut self, bus: &mut B) -> R<u32> {
        let pc = self.pc;
        if pc & 1 != 0 {
            return Err(self.ae(pc, true, true));
        }
        self.cycles += 4;
        self.pc = pc.wrapping_add(2);
        Ok(bus.fetch16(pc & AMASK) as u32)
    }

    #[inline]
    pub(crate) fn fetch32<B: Bus>(&mut self, bus: &mut B) -> R<u32> {
        let hi = self.fetch(bus)?;
        let lo = self.fetch(bus)?;
        Ok(hi << 16 | lo)
    }

    #[inline]
    pub(crate) fn rd8<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        bus.access_at(self.cycles);
        self.cycles += 4;
        bus.read8(addr & AMASK) as u32
    }

    #[inline]
    pub(crate) fn rd16<B: Bus>(&mut self, bus: &mut B, addr: u32, prog: bool) -> R<u32> {
        if addr & 1 != 0 {
            return Err(self.ae(addr, true, prog));
        }
        bus.access_at(self.cycles);
        self.cycles += 4;
        // PC-relative operands are program space (`Bus::fetch16`).
        Ok(if prog { bus.fetch16(addr & AMASK) } else { bus.read16(addr & AMASK) } as u32)
    }

    #[inline]
    pub(crate) fn rd32<B: Bus>(&mut self, bus: &mut B, addr: u32, prog: bool) -> R<u32> {
        if addr & 1 != 0 {
            return Err(self.ae(addr, true, prog));
        }
        bus.access_at(self.cycles);
        self.cycles += 8;
        let (a, b) = (addr & AMASK, addr.wrapping_add(2) & AMASK);
        let (hi, lo) = if prog { (bus.fetch16(a), bus.fetch16(b)) } else { (bus.read16(a), bus.read16(b)) };
        Ok((hi as u32) << 16 | lo as u32)
    }

    #[inline]
    pub(crate) fn rd<B: Bus>(&mut self, bus: &mut B, addr: u32, sz: u32, prog: bool) -> R<u32> {
        match sz {
            1 if prog => {
                bus.access_at(self.cycles);
                self.cycles += 4;
                let w = bus.fetch16(addr & AMASK & !1);
                Ok(if addr & 1 == 0 { w >> 8 } else { w & 0xFF } as u32)
            }
            1 => Ok(self.rd8(bus, addr)),
            2 => self.rd16(bus, addr, prog),
            _ => self.rd32(bus, addr, prog),
        }
    }

    #[inline]
    pub(crate) fn wr8<B: Bus>(&mut self, bus: &mut B, addr: u32, v: u32) {
        bus.access_at(self.cycles);
        self.cycles += 4;
        bus.write8(addr & AMASK, v as u8);
    }

    #[inline]
    pub(crate) fn wr16<B: Bus>(&mut self, bus: &mut B, addr: u32, v: u32) -> R<()> {
        if addr & 1 != 0 {
            return Err(self.ae(addr, false, false));
        }
        bus.access_at(self.cycles);
        self.cycles += 4;
        bus.write16(addr & AMASK, v as u16);
        Ok(())
    }

    #[inline]
    pub(crate) fn wr32<B: Bus>(&mut self, bus: &mut B, addr: u32, v: u32) -> R<()> {
        if addr & 1 != 0 {
            return Err(self.ae(addr, false, false));
        }
        bus.access_at(self.cycles);
        self.cycles += 8;
        bus.write16(addr & AMASK, (v >> 16) as u16);
        bus.write16(addr.wrapping_add(2) & AMASK, v as u16);
        Ok(())
    }

    /// Long write in descending order (low word first), as done by
    /// predecrement destinations and stack pushes.
    #[inline]
    pub(crate) fn wr32_desc<B: Bus>(&mut self, bus: &mut B, addr: u32, v: u32) -> R<()> {
        if addr & 1 != 0 {
            return Err(self.ae(addr, false, false));
        }
        bus.access_at(self.cycles);
        self.cycles += 8;
        bus.write16(addr.wrapping_add(2) & AMASK, v as u16);
        bus.write16(addr & AMASK, (v >> 16) as u16);
        Ok(())
    }

    #[inline]
    pub(crate) fn wr<B: Bus>(&mut self, bus: &mut B, addr: u32, sz: u32, v: u32) -> R<()> {
        match sz {
            1 => {
                self.wr8(bus, addr, v);
                Ok(())
            }
            2 => self.wr16(bus, addr, v),
            _ => self.wr32(bus, addr, v),
        }
    }

    #[inline]
    pub(crate) fn push32<B: Bus>(&mut self, bus: &mut B, v: u32) -> R<()> {
        let sp = self.a[7].wrapping_sub(4);
        if sp & 1 != 0 {
            return Err(self.ae(sp, false, false));
        }
        self.a[7] = sp;
        self.wr32_desc(bus, sp, v)
    }

    #[inline]
    pub(crate) fn pop32<B: Bus>(&mut self, bus: &mut B) -> R<u32> {
        let sp = self.a[7];
        let v = self.rd32(bus, sp, false)?;
        self.a[7] = sp.wrapping_add(4);
        Ok(v)
    }

    // ---------------------------------------------------------------
    // Exceptions.
    // ---------------------------------------------------------------

    /// Group 1/2 exception: stack PC + SR, enter supervisor, vector.
    /// `self.pc` must already hold the PC value to stack. Adds 30
    /// cycles (3 writes, 2 vector reads, handler refill, internal).
    pub(crate) fn exception<B: Bus>(&mut self, bus: &mut B, vector: u32) {
        let old = self.sr;
        self.set_sr((old | SF) & !TF);
        self.push_frame(bus, old);
        if self.halted {
            return;
        }
        self.cycles += 6 + 4;
        self.jump_vector(bus, vector);
    }

    fn push_frame<B: Bus>(&mut self, bus: &mut B, old_sr: u16) {
        let sp = self.a[7].wrapping_sub(6);
        if sp & 1 != 0 {
            // Address error while stacking: treat as a double fault.
            self.halted = true;
            return;
        }
        self.a[7] = sp;
        self.cycles += 12;
        let pc = self.pc;
        bus.write16(sp.wrapping_add(4) & AMASK, pc as u16);
        bus.write16(sp & AMASK, old_sr);
        bus.write16(sp.wrapping_add(2) & AMASK, (pc >> 16) as u16);
    }

    fn jump_vector<B: Bus>(&mut self, bus: &mut B, vector: u32) {
        let va = vector * 4;
        self.cycles += 8;
        let hi = bus.read16(va & AMASK) as u32;
        let lo = bus.read16((va + 2) & AMASK) as u32;
        self.pc = hi << 16 | lo;
    }

    /// Exceptions raised by the instruction itself that must not be
    /// traced and stack the instruction's own address.
    pub(crate) fn exception_at_inst<B: Bus>(&mut self, bus: &mut B, vector: u32) {
        self.pc = self.inst_pc;
        self.trace_ok = false;
        self.exception(bus, vector);
    }

    pub(crate) fn privilege<B: Bus>(&mut self, bus: &mut B) -> R<()> {
        self.exception_at_inst(bus, 8);
        Ok(())
    }

    /// Group 0: address error, 14-byte frame.
    fn address_error<B: Bus>(&mut self, bus: &mut B, e: AddrErr) {
        let old = self.sr;
        self.set_sr((old | SF) & !TF);
        let sp = self.a[7].wrapping_sub(14);
        if sp & 1 != 0 {
            self.halted = true;
            return;
        }
        self.a[7] = sp;
        // Faulted access still takes a bus cycle; then internal work,
        // 7 stacking writes, 2 vector reads, refill.
        self.cycles += 4 + 8 + 28;
        let status = (e.ir & 0xFFE0) | e.status;
        let w = |bus: &mut B, off: u32, v: u32| bus.write16(sp.wrapping_add(off) & AMASK, v as u16);
        w(bus, 12, e.pc);
        w(bus, 8, old as u32);
        w(bus, 10, e.pc >> 16);
        w(bus, 6, e.ir as u32);
        w(bus, 4, e.addr);
        w(bus, 0, status as u32);
        w(bus, 2, e.addr >> 16);
        self.cycles += 2 + 4;
        self.jump_vector(bus, 3);
        self.trace_pending = false;
    }

    fn check_irq<B: Bus>(&mut self, bus: &mut B) -> bool {
        let level = self.irq_level.min(7);
        let mask = ((self.sr >> 8) & 7) as u8;
        let take = if level == 7 {
            self.nmi_pending
        } else {
            level > mask
        };
        if !take {
            return false;
        }
        if level == 7 {
            self.nmi_pending = false;
        }
        self.stopped = false;
        let old = self.sr;
        self.set_sr(((old | SF) & !TF & !0x0700) | ((level as u16) << 8));
        let vector = match bus.int_ack(level) {
            Some(v) => v as u32,
            None => 24 + level as u32,
        };
        // 44 cycles: ack + internal, 3 writes, 2 vector reads, refill.
        self.cycles += 4 + 6;
        self.push_frame(bus, old);
        if self.halted {
            return true;
        }
        self.cycles += 6 + 4 + 4;
        self.jump_vector(bus, vector);
        true
    }

    // ---------------------------------------------------------------
    // Condition codes.
    // ---------------------------------------------------------------

    #[inline]
    pub(crate) fn cond(&self, c: u32) -> bool {
        let sr = self.sr;
        let cf = sr & CF != 0;
        let vf = sr & VF != 0;
        let zf = sr & ZF != 0;
        let nf = sr & NF != 0;
        match c & 15 {
            0 => true,
            1 => false,
            2 => !cf && !zf,
            3 => cf || zf,
            4 => !cf,
            5 => cf,
            6 => !zf,
            7 => zf,
            8 => !vf,
            9 => vf,
            10 => !nf,
            11 => nf,
            12 => nf == vf,
            13 => nf != vf,
            14 => nf == vf && !zf,
            _ => zf || nf != vf,
        }
    }

    /// N/Z from `r`, V=C=0, X unchanged.
    #[inline]
    pub(crate) fn flags_logic(&mut self, r: u32, sz: u32) {
        let mut f = 0;
        if r & sz_msb(sz) != 0 {
            f |= NF;
        }
        if r & sz_mask(sz) == 0 {
            f |= ZF;
        }
        self.sr = (self.sr & !0x0F) | f;
    }

    #[inline]
    pub(crate) fn flags_add(&mut self, s: u32, d: u32, r: u32, sz: u32) {
        let m = sz_msb(sz);
        let mut f = 0;
        if r & m != 0 {
            f |= NF;
        }
        if r & sz_mask(sz) == 0 {
            f |= ZF;
        }
        if (s ^ r) & (d ^ r) & m != 0 {
            f |= VF;
        }
        if ((s & d) | (!r & (s | d))) & m != 0 {
            f |= CF | XF;
        }
        self.sr = (self.sr & !0x1F) | f;
    }

    /// Flags for `r = d - s`; `x` selects whether X is updated.
    #[inline]
    pub(crate) fn flags_sub(&mut self, s: u32, d: u32, r: u32, sz: u32, x: bool) {
        let m = sz_msb(sz);
        let mut f = 0;
        if r & m != 0 {
            f |= NF;
        }
        if r & sz_mask(sz) == 0 {
            f |= ZF;
        }
        if (s ^ d) & (r ^ d) & m != 0 {
            f |= VF;
        }
        if ((s & !d) | (r & !d) | (s & r)) & m != 0 {
            f |= CF;
        }
        if x {
            if f & CF != 0 {
                f |= XF;
            }
            self.sr = (self.sr & !0x1F) | f;
        } else {
            self.sr = (self.sr & !0x0F) | f;
        }
    }

    #[inline]
    pub(crate) fn set_d(&mut self, r: usize, v: u32, sz: u32) {
        let m = sz_mask(sz);
        self.d[r] = (self.d[r] & !m) | (v & m);
    }
}

impl Default for M68000 {
    fn default() -> Self {
        Self::new()
    }
}

impl M68000 {
    /// Serialize the CPU state (registers + exception/trace latches).
    pub fn save(&self, w: &mut aruan_snap::Writer) {
        w.u32s(&self.d);
        w.u32s(&self.a);
        w.u32(self.pc);
        w.u16(self.sr);
        w.u32(self.other_sp);
        w.u8(self.irq_level);
        w.bool(self.stopped);
        w.bool(self.halted);
        w.u32(self.cycles);
        w.u16(self.ir);
        w.u32(self.inst_pc);
        w.u32(self.pc_adj);
        w.bool(self.trace_pending);
        w.bool(self.trace_ok);
        w.u8(self.last_irq);
        w.bool(self.nmi_pending);
    }

    /// Restore what `save` wrote.
    pub fn load(&mut self, r: &mut aruan_snap::Reader) -> aruan_snap::Result<()> {
        let regs = |v: Vec<u32>| -> aruan_snap::Result<[u32; 8]> {
            v.try_into().map_err(|_| "savestate size mismatch".to_string())
        };
        self.d = regs(r.u32s()?)?;
        self.a = regs(r.u32s()?)?;
        self.pc = r.u32()?;
        self.sr = r.u16()?;
        self.other_sp = r.u32()?;
        self.irq_level = r.u8()?;
        self.stopped = r.bool()?;
        self.halted = r.bool()?;
        self.cycles = r.u32()?;
        self.ir = r.u16()?;
        self.inst_pc = r.u32()?;
        self.pc_adj = r.u32()?;
        self.trace_pending = r.bool()?;
        self.trace_ok = r.bool()?;
        self.last_irq = r.u8()?;
        self.nmi_pending = r.bool()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
