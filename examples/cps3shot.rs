//! `cps3shot <zip> <out prefix> <frame> [frame...]` — run a CPS-3 set
//! headless and save the rendered screen at each listed frame.
use aruancpsx::cps3::Cps3;
use std::io::BufWriter;

fn save_png(path: &str, px: &[u32], w: usize, h: usize) {
    let f = std::fs::File::create(path).unwrap();
    let mut e = png::Encoder::new(BufWriter::new(f), w as u32, h as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let mut wr = e.write_header().unwrap();
    let data: Vec<u8> = px[..w * h].iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    wr.write_image_data(&data).unwrap();
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Cps3::new(aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap());
    let mut frames: Vec<u64> = a[3..].iter().map(|x| x.parse().unwrap()).collect();
    frames.sort();
    let mut px = vec![0u32; 512 * 256];
    for f in frames {
        while m.frame_count() < f {
            m.run_frame();
        }
        let (w, h) = m.render(&mut px);
        save_png(&format!("{}_{f:05}.png", a[2]), &px, w, h);
    }
}
