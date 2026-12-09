//! Hex words of the program around an address: `hexat <zip> <hexaddr> [words]`.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let r = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let at = usize::from_str_radix(&a[2], 16).unwrap();
    let n: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(32);
    let p = &r.program;
    for row in (0..n).step_by(8) {
        let o = at + row * 2;
        let ws: Vec<String> = (0..8).map(|k| format!("{:04x}", u16::from_be_bytes([p[o + k * 2], p[o + k * 2 + 1]]))).collect();
        println!("{o:06x}: {}", ws.join(" "));
    }
}
