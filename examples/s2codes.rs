//! Visible scroll2 tile codes of a saved state, one row per tile row:
//! `s2codes <zip> <state file>`.
use aruancpsx::cps1::Cps1;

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
    let v = &m.bus.video;
    let base = ((v.a[2] as usize) << 8 & 0x3FFFF) / 2;
    let (sx, sy) = (v.a[8] as i32, v.a[9] as i32);
    println!("base {base:x} sx {sx} sy {sy}");
    if a.iter().any(|x| x == "--all") {
        for row in 0..64usize {
            let mut line = format!("r{row:02} ");
            let mut any = false;
            for col in 0..64usize {
                let index = (row & 0x0F) | (col & 0x3F) << 4 | (row & 0x30) << 6;
                let c = m.bus.vram[base + index * 2];
                any |= c != m.bus.vram[base];
                line += &if c == m.bus.vram[base] { "  .  ".to_string() } else { format!("{c:04x} ") };
            }
            if any {
                println!("{line}");
            }
        }
        return;
    }
    for cy in 0..15 {
        let mut line = String::new();
        for cx in 0..25 {
            let my = (cy * 16 + 16 + sy).rem_euclid(1024);
            let mx = (cx * 16 + 64 + sx).rem_euclid(1024);
            let (row, col) = ((my / 16) as usize, (mx / 16) as usize);
            let index = (row & 0x0F) | (col & 0x3F) << 4 | (row & 0x30) << 6;
            let e = base + index * 2;
            line += &format!("{:04x}:{:02x} ", m.bus.vram[e], m.bus.vram[e + 1] & 0xFF);
        }
        println!("{line}");
    }
}
