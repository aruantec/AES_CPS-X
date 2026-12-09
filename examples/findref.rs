//! Program words around each absolute-long reference to an address: findref <zip> <hexaddr>
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let r = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let t = u32::from_str_radix(&a[2], 16).unwrap();
    let p = &r.program;
    let w = |o: usize| u16::from_be_bytes([p[o], p[o + 1]]);
    for o in (0..p.len() - 4).step_by(2) {
        if u32::from_be_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]) == t {
            let s = o.saturating_sub(8);
            println!("{o:06x}: {}", (0..12).map(|k| format!("{:04x}", w(s + 2 * k))).collect::<Vec<_>>().join(" "));
        }
    }
}
