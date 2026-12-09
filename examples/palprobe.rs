use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps1::new(roms);
    for _ in 0..a[2].parse::<u32>().unwrap() {
        m.run_frame();
    }
    let base = ((m.bus.video.a[5] as usize) << 8 & 0x3FFFF) / 2;
    for page in 0..6 {
        let w: Vec<String> = (0..16).map(|i| format!("{:04x}", m.bus.vram[base + page * 512 + 16 * 3 + i])).collect();
        println!("page {page} pal 3: {}", w.join(" "));
    }
    let nz = (0..0xC00).filter(|&i| m.bus.vram[base + i] != 0).count();
    println!("nonzero palette words in vram: {nz}");
    println!("internal: {:06x?}", &m.bus.video.palette[512 + 48..512 + 64]);
}
