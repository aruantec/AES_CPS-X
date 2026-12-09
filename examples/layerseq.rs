//! Distinct layer-control values a set writes, with first frame and
//! frame count: `layerseq <zip> <frames>` (coin at 900, start at 960).
use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps1::new(roms);
    let mut seen: Vec<(u16, u32, u32)> = Vec::new();
    for f in 0..a[2].parse::<u32>().unwrap() {
        let system = if a.iter().any(|x| x == "--idle") { 0 } else if (900..906).contains(&f) { 0x01 } else if (960..966).contains(&f) { 0x10 } else { 0 };
        m.set_inputs(aruancpsx::cps1::Inputs { system, ..Default::default() });
        m.run_frame();
        let b = &m.bus.video.b;
        let Some(r) = b.map.layer_ctrl else { continue };
        let v = b.regs[r];
        match seen.iter_mut().find(|s| s.0 == v) {
            Some(s) => s.2 += 1,
            None => seen.push((v, f, 1)),
        }
    }
    for (v, f, n) in seen {
        println!("{v:04x} en {:02x} first {f} frames {n}", v & 0x3E);
    }
}
