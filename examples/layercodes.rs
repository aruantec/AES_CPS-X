//! Visible tile codes of a scroll layer from a state: layercodes <zip> <state> <layer>
use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let bytes = std::fs::read(&a[2]).unwrap();
    let core = if &bytes[..8] == b"AESSTATE" { let n = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize; &bytes[16 + n..] } else { &bytes[..] };
    let mut m = Cps1::new(roms);
    m.load_state(core).unwrap();
    let layer: usize = a[3].parse().unwrap();
    eprintln!("backdrop 0xBFF = {:06x}; sky pal1 pen? frame colours below", m.bus.video.palette[0xBFF]);
    let fb = m.framebuffer();
    let mut h = std::collections::BTreeMap::new();
    for y in 100..140 { for x in 0..60 { *h.entry(fb[y * 384 + x]).or_insert(0u32) += 1; } }
    eprintln!("pal3 page2: {:06x?}", &m.bus.video.palette[2 * 512 + 3 * 16..2 * 512 + 4 * 16]);
    eprintln!("pal1 page2: {:06x?}", &m.bus.video.palette[2 * 512 + 16..2 * 512 + 32]);
    let g = m.gfx();
    for code in [0x9c0usize, 0x1b6] {
        let a = m.bus.video.tile_addr(code * 128, 2).unwrap();
        eprintln!("tile {code:04x} @ {a:06x}:");
        for y in 0..16 { let mut r = String::new(); for x in 0..16 {
            let o = a + y * 8 + if x < 8 { 0 } else { 4 }; let b = 7 - (x & 7);
            let pen = (g[o] >> b & 1) | (g[o + 1] >> b & 1) << 1 | (g[o + 2] >> b & 1) << 2 | (g[o + 3] >> b & 1) << 3;
            r.push(if pen == 15 { '.' } else { char::from_digit(pen as u32, 16).unwrap() }); } eprintln!("  {r}"); }
    }
    eprintln!("colours at the left blocks: {:06x?}", h);
    let v = &m.bus.video;
    let (t, mul, sxr, syr) = match layer { 1 => (8i32, 64usize, 6, 7), 2 => (16, 128, 8, 9), _ => (32, 512, 10, 11) };
    let base = ((v.a[layer] as usize) << 8 & 0x3FFFF & !0x3FFF) / 2;
    let (sx, sy) = (v.a[sxr] as i32, v.a[syr] as i32);
    let size = t * 64;
    for ty in 0..(224 / t + 1) {
        let mut line = String::new();
        for tx in 0..(384 / t + 1) {
            let my = (ty * t + 16 + sy).rem_euclid(size);
            let mx = (tx * t + 64 + sx).rem_euclid(size);
            let (row, col) = ((my / t) as usize, (mx / t) as usize);
            let index = match layer { 1 => (row & 0x1F) | (col & 0x3F) << 5 | (row & 0x20) << 6, 2 => (row & 0x0F) | (col & 0x3F) << 4 | (row & 0x30) << 6, _ => (row & 0x07) | (col & 0x3F) << 3 | (row & 0x38) << 6 };
            let code = m.bus.vram[base + index * 2] as usize;
            let attr = m.bus.vram[base + index * 2 + 1];
            let ad = v.tile_addr(code * mul, layer as u8);
            line += &format!("{code:04x}/{attr:02x}{} ", match ad { Some(x) => format!("@{:x}", x >> 16), None => "@--".into() });
        }
        println!("{line}");
    }
}
