//! Kabuki key recovery: `kabuki <z80 rom file>`.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let rom = std::fs::read(&a[1]).unwrap();
    let t = std::time::Instant::now();
    let k = aruancpsx::kabuki::recover(&rom);
    eprintln!("{:?} in {:?}", k, t.elapsed());
    if let Some(k) = k {
        let (ops, data) = k.decode(&rom);
        println!("ops  {:02x?}", &ops[..24]);
        println!("data {:02x?}", &data[..24]);
        if let Some(out) = a.get(2) {
            let mut all = ops.clone();
            all.extend_from_slice(&data);
            all.extend_from_slice(&rom[0x8000..]);
            std::fs::write(out, all).unwrap();
        }
    }
}
