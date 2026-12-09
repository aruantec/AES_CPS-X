//! Dump deciphered memory as the CPU sees it: `cps3dump <zip> <hex addr> <hex len> <out>`.
use aruancpsx::cps3::Cps3;
use aruancpsx::sh2::Bus;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps3::new(roms);
    let start = u32::from_str_radix(&a[2], 16).unwrap();
    let len = u32::from_str_radix(&a[3], 16).unwrap();
    let mut out = Vec::with_capacity(len as usize);
    for i in (0..len).step_by(2) {
        out.extend_from_slice(&m.bus.fetch16(start + i).to_be_bytes());
    }
    std::fs::write(&a[4], out).unwrap();
}
