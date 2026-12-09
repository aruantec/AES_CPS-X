//! Diagnostics: run N frames and report CPU/video state.
use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let frames: u64 = a[2].parse().unwrap();
    let mut m = Cps1::new(roms);
    let mut pcs = std::collections::BTreeMap::new();
    for f in 0..frames {
        m.run_frame();
        *pcs.entry(m.cpu.pc & !0xFF).or_insert(0) += 1;
        if f % 60 == 0 {
            let vram_nz = m.bus.vram.iter().filter(|&&w| w != 0).count();
            let pal_nz = m.bus.video.palette.iter().filter(|&&c| c != 0).count();
            let ram_nz = m.bus.ram.iter().filter(|&&b| b != 0).count();
            println!("f{f:4} pc={:06x} sr={:04x} vram_nz={vram_nz} pal_nz={pal_nz} ram_nz={ram_nz} cpsa={:04x?}", m.cpu.pc, m.cpu.sr, &m.bus.video.a[..6]);
        }
    }
    println!("pc pages: {:x?}", pcs.iter().take(20).collect::<Vec<_>>());
    println!("d={:08x?}\na={:08x?}", m.cpu.d, m.cpu.a);
}
