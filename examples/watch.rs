//! Trace writes to an address range with the writing PC.
use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps1::new(roms);
    let lo = u32::from_str_radix(&a[2], 16).unwrap();
    let hi = u32::from_str_radix(&a[3], 16).unwrap();
    let max: usize = a[4].parse().unwrap();
    m.bus.watch = Some((lo, hi));
    let mut seen = std::collections::BTreeMap::new();
    for _ in 0..600 {
        m.run_frame();
        for (pc, addr, v, mask) in m.bus.watch_hits.drain(..) {
            let e = seen.entry(pc).or_insert((0, addr, v, mask));
            e.0 += 1;
        }
    }
    for (pc, (n, addr, v, mask)) in seen.iter().take(max) {
        println!("pc {pc:06x} x{n}: first [{addr:06x}] = {v:04x} mask {mask:04x}");
    }
}
