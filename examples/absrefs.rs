//! Histogram of absolute-long operands in a 68000 program within a range:
//! absrefs <zip> <lo hex> <hi hex>
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let r = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let lo = u32::from_str_radix(&a[2], 16).unwrap();
    let hi = u32::from_str_radix(&a[3], 16).unwrap();
    let p = &r.program;
    let mut h = std::collections::BTreeMap::new();
    for o in (0..p.len() - 4).step_by(2) {
        let v = u32::from_be_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]]);
        if (lo..hi).contains(&v) {
            *h.entry(v).or_insert(0u32) += 1;
        }
    }
    for (k, v) in h { println!("{k:06x} x{v}"); }
}
