//! Coin at frame 900, then dump the screen + report at frame N: coinshot <zip> <N> <prefix>
use aruancpsx::cps1::{Cps1, Inputs};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps1::new(roms);
    let n: u32 = a[2].parse().unwrap();
    for f in 0..n {
        let mut i = Inputs::default();
        if (900..906).contains(&f) { i.system = 1; }
        m.set_inputs(i);
        m.run_frame();
    }
    let only = a.get(4).map(|x| x.parse::<u8>().unwrap());
    let layer_px = only.map(|o| m.render_layers(o));
    let px: &[u32] = layer_px.as_deref().unwrap_or(m.framebuffer());
    let f = std::fs::File::create(format!("{}.png", a[3])).unwrap();
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), 384, 224);
    e.set_color(png::ColorType::Rgb);
    let mut w = e.write_header().unwrap();
    w.write_image_data(&px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect::<Vec<_>>()).unwrap();
    let v = &m.bus.video;
    let base = ((v.a[1] as usize) << 8 & 0x3FFFF & !0x3FFF) / 2;
    let mut h = std::collections::BTreeMap::new();
    for i in 0..0x1000 {
        let code = m.bus.vram[base + i * 2] as usize;
        *h.entry(code).or_insert(0u32) += 1;
    }
    let mut top: Vec<_> = h.into_iter().collect();
    top.sort_by_key(|x| std::cmp::Reverse(x.1));
    let mut attrs = std::collections::BTreeMap::new();
    for i in 0..0x1000 {
        let code = m.bus.vram[base + i * 2];
        if code != 0x7020 { *attrs.entry(m.bus.vram[base + i * 2 + 1]).or_insert(0u32) += 1; }
    }
    let pb = ((v.a[5] as usize) << 8 & 0x3FFFF & !0x3FF) / 2;
    for page in 0..6 { println!("rawpal page {page} pal0: {:04x?}", &m.bus.vram[pb + page * 512..pb + page * 512 + 16]); }
    println!("pal0 scroll1: {:06x?}", &v.palette[512..528]);
    println!("scroll1 attrs on text: {attrs:04x?}  scroll1 x/y {:04x} {:04x}", v.a[6], v.a[7]);
    for (code, n) in top.iter().take(12) {
        println!("scroll1 code {code:04x} x{n}: addr {:x?}", v.tile_addr(code * 64, 1));
    }
    println!("{}", m.debug_report().lines().take(10).collect::<Vec<_>>().join("\n"));
}
