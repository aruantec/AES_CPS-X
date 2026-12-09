//! Boot a CPS-3 set headless: `cps3run <zip> <frames>` — prints the
//! loader log, PC hot spots and unmapped accesses by 256-byte page.
use aruancpsx::cps3::Cps3;
use std::collections::BTreeMap;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps3::new(roms);
    for l in &m.log {
        println!("{l}");
    }
    let frames: u64 = a[2].parse().unwrap();
    if let Some(i) = a.iter().position(|x| x == "--watch") {
        let lo = u32::from_str_radix(&a[i + 1], 16).unwrap();
        m.bus.watch = Some((lo, lo + u32::from_str_radix(&a[i + 2], 16).unwrap()));
    }
    if let Some(i) = a.iter().position(|x| x == "--force") {
        let h = |k: usize| u32::from_str_radix(&a[i + k], 16).unwrap();
        m.bus.force = Some((h(1), h(2), h(3)));
    }
    if let Some(i) = a.iter().position(|x| x == "--break") {
        m.break_at = Some(u32::from_str_radix(&a[i + 1], 16).unwrap());
    }
    for _ in 0..frames {
        m.run_frame();
    }
    for h in &m.bus.watch_hits {
        println!("watch: pc {:08x} [{:08x}] = {:x}", h.0, h.1, h.2);
    }
    println!("window reads after boot: {}", m.bus.window_reads);
    println!("scsi commands {:02x?} regs {:02x?}", m.bus.scsi.log, m.bus.scsi.regs);
    for c in &m.bus.scsi.cmds {
        println!("scsi cmd {:02x?} -> status {:02x}, {} bytes", c.0, c.1, c.2);
    }
    if a.iter().any(|x| x == "--dma") {
        for d in &m.bus.dma_log {
            println!("dma: pc {:08x} {:08x} -> {:08x} count {:x} unit {} chcr {:x}", d.0, d.1, d.2, d.3, d.4, d.5);
        }
    }
    if a.iter().any(|x| x == "--cdma") {
        for d in &m.bus.pal_dma_log {
            println!("paldma: src {:08x} dst {:05x} n {:x} fade {:08x}", d.0, d.1, d.2, d.3);
        }
        for d in &m.bus.char_dma_log {
            println!("chardma: list {:06x} entries {}", d.0, d.1);
        }
    }
    for h in &m.break_hits {
        println!("break: frame {} pr {:08x} r4 {:08x} r5 {:08x}", h.0, h.1, h.2, h.3);
    }
    m.trace = Some(Vec::new());
    m.run_frame();
    let t = m.trace.take().unwrap();
    let mut h: BTreeMap<u32, u32> = BTreeMap::new();
    for pc in &t {
        *h.entry(pc & !0x1F).or_default() += 1;
    }
    let mut v: Vec<_> = h.into_iter().collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1));
    println!("pc {:08x} sr {:03x} vbr {:08x} illegal {:x?}; hot {:x?}", m.cpu.pc, m.cpu.sr, m.cpu.vbr, m.cpu.illegal, &v[..v.len().min(6)]);
    if let Some(i) = a.iter().position(|x| x == "--page") {
        let p = u32::from_str_radix(&a[i + 1], 16).unwrap();
        for (addr, acc) in m.bus.unmapped.range(p..p + 0x100) {
            println!("  {addr:08x}: pc {:08x} r {} w {} last {:08x}", acc.pc, acc.reads, acc.writes, acc.last);
        }
    }
    if let Some(i) = a.iter().position(|x| x == "--dump") {
        let dir = &a[i + 1];
        std::fs::create_dir_all(dir).unwrap();
        for (n, d) in [("obj", &m.bus.objram), ("pal", &m.bus.palram), ("vregs", &m.bus.vregs), ("char", &m.bus.charram), ("ss", &m.bus.ssram), ("ssregs", &m.bus.ssregs), ("ram", &m.bus.ram)] {
            std::fs::write(format!("{dir}/{n}.bin"), d).unwrap();
        }
    }
    let mut pages: BTreeMap<u32, (u32, u32, u32, u32, u32)> = BTreeMap::new();
    for (addr, acc) in &m.bus.unmapped {
        let e = pages.entry(addr & !0xFF).or_insert((acc.pc, 0, 0, 0, acc.last));
        e.1 += acc.reads;
        e.2 += acc.writes;
        e.3 += 1;
    }
    for (p, (pc, r, w, n, last)) in pages {
        println!("{p:08x}: first pc {pc:08x} reads {r} writes {w} ({n} addrs) last {last:08x}");
    }
}
