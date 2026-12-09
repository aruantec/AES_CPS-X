//! List program locations that reference CPS-B registers by absolute
//! address (0x800140..0x80017F): `cpsbrefs <zip>`.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let r = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let p = &r.program;
    let w = |o: usize| u16::from_be_bytes([p[o], p[o + 1]]);
    let mut o = 0;
    while o + 4 < p.len() {
        if w(o) == 0x0080 && (0x140..0x180).contains(&w(o + 2)) {
            let s = o.saturating_sub(8);
            let ws: Vec<String> = (0..10).map(|k| format!("{:04x}", w(s + k * 2))).collect();
            println!("{o:06x} reg {:02x}: {}", (w(o + 2) - 0x140) / 2, ws.join(" "));
        }
        o += 2;
    }
}
