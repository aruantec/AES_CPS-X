//! WD33C93 SCSI controller (the CPS-3's link to its CD-ROM drive), as
//! far as the BIOS uses it. Register file behind an address register
//! (written at +0) and a data port (+2); reading +0 gives the auxiliary
//! status (bit 7 INT, bit 5 BSY, bit 4 CIP, bit 0 DBR).

/// Register numbers.
mod reg {
    pub const OWN_ID: usize = 0x00;
    pub const CDB: usize = 0x03;
    pub const TARGET_LUN: usize = 0x0F;
    pub const DEST_ID: usize = 0x15;
    pub const SCSI_STATUS: usize = 0x17;
    pub const COMMAND: usize = 0x18;
    pub const DATA: usize = 0x19;
}

#[derive(Clone, Debug)]
pub struct Wd33c93 {
    pub regs: [u8; 0x20],
    /// Data-in bytes waiting in the data register.
    pub data_in: std::collections::VecDeque<u8>,
    /// The drive's pending sense (key, ASC) for REQUEST SENSE.
    pub sense: (u8, u8),
    /// A command in progress: (status register value, target status,
    /// data, auxiliary-status polls left until it completes). The BIOS
    /// driver reads the status register right after issuing a command
    /// and expects it still busy — completed at once, that read ate the
    /// interrupt the driver then waited for forever.
    pub pending: Option<(u8, u8, Vec<u8>, u32)>,
    pub addr: usize,
    pub int: bool,
    /// Debug: commands issued.
    pub log: Vec<u8>,
    /// Debug: register traffic ('r'/'w', register, value).
    pub io: Vec<(char, usize, u8)>,
    /// Debug: each command block run, with the status and data length.
    pub cmds: Vec<(Vec<u8>, u8, usize)>,
    /// Select-and-Transfer commands issued so far.
    pub selections: u32,
}

impl Default for Wd33c93 {
    fn default() -> Self {
        Self { regs: [0; 0x20], data_in: Default::default(), sense: (0, 0), pending: None, addr: 0, int: false, log: Vec::new(), io: Vec::new(), cmds: Vec::new(), selections: 0 }
    }
}

impl Wd33c93 {
    /// Auxiliary status register.
    pub fn status(&mut self) -> u8 {
        if let Some(p) = self.pending.as_mut() {
            if p.3 > 0 {
                p.3 -= 1;
                return 0x30; // BSY | CIP
            }
            let (st, target, data, _) = self.pending.take().unwrap();
            self.data_in = data.into();
            self.regs[reg::TARGET_LUN] = target;
            self.regs[reg::SCSI_STATUS] = st;
            self.int = true;
        }
        (self.int as u8) << 7 | !self.data_in.is_empty() as u8
    }

    pub fn write_addr(&mut self, v: u8) {
        self.addr = (v & 0x1F) as usize;
    }

    pub fn read_data(&mut self) -> u8 {
        let r = self.addr;
        let v = self.read_data_inner();
        if self.io.len() < 512 {
            self.io.push(('r', r, v));
        }
        v
    }

    fn read_data_inner(&mut self) -> u8 {
        let r = self.addr;
        if r == reg::DATA {
            return self.data_in.pop_front().unwrap_or(0);
        }
        let v = self.regs[r];
        if r == reg::SCSI_STATUS {
            // Reading the status register clears the interrupt. After a
            // completed select-and-transfer the target releases the bus;
            // the BIOS driver then waits for the disconnect (0x85) — its
            // state 2 accepts nothing else.
            self.int = false;
            if v == 0x16 && self.pending.is_none() {
                self.pending = Some((0x85, self.regs[reg::TARGET_LUN], Vec::new(), 2));
            }
        }
        if r != reg::DATA && r != reg::COMMAND {
            self.addr = (self.addr + 1) & 0x1F;
        }
        v
    }

    pub fn write_data(&mut self, v: u8) {
        let r = self.addr;
        if self.io.len() < 512 {
            self.io.push(('w', r, v));
        }
        self.regs[r] = v;
        if r == reg::COMMAND {
            self.command(v);
        }
        if r != reg::DATA && r != reg::COMMAND {
            self.addr = (self.addr + 1) & 0x1F;
        }
    }

    fn command(&mut self, c: u8) {
        if self.log.len() < 256 {
            self.log.push(c);
        }
        match c & 0x7F {
            0x00 => {
                // Reset: status 0x01 with advanced features enabled
                // (own-ID bit 3), else 0x00.
                let eaf = self.regs[reg::OWN_ID] & 0x08 != 0;
                self.pending = Some((eaf as u8, 0, Vec::new(), 2));
            }
            0x08 | 0x09 => self.select_and_transfer(),
            _ => {}
        }
    }

    /// Select-and-Transfer: run the CDB in registers 3.. against the
    /// target in the destination-ID register. A CD-ROM drive answers at
    /// ID 0 with an empty tray; other IDs time out.
    fn select_and_transfer(&mut self) {
        self.selections += 1;
        let target = self.regs[reg::DEST_ID] & 7;
        if target != 0 {
            self.pending = Some((0x42, 0, Vec::new(), 4)); // selection timeout
            return;
        }
        let cdb: Vec<u8> = self.regs[reg::CDB..reg::CDB + 12].to_vec();
        let alloc = cdb[4] as usize;
        let (status, data): (u8, Vec<u8>) = match cdb[0] {
            0x00 => {
                // TEST UNIT READY: no disc.
                self.sense = (0x02, 0x3A);
                (0x02, Vec::new())
            }
            0x03 => {
                let mut d = vec![0u8; 18];
                d[0] = 0x70;
                d[2] = self.sense.0;
                d[7] = 10;
                d[12] = self.sense.1;
                self.sense = (0, 0);
                d.truncate(alloc.max(4).min(18));
                (0x00, d)
            }
            0x12 => {
                let mut d = vec![0u8; 36];
                d[0] = 0x05; // CD-ROM
                d[1] = 0x80; // removable
                d[2] = 0x02;
                d[3] = 0x02;
                d[4] = 31;
                d[8..16].copy_from_slice(b"AES     ");
                d[16..32].copy_from_slice(b"CD-ROM          ");
                d[32..36].copy_from_slice(b"1.00");
                d.truncate(alloc.max(5).min(36));
                (0x00, d)
            }
            _ => {
                self.sense = (0x05, 0x20); // illegal request
                (0x02, Vec::new())
            }
        };
        if self.cmds.len() < 256 {
            let n = (self.regs[reg::OWN_ID] as usize).clamp(6, 12);
            self.cmds.push((cdb[..n].to_vec(), status, data.len()));
        }
        // Select-and-transfer completed.
        self.pending = Some((0x16, status, data, 4));
    }
}
