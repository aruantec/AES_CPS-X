//! Headless CPS-1 run: `cargo run --release --example shots --
//! <set.zip> <frames> <every> <out-prefix> [--sound]` writes PNG
//! screenshots every `every` frames.
use aruancpsx::cps1::{video, Cps1};
use std::io::BufWriter;

fn save_png(path: &str, px: &[u32]) {
    let f = std::fs::File::create(path).unwrap();
    let mut e = png::Encoder::new(BufWriter::new(f), video::WIDTH as u32, video::HEIGHT as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let mut w = e.write_header().unwrap();
    let data: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    w.write_image_data(&data).unwrap();
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    for l in &roms.log {
        eprintln!("{l}");
    }
    let frames: u64 = a[2].parse().unwrap();
    let every: u64 = a[3].parse().unwrap();
    let mut m = Cps1::new(roms);
    if a.iter().any(|x| x == "--sound") {
        m.enable_sound();
    }
    if let Some(h) = a.iter().position(|x| x == "--hide") {
        m.bus.video.hide = a[h + 1].parse().unwrap();
    }
    let t = std::time::Instant::now();
    for f in 1..=frames {
        m.run_frame();
        if f % every == 0 {
            save_png(&format!("{}_{f:05}.png", a[4]), m.framebuffer());
        }
    }
    eprintln!("{frames} frames in {:?}; pc={:06x} sr={:04x}", t.elapsed(), m.cpu.pc, m.cpu.sr);
    eprintln!("cps-b map {:?}, regs {:04x?}", m.bus.video.b.map, &m.bus.video.b.regs);
    eprintln!("cps-a {:04x?}", &m.bus.video.a[..0x12]);
    eprintln!("cps-b probe reads {:?}", m.bus.cpsb_probe_reads);
    if a.iter().any(|x| x == "--layers") {
        for (n, show) in [("spr", 1u8), ("s1", 2), ("s2", 4), ("s3", 8)] {
            save_png(&format!("{}_{n}.png", a[4]), &m.render_layers(show));
        }
    }
    if a.iter().any(|x| x == "--report") {
        eprintln!("{}", m.debug_report());
    }
}
