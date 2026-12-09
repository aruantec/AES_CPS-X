//! `cps3keylog <zip> <from> <to>`: per frame, the writes to the sound
//! key register (0x040E0200) and reads of it.
use aruancpsx::cps3::Cps3;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Cps3::new(aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap());
    let (from, to): (u64, u64) = (a[2].parse().unwrap(), a[3].parse().unwrap());
    while m.frame_count() < to {
        if m.frame_count() >= from {
            m.bus.watch = Some((0x040E_0200, 0x040E_0204));
        }
        m.bus.watch_hits.clear();
        m.run_frame();
        if m.frame_count() > from {
            let w: Vec<String> = m.bus.watch_hits.iter().map(|h| format!("{:04x}@{:x}", h.2, h.0 & 0xFFFFF)).collect();
            println!("{}: {}", m.frame_count(), w.join(" "));
        }
    }
}
