//! `cps3input <zip> <presses> <frames> <out.png>`: presses are
//! `port:bit@frame` joined by commas, each held 12 frames; saves the
//! screen at the end — used to map the input ports.
use aruancpsx::cps3::Cps3;
use std::io::BufWriter;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Cps3::new(aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap());
    let presses: Vec<(usize, u32, u64)> = a[2].split(',').filter(|x| !x.is_empty()).map(|p| {
        let (pb, f) = p.split_once('@').unwrap();
        let (port, bit) = pb.split_once(':').unwrap();
        (port.parse().unwrap(), bit.parse().unwrap(), f.parse().unwrap())
    }).collect();
    let end: u64 = a[3].parse().unwrap();
    while m.frame_count() < end {
        let f = m.frame_count();
        m.bus.inputs = [0xFFFF; 4];
        for &(port, bit, at) in &presses {
            let hold = std::env::var("HOLD").ok().and_then(|v| v.parse().ok()).unwrap_or(12);
            if f >= at && f < at + hold {
                m.bus.inputs[port] &= !(1 << bit);
            }
        }
        m.run_frame();
    }
    if let Ok(dir) = std::env::var("DUMP") {
        std::fs::create_dir_all(&dir).unwrap();
        for (n, d) in [("obj", &m.bus.objram), ("pal", &m.bus.palram), ("vregs", &m.bus.vregs), ("char", &m.bus.charram), ("ss", &m.bus.ssram), ("ssregs", &m.bus.ssregs)] {
            std::fs::write(format!("{dir}/{n}.bin"), d).unwrap();
        }
    }
    let mut px = vec![0u32; 512 * 256];
    let (w, h) = m.render(&mut px);
    let f = std::fs::File::create(&a[4]).unwrap();
    let mut e = png::Encoder::new(BufWriter::new(f), w as u32, h as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let data: Vec<u8> = px[..w * h].iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    e.write_header().unwrap().write_image_data(&data).unwrap();
    let text: String = m.bus.ssram[..0x4000].chunks_exact(4).map(|c| {
        let code = u16::from_be_bytes([c[0], c[1]]);
        if (0x20..0x7F).contains(&code) { code as u8 as char } else { ' ' }
    }).collect::<Vec<char>>().chunks(64).map(|r| r.iter().collect::<String>().trim_end().to_string()).filter(|r| !r.trim().is_empty()).collect::<Vec<_>>().join(" | ");
    println!("{text}");
}
