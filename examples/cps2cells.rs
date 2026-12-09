//! Scroll-layer tile codes around a screen point of a CPS-2 state:
//! `cps2cells <zip> <state> <layer 1-3> <x> <y> [radius]`.
use aruancpsx::cps2::Cps2;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Cps2::new(aruancpsx::cps2rom::load_cps2(std::path::Path::new(&a[1])).unwrap());
    let bytes = std::fs::read(&a[2]).unwrap();
    let core = if bytes.len() > 16 && &bytes[..8] == b"AESSTATE" {
        let n = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        bytes[16 + n..].to_vec()
    } else {
        bytes
    };
    m.load_state(&core).unwrap();
    let layer: usize = a[3].parse().unwrap();
    let (px, py): (i32, i32) = (a[4].parse().unwrap(), a[5].parse().unwrap());
    let rad: i32 = a.get(6).map_or(2, |s| s.parse().unwrap());
    let v = &m.bus.video;
    let tile = [0, 8, 16, 32][layer];
    let map_px = tile * 64;
    let base = (((v.a[layer] as usize) << 8) & 0x3FFFF) / 2;
    let (sx, sy) = (v.a[4 + layer * 2] as i32, v.a[5 + layer * 2] as i32);
    println!("layer {layer} base {base:x} scroll {sx:x},{sy:x}");
    for dy in -rad..=rad {
        let mut line = String::new();
        for dx in -rad..=rad {
            let my = (py + dy * tile + 16 + sy).rem_euclid(map_px);
            let mx = (px + dx * tile + 64 + sx).rem_euclid(map_px);
            let (row, col) = ((my / tile) as usize, (mx / tile) as usize);
            let index = match layer {
                1 => (row & 0x1F) | (col & 0x3F) << 5 | (row & 0x20) << 6,
                2 => (row & 0x0F) | (col & 0x3F) << 4 | (row & 0x30) << 6,
                _ => (row & 0x07) | (col & 0x3F) << 3 | (row & 0x38) << 6,
            };
            let e = base + index * 2;
            line += &format!("{:04x}:{:04x} ", m.bus.vram[e], m.bus.vram[e + 1]);
        }
        println!("{line}");
    }
}
