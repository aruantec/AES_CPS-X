//! `cps3render <zip> <dump dir> <out prefix>`: load a set, overwrite its
//! RAMs from a `--dump` / `DUMP=` directory, and render all layers plus
//! sprites / bands / text alone.
use aruancpsx::cps3::{video, Cps3};
use std::io::BufWriter;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Cps3::new(aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap());
    let d = &a[2];
    for (n, buf) in [("obj", &mut m.bus.objram), ("pal", &mut m.bus.palram), ("vregs", &mut m.bus.vregs), ("char", &mut m.bus.charram), ("ss", &mut m.bus.ssram), ("ssregs", &mut m.bus.ssregs)] {
        if let Ok(v) = std::fs::read(format!("{d}/{n}.bin")) {
            let k = v.len().min(buf.len());
            buf[..k].copy_from_slice(&v[..k]);
        }
    }
    let mut px = vec![0u32; 512 * 256];
    // CUT=n: end the master list after n entries (find the one that
    // spoils a frame).
    if let Some(n) = std::env::var("CUT").ok().and_then(|v| v.parse::<usize>().ok()) {
        m.bus.objram[n * 16..n * 16 + 4].copy_from_slice(&0x8000_0000u32.to_be_bytes());
    }
    for (name, show) in [("all", 7u8), ("spr", 1), ("band", 2), ("text", 4)] {
        let (w, h) = video::render_layers(&m.bus, &mut px, show);
        let f = std::fs::File::create(format!("{}_{name}.png", a[3])).unwrap();
        let mut e = png::Encoder::new(BufWriter::new(f), w as u32, h as u32);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        let data: Vec<u8> = px[..w * h].iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
        e.write_header().unwrap().write_image_data(&data).unwrap();
    }
}
