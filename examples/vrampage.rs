//! Raw tilemap page of a scroll layer as a grid of entry indexes holding
//! non-filler codes: vrampage <zip> <state> <layer>
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let bytes = std::fs::read(&a[2]).unwrap();
    let mut m = aruancpsx::cps1::Cps1::new(roms);
    m.load_state(&bytes).unwrap();
    let layer: usize = a[3].parse().unwrap();
    let v = &m.bus.video;
    let base = ((v.a[layer] as usize) << 8 & 0x3FFFF & !0x3FFF) / 2;
    let filler = m.bus.vram[base];
    // 4096 entries; print as 64 lines of 64, '#' for non-filler.
    for line in 0..64 {
        let s: String = (0..64).map(|k| { let c = m.bus.vram[base + (line * 64 + k) * 2]; if c == filler { '.' } else if c >> 8 == 0x38 { '#' } else { '+' } }).collect();
        println!("{line:2} {s}");
    }
}
