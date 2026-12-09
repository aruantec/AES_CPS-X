//! ZEXDOC / ZEXALL (Frank Cringle's Z80 instruction exercisers) under a
//! minimal CP/M shim: BDOS functions 2 (print char) and 9 (print `$`-
//! terminated string) are trapped at 0005h; a jump to 0000h ends the
//! run. Binaries are read from `%LOCALAPPDATA%\AruanCPSX\testdata\z80`
//! (or `Z80_ZEX_DIR`); absent files skip with a note.
//!
//! Slow (billions of instructions): `cargo test --release -p aruan-z80
//! --test zex -- --ignored --nocapture`.

use aruan_z80::{Bus, Z80};
use std::path::PathBuf;

struct Cpm {
    mem: Vec<u8>,
}

impl Bus for Cpm {
    fn read(&mut self, addr: u16) -> u8 {
        self.mem[addr as usize]
    }
    fn write(&mut self, addr: u16, val: u8) {
        self.mem[addr as usize] = val;
    }
    fn port_in(&mut self, _port: u16) -> u8 {
        0xFF
    }
    fn port_out(&mut self, _port: u16, _val: u8) {}
}

fn zex_path(name: &str) -> Option<PathBuf> {
    let dir = match std::env::var("Z80_ZEX_DIR") {
        Ok(d) => PathBuf::from(d),
        Err(_) => PathBuf::from(std::env::var("LOCALAPPDATA").ok()?).join("AruanCPSX/testdata/z80"),
    };
    let p = dir.join(name);
    p.is_file().then_some(p)
}

/// Runs a CP/M .com; returns (console output, T-states).
fn run_com(image: &[u8], echo: bool) -> (String, u64) {
    let mut bus = Cpm { mem: vec![0; 0x10000] };
    bus.mem[0x100..0x100 + image.len()].copy_from_slice(image);
    // 0005h: RET (BDOS trap point); 0006h: top of TPA for `LD SP,(6)`.
    bus.mem[0x0005] = 0xC9;
    bus.mem[0x0006] = 0x00;
    bus.mem[0x0007] = 0xF0;
    let mut cpu = Z80::new();
    cpu.pc = 0x100;
    cpu.sp = 0xF000;
    // Return address 0000h on the stack (warm boot = exit).
    cpu.sp = cpu.sp.wrapping_sub(2);
    let mut out = String::new();
    let mut t: u64 = 0;
    loop {
        match cpu.pc {
            0x0000 => break,
            0x0005 => {
                let emit = |c: u8, out: &mut String| {
                    out.push(c as char);
                    if echo {
                        use std::io::Write;
                        print!("{}", c as char);
                        let _ = std::io::stdout().flush();
                    }
                };
                match cpu.c {
                    2 => emit(cpu.e, &mut out),
                    9 => {
                        let mut a = cpu.de();
                        while bus.mem[a as usize] != b'$' {
                            emit(bus.mem[a as usize], &mut out);
                            a = a.wrapping_add(1);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        t += cpu.step(&mut bus) as u64;
    }
    (out, t)
}

fn exercise(name: &str) {
    let Some(path) = zex_path(name) else {
        eprintln!("NOTE: {name} not found in %LOCALAPPDATA%\\AruanCPSX\\testdata\\z80 (or Z80_ZEX_DIR); skipping");
        return;
    };
    let image = std::fs::read(path).unwrap();
    let start = std::time::Instant::now();
    let (out, t) = run_com(&image, false);
    println!("{out}");
    println!("\n[{name}: {t} T-states in {:.1?}]", start.elapsed());
    let tests = out.matches("OK").count();
    let errors = out.matches("ERROR").count();
    assert!(out.contains("Tests complete"), "{name} did not complete");
    assert_eq!(errors, 0, "{name} reported errors");
    assert!(tests > 0);
}

#[test]
#[ignore]
fn zexdoc() {
    exercise("zexdoc.com");
}

#[test]
#[ignore]
fn zexall() {
    exercise("zexall.com");
}
