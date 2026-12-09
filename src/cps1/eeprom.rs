//! Microwire serial EEPROM, 1 Kbit, in byte (128 × 8) or word
//! (64 × 16) organisation. Written from the Microwire protocol: with
//! chip select high, each rising clock edge shifts one bit in —
//! leading zeros, a start bit (1), a 2-bit opcode, the address — then
//! data in (writes) or out (reads: a dummy 0, then the word MSB first).
//! The organisation is the game's own (`find_eeprom`): QSound boards
//! clock 11 command bits (7-bit address, bytes), Pang! 3 10 (6-bit
//! address, words).
//!
//! Opcodes: 10 read, 01 write, 11 erase; 00 + the top two address
//! bits: 11 write enable, 00 write disable, 10 erase all, 01 write all.

/// Find a bit-banged Microwire EEPROM in a 68000 program: the command
/// routine raises chip select (`OR.W #$80,D2 / MOVE.W D2,port`) and
/// loads its bit counter (`MOVE.W #n,D3`). Returns (port address,
/// address bits): n+1 command bits = a leading 0, start, 2-bit opcode
/// and the address.
pub fn find_eeprom(program: &[u8]) -> Option<(u32, u32)> {
    let w = |o: usize| program.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let mut o = 0;
    while o + 16 <= program.len() {
        if w(o) == Some(0x0042) && w(o + 2) == Some(0x0080) && w(o + 4) == Some(0x33C2) && w(o + 10) == Some(0x363C) {
            let port = u32::from(w(o + 6)?) << 16 | u32::from(w(o + 8)?);
            let n = u32::from(w(o + 12)?);
            if (8..=12).contains(&n) && port & 1 == 0 {
                return Some((port, n + 1 - 4));
            }
        }
        o += 2;
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// Waiting for the start bit.
    Idle,
    /// Collecting opcode + address (10 bits).
    Command,
    /// Collecting the data bits for a write.
    Data,
    /// Shifting out a word (dummy bit first).
    Read,
}

#[derive(Clone, Debug)]
pub struct Eeprom {
    pub words: Vec<u16>,
    addr_bits: u32,
    data_bits: u32,
    write_enabled: bool,
    cs: bool,
    clk: bool,
    phase: Phase,
    shift: u32,
    count: u32,
    opcode: u8,
    addr: usize,
    out: u32,
    pub dout: bool,
}

impl Default for Eeprom {
    fn default() -> Self {
        Self::new(7)
    }
}

impl Eeprom {
    /// A 1 Kbit part addressed with `addr_bits` (7 = 128 × 8, 6 =
    /// 64 × 16).
    pub fn new(addr_bits: u32) -> Self {
        let data_bits = 1024 >> addr_bits;
        Self {
            words: vec![Self::blank_of(data_bits); 1 << addr_bits],
            addr_bits,
            data_bits,
            write_enabled: false,
            cs: false,
            clk: false,
            phase: Phase::Idle,
            shift: 0,
            count: 0,
            opcode: 0,
            addr: 0,
            out: 0,
            dout: true,
        }
    }

    fn blank_of(data_bits: u32) -> u16 {
        ((1u32 << data_bits) - 1) as u16
    }

    fn blank(&self) -> u16 {
        Self::blank_of(self.data_bits)
    }

    /// Drive the pins.
    pub fn set_pins(&mut self, cs: bool, clk: bool, di: bool) {
        if !cs {
            self.cs = false;
            self.clk = clk;
            self.phase = Phase::Idle;
            // Not selected: the output floats high (also "ready").
            self.dout = true;
            return;
        }
        let rising = clk && !self.clk;
        self.cs = true;
        self.clk = clk;
        if rising {
            self.clock_in(di);
        }
    }

    fn clock_in(&mut self, di: bool) {
        match self.phase {
            Phase::Idle => {
                if di {
                    self.phase = Phase::Command;
                    self.shift = 0;
                    self.count = 0;
                }
            }
            Phase::Command => {
                self.shift = self.shift << 1 | di as u32;
                self.count += 1;
                if self.count == 2 + self.addr_bits {
                    self.opcode = (self.shift >> self.addr_bits) as u8;
                    self.addr = (self.shift as usize) & (self.words.len() - 1);
                    self.command();
                }
            }
            Phase::Data => {
                self.shift = self.shift << 1 | di as u32;
                self.count += 1;
                if self.count == self.data_bits {
                    let v = self.shift as u16 & self.blank();
                    if self.write_enabled {
                        if self.opcode == 1 {
                            self.words[self.addr] = v;
                        } else {
                            self.words.fill(v);
                        }
                    }
                    self.phase = Phase::Idle;
                    self.dout = true;
                }
            }
            Phase::Read => {
                // Word bits out MSB first after the dummy 0; reads
                // continue into the next word while selected.
                self.dout = self.out >> (self.data_bits - 1) & 1 != 0;
                self.out <<= 1;
                self.count += 1;
                if self.count == self.data_bits {
                    self.addr = (self.addr + 1) & (self.words.len() - 1);
                    self.out = u32::from(self.words[self.addr]);
                    self.count = 0;
                }
            }
        }
    }

    fn command(&mut self) {
        match self.opcode {
            2 => {
                self.phase = Phase::Read;
                self.out = u32::from(self.words[self.addr]);
                self.count = 0;
                self.dout = false;
            }
            1 => {
                self.phase = Phase::Data;
                self.shift = 0;
                self.count = 0;
            }
            3 => {
                if self.write_enabled {
                    self.words[self.addr] = self.blank();
                }
                self.phase = Phase::Idle;
            }
            _ => {
                match self.addr >> (self.addr_bits - 2) {
                    3 => self.write_enabled = true,
                    0 => self.write_enabled = false,
                    2 => {
                        if self.write_enabled {
                            let b = self.blank();
                            self.words.fill(b);
                        }
                    }
                    _ => {
                        // Write all: the data bits follow.
                        self.phase = Phase::Data;
                        self.shift = 0;
                        self.count = 0;
                        return;
                    }
                }
                self.phase = Phase::Idle;
            }
        }
    }

    pub fn save(&self, w: &mut aruan_snap::Writer) {
        w.u16s(&self.words);
        w.bool(self.write_enabled);
    }

    pub fn load(&mut self, r: &mut aruan_snap::Reader) -> aruan_snap::Result<()> {
        r.u16s_into(&mut self.words)?;
        self.write_enabled = r.bool()?;
        self.phase = Phase::Idle;
        self.dout = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(e: &mut Eeprom, bits: &[bool]) {
        for &b in bits {
            e.set_pins(true, false, b);
            e.set_pins(true, true, b);
        }
    }

    fn bits(v: u32, n: u32) -> Vec<bool> {
        (0..n).rev().map(|i| v >> i & 1 != 0).collect()
    }

    /// Word organisation (Pang! 3: 64 × 16, 10 command bits).
    #[test]
    fn word_organisation_reads_16_bits() {
        let mut e = Eeprom::new(6);
        send(&mut e, &[false, true]);
        send(&mut e, &bits(0b00_110000, 8)); // EWEN
        e.set_pins(false, false, false);
        send(&mut e, &[false, true]);
        send(&mut e, &bits(0b01 << 6 | 9, 8));
        send(&mut e, &bits(0xBEEF, 16));
        e.set_pins(false, false, false);
        send(&mut e, &[false, true]);
        send(&mut e, &bits(0b10 << 6 | 9, 8));
        let mut v = 0u16;
        for _ in 0..16 {
            send(&mut e, &[false]);
            v = v << 1 | e.dout as u16;
        }
        assert_eq!(v, 0xBEEF);
    }

    /// The port and organisation come from the game's command routine
    /// (`OR.W #$80,D2 / MOVE.W D2,port / MOVE.W #n,D3`).
    #[test]
    fn eeprom_found_from_its_routine() {
        let prog = |port: u32, n: u16| -> Vec<u8> {
            let words = [0x0042, 0x0080, 0x33C2, (port >> 16) as u16, port as u16, 0x363C, n, 0x4E75, 0, 0];
            words.iter().flat_map(|w| w.to_be_bytes()).collect()
        };
        assert_eq!(find_eeprom(&prog(0xF1C006, 10)), Some((0xF1C006, 7)));
        assert_eq!(find_eeprom(&prog(0x80017A, 9)), Some((0x80017A, 6)));
    }

    #[test]
    fn write_then_read_back() {
        let mut e = Eeprom::default();
        // EWEN: 0 1 00 11xxxxx (a leading zero, as the games send)
        send(&mut e, &[false, true]);
        send(&mut e, &bits(0b00_1100000, 9));
        e.set_pins(false, false, false);
        // WRITE addr 5 = 0xBEEF
        send(&mut e, &[true]);
        send(&mut e, &bits(0b01 << 7 | 5, 9));
        send(&mut e, &bits(0xA5, 8));
        e.set_pins(false, false, false);
        // READ addr 5
        send(&mut e, &[true]);
        send(&mut e, &bits(0b10 << 7 | 5, 9));
        assert!(!e.dout, "dummy zero");
        let mut v = 0u16;
        for _ in 0..8 {
            send(&mut e, &[false]);
            v = v << 1 | e.dout as u16;
        }
        assert_eq!(v, 0xA5);
    }
}
