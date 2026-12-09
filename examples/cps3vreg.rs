//! `cps3vreg <zip> <from> <to> <off> [off…]`: print video registers
//! (16-bit, hex offsets) each frame.
use aruancpsx::cps3::Cps3;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Cps3::new(aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap());
    let (from, to): (u64, u64) = (a[2].parse().unwrap(), a[3].parse().unwrap());
    let offs: Vec<usize> = a[4..].iter().map(|x| usize::from_str_radix(x, 16).unwrap()).collect();
    let mut last = String::new();
    while m.frame_count() < to {
        m.run_frame();
        if m.frame_count() >= from {
            let s: Vec<String> = offs.iter().map(|&o| format!("{:04x}", u16::from_be_bytes([m.bus.vregs[o], m.bus.vregs[o + 1]]))).collect();
            let s = s.join(" ");
            if s != last {
                println!("{}: {s}", m.frame_count());
                last = s;
            }
        }
    }
}
