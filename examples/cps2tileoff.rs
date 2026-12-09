//! Which constant graphics offset makes each scroll layer's tilemap
//! continuous: `cps2tileoff <zip> <frames>` — address = code × tile
//! size + offset, offsets tried in 64 KiB steps (wrapping).
use aruancpsx::cps2::Cps2;

fn pen(gfx: &[u8], row: usize, x: usize) -> u8 {
    let o = (row + if x < 8 { 0 } else { 4 }) % gfx.len();
    let bit = 7 - (x & 7);
    let h = &gfx[o..(o + 4).min(gfx.len())];
    if h.len() < 4 { return 15; }
    ((h[0] >> bit) & 1) | ((h[1] >> bit) & 1) << 1 | ((h[2] >> bit) & 1) << 2 | ((h[3] >> bit) & 1) << 3
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Cps2::new(aruancpsx::cps2rom::load_cps2(std::path::Path::new(&a[1])).unwrap());
    for _ in 0..a[2].parse::<u32>().unwrap() {
        m.run_frame();
    }
    let gfx = m.gfx().to_vec();
    let v = &m.bus.video;
    let vram = &m.bus.vram;
    for layer in 1..=3usize {
        let (tile, size, rows): (usize, usize, usize) = match layer { 1 => (8, 64, 32), 2 => (16, 128, 64), _ => (32, 512, 64) };
        let base = (((v.a[layer] as usize) << 8) & 0x3FFFF) / 2;
        let idx = |row: usize, col: usize| match layer {
            1 => (row & 0x1F) | (col & 0x3F) << 5 | (row & 0x20) << 6,
            2 => (row & 0x0F) | (col & 0x3F) << 4 | (row & 0x30) << 6,
            _ => (row & 0x07) | (col & 0x3F) << 3 | (row & 0x38) << 6,
        };
        let cell = |row: usize, col: usize| {
            let e = (base + idx(row, col) * 2) % vram.len();
            (vram[e] as usize, vram[(e + 1) % vram.len()])
        };
        // pixel (x, y) of tile `code` under offset `off`
        let px = |code: usize, attr: u16, col: usize, off: usize, x: usize, y: usize| -> u8 {
            let x = if attr & 0x20 != 0 { tile - 1 - x } else { x };
            let y = if attr & 0x40 != 0 { tile - 1 - y } else { y };
            let addr = (code * size + off) % gfx.len();
            match layer {
                1 => pen(&gfx, addr + y * 8, x + (col & 1) * 8),
                2 => pen(&gfx, addr + y * 8, x),
                _ => pen(&gfx, addr + y * 16 + (x / 16) * 8, x % 16),
            }
        };
        let mut pairs = Vec::new();
        for row in 0..rows {
            for col in 0..63 {
                let (c1, a1) = cell(row, col);
                let (c2, a2) = cell(row, col + 1);
                if c1 != c2 { pairs.push((c1, a1, c2, a2, col)); }
            }
        }
        pairs.truncate(600);
        if !pairs.is_empty() {
            let mut codes: Vec<usize> = pairs.iter().map(|p| p.0).collect();
            codes.sort();
            println!("scroll{layer}: codes {:04x}..{:04x} (median {:04x})", codes[0], codes[codes.len() - 1], codes[codes.len() / 2]);
        }
        let mut scores: Vec<(f32, usize)> = Vec::new();
        for off in (0..gfx.len()).step_by(0x10000) {
            let (mut mm, mut n) = (0u32, 0u32);
            for &(c1, a1, c2, a2, col) in &pairs {
                for k in 0..tile {
                    let p = px(c1, a1, col, off, tile - 1, k);
                    let q = px(c2, a2, col + 1, off, 0, k);
                    n += 1;
                    mm += (p == q && p != 15) as u32;
                }
            }
            scores.push((mm as f32 / n.max(1) as f32, off));
        }
        scores.sort_by(|x, y| y.0.total_cmp(&x.0));
        println!("scroll{layer}: {} pairs, best offsets {:x?}", pairs.len(), &scores[..4.min(scores.len())]);
    }
}
