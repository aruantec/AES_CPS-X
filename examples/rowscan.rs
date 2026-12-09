//! Frames with row scroll on and their black-pixel counts: rowscan <zip> <frames>
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let mut m = aruancpsx::cps1::Cps1::new(roms);
    for f in 1..=a[2].parse::<u32>().unwrap() {
        m.run_frame();
        if f % 100 == 0 && m.bus.video.a[0x11] & 1 != 0 {
            let black = m.framebuffer().iter().filter(|&&c| c == 0).count();
            println!("frame {f}: black {black}");
        }
    }
}
