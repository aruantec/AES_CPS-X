//! `cps3snd <zip> <from> <to> <step>`: print the sound chip's register
//! block (0x040E0000) at intervals — voices of 0x20 bytes, then 0x200+.
use aruancpsx::cps3::Cps3;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Cps3::new(aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap());
    let (from, to, step): (u64, u64, u64) = (a[2].parse().unwrap(), a[3].parse().unwrap(), a[4].parse().unwrap());
    while m.frame_count() < to {
        m.run_frame();
        let f = m.frame_count();
        if f >= from && (f - from) % step == 0 {
            println!("frame {f}");
            for v in 0..16 {
                let r = &m.bus.sound[v * 0x20..v * 0x20 + 0x20];
                if r.iter().any(|&x| x != 0) {
                    let w: Vec<String> = r.chunks(2).map(|c| format!("{:04x}", u16::from_be_bytes([c[0], c[1]]))).collect();
                    println!("  v{v:2}: {}", w.join(" "));
                }
            }
            let k: Vec<String> = m.bus.sound[0x200..0x210].chunks(2).map(|c| format!("{:04x}", u16::from_be_bytes([c[0], c[1]]))).collect();
            println!("  key: {}", k.join(" "));
        }
    }
}
