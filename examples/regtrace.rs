//! Per-frame CPS-A scroll registers after loading a state:
//! `regtrace <zip> <state file> <frames> [out-prefix every]`.
use aruancpsx::cps1::{video, Cps1};
use std::io::BufWriter;

fn save_png(path: &str, px: &[u32]) {
    let f = std::fs::File::create(path).unwrap();
    let mut e = png::Encoder::new(BufWriter::new(f), video::WIDTH as u32, video::HEIGHT as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let mut w = e.write_header().unwrap();
    w.write_image_data(&px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect::<Vec<_>>()).unwrap();
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let bytes = std::fs::read(&a[2]).unwrap();
    let core = if bytes.len() > 16 && &bytes[..8] == b"AESSTATE" {
        let n = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        &bytes[16 + n..]
    } else {
        &bytes[..]
    };
    let mut m = Cps1::new(roms);
    m.load_state(core).unwrap();
    let frames: u32 = a[3].parse().unwrap();
    let every: u32 = a.get(5).map_or(0, |s| s.parse().unwrap());
    for f in 1..=frames {
        m.run_frame();
        let v = &m.bus.video;
        println!("+{f}: s1 {:04x},{:04x} s2 {:04x},{:04x} s3 {:04x},{:04x} bases {:04x?} ctrl {:04x} lay {:04x}", v.a[6], v.a[7], v.a[8], v.a[9], v.a[10], v.a[11], &v.a[..6], v.a[0x11], v.b.regs[v.b.map.layer_ctrl.unwrap_or(0)]);
        if every > 0 && f % every == 0 {
            save_png(&format!("{}_{f:04}.png", a[4]), m.framebuffer());
        }
    }
}
