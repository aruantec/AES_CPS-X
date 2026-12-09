//! Headless gameplay run: coin at `coin`, start 100 frames later, then
//! walk right and mash button 1. `cargo run --release --example play --
//! <set.zip> <frames> <every> <out-prefix> [coin=900]`
use aruancpsx::cps1::{video, Cps1, Inputs};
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
    let frames: u64 = a[2].parse().unwrap();
    let every: u64 = a[3].parse().unwrap();
    let coin: u64 = a.get(5).and_then(|s| s.parse().ok()).unwrap_or(900);
    let coin = if a.get(5).is_some_and(|s| s.starts_with("--")) { 900 } else { coin };
    let mut m = Cps1::new(roms);
    if let Some(h) = a.iter().position(|x| x == "--hide") {
        m.bus.video.hide = a[h + 1].parse().unwrap();
    }
    for f in 1..=frames {
        let mut i = Inputs::default();
        if (coin..coin + 6).contains(&f) {
            i.system = 1;
        }
        if (coin + 100..coin + 106).contains(&f) || (coin + 300..coin + 306).contains(&f) {
            i.system = 0x10;
        }
        if f > coin + 400 {
            i.p1 = if (f / 120) % 3 == 2 { 2 } else { 1 };
            if f % 20 < 4 {
                i.p1 |= 0x10;
            }
        }
        m.set_inputs(i);
        m.run_frame();
        if f % every == 0 {
            save_png(&format!("{}_{f:05}.png", a[4]), m.framebuffer());
        }
    }
    let kinds = aruancpsx::rom::classify_gfx(m.gfx());
    for (layer, reg, t, sxr, syr, mul) in [(1usize, 1usize, 8i32, 6usize, 7usize, 64usize), (2usize, 2usize, 16i32, 8usize, 9usize, 128usize), (3, 3, 32, 10, 11, 512)] {
        let v = &m.bus.video;
        let base = ((v.a[reg] as usize) << 8 & 0x3FFFF & !0x3FFF) / 2;
        let (sx, sy) = (v.a[sxr] as i32, v.a[syr] as i32);
        let size = t * 64;
        eprintln!("scroll{layer} visible codes:");
        for ty in 0..(224 / t + 1) {
            let mut line = String::new();
            for tx in 0..(384 / t + 1) {
                let my = (ty * t + 16 + sy).rem_euclid(size);
                let mx = (tx * t + 64 + sx).rem_euclid(size);
                let (row, col) = ((my / t) as usize, (mx / t) as usize);
                let index = match layer { 1 => (row & 0x1F) | (col & 0x3F) << 5 | (row & 0x20) << 6, 2 => (row & 0x0F) | (col & 0x3F) << 4 | (row & 0x30) << 6, _ => (row & 0x07) | (col & 0x3F) << 3 | (row & 0x38) << 6 };
                let code = m.bus.vram[base + index * 2] as usize;
                let k = kinds.get(code * mul / 0x10000).map_or('?', |k| format!("{k:?}").chars().nth(4).unwrap_or('?'));
                line += &format!("{code:04x}{k} ");
            }
            eprintln!("{line}");
        }
    }
    for page in 0..12 {
        let mut h = std::collections::BTreeMap::new();
        for i in 0..0x1000 { *h.entry(m.bus.vram[page * 0x2000 + i * 2] >> 8).or_insert(0u32) += 1; }
        let mut top: Vec<_> = h.into_iter().collect(); top.sort_by_key(|x| std::cmp::Reverse(x.1)); top.truncate(6);
        eprintln!("vram page {:05x}: {:x?}", page * 0x4000, top);
    }
    eprintln!("cps-b probe reads {:x?}", m.bus.cpsb_probe_reads);
    eprintln!("cps-b map {:?}, regs {:04x?}", m.bus.video.b.map, &m.bus.video.b.regs);
    eprintln!("cps-a {:04x?}", &m.bus.video.a[..0x12]);
}
