//! Histogram of tile codes per scroll layer after N frames.
use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps1::new(roms);
    for _ in 0..a[2].parse::<u32>().unwrap() {
        m.run_frame();
    }
    for (layer, reg) in [(1, 1usize), (2, 2), (3, 3)] {
        let base = ((m.bus.video.a[reg] as usize) << 8 & 0x3FFFF & !0x3FFF) / 2;
        let mut hist = std::collections::BTreeMap::new();
        for i in 0..0x1000 {
            let code = m.bus.vram[base + i * 2];
            *hist.entry(code >> 8).or_insert(0u32) += 1;
        }
        println!("scroll{layer} code>>8 histogram: {:x?}", hist);
    }
    let l = &m.bus.video.obj_latch;
    let mut hist = std::collections::BTreeMap::new();
    for i in 0..256 {
        if l[i * 4 + 3] & 0xFF00 == 0xFF00 { break; }
        *hist.entry(l[i * 4 + 2] >> 8).or_insert(0u32) += 1;
    }
    println!("sprite code>>8 histogram: {:x?}", hist);
}
