//! Record writes to an address range: watchw <zip> <lo hex> <hi hex> <frames>
use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let lo = u32::from_str_radix(&a[2], 16).unwrap();
    let hi = u32::from_str_radix(&a[3], 16).unwrap();
    let mut m = Cps1::new(roms);
    m.bus.watch = Some((lo, hi));
    for f in 0..a[4].parse::<u32>().unwrap() {
        m.bus.watch_hits.clear();
        let coin = (900..906).contains(&f);
        m.set_inputs(aruancpsx::cps1::Inputs { system: coin as u8, ..Default::default() });
        m.run_frame();
        for h in &m.bus.watch_hits { println!("frame {f} pc {:06x} addr {:06x} val {:04x} mask {:04x}", h.0, h.1, h.2, h.3); }
    }
}
