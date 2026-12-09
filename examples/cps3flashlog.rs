//! Flash-area writes of a CPS-3 boot, decoded with the address mask:
//! `cps3flashlog <zip> <frames>`.
use aruancpsx::cps3::Cps3;
use aruancpsx::cps3crypt;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap();
    let key = roms.key;
    let mut m = Cps3::new(roms);
    for _ in 0..a[2].parse::<u32>().unwrap() {
        m.run_frame();
    }
    for d in &m.bus.dma_log {
        println!("dma pc {:08x} src {:08x} dst {:08x} n {:x} size {} chcr {:04x}", d.0, d.1, d.2, d.3, d.4, d.5);
    }
    for (addr, acc) in m.bus.unmapped.range(0x2600_0000..0x2800_0000) {
        let x = addr & 0x1FFF_FFFF;
        println!("{x:08x}: pc {:08x} w {} raw {:08x} decoded {:08x}", acc.pc, acc.writes, acc.last, acc.last ^ cps3crypt::mask(x, key));
    }
}
