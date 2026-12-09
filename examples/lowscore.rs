fn main() {
    let a: Vec<String> = std::env::args().collect();
    let r = aruancpsx::rom::read_zip(std::path::Path::new(&a[1])).unwrap();
    let chip = r.iter().find(|c| c.name == "pa3e_16a.10l").unwrap();
    let block: Vec<u8> = chip.data.chunks(2).flat_map(|w| [w[1], w[0]]).collect();
    for f in &a[2..] {
        let t = std::fs::read(f).unwrap();
        let inv: [u8; 256] = t.try_into().unwrap();
        println!("{f}: {}", aruancpsx::lowcipher::score_inverse(&block, &inv));
    }
    let inv = aruancpsx::lowcipher::recover(&block).unwrap();
    println!("recovered: {}", aruancpsx::lowcipher::score_inverse(&block, &inv));
}
