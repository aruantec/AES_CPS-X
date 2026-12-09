//! Find what enters a 68000 exception handler: trapwatch <zip> <vector> [frames]
use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    // `<vector>` or `pc<hex address>`.
    let (vec, h) = if let Some(x) = a[2].strip_prefix("pc") {
        (0, u32::from_str_radix(x, 16).unwrap())
    } else {
        let vec: usize = a[2].parse().unwrap();
        let p = &roms.program;
        (vec, u32::from_be_bytes([p[vec * 4], p[vec * 4 + 1], p[vec * 4 + 2], p[vec * 4 + 3]]))
    };
    let mut m = Cps1::new(roms);
    m.break_at = Some(h);
    for f in 0..a.get(3).map_or(3000, |s| s.parse().unwrap()) {
        m.run_frame();
        if let Some((pc, d, ar)) = m.break_hit {
            println!("frame {f}: vector {vec} handler {h:06x} entered after pc {pc:06x}\n d {d:08x?}\n a {ar:08x?}");
            println!("trail: {:06x?}", m.trail);
            return;
        }
    }
    println!("not hit");
}
