//! Hitachi SH-2 (SH7604) interpreter: the CPU core only — on-chip
//! peripherals belong to the board's bus. Big-endian, 16-bit fixed
//! instructions, delayed branches.

use aruan_snap::{Reader, Result, Writer};

pub mod soc;

/// What the CPU sees. Accesses are naturally aligned by the core.
pub trait Bus {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn read32(&mut self, addr: u32) -> u32;
    fn write8(&mut self, addr: u32, val: u8);
    fn write16(&mut self, addr: u32, val: u16);
    fn write32(&mut self, addr: u32, val: u32);
    /// An instruction word (decrypting boards decode here).
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.read16(addr)
    }
    /// Interrupt acknowledge for `level`: `Some(vector)` for a vectored
    /// source, `None` = the SH7604 auto-vector (64 + level / 2).
    fn int_ack(&mut self, level: u8) -> Option<u8> {
        let _ = level;
        None
    }
}

const T: u32 = 0x001;
const S: u32 = 0x002;
const Q: u32 = 0x100;
const M: u32 = 0x200;
const SR_MASK: u32 = 0x3F3;

#[derive(Clone, Debug)]
pub struct Sh2 {
    pub r: [u32; 16],
    pub sr: u32,
    pub gbr: u32,
    pub vbr: u32,
    pub mach: u32,
    pub macl: u32,
    pub pr: u32,
    pub pc: u32,
    /// Pending external interrupt level (0 = none).
    pub irq_level: u8,
    /// Vector supplied with the pending interrupt (`None` = auto-vector).
    pub irq_vector: Option<u8>,
    pub sleeping: bool,
    /// Debug: last illegal opcode seen.
    pub illegal: Option<(u32, u16)>,
}

impl Default for Sh2 {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn sext8(v: u32) -> u32 {
    v as u8 as i8 as i32 as u32
}
#[inline]
fn sext12(v: u32) -> u32 {
    (((v & 0xFFF) << 20) as i32 >> 20) as u32
}
#[inline]
fn sext16(v: u32) -> u32 {
    v as u16 as i16 as i32 as u32
}

impl Sh2 {
    pub fn new() -> Self {
        Self { r: [0; 16], sr: 0xF0, gbr: 0, vbr: 0, mach: 0, macl: 0, pr: 0, pc: 0, irq_level: 0, irq_vector: None, sleeping: false, illegal: None }
    }

    /// Power-on reset: PC and R15 from vectors 0 and 1.
    pub fn reset(&mut self, bus: &mut impl Bus) {
        self.vbr = 0;
        self.sr = 0xF0;
        self.pc = bus.read32(0);
        self.r[15] = bus.read32(4);
        self.sleeping = false;
    }

    /// Raise (level > 0) or clear the external interrupt request.
    pub fn set_irq(&mut self, level: u8, vector: Option<u8>) {
        self.irq_level = level;
        self.irq_vector = vector;
    }

    fn t(&self) -> bool {
        self.sr & T != 0
    }
    fn set_t(&mut self, v: bool) {
        if v { self.sr |= T } else { self.sr &= !T }
    }

    fn exception(&mut self, bus: &mut impl Bus, vector: u32, ret_pc: u32) {
        self.r[15] = self.r[15].wrapping_sub(4);
        bus.write32(self.r[15], self.sr);
        self.r[15] = self.r[15].wrapping_sub(4);
        bus.write32(self.r[15], ret_pc);
        self.pc = bus.read32(self.vbr.wrapping_add(vector * 4));
    }

    /// Execute one instruction (a branch together with its delay slot)
    /// or take a pending interrupt. Returns cycles used.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        let mask = ((self.sr >> 4) & 0xF) as u8;
        if self.irq_level > mask {
            let level = self.irq_level;
            let v = bus.int_ack(level).or(self.irq_vector).map_or(64 + u32::from(level) / 2, u32::from);
            self.sleeping = false;
            let pc = self.pc;
            self.exception(bus, v, pc);
            self.sr = (self.sr & !0xF0) | (u32::from(level) << 4);
            return 13;
        }
        if self.sleeping {
            return 4;
        }
        let pc = self.pc;
        let op = bus.fetch16(pc);
        self.pc = pc.wrapping_add(2);
        self.exec(bus, op, pc, false)
    }

    /// Run the delay-slot instruction of a branch at `branch_pc`, then
    /// jump to `target`. The PC has already changed when the slot runs
    /// (the manual's Delay_Slot operation): PC-relative operands of a
    /// slot instruction count from the branch destination.
    fn delay(&mut self, bus: &mut impl Bus, branch_pc: u32, target: u32) -> u32 {
        let slot = branch_pc.wrapping_add(2);
        let op = bus.fetch16(slot);
        self.pc = slot.wrapping_add(2);
        let c = self.exec(bus, op, target, true);
        self.pc = target;
        c + 1
    }

    fn exec(&mut self, bus: &mut impl Bus, op: u16, pc: u32, in_slot: bool) -> u32 {
        let op32 = op as u32;
        let n = ((op >> 8) & 0xF) as usize;
        let m = ((op >> 4) & 0xF) as usize;
        let imm = op32 & 0xFF;
        let d4 = op32 & 0xF;
        match op >> 12 {
            0x0 => match op & 0xF {
                0x2 => match m {
                    0 => self.r[n] = self.sr,
                    1 => self.r[n] = self.gbr,
                    2 => self.r[n] = self.vbr,
                    _ => return self.illegal(bus, op, pc),
                },
                0x3 => match m {
                    0 => {
                        // BSRF Rn
                        if in_slot {
                            return self.illegal(bus, op, pc);
                        }
                        self.pr = pc.wrapping_add(4);
                        let t = pc.wrapping_add(4).wrapping_add(self.r[n]);
                        return self.delay(bus, pc, t) + 1;
                    }
                    2 => {
                        // BRAF Rn
                        if in_slot {
                            return self.illegal(bus, op, pc);
                        }
                        let t = pc.wrapping_add(4).wrapping_add(self.r[n]);
                        return self.delay(bus, pc, t) + 1;
                    }
                    _ => return self.illegal(bus, op, pc),
                },
                0x4 => bus.write8(self.r[n].wrapping_add(self.r[0]), self.r[m] as u8),
                0x5 => bus.write16(self.r[n].wrapping_add(self.r[0]), self.r[m] as u16),
                0x6 => bus.write32(self.r[n].wrapping_add(self.r[0]), self.r[m]),
                0x7 => {
                    self.macl = self.r[n].wrapping_mul(self.r[m]);
                    return 2;
                }
                0x8 => match op {
                    0x0008 => self.sr &= !T,
                    0x0018 => self.sr |= T,
                    0x0028 => {
                        self.mach = 0;
                        self.macl = 0;
                    }
                    _ => return self.illegal(bus, op, pc),
                },
                0x9 => match op & 0x00FF {
                    0x09 if n == 0 => {}
                    0x19 if n == 0 => {
                        self.sr &= !(M | Q | T);
                    }
                    0x29 => self.r[n] = self.sr & T,
                    _ => return self.illegal(bus, op, pc),
                },
                0xA => match m {
                    0 => self.r[n] = self.mach,
                    1 => self.r[n] = self.macl,
                    2 => self.r[n] = self.pr,
                    _ => return self.illegal(bus, op, pc),
                },
                0xB => match op {
                    0x000B => {
                        if in_slot {
                            return self.illegal(bus, op, pc);
                        }
                        let t = self.pr;
                        return self.delay(bus, pc, t) + 1;
                    }
                    0x001B => {
                        self.sleeping = true;
                        return 3;
                    }
                    0x002B => {
                        if in_slot {
                            return self.illegal(bus, op, pc);
                        }
                        let t = bus.read32(self.r[15]);
                        self.r[15] = self.r[15].wrapping_add(4);
                        let sr = bus.read32(self.r[15]);
                        self.r[15] = self.r[15].wrapping_add(4);
                        self.sr = sr & SR_MASK;
                        return self.delay(bus, pc, t) + 3;
                    }
                    _ => return self.illegal(bus, op, pc),
                },
                0xC => self.r[n] = sext8(bus.read8(self.r[m].wrapping_add(self.r[0])) as u32),
                0xD => self.r[n] = sext16(bus.read16(self.r[m].wrapping_add(self.r[0])) as u32),
                0xE => self.r[n] = bus.read32(self.r[m].wrapping_add(self.r[0])),
                0xF => {
                    // MAC.L @Rm+,@Rn+
                    let b = bus.read32(self.r[n]) as i32 as i64;
                    self.r[n] = self.r[n].wrapping_add(4);
                    let a = bus.read32(self.r[m]) as i32 as i64;
                    self.r[m] = self.r[m].wrapping_add(4);
                    let acc = ((self.mach as u64) << 32 | self.macl as u64) as i64;
                    let mut res = acc.wrapping_add(a * b);
                    if self.sr & S != 0 {
                        res = res.clamp(-(1i64 << 47), (1i64 << 47) - 1);
                    }
                    self.mach = (res >> 32) as u32;
                    self.macl = res as u32;
                    return 3;
                }
                _ => return self.illegal(bus, op, pc),
            },
            0x1 => bus.write32(self.r[n].wrapping_add(d4 * 4), self.r[m]),
            0x2 => match op & 0xF {
                0x0 => bus.write8(self.r[n], self.r[m] as u8),
                0x1 => bus.write16(self.r[n], self.r[m] as u16),
                0x2 => bus.write32(self.r[n], self.r[m]),
                0x4 => {
                    let a = self.r[n].wrapping_sub(1);
                    bus.write8(a, self.r[m] as u8);
                    self.r[n] = a;
                }
                0x5 => {
                    let a = self.r[n].wrapping_sub(2);
                    bus.write16(a, self.r[m] as u16);
                    self.r[n] = a;
                }
                0x6 => {
                    let a = self.r[n].wrapping_sub(4);
                    bus.write32(a, self.r[m]);
                    self.r[n] = a;
                }
                0x7 => {
                    // DIV0S
                    let q = self.r[n] >> 31 != 0;
                    let mm = self.r[m] >> 31 != 0;
                    self.sr = (self.sr & !(Q | M | T)) | if q { Q } else { 0 } | if mm { M } else { 0 } | if q != mm { T } else { 0 };
                }
                0x8 => self.set_t(self.r[n] & self.r[m] == 0),
                0x9 => self.r[n] &= self.r[m],
                0xA => self.r[n] ^= self.r[m],
                0xB => self.r[n] |= self.r[m],
                0xC => {
                    let x = self.r[n] ^ self.r[m];
                    let any = x & 0xFF000000 == 0 || x & 0xFF0000 == 0 || x & 0xFF00 == 0 || x & 0xFF == 0;
                    self.set_t(any);
                }
                0xD => self.r[n] = (self.r[n] >> 16) | (self.r[m] << 16),
                0xE => self.macl = (self.r[n] & 0xFFFF) * (self.r[m] & 0xFFFF),
                0xF => self.macl = ((self.r[n] as i16 as i32) * (self.r[m] as i16 as i32)) as u32,
                _ => return self.illegal(bus, op, pc),
            },
            0x3 => match op & 0xF {
                0x0 => self.set_t(self.r[n] == self.r[m]),
                0x2 => self.set_t(self.r[n] >= self.r[m]),
                0x3 => self.set_t(self.r[n] as i32 >= self.r[m] as i32),
                0x4 => self.div1(n, m),
                0x5 => {
                    let p = (self.r[n] as u64) * (self.r[m] as u64);
                    self.mach = (p >> 32) as u32;
                    self.macl = p as u32;
                    return 2;
                }
                0x6 => self.set_t(self.r[n] > self.r[m]),
                0x7 => self.set_t(self.r[n] as i32 > self.r[m] as i32),
                0x8 => self.r[n] = self.r[n].wrapping_sub(self.r[m]),
                0xA => {
                    let (a, b) = (self.r[n], self.r[m]);
                    let c = self.t() as u32;
                    let r = a.wrapping_sub(b).wrapping_sub(c);
                    self.set_t((a as u64) < (b as u64) + c as u64);
                    self.r[n] = r;
                }
                0xB => {
                    let (a, b) = (self.r[n] as i32, self.r[m] as i32);
                    let (r, o) = a.overflowing_sub(b);
                    self.r[n] = r as u32;
                    self.set_t(o);
                }
                0xC => self.r[n] = self.r[n].wrapping_add(self.r[m]),
                0xD => {
                    let p = (self.r[n] as i32 as i64) * (self.r[m] as i32 as i64);
                    self.mach = (p >> 32) as u32;
                    self.macl = p as u32;
                    return 2;
                }
                0xE => {
                    let (a, b) = (self.r[n], self.r[m]);
                    let s = a as u64 + b as u64 + self.t() as u64;
                    self.r[n] = s as u32;
                    self.set_t(s >> 32 != 0);
                }
                0xF => {
                    let (r, o) = (self.r[n] as i32).overflowing_add(self.r[m] as i32);
                    self.r[n] = r as u32;
                    self.set_t(o);
                }
                _ => return self.illegal(bus, op, pc),
            },
            0x4 => return self.exec4(bus, op, pc, n, m, in_slot),
            0x5 => self.r[n] = bus.read32(self.r[m].wrapping_add(d4 * 4)),
            0x6 => match op & 0xF {
                0x0 => self.r[n] = sext8(bus.read8(self.r[m]) as u32),
                0x1 => self.r[n] = sext16(bus.read16(self.r[m]) as u32),
                0x2 => self.r[n] = bus.read32(self.r[m]),
                0x3 => self.r[n] = self.r[m],
                0x4 => {
                    let v = sext8(bus.read8(self.r[m]) as u32);
                    if n != m {
                        self.r[m] = self.r[m].wrapping_add(1);
                    }
                    self.r[n] = v;
                }
                0x5 => {
                    let v = sext16(bus.read16(self.r[m]) as u32);
                    if n != m {
                        self.r[m] = self.r[m].wrapping_add(2);
                    }
                    self.r[n] = v;
                }
                0x6 => {
                    let v = bus.read32(self.r[m]);
                    if n != m {
                        self.r[m] = self.r[m].wrapping_add(4);
                    }
                    self.r[n] = v;
                }
                0x7 => self.r[n] = !self.r[m],
                0x8 => {
                    let v = self.r[m];
                    self.r[n] = (v & 0xFFFF0000) | ((v & 0xFF) << 8) | ((v >> 8) & 0xFF);
                }
                0x9 => self.r[n] = self.r[m].rotate_left(16),
                0xA => {
                    let v = self.r[m];
                    let c = self.t() as u32;
                    let r = 0u32.wrapping_sub(v).wrapping_sub(c);
                    self.set_t(v != 0 || c != 0);
                    self.r[n] = r;
                }
                0xB => self.r[n] = self.r[m].wrapping_neg(),
                0xC => self.r[n] = self.r[m] & 0xFF,
                0xD => self.r[n] = self.r[m] & 0xFFFF,
                0xE => self.r[n] = sext8(self.r[m]),
                0xF => self.r[n] = sext16(self.r[m]),
                _ => unreachable!(),
            },
            0x7 => self.r[n] = self.r[n].wrapping_add(sext8(imm)),
            0x8 => match n {
                0x0 => bus.write8(self.r[m].wrapping_add(d4), self.r[0] as u8),
                0x1 => bus.write16(self.r[m].wrapping_add(d4 * 2), self.r[0] as u16),
                0x4 => self.r[0] = sext8(bus.read8(self.r[m].wrapping_add(d4)) as u32),
                0x5 => self.r[0] = sext16(bus.read16(self.r[m].wrapping_add(d4 * 2)) as u32),
                0x8 => self.set_t(self.r[0] == sext8(imm)),
                0x9 | 0xB => {
                    if in_slot {
                        return self.illegal(bus, op, pc);
                    }
                    let taken = self.t() == (n == 0x9);
                    if taken {
                        self.pc = pc.wrapping_add(4).wrapping_add(sext8(imm) << 1);
                        return 3;
                    }
                }
                0xD | 0xF => {
                    if in_slot {
                        return self.illegal(bus, op, pc);
                    }
                    let taken = self.t() == (n == 0xD);
                    if taken {
                        let t = pc.wrapping_add(4).wrapping_add(sext8(imm) << 1);
                        return self.delay(bus, pc, t) + 1;
                    }
                }
                _ => return self.illegal(bus, op, pc),
            },
            0x9 => {
                let a = pc.wrapping_add(4).wrapping_add(imm * 2);
                self.r[n] = sext16(bus.read16(a) as u32);
            }
            0xA | 0xB => {
                if in_slot {
                    return self.illegal(bus, op, pc);
                }
                if op >> 12 == 0xB {
                    self.pr = pc.wrapping_add(4);
                }
                let t = pc.wrapping_add(4).wrapping_add(sext12(op32) << 1);
                return self.delay(bus, pc, t) + 1;
            }
            0xC => match n {
                0x0 => bus.write8(self.gbr.wrapping_add(imm), self.r[0] as u8),
                0x1 => bus.write16(self.gbr.wrapping_add(imm * 2), self.r[0] as u16),
                0x2 => bus.write32(self.gbr.wrapping_add(imm * 4), self.r[0]),
                0x3 => {
                    if in_slot {
                        return self.illegal(bus, op, pc);
                    }
                    let ret = pc.wrapping_add(2);
                    self.exception(bus, imm, ret);
                    return 8;
                }
                0x4 => self.r[0] = sext8(bus.read8(self.gbr.wrapping_add(imm)) as u32),
                0x5 => self.r[0] = sext16(bus.read16(self.gbr.wrapping_add(imm * 2)) as u32),
                0x6 => self.r[0] = bus.read32(self.gbr.wrapping_add(imm * 4)),
                0x7 => self.r[0] = (pc.wrapping_add(4) & !3).wrapping_add(imm * 4),
                0x8 => self.set_t(self.r[0] & imm == 0),
                0x9 => self.r[0] &= imm,
                0xA => self.r[0] ^= imm,
                0xB => self.r[0] |= imm,
                0xC => {
                    let v = bus.read8(self.gbr.wrapping_add(self.r[0])) as u32;
                    self.set_t(v & imm == 0);
                    return 3;
                }
                0xD | 0xE | 0xF => {
                    let a = self.gbr.wrapping_add(self.r[0]);
                    let v = bus.read8(a) as u32;
                    let r = match n {
                        0xD => v & imm,
                        0xE => v ^ imm,
                        _ => v | imm,
                    };
                    bus.write8(a, r as u8);
                    return 3;
                }
                _ => unreachable!(),
            },
            0xD => {
                let a = (pc.wrapping_add(4) & !3).wrapping_add(imm * 4);
                self.r[n] = bus.read32(a);
            }
            0xE => self.r[n] = sext8(imm),
            _ => return self.illegal(bus, op, pc),
        }
        1
    }

    fn exec4(&mut self, bus: &mut impl Bus, op: u16, pc: u32, n: usize, m: usize, in_slot: bool) -> u32 {
        match op & 0xFF {
            0x00 => {
                self.set_t(self.r[n] >> 31 != 0);
                self.r[n] <<= 1;
            }
            0x10 => {
                self.r[n] = self.r[n].wrapping_sub(1);
                self.set_t(self.r[n] == 0);
            }
            0x20 => {
                self.set_t(self.r[n] >> 31 != 0);
                self.r[n] <<= 1;
            }
            0x01 => {
                self.set_t(self.r[n] & 1 != 0);
                self.r[n] >>= 1;
            }
            0x11 => self.set_t(self.r[n] as i32 >= 0),
            0x21 => {
                self.set_t(self.r[n] & 1 != 0);
                self.r[n] = ((self.r[n] as i32) >> 1) as u32;
            }
            0x15 => self.set_t(self.r[n] as i32 > 0),
            0x04 => {
                self.set_t(self.r[n] >> 31 != 0);
                self.r[n] = self.r[n].rotate_left(1);
            }
            0x24 => {
                let c = self.t() as u32;
                self.set_t(self.r[n] >> 31 != 0);
                self.r[n] = (self.r[n] << 1) | c;
            }
            0x05 => {
                self.set_t(self.r[n] & 1 != 0);
                self.r[n] = self.r[n].rotate_right(1);
            }
            0x25 => {
                let c = self.t() as u32;
                self.set_t(self.r[n] & 1 != 0);
                self.r[n] = (self.r[n] >> 1) | (c << 31);
            }
            0x08 => self.r[n] <<= 2,
            0x18 => self.r[n] <<= 8,
            0x28 => self.r[n] <<= 16,
            0x09 => self.r[n] >>= 2,
            0x19 => self.r[n] >>= 8,
            0x29 => self.r[n] >>= 16,
            0x02 | 0x12 | 0x22 | 0x03 | 0x13 | 0x23 => {
                let v = match op & 0xFF {
                    0x02 => self.mach,
                    0x12 => self.macl,
                    0x22 => self.pr,
                    0x03 => self.sr,
                    0x13 => self.gbr,
                    _ => self.vbr,
                };
                let a = self.r[n].wrapping_sub(4);
                bus.write32(a, v);
                self.r[n] = a;
                return 2;
            }
            0x06 | 0x16 | 0x26 | 0x07 | 0x17 | 0x27 => {
                let v = bus.read32(self.r[n]);
                self.r[n] = self.r[n].wrapping_add(4);
                match op & 0xFF {
                    0x06 => self.mach = v,
                    0x16 => self.macl = v,
                    0x26 => self.pr = v,
                    0x07 => self.sr = v & SR_MASK,
                    0x17 => self.gbr = v,
                    _ => self.vbr = v,
                }
                return 3;
            }
            0x0A => self.mach = self.r[n],
            0x1A => self.macl = self.r[n],
            0x2A => self.pr = self.r[n],
            0x0E => self.sr = self.r[n] & SR_MASK,
            0x1E => self.gbr = self.r[n],
            0x2E => self.vbr = self.r[n],
            0x0B | 0x2B => {
                if in_slot {
                    return self.illegal(bus, op, pc);
                }
                if op & 0xFF == 0x0B {
                    self.pr = pc.wrapping_add(4);
                }
                let t = self.r[n];
                return self.delay(bus, pc, t) + 1;
            }
            0x1B => {
                let v = bus.read8(self.r[n]);
                self.set_t(v == 0);
                bus.write8(self.r[n], v | 0x80);
                return 4;
            }
            _ if op & 0xF == 0xF => {
                // MAC.W @Rm+,@Rn+
                let b = bus.read16(self.r[n]) as i16 as i64;
                self.r[n] = self.r[n].wrapping_add(2);
                let a = bus.read16(self.r[m]) as i16 as i64;
                self.r[m] = self.r[m].wrapping_add(2);
                if self.sr & S != 0 {
                    let r = (self.macl as i32 as i64) + a * b;
                    if r > i32::MAX as i64 || r < i32::MIN as i64 {
                        self.mach |= 1;
                        self.macl = if r > 0 { i32::MAX as u32 } else { i32::MIN as u32 };
                    } else {
                        self.macl = r as u32;
                    }
                } else {
                    let acc = ((self.mach as u64) << 32 | self.macl as u64) as i64;
                    let r = acc.wrapping_add(a * b);
                    self.mach = (r >> 32) as u32;
                    self.macl = r as u32;
                }
                return 3;
            }
            _ => return self.illegal(bus, op, pc),
        }
        1
    }

    /// DIV1 Rm,Rn — one step of the non-restoring division.
    fn div1(&mut self, n: usize, m: usize) {
        let old_q = self.sr & Q != 0;
        let mm = self.sr & M != 0;
        let mut q = self.r[n] >> 31 != 0;
        self.r[n] = (self.r[n] << 1) | self.t() as u32;
        let tmp0 = self.r[n];
        // Subtract when the old Q equals M, else add; the new Q is the
        // shifted-out bit, the carry/borrow and M combined (the manual's
        // eight-case table reduces to this).
        let c = if old_q == mm {
            self.r[n] = self.r[n].wrapping_sub(self.r[m]);
            self.r[n] > tmp0
        } else {
            self.r[n] = self.r[n].wrapping_add(self.r[m]);
            self.r[n] < tmp0
        };
        q = q ^ c ^ mm;
        if q { self.sr |= Q } else { self.sr &= !Q }
        self.set_t(q == mm);
    }

    fn illegal(&mut self, bus: &mut impl Bus, op: u16, pc: u32) -> u32 {
        self.illegal = Some((pc, op));
        self.exception(bus, 4, pc);
        8
    }

    pub fn save(&self, w: &mut Writer) {
        w.u32s(&self.r);
        for v in [self.sr, self.gbr, self.vbr, self.mach, self.macl, self.pr, self.pc] {
            w.u32(v);
        }
        w.bool(self.sleeping);
    }

    pub fn load(&mut self, r: &mut Reader) -> Result<()> {
        let regs = r.u32s()?;
        if regs.len() == 16 {
            self.r.copy_from_slice(&regs);
        }
        self.sr = r.u32()?;
        self.gbr = r.u32()?;
        self.vbr = r.u32()?;
        self.mach = r.u32()?;
        self.macl = r.u32()?;
        self.pr = r.u32()?;
        self.pc = r.u32()?;
        self.sleeping = r.bool()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
