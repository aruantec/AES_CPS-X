//! Work-RAM bytes that differ between two scripted runs from one state:
//! `ramdiff <zip> <state> <frames> "<f:input ...>" "<f:input ...>"`.
use aruancpsx::cps1::{Cps1, Inputs};

fn run(a: &[String], script: &str) -> (Vec<u8>, Vec<u16>, Vec<u16>) {
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let bytes = std::fs::read(&a[2]).unwrap();
    let core = if bytes.len() > 16 && &bytes[..8] == b"AESSTATE" {
        let n = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        &bytes[16 + n..]
    } else {
        &bytes[..]
    };
    let mut m = Cps1::new(roms);
    m.load_state(core).unwrap();
    let script: Vec<(u32, &str)> = script.split_whitespace().map(|s| {
        let (f, i) = s.split_once(':').unwrap();
        (f.parse().unwrap(), i)
    }).collect();
    for f in 1..=a[3].parse::<u32>().unwrap() {
        let mut i = Inputs::default();
        for &(at, what) in &script {
            if (at..at + 6).contains(&f) {
                match what {
                    "start" => i.system |= 0x10,
                    "right" => i.p1 |= 0x01,
                    "left" => i.p1 |= 0x02,
                    "b1" => i.p1 |= 0x10,
                    _ => panic!("input {what}"),
                }
            }
        }
        m.set_inputs(i);
        m.run_frame();
    }
    let v = &m.bus.video;
    let regs: Vec<u16> = v.a.iter().chain(v.b.regs.iter()).copied().collect();
    (m.bus.ram.clone(), m.bus.vram.clone(), regs)
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let x = run(&a, &a[4]);
    let y = run(&a, &a[5]);
    let ram = x.0.iter().zip(&y.0).filter(|(p, q)| p != q).count();
    println!("ram bytes differing: {ram}");
    for (i, (p, q)) in x.2.iter().zip(&y.2).enumerate() {
        if p != q {
            println!("{} reg {:02x}: {p:04x} {q:04x}", if i < 32 { "cps-a" } else { "cps-b" }, i % 32);
        }
    }
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, (p, q)) in x.1.iter().zip(&y.1).enumerate() {
        if p != q {
            match runs.last_mut() {
                Some(r) if i - r.1 <= 8 => r.1 = i,
                _ => runs.push((i, i)),
            }
        }
    }
    for (s, e) in runs.iter().take(40) {
        println!("vram {:06x}-{:06x}", 0x900000 + s * 2, 0x900000 + e * 2);
    }
}
