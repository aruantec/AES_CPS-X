//! Is each word data chip loaded swapped? orient <zip> <chip name>
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = std::path::Path::new(&a[1]);
    let r = aruancpsx::rom::load_cps1(p).unwrap();
    let chips = aruancpsx::rom::read_zip(p).unwrap();
    let c = chips.iter().find(|c| c.name == a[2]).unwrap();
    let probe = &c.data[0x1000..0x1010];
    let swapped: Vec<u8> = probe.chunks(2).flat_map(|w| [w[1], w[0]]).collect();
    let prog = &r.program;
    let find = |pat: &[u8]| prog.windows(pat.len()).position(|w| w == pat);
    println!("{}: stored at {:x?}, swapped at {:x?}", a[2], find(probe), find(&swapped));
}
