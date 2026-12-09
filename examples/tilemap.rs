//! Render a whole scroll tilemap (debug): tilemap <zip> <frames> <layer> <out.png>
use aruancpsx::cps1::Cps1;
use std::io::BufWriter;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let gfx = roms.gfx.clone();
    let mut m = Cps1::new(roms);
    for _ in 0..a[2].parse::<u32>().unwrap() {
        m.run_frame();
    }
    let layer: usize = a[3].parse().unwrap();
    let img = m.bus.video.render_tilemap(&m.bus.vram, &gfx, layer as u8);
    let size = (img.len() as f64).sqrt() as u32;
    let f = std::fs::File::create(&a[4]).unwrap();
    let mut e = png::Encoder::new(BufWriter::new(f), size, size);
    e.set_color(png::ColorType::Rgb);
    let mut w = e.write_header().unwrap();
    w.write_image_data(&img.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect::<Vec<_>>()).unwrap();
}
