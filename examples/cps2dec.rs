//! Decrypt a CPS-2 set's program and report how code-like it is:
//! `cps2dec <zip> [out.bin]` — program chips in number order (03, 04 …).
use std::io::Read;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut z = zip::ZipArchive::new(std::fs::File::open(&a[1]).unwrap()).unwrap();
    let mut key = None;
    let mut prog: Vec<(u32, String, Vec<u8>)> = Vec::new();
    for i in 0..z.len() {
        let mut f = z.by_index(i).unwrap();
        let name = f.name().unwrap().to_string();
        let mut d = Vec::new();
        f.read_to_end(&mut d).unwrap();
        if name.ends_with(".key") {
            key = aruancpsx::cps2crypt::Key::parse(&d);
        } else if d.len() == 0x80000 {
            // program chips: "<prefix>.NN" / "<prefix>NN" with NN 03..10
            let digits: String = name.rsplit(['.', '-']).next().unwrap().chars().filter(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u32>() {
                if (3..=10).contains(&n) {
                    prog.push((n, name, d));
                }
            }
        }
    }
    prog.sort();
    let key = key.expect("no key");
    println!("key {:08x} {:08x} range {:06x}..{:06x}", key.master[0], key.master[1], key.lower, key.upper);
    let mut raw: Vec<u8> = prog.iter().flat_map(|p| p.2.clone()).collect();
    if std::env::var_os("SWAP").is_some() {
        for w in raw.chunks_exact_mut(2) {
            w.swap(0, 1);
        }
    }
    println!("chips {:?}", prog.iter().map(|p| p.1.as_str()).collect::<Vec<_>>());
    let t = std::time::Instant::now();
    let dec = aruancpsx::cps2crypt::decrypt(&raw, &key);
    println!("decrypt {:?}", t.elapsed());
    let rts = |d: &[u8]| d[..(key.upper as usize).min(d.len())].chunks_exact(2).filter(|w| w == &[0x4E, 0x75]).count();
    println!("RTS words: raw {} decrypted {}", rts(&raw), rts(&dec));
    println!("reset sp {:08x} pc {:08x}", u32::from_be_bytes(raw[0..4].try_into().unwrap()), u32::from_be_bytes(raw[4..8].try_into().unwrap()));
    let pc = (u32::from_be_bytes(raw[4..8].try_into().unwrap()) as usize).min(raw.len() - 16);
    println!("first words at pc: {:04x?}", dec[pc..pc + 16].chunks(2).map(|w| u16::from_be_bytes([w[0], w[1]])).collect::<Vec<_>>());
    if let Some(o) = a.get(2) {
        std::fs::write(o, &dec).unwrap();
    }
}
