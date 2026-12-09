//! Opcode classification. Every one of the 65536 opcode words is
//! classified once into an [`Op`] (with addressing-mode legality already
//! checked), so the hot path is a single table load + `match`.

use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum Op {
    Illegal,
    LineA,
    LineF,
    // line 0
    ImmCcr,
    ImmSr,
    Ori,
    Andi,
    Subi,
    Addi,
    Eori,
    Cmpi,
    BtstD,
    BchgD,
    BclrD,
    BsetD,
    BtstI,
    BchgI,
    BclrI,
    BsetI,
    Movep,
    // lines 1..3
    Move,
    Movea,
    // line 4
    MoveFromSr,
    MoveToCcr,
    MoveToSr,
    Negx,
    Clr,
    Neg,
    Not,
    Nbcd,
    Swap,
    Pea,
    ExtW,
    ExtL,
    MovemToMem,
    MovemToReg,
    Tst,
    Tas,
    Trap,
    Link,
    Unlk,
    MoveToUsp,
    MoveFromUsp,
    Reset,
    Nop,
    Stop,
    Rte,
    Rts,
    Trapv,
    Rtr,
    Jsr,
    Jmp,
    Chk,
    Lea,
    // line 5..7
    AddqSubq,
    Scc,
    Dbcc,
    Bcc,
    Bsr,
    Moveq,
    // line 8
    OrToD,
    OrToEa,
    Divu,
    Divs,
    Sbcd,
    // line 9 / D
    SubToD,
    SubToEa,
    Suba,
    Subx,
    AddToD,
    AddToEa,
    Adda,
    Addx,
    // line B
    CmpD,
    Cmpa,
    Eor,
    Cmpm,
    // line C
    AndToD,
    AndToEa,
    Mulu,
    Muls,
    Abcd,
    Exg,
    // line E
    ShiftReg,
    ShiftMem,
}

// Addressing-mode classes as bit sets over the 12 68000 modes:
// 0 Dn, 1 An, 2 (An), 3 (An)+, 4 -(An), 5 (d16,An), 6 (d8,An,Xn),
// 7 abs.W, 8 abs.L, 9 (d16,PC), 10 (d8,PC,Xn), 11 #imm.
const ALL: u16 = 0xFFF;
const DATA: u16 = ALL & !0x002;
const DATA_ALT: u16 = 0x1FD;
const MEM_ALT: u16 = 0x1FC;
const ALT: u16 = 0x1FF;
const CTRL: u16 = 0x7E4;
const CTRL_ALT: u16 = 0x1E4;
const IMM: u16 = 0x800;
const AN: u16 = 0x002;
const PREDEC: u16 = 0x010;
const POSTINC: u16 = 0x008;

#[inline]
fn ea_ok(mode: u32, reg: u32, cls: u16) -> bool {
    let idx = if mode < 7 {
        mode
    } else if reg <= 4 {
        7 + reg
    } else {
        return false;
    };
    cls & (1 << idx) != 0
}

fn classify(op: u32) -> Op {
    use Op::*;
    let mode = (op >> 3) & 7;
    let reg = op & 7;
    let ea = |cls: u16| ea_ok(mode, reg, cls);
    let sz = (op >> 6) & 3;
    let bit8 = op & 0x100 != 0;
    let pick = |ok: bool, o: Op| if ok { o } else { Illegal };

    match op >> 12 {
        0x0 => {
            if bit8 {
                if mode == 1 {
                    return Movep;
                }
                return match sz {
                    0 => pick(ea(DATA), BtstD),
                    1 => pick(ea(DATA_ALT), BchgD),
                    2 => pick(ea(DATA_ALT), BclrD),
                    _ => pick(ea(DATA_ALT), BsetD),
                };
            }
            let kind = (op >> 9) & 7;
            match kind {
                0 | 1 | 5 => {
                    if op & 0xFF == 0x3C {
                        return pick(sz == 0, ImmCcr);
                    }
                    if op & 0xFF == 0x7C {
                        return ImmSr;
                    }
                    let o = match kind {
                        0 => Ori,
                        1 => Andi,
                        _ => Eori,
                    };
                    pick(sz < 3 && ea(DATA_ALT), o)
                }
                2 => pick(sz < 3 && ea(DATA_ALT), Subi),
                3 => pick(sz < 3 && ea(DATA_ALT), Addi),
                6 => pick(sz < 3 && ea(DATA_ALT), Cmpi),
                4 => match sz {
                    0 => pick(ea(DATA & !IMM), BtstI),
                    1 => pick(ea(DATA_ALT), BchgI),
                    2 => pick(ea(DATA_ALT), BclrI),
                    _ => pick(ea(DATA_ALT), BsetI),
                },
                _ => Illegal,
            }
        }
        0x1..=0x3 => {
            let byte = op >> 12 == 1;
            let dmode = (op >> 6) & 7;
            let dreg = (op >> 9) & 7;
            let src_ok = ea(if byte { DATA } else { ALL });
            if !src_ok {
                return Illegal;
            }
            if dmode == 1 {
                pick(!byte, Movea)
            } else {
                pick(ea_ok(dmode, dreg, DATA_ALT), Move)
            }
        }
        0x4 => {
            if bit8 {
                return match (op >> 6) & 3 {
                    2 => pick(ea(DATA), Chk),
                    3 => pick(ea(CTRL), Lea),
                    _ => Illegal,
                };
            }
            match (op >> 8) & 0xF {
                0x0 => {
                    if sz == 3 {
                        pick(ea(DATA_ALT), MoveFromSr)
                    } else {
                        pick(ea(DATA_ALT), Negx)
                    }
                }
                0x2 => pick(sz != 3 && ea(DATA_ALT), Clr),
                0x4 => {
                    if sz == 3 {
                        pick(ea(DATA), MoveToCcr)
                    } else {
                        pick(ea(DATA_ALT), Neg)
                    }
                }
                0x6 => {
                    if sz == 3 {
                        pick(ea(DATA), MoveToSr)
                    } else {
                        pick(ea(DATA_ALT), Not)
                    }
                }
                0x8 => match sz {
                    0 => pick(ea(DATA_ALT), Nbcd),
                    1 => {
                        if mode == 0 {
                            Swap
                        } else {
                            pick(ea(CTRL), Pea)
                        }
                    }
                    2 => {
                        if mode == 0 {
                            ExtW
                        } else {
                            pick(ea(CTRL_ALT | PREDEC), MovemToMem)
                        }
                    }
                    _ => {
                        if mode == 0 {
                            ExtL
                        } else {
                            pick(ea(CTRL_ALT | PREDEC), MovemToMem)
                        }
                    }
                },
                0xA => {
                    if op == 0x4AFC {
                        Illegal
                    } else if sz == 3 {
                        pick(ea(DATA_ALT), Tas)
                    } else {
                        pick(ea(DATA_ALT), Tst)
                    }
                }
                0xC => pick(sz >= 2 && ea(CTRL | POSTINC), MovemToReg),
                0xE => match sz {
                    1 => match mode {
                        0 | 1 => Trap,
                        2 => Link,
                        3 => Unlk,
                        4 => MoveToUsp,
                        5 => MoveFromUsp,
                        6 => match reg {
                            0 => Reset,
                            1 => Nop,
                            2 => Stop,
                            3 => Rte,
                            5 => Rts,
                            6 => Trapv,
                            7 => Rtr,
                            _ => Illegal,
                        },
                        _ => Illegal,
                    },
                    2 => pick(ea(CTRL), Jsr),
                    3 => pick(ea(CTRL), Jmp),
                    _ => Illegal,
                },
                _ => Illegal,
            }
        }
        0x5 => {
            if sz == 3 {
                if mode == 1 {
                    Dbcc
                } else {
                    pick(ea(DATA_ALT), Scc)
                }
            } else {
                pick(ea(ALT) && !(sz == 0 && mode == 1), AddqSubq)
            }
        }
        0x6 => {
            if (op >> 8) & 0xF == 1 {
                Bsr
            } else {
                Bcc
            }
        }
        0x7 => pick(!bit8, Moveq),
        0x8 => {
            if sz == 3 {
                pick(ea(DATA), if bit8 { Divs } else { Divu })
            } else if bit8 && mode <= 1 {
                pick(sz == 0, Sbcd)
            } else if bit8 {
                pick(ea(MEM_ALT), OrToEa)
            } else {
                pick(ea(DATA), OrToD)
            }
        }
        0x9 | 0xD => {
            let add = op >> 12 == 0xD;
            if sz == 3 {
                pick(ea(ALL), if add { Adda } else { Suba })
            } else if bit8 && mode <= 1 {
                if add { Addx } else { Subx }
            } else if bit8 {
                pick(ea(MEM_ALT), if add { AddToEa } else { SubToEa })
            } else {
                let cls = if sz == 0 { ALL & !AN } else { ALL };
                pick(ea(cls), if add { AddToD } else { SubToD })
            }
        }
        0xB => {
            if sz == 3 {
                pick(ea(ALL), Cmpa)
            } else if bit8 {
                if mode == 1 {
                    Cmpm
                } else {
                    pick(ea(DATA_ALT), Eor)
                }
            } else {
                let cls = if sz == 0 { ALL & !AN } else { ALL };
                pick(ea(cls), CmpD)
            }
        }
        0xC => {
            if sz == 3 {
                pick(ea(DATA), if bit8 { Muls } else { Mulu })
            } else if bit8 && mode <= 1 {
                match (op >> 3) & 0x1F {
                    0b00000 | 0b00001 => Abcd,
                    0b01000 | 0b01001 | 0b10001 => Exg,
                    _ => Illegal,
                }
            } else if bit8 {
                pick(ea(MEM_ALT), AndToEa)
            } else {
                pick(ea(DATA), AndToD)
            }
        }
        0xE => {
            if sz == 3 {
                pick(op & 0x800 == 0 && ea(MEM_ALT), ShiftMem)
            } else {
                ShiftReg
            }
        }
        0xA => LineA,
        _ => LineF,
    }
}

static TABLE: OnceLock<Box<[Op; 65536]>> = OnceLock::new();

pub(crate) fn table() -> &'static [Op; 65536] {
    TABLE.get_or_init(|| {
        let mut t = Box::new([Op::Illegal; 65536]);
        for (op, slot) in t.iter_mut().enumerate() {
            *slot = classify(op as u32);
        }
        t
    })
}
