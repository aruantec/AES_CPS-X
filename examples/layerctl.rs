//! Distinct layer-control values over a run: `layerctl <zip> <frames>`.
use aruancpsx::cps1::{Cps1, Inputs};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps1::new(roms);
    let mut last = 0xFFFFu16;
    for f in 1..=a[2].parse::<u64>().unwrap() {
        let mut i = Inputs::default();
        if (900..906).contains(&f) { i.system = 1; }
        if (1000..1006).contains(&f) || (1200..1206).contains(&f) { i.system = 0x10; }
        if f > 1300 { i.p1 = 1; if f % 20 < 4 { i.p1 |= 0x10; } }
        m.set_inputs(i);
        m.run_frame();
        let b = &m.bus.video.b;
        let v = b.map.layer_ctrl.map_or(0, |r| b.regs[r]);
        if v != last { println!("frame {f}: layer ctrl {v:04x} (enables {:05b})", (v >> 1) & 0x1F); last = v; }
    }
}
