//! Instruction execution.

use crate::decode::Op;
use crate::{Bus, CF, M68000, NF, R, SF, VF, XF, ZF, sext, sz_mask, sz_msb};

/// A resolved effective address.
#[derive(Clone, Copy)]
pub(crate) enum Ea {
    D(usize),
    A(usize),
    /// Data-space memory operand.
    M(u32),
    /// Program-space memory operand (PC-relative modes).
    P(u32),
    /// Immediate value.
    I(u32),
}

#[inline]
fn size_std(op: u32) -> u32 {
    match (op >> 6) & 3 {
        0 => 1,
        1 => 2,
        _ => 4,
    }
}

/// (An)+ / -(An) step: byte accesses through A7 keep it word-aligned.
#[inline]
fn an_step(r: usize, sz: u32) -> u32 {
    if sz == 1 && r == 7 { 2 } else { sz }
}

/// True for Dn, An and #imm source operands (ALU long forms take 2
/// extra internal cycles with these).
#[inline]
fn reg_or_imm(mode: u32, reg: u32) -> bool {
    mode <= 1 || (mode == 7 && reg == 4)
}

impl M68000 {
    // ---------------------------------------------------------------
    // Effective addresses.
    // ---------------------------------------------------------------

    #[inline]
    fn index(&self, ext: u32) -> u32 {
        let r = ((ext >> 12) & 7) as usize;
        let v = if ext & 0x8000 != 0 {
            self.a[r]
        } else {
            self.d[r]
        };
        let v = if ext & 0x800 != 0 {
            v
        } else {
            v as u16 as i16 as i32 as u32
        };
        v.wrapping_add(ext as u8 as i8 as i32 as u32)
    }

    #[inline]
    pub(crate) fn ea<B: Bus>(&mut self, bus: &mut B, mode: u32, reg: u32, sz: u32) -> R<Ea> {
        let r = reg as usize;
        self.pc_adj = match mode {
            4 if sz != 4 => 2,
            5 | 6 => (-2i32) as u32,
            7 if reg == 2 || reg == 3 => (-2i32) as u32,
            _ => 0,
        };
        Ok(match mode {
            0 => Ea::D(r),
            1 => Ea::A(r),
            2 => Ea::M(self.a[r]),
            3 => {
                let a = self.a[r];
                // A long access to an odd address faults before the
                // increment is committed.
                if !(sz == 4 && a & 1 != 0) {
                    self.a[r] = a.wrapping_add(an_step(r, sz));
                }
                Ea::M(a)
            }
            4 => {
                self.cycles += 2;
                let a = self.a[r].wrapping_sub(an_step(r, sz));
                self.a[r] = a;
                Ea::M(a)
            }
            5 => {
                let d = self.fetch(bus)? as u16 as i16 as i32 as u32;
                Ea::M(self.a[r].wrapping_add(d))
            }
            6 => {
                let ext = self.fetch(bus)?;
                self.cycles += 2;
                Ea::M(self.a[r].wrapping_add(self.index(ext)))
            }
            _ => match reg {
                0 => Ea::M(self.fetch(bus)? as u16 as i16 as i32 as u32),
                1 => Ea::M(self.fetch32(bus)?),
                2 => {
                    let base = self.pc;
                    let d = self.fetch(bus)? as u16 as i16 as i32 as u32;
                    Ea::P(base.wrapping_add(d))
                }
                3 => {
                    let base = self.pc;
                    let ext = self.fetch(bus)?;
                    self.cycles += 2;
                    Ea::P(base.wrapping_add(self.index(ext)))
                }
                _ => Ea::I(match sz {
                    1 => self.fetch(bus)? & 0xFF,
                    2 => self.fetch(bus)?,
                    _ => self.fetch32(bus)?,
                }),
            },
        })
    }

    /// Address of a control-mode operand.
    #[inline]
    fn ea_addr<B: Bus>(&mut self, bus: &mut B, mode: u32, reg: u32) -> R<u32> {
        match self.ea(bus, mode, reg, 4)? {
            Ea::M(a) | Ea::P(a) => Ok(a),
            _ => Ok(0),
        }
    }

    #[inline]
    pub(crate) fn rd_ea<B: Bus>(&mut self, bus: &mut B, ea: Ea, sz: u32) -> R<u32> {
        match ea {
            Ea::D(r) => Ok(self.d[r] & sz_mask(sz)),
            Ea::A(r) => Ok(self.a[r] & sz_mask(sz)),
            Ea::M(a) => self.rd(bus, a, sz, false),
            Ea::P(a) => self.rd(bus, a, sz, true),
            Ea::I(v) => Ok(v),
        }
    }

    #[inline]
    pub(crate) fn wr_ea<B: Bus>(&mut self, bus: &mut B, ea: Ea, sz: u32, v: u32) -> R<()> {
        match ea {
            Ea::D(r) => {
                self.set_d(r, v, sz);
                Ok(())
            }
            Ea::A(r) => {
                self.a[r] = v;
                Ok(())
            }
            Ea::M(a) | Ea::P(a) => self.wr(bus, a, sz, v),
            Ea::I(_) => Ok(()),
        }
    }

    /// Transfer control; an odd target faults on the refill fetch.
    /// Transfer control. An odd target faults on the refill fetch; the
    /// frame then holds the PC as it was before the transfer.
    /// `ok`/`fault`: internal cycles taken on each path.
    #[inline]
    fn jump(&mut self, target: u32, ok: u32, fault: i32) -> R<()> {
        if target & 1 != 0 {
            self.cycles = self.cycles.wrapping_add(fault as u32);
            let mut e = self.ae(target, true, true);
            e.pc = self.pc;
            return Err(e);
        }
        self.cycles += ok;
        self.pc = target;
        Ok(())
    }

    #[inline]
    fn flags_x(&mut self, r: u32, sz: u32, oldz: u16) {
        // ADDX/SUBX/NEGX: Z is only ever cleared.
        if r & sz_mask(sz) == 0 {
            self.sr = (self.sr & !ZF) | oldz;
        }
    }

    // ---------------------------------------------------------------
    // Dispatch.
    // ---------------------------------------------------------------

    pub(crate) fn dispatch<B: Bus>(&mut self, bus: &mut B, op: u32) -> R<()> {
        let mode = (op >> 3) & 7;
        let reg = op & 7;
        let rx = ((op >> 9) & 7) as usize;
        let kind = self.table[op as usize];
        match kind {
            Op::Illegal => {
                self.exception_at_inst(bus, 4);
                Ok(())
            }
            Op::LineA => {
                self.exception_at_inst(bus, 10);
                Ok(())
            }
            Op::LineF => {
                self.exception_at_inst(bus, 11);
                Ok(())
            }

            Op::ImmCcr => {
                let imm = (self.fetch(bus)? & 0xFF) as u16;
                let ccr = self.sr & 0xFF;
                let v = match (op >> 9) & 7 {
                    0 => ccr | imm,
                    1 => ccr & imm,
                    _ => ccr ^ imm,
                };
                self.sr = (self.sr & 0xFF00) | (v & 0x1F);
                self.cycles += 12;
                Ok(())
            }
            Op::ImmSr => {
                if self.sr & SF == 0 {
                    return self.privilege(bus);
                }
                let imm = self.fetch(bus)? as u16;
                let v = match (op >> 9) & 7 {
                    0 => self.sr | imm,
                    1 => self.sr & imm,
                    _ => self.sr ^ imm,
                };
                self.set_sr(v);
                self.cycles += 12;
                Ok(())
            }
            Op::Ori | Op::Andi | Op::Eori | Op::Subi | Op::Addi | Op::Cmpi => {
                let sz = size_std(op);
                let imm = if sz == 4 {
                    self.fetch32(bus)?
                } else {
                    self.fetch(bus)? & sz_mask(sz)
                };
                let ea = self.ea(bus, mode, reg, sz)?;
                let d = self.rd_ea(bus, ea, sz)?;
                let r = match kind {
                    Op::Ori => {
                        let r = d | imm;
                        self.flags_logic(r, sz);
                        r
                    }
                    Op::Andi => {
                        let r = d & imm;
                        self.flags_logic(r, sz);
                        r
                    }
                    Op::Eori => {
                        let r = d ^ imm;
                        self.flags_logic(r, sz);
                        r
                    }
                    Op::Subi => {
                        let r = d.wrapping_sub(imm);
                        self.flags_sub(imm, d, r, sz, true);
                        r
                    }
                    Op::Addi => {
                        let r = d.wrapping_add(imm);
                        self.flags_add(imm, d, r, sz);
                        r
                    }
                    _ => {
                        let r = d.wrapping_sub(imm);
                        self.flags_sub(imm, d, r, sz, false);
                        if mode == 0 && sz == 4 {
                            self.cycles += 2;
                        }
                        return Ok(());
                    }
                };
                if mode == 0 && sz == 4 {
                    self.cycles += 4;
                }
                self.wr_ea(bus, ea, sz, r)
            }

            Op::BtstD
            | Op::BchgD
            | Op::BclrD
            | Op::BsetD
            | Op::BtstI
            | Op::BchgI
            | Op::BclrI
            | Op::BsetI => {
                let bit = match kind {
                    Op::BtstD | Op::BchgD | Op::BclrD | Op::BsetD => self.d[rx],
                    _ => self.fetch(bus)?,
                };
                let which = (op >> 6) & 3; // 0 tst, 1 chg, 2 clr, 3 set
                if mode == 0 {
                    let b = bit & 31;
                    let m = 1u32 << b;
                    let v = self.d[reg as usize];
                    self.sr = if v & m == 0 {
                        self.sr | ZF
                    } else {
                        self.sr & !ZF
                    };
                    let hi = if b >= 16 { 2 } else { 0 };
                    match which {
                        0 => self.cycles += 2,
                        1 => {
                            self.d[reg as usize] = v ^ m;
                            self.cycles += 2 + hi;
                        }
                        2 => {
                            self.d[reg as usize] = v & !m;
                            self.cycles += 4 + hi;
                        }
                        _ => {
                            self.d[reg as usize] = v | m;
                            self.cycles += 2 + hi;
                        }
                    }
                    Ok(())
                } else {
                    let ea = self.ea(bus, mode, reg, 1)?;
                    let v = self.rd_ea(bus, ea, 1)?;
                    if let Ea::I(_) = ea {
                        self.cycles += 2;
                    }
                    let m = 1u32 << (bit & 7);
                    self.sr = if v & m == 0 {
                        self.sr | ZF
                    } else {
                        self.sr & !ZF
                    };
                    let r = match which {
                        0 => return Ok(()),
                        1 => v ^ m,
                        2 => v & !m,
                        _ => v | m,
                    };
                    self.wr_ea(bus, ea, 1, r)
                }
            }

            Op::Movep => {
                let ay = reg as usize;
                let disp = self.fetch(bus)? as u16 as i16 as i32 as u32;
                let addr = self.a[ay].wrapping_add(disp);
                match (op >> 6) & 3 {
                    0 => {
                        let hi = self.rd8(bus, addr);
                        let lo = self.rd8(bus, addr.wrapping_add(2));
                        self.set_d(rx, hi << 8 | lo, 2);
                    }
                    1 => {
                        let mut v = 0;
                        for i in 0..4 {
                            v = v << 8 | self.rd8(bus, addr.wrapping_add(i * 2));
                        }
                        self.d[rx] = v;
                    }
                    2 => {
                        let v = self.d[rx];
                        self.wr8(bus, addr, v >> 8);
                        self.wr8(bus, addr.wrapping_add(2), v);
                    }
                    _ => {
                        let v = self.d[rx];
                        for i in 0..4 {
                            self.wr8(bus, addr.wrapping_add(i * 2), v >> (24 - 8 * i));
                        }
                    }
                }
                Ok(())
            }

            Op::Move | Op::Movea => {
                let sz = match op >> 12 {
                    1 => 1,
                    3 => 2,
                    _ => 4,
                };
                let src = self.ea(bus, mode, reg, sz)?;
                let v = self.rd_ea(bus, src, sz)?;
                let dmode = (op >> 6) & 7;
                if kind == Op::Movea {
                    self.a[rx] = sext(v, sz);
                    return Ok(());
                }
                self.op_move_store(bus, mode, dmode, rx, sz, v)
            }

            Op::MoveFromSr => {
                let ea = self.ea(bus, mode, reg, 2)?;
                let sr = self.sr as u32;
                match ea {
                    Ea::D(r) => {
                        self.cycles += 2;
                        self.set_d(r, sr, 2);
                        Ok(())
                    }
                    Ea::M(a) => {
                        self.rd16(bus, a, false)?;
                        self.wr16(bus, a, sr)
                    }
                    _ => Ok(()),
                }
            }
            Op::MoveToCcr => {
                let ea = self.ea(bus, mode, reg, 2)?;
                let v = self.rd_ea(bus, ea, 2)? as u16;
                self.sr = (self.sr & 0xFF00) | (v & 0x1F);
                self.cycles += 8;
                Ok(())
            }
            Op::MoveToSr => {
                if self.sr & SF == 0 {
                    return self.privilege(bus);
                }
                let ea = self.ea(bus, mode, reg, 2)?;
                let v = self.rd_ea(bus, ea, 2)? as u16;
                self.set_sr(v);
                self.cycles += 8;
                Ok(())
            }

            Op::Negx | Op::Clr | Op::Neg | Op::Not => {
                let sz = size_std(op);
                let ea = self.ea(bus, mode, reg, sz)?;
                let d = self.rd_ea(bus, ea, sz)?;
                let r = match kind {
                    Op::Negx => {
                        let x = (self.sr >> 4) as u32 & 1;
                        let r = 0u32.wrapping_sub(d).wrapping_sub(x);
                        let oldz = self.sr & ZF;
                        self.flags_sub(d, 0, r, sz, true);
                        self.flags_x(r, sz, oldz);
                        r
                    }
                    Op::Clr => {
                        self.sr = (self.sr & !0x0F) | ZF;
                        0
                    }
                    Op::Neg => {
                        let r = 0u32.wrapping_sub(d);
                        self.flags_sub(d, 0, r, sz, true);
                        r
                    }
                    _ => {
                        let r = !d;
                        self.flags_logic(r, sz);
                        r
                    }
                };
                if mode == 0 && sz == 4 {
                    self.cycles += 2;
                }
                self.wr_ea(bus, ea, sz, r)
            }

            Op::Nbcd => {
                let ea = self.ea(bus, mode, reg, 1)?;
                let d = self.rd_ea(bus, ea, 1)?;
                let r = self.sbcd(d, 0);
                if mode == 0 {
                    self.cycles += 2;
                }
                self.wr_ea(bus, ea, 1, r)
            }
            Op::Swap => {
                let r = reg as usize;
                let v = self.d[r].rotate_left(16);
                self.d[r] = v;
                self.flags_logic(v, 4);
                Ok(())
            }
            Op::Pea => {
                let addr = self.ea_addr(bus, mode, reg)?;
                if mode == 6 || (mode == 7 && reg == 3) {
                    self.cycles += 2;
                }
                self.push32(bus, addr)
            }
            Op::ExtW => {
                let r = reg as usize;
                let v = self.d[r] as u8 as i8 as i16 as u16 as u32;
                self.set_d(r, v, 2);
                self.flags_logic(v, 2);
                Ok(())
            }
            Op::ExtL => {
                let r = reg as usize;
                let v = self.d[r] as u16 as i16 as i32 as u32;
                self.d[r] = v;
                self.flags_logic(v, 4);
                Ok(())
            }

            Op::MovemToMem => {
                let sz = if op & 0x40 != 0 { 4 } else { 2 };
                let mask = self.fetch(bus)?;
                if mode == 4 {
                    let r = reg as usize;
                    let mut addr = self.a[r];
                    self.pc_adj = 2;
                    for i in 0..16 {
                        if mask & (1 << i) != 0 {
                            let rn = 15 - i;
                            let v = if rn >= 8 { self.a[rn - 8] } else { self.d[rn] };
                            addr = addr.wrapping_sub(sz);
                            let r = if sz == 4 {
                                self.wr32_desc(bus, addr, v)
                            } else {
                                self.wr16(bus, addr, v)
                            };
                            if let Err(mut e) = r {
                                // Long predecrement writes the low word first.
                                if sz == 4 {
                                    e.addr = addr.wrapping_add(2);
                                }
                                return Err(e);
                            }
                        }
                    }
                    self.a[r] = addr;
                } else {
                    let mut addr = self.ea_addr(bus, mode, reg)?;
                    self.pc_adj = 2;
                    for i in 0..16 {
                        if mask & (1 << i) != 0 {
                            let v = if i >= 8 { self.a[i - 8] } else { self.d[i] };
                            self.wr(bus, addr, sz, v)?;
                            addr = addr.wrapping_add(sz);
                        }
                    }
                }
                Ok(())
            }
            Op::MovemToReg => {
                let sz = if op & 0x40 != 0 { 4 } else { 2 };
                let mask = self.fetch(bus)?;
                let prog = mode == 7 && reg >= 2;
                let mut addr = if mode == 3 {
                    self.a[reg as usize]
                } else {
                    self.ea_addr(bus, mode, reg)?
                };
                self.pc_adj = 2;
                for i in 0..16 {
                    if mask & (1 << i) != 0 {
                        let v = sext(self.rd(bus, addr, sz, prog)?, sz);
                        if i >= 8 {
                            self.a[i - 8] = v;
                        } else {
                            self.d[i] = v;
                        }
                        addr = addr.wrapping_add(sz);
                    }
                }
                self.rd16(bus, addr, prog)?;
                if mode == 3 {
                    self.a[reg as usize] = addr;
                }
                Ok(())
            }

            Op::Tst => {
                let sz = size_std(op);
                let ea = self.ea(bus, mode, reg, sz)?;
                let v = self.rd_ea(bus, ea, sz)?;
                self.flags_logic(v, sz);
                Ok(())
            }
            Op::Tas => {
                let ea = self.ea(bus, mode, reg, 1)?;
                let v = self.rd_ea(bus, ea, 1)?;
                self.flags_logic(v, 1);
                if mode != 0 {
                    self.cycles += 2;
                    if !bus.tas_writes_back() {
                        // The write cycle runs but is not completed.
                        self.cycles += 4;
                        return Ok(());
                    }
                }
                self.wr_ea(bus, ea, 1, v | 0x80)
            }
            Op::Trap => {
                self.exception(bus, 32 + (op & 15));
                Ok(())
            }
            Op::Link => {
                let r = reg as usize;
                let disp = self.fetch(bus)? as u16 as i16 as i32 as u32;
                let v = self.a[r];
                self.push32(bus, v)?;
                self.a[r] = self.a[7];
                self.a[7] = self.a[7].wrapping_add(disp);
                Ok(())
            }
            Op::Unlk => {
                let r = reg as usize;
                let sp = self.a[r];
                self.pc_adj = 2;
                let v = self.rd32(bus, sp, false)?;
                self.a[7] = sp.wrapping_add(4);
                self.a[r] = v;
                Ok(())
            }
            Op::MoveToUsp => {
                if self.sr & SF == 0 {
                    return self.privilege(bus);
                }
                self.other_sp = self.a[reg as usize];
                Ok(())
            }
            Op::MoveFromUsp => {
                if self.sr & SF == 0 {
                    return self.privilege(bus);
                }
                self.a[reg as usize] = self.other_sp;
                Ok(())
            }
            Op::Reset => {
                if self.sr & SF == 0 {
                    return self.privilege(bus);
                }
                bus.reset_devices();
                self.cycles += 128;
                Ok(())
            }
            Op::Nop => Ok(()),
            Op::Stop => {
                if self.sr & SF == 0 {
                    return self.privilege(bus);
                }
                let v = self.fetch(bus)? as u16;
                self.cycles -= 4; // the queue is not refilled
                self.set_sr(v);
                self.stopped = true;
                Ok(())
            }
            Op::Rte => {
                if self.sr & SF == 0 {
                    return self.privilege(bus);
                }
                let sp = self.a[7];
                let sr = self.rd16(bus, sp, false)? as u16;
                let pc = self.rd32(bus, sp.wrapping_add(2), false)?;
                self.a[7] = sp.wrapping_add(6);
                self.set_sr(sr);
                self.jump(pc, 4, 0)
            }
            Op::Rts => {
                let pc = self.pop32(bus)?;
                self.jump(pc, 4, 0)
            }
            Op::Trapv => {
                if self.sr & VF != 0 {
                    self.exception(bus, 7);
                }
                Ok(())
            }
            Op::Rtr => {
                let sp = self.a[7];
                let ccr = self.rd16(bus, sp, false)? as u16;
                let pc = self.rd32(bus, sp.wrapping_add(2), false)?;
                self.a[7] = sp.wrapping_add(6);
                self.sr = (self.sr & 0xFF00) | (ccr & 0x1F);
                self.jump(pc, 4, 0)
            }
            Op::Jsr | Op::Jmp => {
                let target = self.ea_addr(bus, mode, reg)?;
                let extra = match (mode, reg) {
                    (2, _) => 4,
                    (5, _) | (7, 0) | (7, 2) => 2,
                    (6, _) | (7, 3) => 4,
                    _ => 0,
                };
                // On a fault the extension words held in the prefetch
                // queue were never refilled.
                let fault = match (mode, reg) {
                    (5, _) | (7, 0) | (7, 2) => -2,
                    (7, 1) => -4,
                    _ => 0,
                };
                let ret = self.pc;
                // The target is checked before the return address is
                // stacked. JMP stacks the address after its opcode.
                if let Err(mut e) = self.jump(target, extra, fault) {
                    if kind == Op::Jmp {
                        e.pc = self.inst_pc.wrapping_add(2);
                    }
                    return Err(e);
                }
                if kind == Op::Jsr {
                    self.push32(bus, ret)?;
                }
                Ok(())
            }
            Op::Chk => {
                let ea = self.ea(bus, mode, reg, 2)?;
                let src = self.rd_ea(bus, ea, 2)? as u16 as i16;
                let dn = self.d[rx] as u16 as i16;
                self.cycles += 4;
                self.sr &= !(ZF | VF | CF);
                if dn == 0 {
                    self.sr |= ZF;
                }
                self.sr &= !NF;
                if dn < 0 {
                    self.sr |= NF;
                    // The upper-bound compare (src - dn, 16-bit) runs
                    // first; when its result is negative the trap is
                    // taken 2 cycles earlier.
                    if (src as i32 - dn as i32) & 0x8000 == 0 {
                        self.cycles += 2;
                    }
                    self.exception(bus, 6);
                } else if dn > src {
                    self.exception(bus, 6);
                } else {
                    self.cycles += 2;
                }
                Ok(())
            }
            Op::Lea => {
                let addr = self.ea_addr(bus, mode, reg)?;
                if mode == 6 || (mode == 7 && reg == 3) {
                    self.cycles += 2;
                }
                self.a[rx] = addr;
                Ok(())
            }

            Op::AddqSubq => {
                let q = (op >> 9) & 7;
                let q = if q == 0 { 8 } else { q };
                let sub = op & 0x100 != 0;
                let sz = size_std(op);
                if mode == 1 {
                    let r = reg as usize;
                    self.a[r] = if sub {
                        self.a[r].wrapping_sub(q)
                    } else {
                        self.a[r].wrapping_add(q)
                    };
                    self.cycles += 4;
                    return Ok(());
                }
                let ea = self.ea(bus, mode, reg, sz)?;
                let d = self.rd_ea(bus, ea, sz)?;
                let r = if sub {
                    let r = d.wrapping_sub(q);
                    self.flags_sub(q, d, r, sz, true);
                    r
                } else {
                    let r = d.wrapping_add(q);
                    self.flags_add(q, d, r, sz);
                    r
                };
                if mode == 0 && sz == 4 {
                    self.cycles += 4;
                }
                self.wr_ea(bus, ea, sz, r)
            }
            Op::Scc => {
                let c = self.cond(op >> 8);
                let v = if c { 0xFF } else { 0 };
                let ea = self.ea(bus, mode, reg, 1)?;
                match ea {
                    Ea::D(r) => {
                        if c {
                            self.cycles += 2;
                        }
                        self.set_d(r, v, 1);
                        Ok(())
                    }
                    _ => {
                        self.rd_ea(bus, ea, 1)?;
                        self.wr_ea(bus, ea, 1, v)
                    }
                }
            }
            Op::Dbcc => {
                let disp = self.fetch(bus)? as u16 as i16 as i32 as u32;
                if self.cond(op >> 8) {
                    self.cycles += 4;
                    return Ok(());
                }
                let r = reg as usize;
                let cnt = (self.d[r] as u16).wrapping_sub(1);
                if cnt != 0xFFFF {
                    let target = self.inst_pc.wrapping_add(2).wrapping_add(disp);
                    self.jump(target, 2, -2)?;
                    self.set_d(r, cnt as u32, 2);
                    Ok(())
                } else {
                    self.set_d(r, cnt as u32, 2);
                    self.cycles += 6;
                    Ok(())
                }
            }
            Op::Bcc | Op::Bsr => {
                let d8 = op & 0xFF;
                let disp = if d8 == 0 {
                    self.fetch(bus)? as u16 as i16 as i32 as u32
                } else {
                    d8 as u8 as i8 as i32 as u32
                };
                let target = self.inst_pc.wrapping_add(2).wrapping_add(disp);
                let extra = if d8 == 0 { 2 } else { 6 };
                let fault = if d8 == 0 { -2 } else { 2 };
                if kind == Op::Bsr {
                    let ret = self.pc;
                    self.push32(bus, ret)?;
                    return self.jump(target, extra, fault).map_err(|mut e| {
                        e.pc = target;
                        e
                    });
                }
                if self.cond(op >> 8) {
                    // A word-displacement branch stacks the address of
                    // its extension word.
                    let at = self.inst_pc.wrapping_add(2);
                    self.jump(target, extra, fault).map_err(|mut e| {
                        if d8 == 0 {
                            e.pc = at;
                        }
                        e
                    })
                } else {
                    self.cycles += 4;
                    Ok(())
                }
            }
            Op::Moveq => {
                let v = op as u8 as i8 as i32 as u32;
                self.d[rx] = v;
                self.flags_logic(v, 4);
                Ok(())
            }

            Op::OrToD | Op::AndToD | Op::SubToD | Op::AddToD | Op::CmpD => {
                let sz = size_std(op);
                let ea = self.ea(bus, mode, reg, sz)?;
                let s = self.rd_ea(bus, ea, sz)?;
                let d = self.d[rx] & sz_mask(sz);
                if sz == 4 {
                    self.cycles += if kind == Op::CmpD || !reg_or_imm(mode, reg) {
                        2
                    } else {
                        4
                    };
                }
                let r = match kind {
                    Op::OrToD => {
                        let r = d | s;
                        self.flags_logic(r, sz);
                        r
                    }
                    Op::AndToD => {
                        let r = d & s;
                        self.flags_logic(r, sz);
                        r
                    }
                    Op::SubToD => {
                        let r = d.wrapping_sub(s);
                        self.flags_sub(s, d, r, sz, true);
                        r
                    }
                    Op::AddToD => {
                        let r = d.wrapping_add(s);
                        self.flags_add(s, d, r, sz);
                        r
                    }
                    _ => {
                        let r = d.wrapping_sub(s);
                        self.flags_sub(s, d, r, sz, false);
                        return Ok(());
                    }
                };
                self.set_d(rx, r, sz);
                Ok(())
            }
            Op::OrToEa | Op::AndToEa | Op::SubToEa | Op::AddToEa | Op::Eor => {
                let sz = size_std(op);
                let ea = self.ea(bus, mode, reg, sz)?;
                let d = self.rd_ea(bus, ea, sz)?;
                let s = self.d[rx] & sz_mask(sz);
                let r = match kind {
                    Op::OrToEa => {
                        let r = d | s;
                        self.flags_logic(r, sz);
                        r
                    }
                    Op::AndToEa => {
                        let r = d & s;
                        self.flags_logic(r, sz);
                        r
                    }
                    Op::Eor => {
                        let r = d ^ s;
                        self.flags_logic(r, sz);
                        if mode == 0 && sz == 4 {
                            self.cycles += 4;
                        }
                        r
                    }
                    Op::SubToEa => {
                        let r = d.wrapping_sub(s);
                        self.flags_sub(s, d, r, sz, true);
                        r
                    }
                    _ => {
                        let r = d.wrapping_add(s);
                        self.flags_add(s, d, r, sz);
                        r
                    }
                };
                self.wr_ea(bus, ea, sz, r)
            }
            Op::Suba | Op::Adda | Op::Cmpa => {
                let sz = if op & 0x100 != 0 { 4 } else { 2 };
                let ea = self.ea(bus, mode, reg, sz)?;
                let s = sext(self.rd_ea(bus, ea, sz)?, sz);
                let d = self.a[rx];
                match kind {
                    Op::Cmpa => {
                        let r = d.wrapping_sub(s);
                        self.flags_sub(s, d, r, 4, false);
                        self.cycles += 2;
                    }
                    _ => {
                        self.a[rx] = if kind == Op::Adda {
                            d.wrapping_add(s)
                        } else {
                            d.wrapping_sub(s)
                        };
                        self.cycles += if sz == 2 || reg_or_imm(mode, reg) {
                            4
                        } else {
                            2
                        };
                    }
                }
                Ok(())
            }
            Op::Subx | Op::Addx => {
                let sz = size_std(op);
                let ry = reg as usize;
                let add = kind == Op::Addx;
                let (s, d, dst) = if op & 8 == 0 {
                    if sz == 4 {
                        self.cycles += 4;
                    }
                    (
                        self.d[ry] & sz_mask(sz),
                        self.d[rx] & sz_mask(sz),
                        Ea::D(rx),
                    )
                } else {
                    self.cycles += 2;
                    self.pc_adj = 2;
                    // Long operands are read low word first (at An-2).
                    let lo = if sz == 4 { 2 } else { 0 };
                    let sa = self.a[ry].wrapping_sub(an_step(ry, sz));
                    if !(sz == 4 && sa & 1 != 0) {
                        self.a[ry] = sa;
                    }
                    let s = self.rd(bus, sa, sz, false).map_err(|mut e| {
                        e.addr = e.addr.wrapping_add(lo);
                        e
                    })?;
                    let da = self.a[rx].wrapping_sub(an_step(rx, sz));
                    if !(sz == 4 && da & 1 != 0) {
                        self.a[rx] = da;
                    }
                    let d = self.rd(bus, da, sz, false).map_err(|mut e| {
                        e.addr = e.addr.wrapping_add(lo);
                        e
                    })?;
                    (s, d, Ea::M(da))
                };
                let x = (self.sr >> 4) as u32 & 1;
                let oldz = self.sr & ZF;
                let r = if add {
                    let r = d.wrapping_add(s).wrapping_add(x);
                    self.flags_add(s, d, r, sz);
                    r
                } else {
                    let r = d.wrapping_sub(s).wrapping_sub(x);
                    self.flags_sub(s, d, r, sz, true);
                    r
                };
                self.flags_x(r, sz, oldz);
                match dst {
                    Ea::M(a) if sz == 4 => self.wr32_desc(bus, a, r),
                    _ => self.wr_ea(bus, dst, sz, r),
                }
            }
            Op::Cmpm => {
                let sz = size_std(op);
                let ry = reg as usize;
                self.pc_adj = 2;
                // A faulting long operand leaves An advanced by one word.
                let inc = |a: u32, r: usize| {
                    if sz == 4 && a & 1 != 0 {
                        2
                    } else {
                        an_step(r, sz)
                    }
                };
                let sa = self.a[ry];
                self.a[ry] = sa.wrapping_add(inc(sa, ry));
                let s = self.rd(bus, sa, sz, false)?;
                let da = self.a[rx];
                let d = self.rd(bus, da, sz, false)?;
                self.a[rx] = da.wrapping_add(an_step(rx, sz));
                let r = d.wrapping_sub(s);
                self.flags_sub(s, d, r, sz, false);
                Ok(())
            }

            Op::Mulu | Op::Muls => {
                let ea = self.ea(bus, mode, reg, 2)?;
                let s = self.rd_ea(bus, ea, 2)?;
                let r = if kind == Op::Mulu {
                    self.cycles += 34 + 2 * s.count_ones();
                    (self.d[rx] & 0xFFFF) * s
                } else {
                    let pat = ((s << 1) ^ s) & 0xFFFF;
                    self.cycles += 34 + 2 * pat.count_ones();
                    ((self.d[rx] as u16 as i16 as i32) * (s as u16 as i16 as i32)) as u32
                };
                self.d[rx] = r;
                self.flags_logic(r, 4);
                Ok(())
            }
            Op::Divu => {
                let ea = self.ea(bus, mode, reg, 2)?;
                let s = self.rd_ea(bus, ea, 2)?;
                let dividend = self.d[rx];
                if s == 0 {
                    self.sr &= !(CF | VF);
                    self.cycles += 4;
                    self.exception(bus, 5);
                    return Ok(());
                }
                self.cycles += divu_cycles(dividend, s) - 4;
                let q = dividend / s;
                if q > 0xFFFF {
                    self.sr = (self.sr & !0x0F) | VF | NF;
                } else {
                    let rem = dividend % s;
                    self.d[rx] = rem << 16 | q;
                    self.flags_logic(q, 2);
                }
                Ok(())
            }
            Op::Divs => {
                let ea = self.ea(bus, mode, reg, 2)?;
                let s = self.rd_ea(bus, ea, 2)? as u16 as i16 as i32;
                let dividend = self.d[rx] as i32;
                if s == 0 {
                    self.sr &= !(CF | VF);
                    self.cycles += 4;
                    self.exception(bus, 5);
                    return Ok(());
                }
                self.cycles += divs_cycles(dividend, s) - 4;
                let q = (dividend as i64) / (s as i64);
                if q > i16::MAX as i64 || q < i16::MIN as i64 {
                    self.sr = (self.sr & !0x0F) | VF | NF;
                } else {
                    let rem = (dividend as i64) % (s as i64);
                    self.d[rx] = (rem as u32) << 16 | (q as u32 & 0xFFFF);
                    self.flags_logic(q as u32, 2);
                }
                Ok(())
            }
            Op::Abcd | Op::Sbcd => {
                let ry = reg as usize;
                self.cycles += 2;
                let (s, d, dst) = if op & 8 == 0 {
                    (self.d[ry] & 0xFF, self.d[rx] & 0xFF, Ea::D(rx))
                } else {
                    let sa = self.a[ry].wrapping_sub(an_step(ry, 1));
                    self.a[ry] = sa;
                    let s = self.rd8(bus, sa);
                    let da = self.a[rx].wrapping_sub(an_step(rx, 1));
                    self.a[rx] = da;
                    let d = self.rd8(bus, da);
                    (s, d, Ea::M(da))
                };
                let r = if kind == Op::Abcd {
                    self.abcd(s, d)
                } else {
                    self.sbcd(s, d)
                };
                self.wr_ea(bus, dst, 1, r)
            }
            Op::Exg => {
                let ry = reg as usize;
                match (op >> 3) & 0x1F {
                    0x08 => self.d.swap(rx, ry),
                    0x09 => self.a.swap(rx, ry),
                    _ => std::mem::swap(&mut self.d[rx], &mut self.a[ry]),
                }
                self.cycles += 2;
                Ok(())
            }

            Op::ShiftReg => {
                let sz = size_std(op);
                let r = reg as usize;
                let cnt = if op & 0x20 != 0 {
                    self.d[rx] & 63
                } else if rx == 0 {
                    8
                } else {
                    rx as u32
                };
                let v = self.d[r] & sz_mask(sz);
                let res = self.shift((op >> 3) & 3, op & 0x100 != 0, v, cnt, sz);
                self.set_d(r, res, sz);
                self.cycles += 2 + 2 * cnt + if sz == 4 { 2 } else { 0 };
                Ok(())
            }
            Op::ShiftMem => {
                let ea = self.ea(bus, mode, reg, 2)?;
                let v = self.rd_ea(bus, ea, 2)?;
                let res = self.shift((op >> 9) & 3, op & 0x100 != 0, v, 1, 2);
                self.wr_ea(bus, ea, 2, res)
            }
        }
    }

    /// MOVE destination half. Separate because an address error on the
    /// write has mode-dependent side effects on the stacked frame, the
    /// address register and the flags (the 68000 evaluates the flags of
    /// a long move in two word halves around the bus cycles).
    fn op_move_store<B: Bus>(
        &mut self,
        bus: &mut B,
        smode: u32,
        dmode: u32,
        rx: usize,
        sz: u32,
        v: u32,
    ) -> R<()> {
        let old_sr = self.sr;
        let dst = match dmode {
            // (An)+: the increment is only committed by a completed write.
            3 => Ea::M(self.a[rx]),
            // -(An): no extra internal cycles for a MOVE destination;
            // a long write faults before the decrement is committed.
            4 => {
                let a = self.a[rx].wrapping_sub(an_step(rx, sz));
                if sz != 4 {
                    self.a[rx] = a;
                }
                Ea::M(a)
            }
            _ => self.ea(bus, dmode, rx as u32, sz)?,
        };
        self.flags_logic(v, sz);
        // Without destination extension words the final prefetch runs
        // before the write; with a memory source, an abs.L destination's
        // last word is consumed without a refill.
        let src_mem = smode >= 2 && !(smode == 7 && self.ir & 7 == 4);
        self.pc_adj = if dmode <= 4 {
            2
        } else if dmode == 7 && rx == 1 && src_mem {
            (-2i32) as u32
        } else {
            0
        };
        let r = match dst {
            Ea::M(a) if dmode == 4 && sz == 4 => self.wr32_desc(bus, a, v),
            _ => self.wr_ea(bus, dst, sz, v),
        };
        match r {
            Ok(()) => {
                match dmode {
                    3 => self.a[rx] = self.a[rx].wrapping_add(an_step(rx, sz)),
                    4 if sz == 4 => self.a[rx] = self.a[rx].wrapping_sub(4),
                    _ => {}
                }
                Ok(())
            }
            Err(mut e) => {
                if dmode == 4 {
                    self.cycles += 4;
                } else if self.pc_adj == (-2i32) as u32 {
                    self.cycles -= 4;
                }
                if dmode == 4 {
                    if sz == 4 {
                        // Low word is written first.
                        e.addr = e.addr.wrapping_add(2);
                    } else {
                        // IR already holds the next opcode.
                        e.ir = bus.fetch16(self.pc & crate::AMASK);
                    }
                }
                let abs_l_mem = dmode == 7 && rx == 1 && src_mem;
                if sz == 4 && (matches!(dmode, 2 | 3 | 5 | 6) || abs_l_mem) {
                    // Flags as left by the source fetch: a memory read
                    // evaluated its low word, registers left them as is.
                    self.sr = old_sr;
                    if src_mem {
                        self.flags_logic(v & 0xFFFF, 2);
                    }
                    if dmode == 5 || dmode == 6 {
                        // High-word N/Z already evaluated.
                        let vc = self.sr & (VF | CF);
                        self.flags_logic(v >> 16, 2);
                        self.sr = (self.sr & !(VF | CF)) | vc;
                    }
                }
                Err(e)
            }
        }
    }

    // ---------------------------------------------------------------
    // Arithmetic helpers.
    // ---------------------------------------------------------------

    /// Decimal add with the 68000's undocumented V/N behavior.
    fn abcd(&mut self, s: u32, d: u32) -> u32 {
        let x = (self.sr >> 4) as u32 & 1;
        let bin = s + d + x;
        // Binary carries out of each nibble.
        let bc = ((s & d) | (!bin & s) | (!bin & d)) & 0x88;
        // Decimal carries: a nibble exceeding 9.
        let dc = (((bin + 0x66) ^ bin) & 0x110) >> 1;
        let corr = (bc | dc) - ((bc | dc) >> 2);
        let res = bin + corr;
        let carry = (bc | (bin & !res)) & 0x80 != 0;
        let mut f = self.sr & !(XF | NF | VF | CF);
        if carry {
            f |= XF | CF;
        }
        if (!bin & res) & 0x80 != 0 {
            f |= VF;
        }
        if res & 0x80 != 0 {
            f |= NF;
        }
        if res & 0xFF != 0 {
            f &= !ZF;
        }
        self.sr = f;
        res & 0xFF
    }

    /// Decimal subtract `d - s - X` with the undocumented V/N behavior.
    fn sbcd(&mut self, s: u32, d: u32) -> u32 {
        let x = (self.sr >> 4) as u32 & 1;
        let bin = d.wrapping_sub(s).wrapping_sub(x);
        let bc = ((!d & s) | (bin & !d) | (bin & s)) & 0x88;
        let corr = bc - (bc >> 2);
        let res = bin.wrapping_sub(corr);
        let carry = (bc | (!bin & res)) & 0x80 != 0;
        let mut f = self.sr & !(XF | NF | VF | CF);
        if carry {
            f |= XF | CF;
        }
        if (bin & !res) & 0x80 != 0 {
            f |= VF;
        }
        if res & 0x80 != 0 {
            f |= NF;
        }
        if res & 0xFF != 0 {
            f &= !ZF;
        }
        self.sr = f;
        res & 0xFF
    }

    /// Shift/rotate `v` (already masked to `sz`) by `cnt`; sets flags.
    /// `kind`: 0 AS, 1 LS, 2 ROX, 3 RO.
    fn shift(&mut self, kind: u32, left: bool, v: u32, cnt: u32, sz: u32) -> u32 {
        let bits = sz * 8;
        let m = sz_mask(sz);
        let msb = sz_msb(sz);
        let xold = self.sr & XF != 0;
        let mut c = false;
        let mut vf = false;
        let mut x = xold;
        let r;
        if cnt == 0 {
            r = v;
            if kind == 2 {
                c = xold;
            }
        } else {
            match (kind, left) {
                (0, true) | (1, true) => {
                    if cnt >= bits {
                        r = 0;
                        c = cnt == bits && v & 1 != 0;
                        if kind == 0 {
                            vf = v != 0;
                        }
                    } else {
                        r = (v << cnt) & m;
                        c = (v >> (bits - cnt)) & 1 != 0;
                        if kind == 0 {
                            let top = if cnt + 1 >= bits {
                                m
                            } else {
                                m ^ (m >> (cnt + 1))
                            };
                            let t = v & top;
                            vf = t != 0 && t != top;
                        }
                    }
                    x = c;
                }
                (0, false) => {
                    let neg = v & msb != 0;
                    if cnt >= bits {
                        r = if neg { m } else { 0 };
                        c = neg;
                    } else {
                        r = ((sext(v, sz) as i32) >> cnt) as u32 & m;
                        c = (v >> (cnt - 1)) & 1 != 0;
                    }
                    x = c;
                }
                (1, false) => {
                    if cnt >= bits {
                        r = 0;
                        c = cnt == bits && v & msb != 0;
                    } else {
                        r = v >> cnt;
                        c = (v >> (cnt - 1)) & 1 != 0;
                    }
                    x = c;
                }
                (3, true) => {
                    let n = cnt % bits;
                    r = if n == 0 {
                        v
                    } else {
                        ((v << n) | (v >> (bits - n))) & m
                    };
                    c = r & 1 != 0;
                }
                (3, false) => {
                    let n = cnt % bits;
                    r = if n == 0 {
                        v
                    } else {
                        ((v >> n) | (v << (bits - n))) & m
                    };
                    c = r & msb != 0;
                }
                _ => {
                    // ROXL / ROXR through X: a (bits+1)-bit rotation.
                    let w = bits as u64 + 1;
                    let wm = (1u64 << w) - 1;
                    let val = ((xold as u64) << bits) | v as u64;
                    let n = cnt as u64 % w;
                    let rot = if n == 0 {
                        val
                    } else if left {
                        ((val << n) | (val >> (w - n))) & wm
                    } else {
                        ((val >> n) | (val << (w - n))) & wm
                    };
                    r = rot as u32 & m;
                    x = (rot >> bits) & 1 != 0;
                    c = x;
                }
            }
        }
        let mut f = 0;
        if r & msb != 0 {
            f |= NF;
        }
        if r == 0 {
            f |= ZF;
        }
        if vf {
            f |= VF;
        }
        if c {
            f |= CF;
        }
        if x {
            f |= XF;
        }
        self.sr = (self.sr & !0x1F) | f;
        r
    }
}

/// DIVU execution time (total, excluding EA), derived from the shift-
/// and-subtract hardware algorithm: each of the 16 quotient steps costs
/// more when the partial remainder does not require a subtract.
pub(crate) fn divu_cycles(dividend: u32, divisor: u32) -> u32 {
    if (dividend >> 16) >= divisor {
        return 10;
    }
    let mut mc = 38u32;
    let hdiv = divisor << 16;
    let mut rem = dividend;
    for _ in 0..15 {
        let msb = rem & 0x8000_0000 != 0;
        rem <<= 1;
        if msb {
            rem = rem.wrapping_sub(hdiv);
        } else {
            mc += 2;
            if rem >= hdiv {
                rem -= hdiv;
                mc -= 1;
            }
        }
    }
    mc * 2
}

/// DIVS execution time (total, excluding EA).
pub(crate) fn divs_cycles(dividend: i32, divisor: i32) -> u32 {
    let mut mc = 6u32;
    if dividend < 0 {
        mc += 1;
    }
    let adend = dividend.unsigned_abs();
    let asor = divisor.unsigned_abs();
    if (adend >> 16) >= asor {
        return (mc + 2) * 2;
    }
    mc += 55;
    if divisor >= 0 {
        if dividend >= 0 {
            mc -= 1;
        } else {
            mc += 1;
        }
    }
    let mut q = adend / asor;
    for _ in 0..15 {
        if q & 0x8000 == 0 {
            mc += 1;
        }
        q <<= 1;
    }
    mc * 2
}
