//! CRC32 of every set's assembled graphics, for spotting which boards a
//! loader change touches: `cargo run --release --example gfxhash -- <dir>`.
fn main() {
    let dir = std::env::args().nth(1).expect("usage: gfxhash <dir>");
    let mut paths: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    for p in paths.iter().filter(|p| p.extension().is_some_and(|e| e == "zip")) {
        let name = p.file_stem().unwrap().to_string_lossy();
        match aruancpsx::rom::load_cps1(p) {
            Ok(r) => println!("{name} {:08x} {:08x}", crc32(&r.gfx), crc32(&r.program)),
            Err(e) => println!("{name} FAIL {e}"),
        }
    }
}

fn crc32(d: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in d {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}
