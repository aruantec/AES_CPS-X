//! Instruction decode and execution.
//!
//! Opcodes are split as `x = op>>6`, `y = (op>>3)&7`, `z = op&7`,
//! `p = y>>1`, `q = y&1` (Z80 manual operand encodings). `idx`
//! selects the HL slot: 0 = HL, 1 = IX (DD), 2 = IY (FD).

use crate::flags::{SZ53, SZ53P, parity};
use crate::{Bus, CF, HF, NF, PF, SF, XF, YF, Z80, ZF};
use std::mem::swap;

impl Z80 {
    // --- fetch / memory helpers ------------------------------------

    /// M1 opcode fetch: bumps R.
    #[inline]
    fn fetch_op(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.fetch(self.pc);
        self.pc = self.pc.wrapping_add(1);
        self.inc_r();
        v
    }

    #[inline]
    fn imm8(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    #[inline]
    fn imm16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.imm8(bus) as u16;
        let hi = self.imm8(bus) as u16;
        hi << 8 | lo
    }

    #[inline]
    fn read16(bus: &mut impl Bus, addr: u16) -> u16 {
        let lo = bus.read(addr) as u16;
        let hi = bus.read(addr.wrapping_add(1)) as u16;
        hi << 8 | lo
    }

    #[inline]
    fn write16(bus: &mut impl Bus, addr: u16, v: u16) {
        bus.write(addr, v as u8);
        bus.write(addr.wrapping_add(1), (v >> 8) as u8);
    }

    #[inline]
    fn setf(&mut self, f: u8) {
        self.f = f;
        self.fw = true;
    }

    // --- register file access --------------------------------------

    #[inline]
    fn get_r(&self, r: u8, idx: u8) -> u8 {
        match r {
            0 => self.b,
            1 => self.c,
            2 => self.d,
            3 => self.e,
            4 => match idx {
                0 => self.h,
                1 => (self.ix >> 8) as u8,
                _ => (self.iy >> 8) as u8,
            },
            5 => match idx {
                0 => self.l,
                1 => self.ix as u8,
                _ => self.iy as u8,
            },
            _ => self.a,
        }
    }

    #[inline]
    fn set_r(&mut self, r: u8, v: u8, idx: u8) {
        match r {
            0 => self.b = v,
            1 => self.c = v,
            2 => self.d = v,
            3 => self.e = v,
            4 => match idx {
                0 => self.h = v,
                1 => self.ix = (self.ix & 0x00FF) | (v as u16) << 8,
                _ => self.iy = (self.iy & 0x00FF) | (v as u16) << 8,
            },
            5 => match idx {
                0 => self.l = v,
                1 => self.ix = (self.ix & 0xFF00) | v as u16,
                _ => self.iy = (self.iy & 0xFF00) | v as u16,
            },
            _ => self.a = v,
        }
    }

    #[inline]
    fn get_hl(&self, idx: u8) -> u16 {
        match idx {
            0 => self.hl(),
            1 => self.ix,
            _ => self.iy,
        }
    }

    #[inline]
    fn put_hl(&mut self, idx: u8, v: u16) {
        match idx {
            0 => self.set_hl(v),
            1 => self.ix = v,
            _ => self.iy = v,
        }
    }

    /// rp table: BC, DE, HL/IX/IY, SP.
    #[inline]
    fn get_rp(&self, p: u8, idx: u8) -> u16 {
        match p {
            0 => self.bc(),
            1 => self.de(),
            2 => self.get_hl(idx),
            _ => self.sp,
        }
    }

    #[inline]
    fn set_rp(&mut self, p: u8, v: u16, idx: u8) {
        match p {
            0 => self.set_bc(v),
            1 => self.set_de(v),
            2 => self.put_hl(idx, v),
            _ => self.sp = v,
        }
    }

    /// Address of the `(HL)` operand; for IX/IY reads the displacement
    /// and latches the effective address in WZ.
    #[inline]
    fn mem_addr(&mut self, bus: &mut impl Bus, idx: u8) -> u16 {
        if idx == 0 {
            self.hl()
        } else {
            let d = self.imm8(bus) as i8;
            let a = self.get_hl(idx).wrapping_add(d as i16 as u16);
            self.wz = a;
            a
        }
    }

    #[inline]
    fn cond(&self, y: u8) -> bool {
        let f = self.f;
        match y {
            0 => f & ZF == 0,
            1 => f & ZF != 0,
            2 => f & CF == 0,
            3 => f & CF != 0,
            4 => f & PF == 0,
            5 => f & PF != 0,
            6 => f & SF == 0,
            _ => f & SF != 0,
        }
    }

    // --- ALU --------------------------------------------------------

    #[inline]
    fn add8(&mut self, v: u8, c: u8) {
        let a = self.a;
        let res = a as u16 + v as u16 + c as u16;
        let r = res as u8;
        let mut f = SZ53[r as usize] | ((a ^ v ^ r) & HF);
        if (a ^ r) & (v ^ r) & 0x80 != 0 {
            f |= PF;
        }
        if res > 0xFF {
            f |= CF;
        }
        self.a = r;
        self.setf(f);
    }

    /// A - v - c, flags set (X/Y from the result); returns the result.
    #[inline]
    fn sub8(&mut self, v: u8, c: u8) -> u8 {
        let a = self.a;
        let res = (a as u16).wrapping_sub(v as u16).wrapping_sub(c as u16);
        let r = res as u8;
        let mut f = SZ53[r as usize] | NF | ((a ^ v ^ r) & HF);
        if (a ^ v) & (a ^ r) & 0x80 != 0 {
            f |= PF;
        }
        if res > 0xFF {
            f |= CF;
        }
        self.setf(f);
        r
    }

    #[inline]
    fn alu(&mut self, y: u8, v: u8) {
        match y {
            0 => self.add8(v, 0),
            1 => self.add8(v, self.f & CF),
            2 => self.a = self.sub8(v, 0),
            3 => self.a = self.sub8(v, self.f & CF),
            4 => {
                self.a &= v;
                self.setf(SZ53P[self.a as usize] | HF);
            }
            5 => {
                self.a ^= v;
                self.setf(SZ53P[self.a as usize]);
            }
            6 => {
                self.a |= v;
                self.setf(SZ53P[self.a as usize]);
            }
            _ => {
                // CP: X/Y come from the operand, not the result.
                self.sub8(v, 0);
                let f = (self.f & !(XF | YF)) | (v & (XF | YF));
                self.setf(f);
            }
        }
    }

    #[inline]
    fn inc8(&mut self, v: u8) -> u8 {
        let r = v.wrapping_add(1);
        let mut f = (self.f & CF) | SZ53[r as usize];
        if r & 0x0F == 0 {
            f |= HF;
        }
        if r == 0x80 {
            f |= PF;
        }
        self.setf(f);
        r
    }

    #[inline]
    fn dec8(&mut self, v: u8) -> u8 {
        let r = v.wrapping_sub(1);
        let mut f = (self.f & CF) | SZ53[r as usize] | NF;
        if v & 0x0F == 0 {
            f |= HF;
        }
        if v == 0x80 {
            f |= PF;
        }
        self.setf(f);
        r
    }

    fn add16(&mut self, a: u16, b: u16) -> u16 {
        let res = a as u32 + b as u32;
        let r = res as u16;
        let mut f = (self.f & (SF | ZF | PF)) | ((r >> 8) as u8 & (XF | YF));
        f |= ((a ^ b ^ r) >> 8) as u8 & HF;
        if res > 0xFFFF {
            f |= CF;
        }
        self.setf(f);
        r
    }

    fn adc16(&mut self, a: u16, b: u16) -> u16 {
        let c = (self.f & CF) as u32;
        let res = a as u32 + b as u32 + c;
        let r = res as u16;
        let mut f = (r >> 8) as u8 & (SF | XF | YF);
        f |= ((a ^ b ^ r) >> 8) as u8 & HF;
        if r == 0 {
            f |= ZF;
        }
        if !(a ^ b) & (a ^ r) & 0x8000 != 0 {
            f |= PF;
        }
        if res > 0xFFFF {
            f |= CF;
        }
        self.setf(f);
        r
    }

    fn sbc16(&mut self, a: u16, b: u16) -> u16 {
        let c = (self.f & CF) as u32;
        let res = (a as u32).wrapping_sub(b as u32).wrapping_sub(c);
        let r = res as u16;
        let mut f = ((r >> 8) as u8 & (SF | XF | YF)) | NF;
        f |= ((a ^ b ^ r) >> 8) as u8 & HF;
        if r == 0 {
            f |= ZF;
        }
        if (a ^ b) & (a ^ r) & 0x8000 != 0 {
            f |= PF;
        }
        if res > 0xFFFF {
            f |= CF;
        }
        self.setf(f);
        r
    }

    /// CB-page shift/rotate selected by `y`.
    #[inline]
    fn rot(&mut self, y: u8, v: u8) -> u8 {
        let c = self.f & CF;
        let (r, co) = match y {
            0 => (v.rotate_left(1), v >> 7),           // RLC
            1 => (v.rotate_right(1), v & 1),           // RRC
            2 => ((v << 1) | c, v >> 7),               // RL
            3 => ((v >> 1) | (c << 7), v & 1),         // RR
            4 => (v << 1, v >> 7),                     // SLA
            5 => ((v >> 1) | (v & 0x80), v & 1),       // SRA
            6 => ((v << 1) | 1, v >> 7),               // SLL (undocumented)
            _ => (v >> 1, v & 1),                      // SRL
        };
        self.setf(SZ53P[r as usize] | co);
        r
    }

    /// BIT n: X/Y come from `xy` (the register, or WZ high for memory).
    #[inline]
    fn bit(&mut self, n: u8, v: u8, xy: u8) {
        let b = v & (1 << n);
        let mut f = (self.f & CF) | HF | (xy & (XF | YF));
        if b == 0 {
            f |= ZF | PF;
        }
        if b & 0x80 != 0 {
            f |= SF;
        }
        self.setf(f);
    }

    fn daa(&mut self) {
        let a = self.a;
        let f = self.f;
        let mut diff = 0u8;
        let mut c = f & CF;
        if f & HF != 0 || a & 0x0F > 9 {
            diff |= 0x06;
        }
        if c != 0 || a > 0x99 {
            diff |= 0x60;
            c = CF;
        }
        let n = f & NF;
        let (r, h) = if n != 0 {
            (a.wrapping_sub(diff), f & HF != 0 && a & 0x0F < 6)
        } else {
            (a.wrapping_add(diff), a & 0x0F > 9)
        };
        self.a = r;
        self.setf(SZ53P[r as usize] | n | c | if h { HF } else { 0 });
    }

    /// X/Y of SCF/CCF: `((Q ^ F) | A)` — Q is the previous
    /// instruction's flag write (0 if it wrote none).
    #[inline]
    fn scf_ccf_xy(&self) -> u8 {
        ((self.q ^ self.f) | self.a) & (XF | YF)
    }

    // --- dispatch ---------------------------------------------------

    pub(crate) fn exec(&mut self, bus: &mut impl Bus) -> u32 {
        let op = self.fetch_op(bus);
        match op {
            0xCB => self.exec_cb(bus),
            0xED => self.exec_ed(bus),
            0xDD => self.exec_xy(bus, 1),
            0xFD => self.exec_xy(bus, 2),
            _ => self.exec_main(bus, op, 0),
        }
    }

    /// After a DD/FD prefix. Further DD/FD prefixes restart the
    /// prefix (each costs 4 T, last one wins); ED cancels it.
    fn exec_xy(&mut self, bus: &mut impl Bus, mut idx: u8) -> u32 {
        // The prefix is itself a flag-less M1 step: it clears Q, which
        // a following SCF/CCF sees.
        self.q = 0;
        let mut cyc = 4;
        loop {
            let op = self.fetch_op(bus);
            match op {
                0xDD => {
                    idx = 1;
                    cyc += 4;
                }
                0xFD => {
                    idx = 2;
                    cyc += 4;
                }
                0xED => return cyc + self.exec_ed(bus),
                0xCB => return cyc + self.exec_xy_cb(bus, idx),
                _ => return cyc + self.exec_main(bus, op, idx),
            }
        }
    }

    /// Unprefixed / DD / FD page. Returns T-states excluding the
    /// DD/FD prefix fetch.
    fn exec_main(&mut self, bus: &mut impl Bus, op: u8, idx: u8) -> u32 {
        let y = (op >> 3) & 7;
        let z = op & 7;
        let p = y >> 1;
        match op {
            0x00 => 4,
            0x08 => {
                swap(&mut self.a, &mut self.a_);
                swap(&mut self.f, &mut self.f_);
                4
            }
            0x10 => {
                let d = self.imm8(bus) as i8;
                self.b = self.b.wrapping_sub(1);
                if self.b != 0 {
                    self.pc = self.pc.wrapping_add(d as i16 as u16);
                    self.wz = self.pc;
                    13
                } else {
                    8
                }
            }
            0x18 => {
                let d = self.imm8(bus) as i8;
                self.pc = self.pc.wrapping_add(d as i16 as u16);
                self.wz = self.pc;
                12
            }
            0x20 | 0x28 | 0x30 | 0x38 => {
                let d = self.imm8(bus) as i8;
                if self.cond(y - 4) {
                    self.pc = self.pc.wrapping_add(d as i16 as u16);
                    self.wz = self.pc;
                    12
                } else {
                    7
                }
            }
            0x01 | 0x11 | 0x21 | 0x31 => {
                let nn = self.imm16(bus);
                self.set_rp(p, nn, idx);
                10
            }
            0x09 | 0x19 | 0x29 | 0x39 => {
                let hl = self.get_hl(idx);
                let v = self.get_rp(p, idx);
                self.wz = hl.wrapping_add(1);
                let r = self.add16(hl, v);
                self.put_hl(idx, r);
                11
            }
            0x02 | 0x12 => {
                let addr = if op == 0x02 { self.bc() } else { self.de() };
                bus.write(addr, self.a);
                self.wz = (self.a as u16) << 8 | (addr.wrapping_add(1) & 0xFF);
                7
            }
            0x0A | 0x1A => {
                let addr = if op == 0x0A { self.bc() } else { self.de() };
                self.a = bus.read(addr);
                self.wz = addr.wrapping_add(1);
                7
            }
            0x22 => {
                let nn = self.imm16(bus);
                Self::write16(bus, nn, self.get_hl(idx));
                self.wz = nn.wrapping_add(1);
                16
            }
            0x2A => {
                let nn = self.imm16(bus);
                let v = Self::read16(bus, nn);
                self.put_hl(idx, v);
                self.wz = nn.wrapping_add(1);
                16
            }
            0x32 => {
                let nn = self.imm16(bus);
                bus.write(nn, self.a);
                self.wz = (self.a as u16) << 8 | (nn.wrapping_add(1) & 0xFF);
                13
            }
            0x3A => {
                let nn = self.imm16(bus);
                self.a = bus.read(nn);
                self.wz = nn.wrapping_add(1);
                13
            }
            0x03 | 0x13 | 0x23 | 0x33 => {
                let v = self.get_rp(p, idx).wrapping_add(1);
                self.set_rp(p, v, idx);
                6
            }
            0x0B | 0x1B | 0x2B | 0x3B => {
                let v = self.get_rp(p, idx).wrapping_sub(1);
                self.set_rp(p, v, idx);
                6
            }
            0x34 => {
                let addr = self.mem_addr(bus, idx);
                let v = bus.read(addr);
                let r = self.inc8(v);
                bus.write(addr, r);
                if idx != 0 { 19 } else { 11 }
            }
            0x35 => {
                let addr = self.mem_addr(bus, idx);
                let v = bus.read(addr);
                let r = self.dec8(v);
                bus.write(addr, r);
                if idx != 0 { 19 } else { 11 }
            }
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x3C => {
                let r = self.inc8(self.get_r(y, idx));
                self.set_r(y, r, idx);
                4
            }
            0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x3D => {
                let r = self.dec8(self.get_r(y, idx));
                self.set_r(y, r, idx);
                4
            }
            0x36 => {
                let addr = self.mem_addr(bus, idx);
                let n = self.imm8(bus);
                bus.write(addr, n);
                if idx != 0 { 15 } else { 10 }
            }
            0x06 | 0x0E | 0x16 | 0x1E | 0x26 | 0x2E | 0x3E => {
                let n = self.imm8(bus);
                self.set_r(y, n, idx);
                7
            }
            0x07 => {
                let a = self.a.rotate_left(1);
                self.a = a;
                let f = (self.f & (SF | ZF | PF)) | (a & (XF | YF | CF));
                self.setf(f);
                4
            }
            0x0F => {
                let c = self.a & 1;
                let a = self.a.rotate_right(1);
                self.a = a;
                let f = (self.f & (SF | ZF | PF)) | (a & (XF | YF)) | c;
                self.setf(f);
                4
            }
            0x17 => {
                let c = self.a >> 7;
                let a = (self.a << 1) | (self.f & CF);
                self.a = a;
                let f = (self.f & (SF | ZF | PF)) | (a & (XF | YF)) | c;
                self.setf(f);
                4
            }
            0x1F => {
                let c = self.a & 1;
                let a = (self.a >> 1) | ((self.f & CF) << 7);
                self.a = a;
                let f = (self.f & (SF | ZF | PF)) | (a & (XF | YF)) | c;
                self.setf(f);
                4
            }
            0x27 => {
                self.daa();
                4
            }
            0x2F => {
                self.a = !self.a;
                let f = (self.f & (SF | ZF | PF | CF)) | HF | NF | (self.a & (XF | YF));
                self.setf(f);
                4
            }
            0x37 => {
                let f = (self.f & (SF | ZF | PF)) | CF | self.scf_ccf_xy();
                self.setf(f);
                4
            }
            0x3F => {
                let c = self.f & CF;
                let f = (self.f & (SF | ZF | PF))
                    | if c != 0 { HF } else { CF }
                    | self.scf_ccf_xy();
                self.setf(f);
                4
            }
            0x76 => {
                self.halted = true;
                4
            }
            0x40..=0x7F => {
                if z == 6 {
                    let addr = self.mem_addr(bus, idx);
                    let v = bus.read(addr);
                    self.set_r(y, v, 0);
                    if idx != 0 { 15 } else { 7 }
                } else if y == 6 {
                    let addr = self.mem_addr(bus, idx);
                    bus.write(addr, self.get_r(z, 0));
                    if idx != 0 { 15 } else { 7 }
                } else {
                    let v = self.get_r(z, idx);
                    self.set_r(y, v, idx);
                    4
                }
            }
            0x80..=0xBF => {
                if z == 6 {
                    let addr = self.mem_addr(bus, idx);
                    let v = bus.read(addr);
                    self.alu(y, v);
                    if idx != 0 { 15 } else { 7 }
                } else {
                    let v = self.get_r(z, idx);
                    self.alu(y, v);
                    4
                }
            }
            0xC9 => {
                self.pc = self.pop(bus);
                self.wz = self.pc;
                10
            }
            0xD9 => {
                swap(&mut self.b, &mut self.b_);
                swap(&mut self.c, &mut self.c_);
                swap(&mut self.d, &mut self.d_);
                swap(&mut self.e, &mut self.e_);
                swap(&mut self.h, &mut self.h_);
                swap(&mut self.l, &mut self.l_);
                4
            }
            0xE9 => {
                self.pc = self.get_hl(idx);
                4
            }
            0xF9 => {
                self.sp = self.get_hl(idx);
                6
            }
            0xC3 => {
                let nn = self.imm16(bus);
                self.pc = nn;
                self.wz = nn;
                10
            }
            0xD3 => {
                let n = self.imm8(bus);
                let port = (self.a as u16) << 8 | n as u16;
                bus.port_out(port, self.a);
                self.wz = (self.a as u16) << 8 | (n.wrapping_add(1) as u16);
                11
            }
            0xDB => {
                let n = self.imm8(bus);
                let port = (self.a as u16) << 8 | n as u16;
                self.wz = port.wrapping_add(1);
                self.a = bus.port_in(port);
                11
            }
            0xE3 => {
                let v = Self::read16(bus, self.sp);
                Self::write16(bus, self.sp, self.get_hl(idx));
                self.put_hl(idx, v);
                self.wz = v;
                19
            }
            0xEB => {
                swap(&mut self.d, &mut self.h);
                swap(&mut self.e, &mut self.l);
                4
            }
            0xF3 => {
                self.iff1 = false;
                self.iff2 = false;
                4
            }
            0xFB => {
                self.iff1 = true;
                self.iff2 = true;
                self.ei_delay = true;
                4
            }
            0xCD => {
                let nn = self.imm16(bus);
                let pc = self.pc;
                self.push(bus, pc);
                self.pc = nn;
                self.wz = nn;
                17
            }
            // CB/DD/ED/FD never reach here: exec/exec_xy route them.
            0xCB | 0xDD | 0xED | 0xFD => unreachable!(),
            _ => match z {
                0 => {
                    if self.cond(y) {
                        self.pc = self.pop(bus);
                        self.wz = self.pc;
                        11
                    } else {
                        5
                    }
                }
                1 => {
                    let v = self.pop(bus);
                    match p {
                        0 => self.set_bc(v),
                        1 => self.set_de(v),
                        2 => self.put_hl(idx, v),
                        _ => self.set_af(v),
                    }
                    10
                }
                2 => {
                    let nn = self.imm16(bus);
                    self.wz = nn;
                    if self.cond(y) {
                        self.pc = nn;
                    }
                    10
                }
                4 => {
                    let nn = self.imm16(bus);
                    self.wz = nn;
                    if self.cond(y) {
                        let pc = self.pc;
                        self.push(bus, pc);
                        self.pc = nn;
                        17
                    } else {
                        10
                    }
                }
                5 => {
                    let v = match p {
                        0 => self.bc(),
                        1 => self.de(),
                        2 => self.get_hl(idx),
                        _ => self.af(),
                    };
                    self.push(bus, v);
                    11
                }
                6 => {
                    let n = self.imm8(bus);
                    self.alu(y, n);
                    7
                }
                7 => {
                    let pc = self.pc;
                    self.push(bus, pc);
                    self.pc = (y as u16) << 3;
                    self.wz = self.pc;
                    11
                }
                _ => unreachable!(),
            },
        }
    }

    /// CB page (no index prefix).
    fn exec_cb(&mut self, bus: &mut impl Bus) -> u32 {
        let op = self.fetch_op(bus);
        let x = op >> 6;
        let y = (op >> 3) & 7;
        let z = op & 7;
        if z == 6 {
            let hl = self.hl();
            let v = bus.read(hl);
            match x {
                0 => {
                    let r = self.rot(y, v);
                    bus.write(hl, r);
                    15
                }
                1 => {
                    // X/Y leak from the internal WZ register.
                    self.bit(y, v, (self.wz >> 8) as u8);
                    12
                }
                2 => {
                    bus.write(hl, v & !(1 << y));
                    15
                }
                _ => {
                    bus.write(hl, v | (1 << y));
                    15
                }
            }
        } else {
            let v = self.get_r(z, 0);
            match x {
                0 => {
                    let r = self.rot(y, v);
                    self.set_r(z, r, 0);
                }
                1 => self.bit(y, v, v),
                2 => self.set_r(z, v & !(1 << y), 0),
                _ => self.set_r(z, v | (1 << y), 0),
            }
            8
        }
    }

    /// DD CB d op / FD CB d op. Returns T-states excluding the DD/FD
    /// fetch. The displacement and the final opcode are plain memory
    /// reads (no R increment). Non-BIT ops also copy the result into
    /// register `z` unless z == 6 (undocumented).
    fn exec_xy_cb(&mut self, bus: &mut impl Bus, idx: u8) -> u32 {
        let d = self.imm8(bus) as i8;
        let addr = self.get_hl(idx).wrapping_add(d as i16 as u16);
        self.wz = addr;
        let op = self.imm8(bus);
        let x = op >> 6;
        let y = (op >> 3) & 7;
        let z = op & 7;
        let v = bus.read(addr);
        let r = match x {
            0 => self.rot(y, v),
            1 => {
                self.bit(y, v, (addr >> 8) as u8);
                return 16;
            }
            2 => v & !(1 << y),
            _ => v | (1 << y),
        };
        bus.write(addr, r);
        if z != 6 {
            self.set_r(z, r, 0);
        }
        19
    }

    /// ED page.
    fn exec_ed(&mut self, bus: &mut impl Bus) -> u32 {
        let op = self.fetch_op(bus);
        let y = (op >> 3) & 7;
        let z = op & 7;
        let p = y >> 1;
        match op {
            0x40..=0x7F => match z {
                0 => {
                    // IN r,(C); y==6 is IN (C)/IN F,(C): flags only.
                    let bc = self.bc();
                    let v = bus.port_in(bc);
                    self.wz = bc.wrapping_add(1);
                    let f = (self.f & CF) | SZ53P[v as usize];
                    self.setf(f);
                    if y != 6 {
                        self.set_r(y, v, 0);
                    }
                    12
                }
                1 => {
                    // OUT (C),r; y==6 outputs 0 (NMOS).
                    let v = if y == 6 { 0 } else { self.get_r(y, 0) };
                    let bc = self.bc();
                    bus.port_out(bc, v);
                    self.wz = bc.wrapping_add(1);
                    12
                }
                2 => {
                    let hl = self.hl();
                    let v = self.get_rp(p, 0);
                    self.wz = hl.wrapping_add(1);
                    let r = if y & 1 == 0 { self.sbc16(hl, v) } else { self.adc16(hl, v) };
                    self.set_hl(r);
                    15
                }
                3 => {
                    let nn = self.imm16(bus);
                    if y & 1 == 0 {
                        Self::write16(bus, nn, self.get_rp(p, 0));
                    } else {
                        let v = Self::read16(bus, nn);
                        self.set_rp(p, v, 0);
                    }
                    self.wz = nn.wrapping_add(1);
                    20
                }
                4 => {
                    // NEG (and its 7 mirrors).
                    let v = self.a;
                    self.a = 0;
                    self.a = self.sub8(v, 0);
                    8
                }
                5 => {
                    // RETN / RETI (and mirrors): all copy IFF2 to IFF1.
                    self.iff1 = self.iff2;
                    self.pc = self.pop(bus);
                    self.wz = self.pc;
                    14
                }
                6 => {
                    self.im = [0, 0, 1, 2, 0, 0, 1, 2][y as usize];
                    8
                }
                _ => match y {
                    0 => {
                        self.i = self.a;
                        9
                    }
                    1 => {
                        self.r = self.a;
                        9
                    }
                    2 | 3 => {
                        let v = if y == 2 { self.i } else { self.r };
                        self.a = v;
                        let mut f = (self.f & CF) | SZ53[v as usize];
                        if self.iff2 {
                            f |= PF;
                        }
                        self.setf(f);
                        self.p = true;
                        9
                    }
                    4 => {
                        // RRD
                        let hl = self.hl();
                        let v = bus.read(hl);
                        bus.write(hl, (self.a << 4) | (v >> 4));
                        self.a = (self.a & 0xF0) | (v & 0x0F);
                        let f = (self.f & CF) | SZ53P[self.a as usize];
                        self.setf(f);
                        self.wz = hl.wrapping_add(1);
                        18
                    }
                    5 => {
                        // RLD
                        let hl = self.hl();
                        let v = bus.read(hl);
                        bus.write(hl, (v << 4) | (self.a & 0x0F));
                        self.a = (self.a & 0xF0) | (v >> 4);
                        let f = (self.f & CF) | SZ53P[self.a as usize];
                        self.setf(f);
                        self.wz = hl.wrapping_add(1);
                        18
                    }
                    _ => 8,
                },
            },
            0xA0..=0xA3 | 0xA8..=0xAB | 0xB0..=0xB3 | 0xB8..=0xBB => self.block(bus, y, z),
            _ => 8, // undefined ED: 8 T no-op
        }
    }

    /// LDI/CPI/INI/OUTI family. `y`: 4=inc, 5=dec, 6=inc-repeat,
    /// 7=dec-repeat; `z`: 0=LD 1=CP 2=IN 3=OUT.
    fn block(&mut self, bus: &mut impl Bus, y: u8, z: u8) -> u32 {
        let dec = y & 1 != 0;
        let rep = y >= 6;
        let step: u16 = if dec { 0xFFFF } else { 1 };
        let hl = self.hl();
        match z {
            0 => {
                let v = bus.read(hl);
                let de = self.de();
                bus.write(de, v);
                self.set_hl(hl.wrapping_add(step));
                self.set_de(de.wrapping_add(step));
                let bc = self.bc().wrapping_sub(1);
                self.set_bc(bc);
                let n = v.wrapping_add(self.a);
                let mut f = (self.f & (SF | ZF | CF)) | (n & XF) | ((n << 4) & YF);
                if bc != 0 {
                    f |= PF;
                }
                if rep && bc != 0 {
                    self.pc = self.pc.wrapping_sub(2);
                    self.wz = self.pc.wrapping_add(1);
                    f = (f & !(XF | YF)) | ((self.pc >> 8) as u8 & (XF | YF));
                    self.setf(f);
                    21
                } else {
                    self.setf(f);
                    16
                }
            }
            1 => {
                let v = bus.read(hl);
                let r = self.a.wrapping_sub(v);
                self.set_hl(hl.wrapping_add(step));
                let bc = self.bc().wrapping_sub(1);
                self.set_bc(bc);
                self.wz = self.wz.wrapping_add(step);
                let h = (self.a ^ v ^ r) & HF;
                let n = r.wrapping_sub(h >> 4);
                let mut f = (self.f & CF) | NF | h | (SZ53[r as usize] & (SF | ZF)) | (n & XF) | ((n << 4) & YF);
                if bc != 0 {
                    f |= PF;
                }
                if rep && bc != 0 && r != 0 {
                    self.pc = self.pc.wrapping_sub(2);
                    self.wz = self.pc.wrapping_add(1);
                    f = (f & !(XF | YF)) | ((self.pc >> 8) as u8 & (XF | YF));
                    self.setf(f);
                    21
                } else {
                    self.setf(f);
                    16
                }
            }
            2 => {
                let bc = self.bc();
                let v = bus.port_in(bc);
                self.wz = bc.wrapping_add(step);
                bus.write(hl, v);
                self.b = self.b.wrapping_sub(1);
                self.set_hl(hl.wrapping_add(step));
                let k = v as u16 + self.c.wrapping_add(step as u8) as u16;
                self.block_io_flags(v, k, rep)
            }
            _ => {
                self.b = self.b.wrapping_sub(1);
                let v = bus.read(hl);
                let bc = self.bc();
                bus.port_out(bc, v);
                self.wz = bc.wrapping_add(step);
                let nhl = hl.wrapping_add(step);
                self.set_hl(nhl);
                let k = v as u16 + (nhl as u8) as u16;
                self.block_io_flags(v, k, rep)
            }
        }
    }

    /// Flags of INI/IND/OUTI/OUTD (+ repeat forms). `k` is the
    /// internal 9-bit sum (value + C±1, or value + L).
    fn block_io_flags(&mut self, v: u8, k: u16, rep: bool) -> u32 {
        let b = self.b;
        let mut f = SZ53[b as usize];
        if v & 0x80 != 0 {
            f |= NF;
        }
        let carry = k > 0xFF;
        if carry {
            f |= HF | CF;
        }
        let mut pf = parity((k as u8 & 7) ^ b);
        let cyc = if rep && b != 0 {
            self.pc = self.pc.wrapping_sub(2);
            self.wz = self.pc.wrapping_add(1);
            f = (f & !(XF | YF)) | ((self.pc >> 8) as u8 & (XF | YF));
            if carry {
                f &= !HF;
                if v & 0x80 != 0 {
                    pf ^= !parity(b.wrapping_sub(1) & 7);
                    if b & 0x0F == 0 {
                        f |= HF;
                    }
                } else {
                    pf ^= !parity(b.wrapping_add(1) & 7);
                    if b & 0x0F == 0x0F {
                        f |= HF;
                    }
                }
            } else {
                pf ^= !parity(b & 7);
            }
            21
        } else {
            16
        };
        if pf {
            f |= PF;
        }
        self.setf(f);
        cyc
    }
}
