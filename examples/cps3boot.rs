//! Run a CPS-3 BIOS on the SH-2 with only BIOS + work RAM mapped and
//! log every other access: `cps3boot <zip> <k1> <k2> <steps>`.
use aruancpsx::cps3crypt::{self, Key};
use aruancpsx::sh2::{Bus, Sh2};
use std::collections::BTreeMap;
use std::io::Read;

struct B {
    bios: Vec<u8>,
    ram: Vec<u8>,
    cache: Vec<u8>,
    onchip: Vec<u8>,
    key: Key,
    log: BTreeMap<u32, (u32, u32, u32, u32)>, // addr → (first pc, reads, writes, last value)
    pc: u32,
}

impl B {
    fn note(&mut self, a: u32, w: Option<u32>) {
        if self.log.len() > 400 && !self.log.contains_key(&a) {
            return;
        }
        let e = self.log.entry(a).or_insert((self.pc, 0, 0, 0));
        match w {
            Some(v) => {
                e.2 += 1;
                e.3 = v;
            }
            None => e.1 += 1,
        }
    }
    fn mem(&mut self, a: u32) -> Option<(&mut Vec<u8>, usize)> {
        match a {
            0x0000_0000..=0x0007_FFFF => Some((&mut self.bios, a as usize)),
            0x0200_0000..=0x0207_FFFF => Some((&mut self.ram, (a - 0x0200_0000) as usize)),
            0xC000_0000..=0xC000_0FFF => Some((&mut self.cache, (a - 0xC000_0000) as usize)),
            0xFFFF_FE00..=0xFFFF_FFFF => Some((&mut self.onchip, (a - 0xFFFF_FE00) as usize)),
            _ => None,
        }
    }
}

impl Bus for B {
    fn fetch16(&mut self, a: u32) -> u16 {
        if (0xC000_0000..0xC000_1000).contains(&a) {
            let i = (a & 0xFFC) as usize;
            let w = u32::from_be_bytes([self.cache[i], self.cache[i + 1], self.cache[i + 2], self.cache[i + 3]]) ^ cps3crypt::mask(a & !3, self.key);
            return if a & 2 == 0 { (w >> 16) as u16 } else { w as u16 };
        }
        self.read16(a)
    }
    fn read8(&mut self, a: u32) -> u8 {
        match self.mem(a) {
            Some((m, i)) => m[i],
            None => {
                self.note(a, None);
                0
            }
        }
    }
    fn read16(&mut self, a: u32) -> u16 {
        match self.mem(a) {
            Some((m, i)) => u16::from_be_bytes([m[i], m[i + 1]]),
            None => {
                self.note(a, None);
                0
            }
        }
    }
    fn read32(&mut self, a: u32) -> u32 {
        match self.mem(a) {
            Some((m, i)) => u32::from_be_bytes([m[i], m[i + 1], m[i + 2], m[i + 3]]),
            None => {
                self.note(a, None);
                0
            }
        }
    }
    fn write8(&mut self, a: u32, v: u8) {
        match self.mem(a) {
            Some((m, i)) => m[i] = v,
            None => self.note(a, Some(v as u32)),
        }
    }
    fn write16(&mut self, a: u32, v: u16) {
        match self.mem(a) {
            Some((m, i)) => m[i..i + 2].copy_from_slice(&v.to_be_bytes()),
            None => self.note(a, Some(v as u32)),
        }
    }
    fn write32(&mut self, a: u32, v: u32) {
        match self.mem(a) {
            Some((m, i)) => m[i..i + 4].copy_from_slice(&v.to_be_bytes()),
            None => self.note(a, Some(v)),
        }
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut z = zip::ZipArchive::new(std::fs::File::open(&a[1]).unwrap()).unwrap();
    let mut bios = Vec::new();
    for i in 0..z.len() {
        let mut f = z.by_index(i).unwrap();
        if f.name().unwrap().ends_with(".u2") {
            f.read_to_end(&mut bios).unwrap();
        }
    }
    let key = Key { k1: u32::from_str_radix(&a[2], 16).unwrap(), k2: u32::from_str_radix(&a[3], 16).unwrap() };
    let bios = cps3crypt::decrypt(&bios, 0, key);
    println!("vectors {:08x?}", bios[..32].chunks(4).map(|w| u32::from_be_bytes([w[0], w[1], w[2], w[3]])).collect::<Vec<_>>());
    let mut b = B { bios, ram: vec![0; 0x80000], cache: vec![0; 0x1000], onchip: vec![0; 0x200], key, log: BTreeMap::new(), pc: 0 };
    let mut cpu = Sh2::new();
    cpu.reset(&mut b);
    let steps: u64 = a[4].parse().unwrap();
    let mut hist: BTreeMap<u32, u64> = BTreeMap::new();
    for s in 0..steps {
        if s < 0 {
            println!("step {s}: pc {:08x} op {:04x} r0 {:08x} r15 {:08x}", cpu.pc, b.read16(cpu.pc), cpu.r[0], cpu.r[15]);
        }
        b.pc = cpu.pc;
        if s + 200000 > steps {
            *hist.entry(cpu.pc & !0x3F).or_default() += 1;
        }
        cpu.step(&mut b);
    }
    println!("pc {:08x} sr {:08x} vbr {:08x} illegal {:x?}", cpu.pc, cpu.sr, cpu.vbr, cpu.illegal);
    let mut h: Vec<_> = hist.into_iter().collect();
    h.sort_by_key(|x| std::cmp::Reverse(x.1));
    println!("hot: {:x?}", &h[..h.len().min(6)]);
    let mut pages: BTreeMap<u32, (u32, u32, u32, u32)> = BTreeMap::new();
    for (addr, (pc, r, w, _)) in &b.log {
        let e = pages.entry(addr & !0xFF).or_insert((*pc, 0, 0, 0));
        e.1 += r;
        e.2 += w;
        e.3 += 1;
    }
    for (p, (pc, r, w, n)) in pages {
        println!("{p:08x}: first pc {pc:08x} reads {r} writes {w} ({n} addrs)");
    }
}
