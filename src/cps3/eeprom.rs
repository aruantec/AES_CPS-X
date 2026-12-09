//! The cartridge's settings EEPROM (64 x 16-bit words) behind its
//! address-decoded controller at 0x05001000.
//!
//! Derived from the game program's own EEPROM routines: every access to
//! 0x05001000 + offset issues one serial-EEPROM instruction, where
//! `offset / 2` is the 8-bit instruction (2-bit opcode, 6-bit word
//! address) — reads at 0x060 / 0x000 enable / disable writes, a write to
//! 0x080 + 2n stores the bus value in word n, a write to 0x180 + 2n
//! erases it, a read at 0x100 + 2n loads word n into the data latch at
//! 0x05001202. Bit 0 of 0x05001200 is busy (never set here: commands
//! complete at once).

pub const BASE: u32 = 0x0500_1000;
/// Instruction window + the status / data registers.
pub const END: u32 = 0x0500_1204;
pub const WORDS: usize = 64;

#[derive(Clone)]
pub struct CartEeprom {
    pub words: [u16; WORDS],
    write_enabled: bool,
    latch: u16,
}

impl Default for CartEeprom {
    fn default() -> Self {
        Self { words: [0xFFFF; WORDS], write_enabled: false, latch: 0xFFFF }
    }
}

impl CartEeprom {
    /// A 16-bit read at `a` (BASE..END).
    pub fn read(&mut self, a: u32) -> u16 {
        match a - BASE {
            0x200 => 0, // status: ready
            0x202 => self.latch,
            off => {
                self.command(off, None);
                0
            }
        }
    }

    /// A 16-bit write of `v` at `a` (BASE..END).
    pub fn write(&mut self, a: u32, v: u16) {
        let off = a - BASE;
        if off < 0x200 {
            self.command(off, Some(v));
        }
    }

    fn command(&mut self, off: u32, data: Option<u16>) {
        let ins = (off >> 1) & 0xFF;
        let n = (ins & 0x3F) as usize;
        match ins >> 6 {
            0 => match n >> 4 {
                0 => self.write_enabled = false,
                3 => self.write_enabled = true,
                2 if self.write_enabled => self.words = [0xFFFF; WORDS],
                1 => {
                    if let (true, Some(v)) = (self.write_enabled, data) {
                        self.words = [v; WORDS];
                    }
                }
                _ => {}
            },
            1 => {
                if let (true, Some(v)) = (self.write_enabled, data) {
                    self.words[n] = v;
                }
            }
            2 => self.latch = self.words[n],
            _ => {
                if self.write_enabled {
                    self.words[n] = 0xFFFF;
                }
            }
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.words.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    /// Restore from `to_bytes` output; other lengths are ignored.
    pub fn load_bytes(&mut self, b: &[u8]) {
        if b.len() == WORDS * 2 {
            for (w, c) in self.words.iter_mut().zip(b.chunks(2)) {
                *w = u16::from_be_bytes([c[0], c[1]]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_then_read_back_through_the_latch() {
        let mut e = CartEeprom::default();
        // Writes are ignored until enabled.
        e.write(BASE + 0x80 + 2 * 5, 0x1234);
        e.read(BASE + 0x100 + 2 * 5);
        assert_eq!(e.read(BASE + 0x202), 0xFFFF);
        e.read(BASE + 0x60); // enable
        e.write(BASE + 0x180 + 2 * 5, 0); // erase
        e.write(BASE + 0x80 + 2 * 5, 0x1234);
        e.read(BASE); // disable
        e.write(BASE + 0x80 + 2 * 5, 0x5678);
        e.read(BASE + 0x100 + 2 * 5);
        assert_eq!(e.read(BASE + 0x202), 0x1234);
        assert_eq!(e.read(BASE + 0x200) & 1, 0);
    }
}
