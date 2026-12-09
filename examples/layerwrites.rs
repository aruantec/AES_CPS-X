//! Per-frame tilemap writes per scroll layer next to the layer-control
//! value, printed when either changes character:
//! `layerwrites <zip> <frames>` (coin at 900, start at 960).
use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps1::new(roms);
    m.bus.watch = Some((0x900000, 0x930000));
    let mut last = String::new();
    let mut run = 0;
    for f in 0..a[2].parse::<u32>().unwrap() {
        let system = if (900..906).contains(&f) { 0x01 } else if (960..966).contains(&f) { 0x10 } else { 0 };
        m.set_inputs(aruancpsx::cps1::Inputs { system, ..Default::default() });
        m.bus.watch_hits.clear();
        m.run_frame();
        let v = &m.bus.video;
        let base = |reg: usize, size: u32| {
            let b = 0x900000 + ((u32::from(v.a[reg]) << 8) & 0x3FFFF);
            (b, b + size)
        };
        let ranges = [base(2, 0x4000), base(3, 0x4000), base(4, 0x4000)];
        let mut n = [0u32; 3];
        for h in &m.bus.watch_hits {
            for (k, r) in ranges.iter().enumerate() {
                if h.1 >= r.0 && h.1 < r.1 {
                    n[k] += 1;
                }
            }
        }
        let lc = v.b.map.layer_ctrl.map_or(0, |r| v.b.regs[r]) & 0x3E;
        let key = format!("en {lc:02x} s1 {} s2 {} s3 {}", n[0].min(1), n[1].min(1), n[2].min(1));
        if key != last {
            println!("f{f} (prev x{run}) en {lc:02x} writes s1 {} s2 {} s3 {}", n[0], n[1], n[2]);
            last = key;
            run = 0;
        }
        run += 1;
    }
}
