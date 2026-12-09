//! Load a state, play scripted inputs and save frames:
//! `script <zip> <state> <frames> <every> <out-prefix> [f:input ...]`
//! inputs: start coin b1 b2 left right up down, held 6 frames from f.
use aruancpsx::cps1::{video, Cps1, Inputs};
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
    let every: u32 = a[4].parse().unwrap();
    let script: Vec<(u32, String)> = a[6..].iter().map(|s| {
        let (f, i) = s.split_once(':').unwrap();
        (f.parse().unwrap(), i.to_string())
    }).collect();
    // `WATCH=lo-hi` (hex): print writes into that range per frame.
    if let Ok(w) = std::env::var("WATCH") {
        let (lo, hi) = w.split_once('-').unwrap();
        m.bus.watch = Some((u32::from_str_radix(lo, 16).unwrap(), u32::from_str_radix(hi, 16).unwrap()));
    }
    for f in 1..=frames {
        m.bus.watch_hits.clear();
        let mut i = Inputs::default();
        for (at, what) in &script {
            if (*at..*at + 6).contains(&f) {
                match what.as_str() {
                    "start" => i.system |= 0x10,
                    "coin" => i.system |= 0x01,
                    "right" => i.p1 |= 0x01,
                    "left" => i.p1 |= 0x02,
                    "down" => i.p1 |= 0x04,
                    "up" => i.p1 |= 0x08,
                    "b1" => i.p1 |= 0x10,
                    "b2" => i.p1 |= 0x20,
                    _ => panic!("input {what}"),
                }
            }
        }
        m.set_inputs(i);
        m.run_frame();
        for h in &m.bus.watch_hits {
            println!("+{f} pc {:06x} addr {:06x} val {:04x}", h.0, h.1, h.2);
        }
        if f % every == 0 {
            let n = m.bus.video.obj_latch.chunks(4).take_while(|e| e[3] & 0xFF00 != 0xFF00).filter(|e| e.iter().any(|&w| w != 0)).count();
            println!("+{f}: {n} sprites, obj base {:04x}", m.bus.video.a[0]);
            save_png(&format!("{}_{f:04}.png", a[5]), m.framebuffer());
        }
    }
}
