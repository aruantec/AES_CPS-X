//! CPS-3 romset loader: the BIOS (`*.29f400.u2`, 512 KiB) and the
//! cartridge's flash SIMMs (`<set>-simmN.k`, 2 MiB chips). SIMMs 1 and 2
//! hold the program: each module's four chips are the four bytes of a
//! 32-bit word (chip .0 the most significant — the only order that
//! decrypts to SH-2 code: 7600 RTS against 35), seen by the CPU at
//! 0x06000000 / 0x06800000. SIMMs 3-6 hold graphics and samples.

use std::io::Read;
use std::path::Path;

use crate::cps3crypt::{self, Key};

/// End of the enciphered BIOS area.
pub const BIOS_CIPHER_END: usize = 0x1FF00;

pub struct Cps3Roms {
    /// BIOS, decrypted.
    pub bios: Vec<u8>,
    /// Program flash (SIMM 1 then SIMM 2), as stored (encrypted).
    pub program: Vec<u8>,
    /// SIMMs 3-6 by module: each module's chips in order.
    pub data_simms: Vec<(u32, Vec<Vec<u8>>)>,
    pub key: Key,
    pub log: Vec<String>,
}

fn simm_of(name: &str) -> Option<(u32, u32)> {
    let l = name.to_ascii_lowercase();
    let t = l.rsplit("-simm").next().filter(|_| l.contains("-simm"))?;
    let (m, k) = t.split_once('.')?;
    Some((m.parse().ok()?, k.parse().ok()?))
}

pub fn load_cps3(path: &Path) -> Result<Cps3Roms, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut bios = None;
    let mut simms: std::collections::BTreeMap<u32, Vec<(u32, Vec<u8>)>> = Default::default();
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| e.to_string())?;
        let name = e.name().map_err(|e| e.to_string())?.to_string();
        let mut d = Vec::new();
        e.read_to_end(&mut d).map_err(|e| e.to_string())?;
        if name.to_ascii_lowercase().ends_with(".u2") {
            bios = Some(d);
        } else if let Some((m, k)) = simm_of(&name) {
            simms.entry(m).or_default().push((k, d));
        }
    }
    let bios = bios.ok_or("no CPS-3 BIOS (.u2) in the set")?;
    let crc = crc32fast::hash(&bios);
    let (key, title) = cps3crypt::DERIVED.iter().find(|d| d.0 == crc).map(|d| (d.1, d.2)).ok_or(format!("no key derived for this BIOS (crc {crc:08x})"))?;
    let mut log = vec![format!("BIOS crc {crc:08x} ({title}), key {:08x} {:08x}", key.k1, key.k2)];
    // Only the BIOS code area is enciphered: from 0x1FF00 up (the flash
    // command table — AA/55/F0/90… in every byte lane, identical in all
    // six sets — and the blank rest) the chip is stored plain.
    let mut plain = bios.clone();
    let dec = cps3crypt::decrypt(&bios[..BIOS_CIPHER_END], 0, key);
    plain[..BIOS_CIPHER_END].copy_from_slice(&dec);
    let bios = plain;
    let mut program = Vec::new();
    for m in [1u32, 2] {
        let Some(chips) = simms.get_mut(&m) else {
            if m == 1 {
                return Err("no program SIMM 1".into());
            }
            continue;
        };
        chips.sort_by_key(|c| c.0);
        if chips.len() != 4 {
            return Err(format!("SIMM {m} has {} chips, expected 4", chips.len()));
        }
        let len = chips.iter().map(|c| c.1.len()).min().unwrap_or(0);
        let mut block = Vec::with_capacity(len * 4);
        for i in 0..len {
            for c in chips.iter() {
                block.push(c.1[i]);
            }
        }
        program.resize(((m - 1) * 0x800000) as usize, 0xFF);
        program.extend_from_slice(&block);
        log.push(format!("program SIMM {m}: {} KiB at {:08x}", block.len() / 1024, 0x0600_0000 + (m - 1) * 0x800000));
    }
    let data_simms: Vec<(u32, Vec<Vec<u8>>)> = simms
        .into_iter()
        .filter(|(m, _)| *m >= 3)
        .map(|(m, mut c)| {
            c.sort_by_key(|x| x.0);
            (m, c.into_iter().map(|x| x.1).collect())
        })
        .collect();
    for (m, c) in &data_simms {
        log.push(format!("data SIMM {m}: {} chips", c.len()));
    }
    Ok(Cps3Roms { bios, program, data_simms, key, log })
}
