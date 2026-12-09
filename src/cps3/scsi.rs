//! WD33C93 SCSI controller (the CPS-3's link to its CD-ROM drive), as
//! far as the BIOS and the games' disc checks use it. Register file behind an address register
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

/// The CD-ROM drive's SCSI ID: games select it at ID 1 (Red Earth's
/// "NO CD-ROM DRIVE" check), the board's own controller sits at 7.
pub const DRIVE_ID: u8 = 1;

/// Blocks on the disc the drive reports (a full 74-minute CD).
const DISC_BLOCKS: u32 = 333_000;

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
    /// The disc's volume ID (the program flash's trailer, e.g. "CAP-WZD-5").
    pub disc_id: Vec<u8>,
}

impl Default for Wd33c93 {
    fn default() -> Self {
        Self { regs: [0; 0x20], data_in: Default::default(), sense: (0, 0), pending: None, addr: 0, int: false, log: Vec::new(), io: Vec::new(), cmds: Vec::new(), selections: 0, disc_id: Vec::new() }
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
        // Data-in comes first: the interrupt shows only once the host has
        // read every byte. Raised together, Red Earth's driver took the
        // interrupt after the first byte and ended the transfer there.
        let data = !self.data_in.is_empty();
        ((self.int && !data) as u8) << 7 | data as u8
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
    /// `DRIVE_ID` with an empty tray; other IDs time out.
    fn select_and_transfer(&mut self) {
        self.selections += 1;
        let target = self.regs[reg::DEST_ID] & 7;
        if target != DRIVE_ID {
            self.pending = Some((0x42, 0, Vec::new(), 4)); // selection timeout
            return;
        }
        let cdb: Vec<u8> = self.regs[reg::CDB..reg::CDB + 12].to_vec();
        let alloc = cdb[4] as usize;
        let (status, data): (u8, Vec<u8>) = match cdb[0] {
            0x00 => {
                // TEST UNIT READY: a disc is in (Red Earth checks the
                // drive when a game starts and stops on "not ready").
                (0x00, Vec::new())
            }
            // START STOP UNIT: spin up / eject — accepted.
            0x1B => (0x00, Vec::new()),
            0x25 => {
                // READ CAPACITY: last block, 2048-byte blocks.
                let mut d = (DISC_BLOCKS - 1).to_be_bytes().to_vec();
                d.extend_from_slice(&2048u32.to_be_bytes());
                (0x00, d)
            }
            0x43 => {
                // READ TOC: one data track at LBA 0, then the lead-out.
                let alloc = usize::from(u16::from_be_bytes([cdb[7], cdb[8]]));
                let mut d = vec![0x00, 0x12, 0x01, 0x01];
                for (track, lba) in [(0x01u8, 0u32), (0xAA, DISC_BLOCKS)] {
                    d.extend_from_slice(&[0x00, 0x14, track, 0x00]);
                    d.extend_from_slice(&lba.to_be_bytes());
                }
                d.truncate(alloc);
                (0x00, d)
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
            0x28 => {
                let lba = u32::from_be_bytes([cdb[2], cdb[3], cdb[4], cdb[5]]);
                let n = usize::from(u16::from_be_bytes([cdb[7], cdb[8]]));
                let mut d = Vec::with_capacity(n * 2048);
                for b in 0..n as u32 {
                    d.extend_from_slice(&self.block(lba + b));
                }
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

    /// One 2048-byte block of the synthetic disc: an ISO 9660 primary
    /// volume descriptor at 16 naming `disc_id`, zeros elsewhere.
    fn block(&self, lba: u32) -> Vec<u8> {
        let mut d = vec![0u8; 2048];
        if lba == 16 {
            d[0] = 1;
            d[1..6].copy_from_slice(b"CD001");
            d[6] = 1;
            d[8..72].fill(b' ');
            let n = self.disc_id.len().min(32);
            d[40..40 + n].copy_from_slice(&self.disc_id[..n]);
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run one Select-and-Transfer the way the games' driver does:
    /// poll the auxiliary status, read data while DBR is set, stop at
    /// the interrupt and read the status registers.
    fn run(s: &mut Wd33c93, target: u8, cdb: &[u8]) -> (u8, u8, Vec<u8>) {
        s.regs[reg::DEST_ID] = 0x60 | target;
        s.regs[reg::CDB..reg::CDB + cdb.len()].copy_from_slice(cdb);
        s.write_addr(reg::COMMAND as u8);
        s.write_data(0x08);
        let mut data = Vec::new();
        for _ in 0..100_000 {
            let aux = s.status();
            if aux & 0x80 != 0 {
                break;
            }
            if aux & 1 != 0 {
                s.write_addr(reg::DATA as u8);
                data.push(s.read_data());
            }
        }
        s.write_addr(reg::TARGET_LUN as u8);
        let target_status = s.read_data();
        s.write_addr(reg::SCSI_STATUS as u8);
        (s.read_data(), target_status, data)
    }

    /// Red Earth's game-start check: drive at ID 1, ready, then capacity,
    /// TOC and the volume descriptor read back in full. The drive sat at
    /// ID 0 ("NO CD-ROM DRIVE"), and the interrupt rose with the first
    /// data byte so every transfer ended after one byte ("NO CD-ROM").
    #[test]
    fn games_find_a_ready_disc_at_id_1() {
        let mut s = Wd33c93 { disc_id: b"CAP-WZD-5".to_vec(), ..Default::default() };
        assert_eq!(run(&mut s, 0, &[0; 6]).0, 0x42, "no device at ID 0");
        assert_eq!(run(&mut s, DRIVE_ID, &[0; 6]), (0x16, 0, vec![]), "test unit ready");
        let (_, st, inq) = run(&mut s, DRIVE_ID, &[0x12, 0, 0, 0, 0x24, 0]);
        assert_eq!((st, inq.len(), inq[0]), (0, 0x24, 0x05));
        let (_, st, cap) = run(&mut s, DRIVE_ID, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!((st, &cap[4..]), (0, &[0, 0, 8, 0][..]));
        let (_, st, toc) = run(&mut s, DRIVE_ID, &[0x43, 0, 0, 0, 0, 0, 0, 0, 0x0C, 0]);
        assert_eq!((st, toc.len(), toc[2], toc[6]), (0, 12, 1, 1));
        let (_, st, pvd) = run(&mut s, DRIVE_ID, &[0x28, 0, 0, 0, 0, 0x10, 0, 0, 1, 0]);
        assert_eq!((st, pvd.len()), (0, 2048));
        assert_eq!(&pvd[1..6], b"CD001");
        assert_eq!(&pvd[40..49], b"CAP-WZD-5");
    }
}
