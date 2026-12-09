//! SingleStepTests/m68000 conformance harness.
//!
//! Reads the binary `.json.bin` vectors from
//! `%LOCALAPPDATA%\AruanCPSX\testdata\m68000\v1` (override with
//! `M68K_TESTDATA=<dir>`). Skips with a note if the data is absent.
//!
//! Env knobs:
//! - `M68K_FILTER=<substr>`: only run files whose name contains it.
//! - `M68K_SHOW=<n>`: print the first n state failures per file.
//! - `M68K_SHOW_CYCLES=<n>`: print the first n cycle mismatches per file.
//! - `M68K_LENIENT=1`: report only; by default any state or cycle
//!   mismatch fails the test (the core matches all vectors).
//!
//! Test-state conventions (see the vectors' README):
//! - `pc` is the address the prefetch will read next, i.e. the
//!   instruction address + 4; the two prefetch words are the opcode and
//!   the following word, which the RAM image also contains.
//! - RAM entries are (even address, 16-bit word) pairs.

use aruan_m68k::{Bus, M68000};
use std::path::PathBuf;

struct State {
    regs: [u32; 19], // d0-7, a0-6, usp, ssp, sr, pc
    prefetch: [u32; 2],
    ram: Vec<(u32, u16)>,
}

struct Test {
    name: String,
    init: State,
    fin: State,
    length: u32,
}

struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl Rd<'_> {
    fn u8(&mut self) -> u8 {
        let v = self.b[self.p];
        self.p += 1;
        v
    }
    fn u16(&mut self) -> u16 {
        let v = u16::from_le_bytes([self.b[self.p], self.b[self.p + 1]]);
        self.p += 2;
        v
    }
    fn u32(&mut self) -> u32 {
        let v = u32::from_le_bytes(self.b[self.p..self.p + 4].try_into().unwrap());
        self.p += 4;
        v
    }
    fn state(&mut self) -> State {
        let _n = self.u32();
        assert_eq!(self.u32(), 0x0123_4567);
        let mut regs = [0; 19];
        for r in regs.iter_mut() {
            *r = self.u32();
        }
        let prefetch = [self.u32(), self.u32()];
        let n = self.u32() as usize;
        let mut ram = Vec::with_capacity(n);
        for _ in 0..n {
            let a = self.u32();
            let d = self.u16();
            ram.push((a, d));
        }
        State {
            regs,
            prefetch,
            ram,
        }
    }
    fn test(&mut self) -> Test {
        let _n = self.u32();
        assert_eq!(self.u32(), 0xABC1_2367);
        let _n = self.u32();
        assert_eq!(self.u32(), 0x89AB_CDEF);
        let len = self.u32() as usize;
        let name = String::from_utf8_lossy(&self.b[self.p..self.p + len]).into_owned();
        self.p += len;
        let init = self.state();
        let fin = self.state();
        let _n = self.u32();
        assert_eq!(self.u32(), 0x4567_89AB);
        let length = self.u32();
        let ntx = self.u32();
        for _ in 0..ntx {
            let tw = self.u8();
            let _cycles = self.u32();
            if tw != 0 {
                self.p += 20;
            }
        }
        Test {
            name,
            init,
            fin,
            length,
        }
    }
}

fn parse(bytes: &[u8]) -> Vec<Test> {
    let mut r = Rd { b: bytes, p: 0 };
    assert_eq!(r.u32(), 0x1A3F_5D71);
    let n = r.u32();
    (0..n).map(|_| r.test()).collect()
}

struct TestBus {
    mem: Vec<u8>,
    dirty: Vec<u32>,
}

impl Bus for TestBus {
    fn read8(&mut self, addr: u32) -> u8 {
        self.mem[addr as usize]
    }
    fn read16(&mut self, addr: u32) -> u16 {
        let a = addr as usize;
        assert!(a & 1 == 0, "odd read16 reached the bus: {addr:06x}");
        (self.mem[a] as u16) << 8 | self.mem[a + 1] as u16
    }
    fn write8(&mut self, addr: u32, val: u8) {
        self.mem[addr as usize] = val;
        self.dirty.push(addr);
    }
    fn write16(&mut self, addr: u32, val: u16) {
        let a = addr as usize;
        assert!(a & 1 == 0, "odd write16 reached the bus: {addr:06x}");
        self.mem[a] = (val >> 8) as u8;
        self.mem[a + 1] = val as u8;
        self.dirty.push(addr);
        self.dirty.push(addr + 1);
    }
}

fn data_dir() -> PathBuf {
    if let Ok(p) = std::env::var("M68K_TESTDATA") {
        return PathBuf::from(p);
    }
    let base = std::env::var("LOCALAPPDATA").unwrap_or_default();
    PathBuf::from(base)
        .join("AruanCPSX")
        .join("testdata")
        .join("m68000")
        .join("v1")
}

const REG_NAMES: [&str; 19] = [
    "d0", "d1", "d2", "d3", "d4", "d5", "d6", "d7", "a0", "a1", "a2", "a3", "a4", "a5", "a6",
    "usp", "ssp", "sr", "pc",
];

fn cpu_regs(cpu: &M68000) -> [u32; 19] {
    let mut r = [0u32; 19];
    r[..8].copy_from_slice(&cpu.d);
    r[8..15].copy_from_slice(&cpu.a[..7]);
    r[15] = cpu.usp();
    r[16] = cpu.ssp();
    r[17] = cpu.sr as u32;
    // The vectors' PC is the prefetch address (instruction + 4). STOP
    // leaves the queue unrefilled, so there it equals our logical PC.
    r[18] = if cpu.stopped {
        cpu.pc
    } else {
        cpu.pc.wrapping_add(4)
    };
    r
}

/// Run one test; returns (state mismatches, cycles).
fn run_one(bus: &mut TestBus, t: &Test) -> (Vec<String>, u32) {
    // Clear what the previous test touched.
    for a in bus.dirty.drain(..) {
        bus.mem[a as usize] = 0;
    }
    let ini = &t.init;
    for &(a, d) in &ini.ram {
        let a = (a & 0xFF_FFFE) as usize;
        bus.mem[a] = (d >> 8) as u8;
        bus.mem[a + 1] = d as u8;
        bus.dirty.push(a as u32);
        bus.dirty.push(a as u32 + 1);
    }
    let pc = ini.regs[18].wrapping_sub(4);
    // Prefetch words live at pc / pc+2; the RAM image normally has
    // them, but make sure.
    for (i, &w) in ini.prefetch.iter().enumerate() {
        let a = (pc.wrapping_add(2 * i as u32) & 0xFF_FFFE) as usize;
        if !ini.ram.iter().any(|&(ra, _)| ra as usize == a) {
            bus.mem[a] = (w >> 8) as u8;
            bus.mem[a + 1] = w as u8;
            bus.dirty.push(a as u32);
            bus.dirty.push(a as u32 + 1);
        }
    }

    let mut cpu = M68000::new();
    cpu.d.copy_from_slice(&ini.regs[..8]);
    cpu.a[..7].copy_from_slice(&ini.regs[8..15]);
    cpu.sr = ini.regs[17] as u16;
    if cpu.sr & 0x2000 != 0 {
        cpu.a[7] = ini.regs[16];
        cpu.other_sp = ini.regs[15];
    } else {
        cpu.a[7] = ini.regs[15];
        cpu.other_sp = ini.regs[16];
    }
    cpu.pc = pc;

    let cycles = cpu.step(bus);

    let mut errs = Vec::new();
    let got = cpu_regs(&cpu);
    for i in 0..19 {
        if got[i] != t.fin.regs[i] {
            errs.push(format!(
                "{}: got {:08x} want {:08x}",
                REG_NAMES[i], got[i], t.fin.regs[i]
            ));
        }
    }
    for &(a, d) in &t.fin.ram {
        let a = (a & 0xFF_FFFE) as usize;
        let g = (bus.mem[a] as u16) << 8 | bus.mem[a + 1] as u16;
        if g != d {
            errs.push(format!("ram[{a:06x}]: got {g:04x} want {d:04x}"));
        }
    }
    (errs, cycles)
}

/// Instruction form of a test name with the test number, opcode,
/// numbers and register numbers stripped ("ADD.w Dn, (d16, An)").
fn norm_form(name: &str) -> String {
    let n = name.split_once(' ').map(|(_, b)| b).unwrap_or(name);
    let n = n.rsplit_once(' ').map(|(a, _)| a).unwrap_or(n);
    let toks: Vec<String> = n
        .split(' ')
        .map(|tok| {
            let core = tok.trim_end_matches(',');
            if core.parse::<i64>().is_ok() {
                tok.replace(core, "#")
            } else {
                tok.to_string()
            }
        })
        .collect();
    let mut form = toks.join(" ");
    for r in 0..8 {
        form = form
            .replace(&format!("A{r}"), "An")
            .replace(&format!("D{r}"), "Dn");
    }
    form
}

/// Diagnostic (`M68K_AE_REPORT=1`): for every vector that ends in an
/// address-error frame, tabulate (stacked PC - instruction address) and
/// the stacked status word's low bits per instruction form.
#[test]
fn address_error_report() {
    if std::env::var("M68K_AE_REPORT").is_err() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(data_dir()) else {
        return;
    };
    let filter = std::env::var("M68K_FILTER").ok();
    let mut agg: std::collections::BTreeMap<String, std::collections::BTreeMap<String, usize>> =
        Default::default();
    for e in rd.flatten() {
        let p = e.path();
        let fname = p.file_name().unwrap().to_string_lossy().into_owned();
        if !fname.ends_with(".json.bin")
            || filter.as_ref().is_some_and(|f| !fname.contains(f.as_str()))
        {
            continue;
        }
        for t in parse(&std::fs::read(&p).unwrap()) {
            let look = |ram: &[(u32, u16)], a: u32| {
                ram.iter().find(|&&(x, _)| x == a).map(|&(_, d)| d as u32)
            };
            let (Some(vh), Some(vl)) = (look(&t.init.ram, 0xC), look(&t.init.ram, 0xE)) else {
                continue;
            };
            if t.fin.regs[18].wrapping_sub(4) != (vh << 16 | vl) {
                continue;
            }
            let sp = t.fin.regs[16];
            let w = |o: u32| look(&t.fin.ram, sp.wrapping_add(o) & 0xFF_FFFF).unwrap_or(0xDEAD);
            let stacked = w(10) << 16 | w(12);
            let inst = t.init.regs[18].wrapping_sub(4);
            let off = stacked.wrapping_sub(inst) as i32;
            let status = w(0) & 0x1F;
            let form = norm_form(&t.name);
            *agg.entry(form)
                .or_default()
                .entry(format!("pc{off:+} st{status:02x}"))
                .or_default() += 1;
        }
    }
    for (form, h) in agg {
        let v: Vec<String> = h.iter().map(|(k, n)| format!("{k} x{n}")).collect();
        println!("{form:<40} {}", v.join(" | "));
    }
}

#[test]
fn singlestep_m68000() {
    let dir = data_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        eprintln!(
            "NOTE: SingleStepTests data not found at {} — skipping",
            dir.display()
        );
        return;
    };
    let filter = std::env::var("M68K_FILTER").ok();
    let show: usize = std::env::var("M68K_SHOW")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let show_cyc: usize = std::env::var("M68K_SHOW_CYCLES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let strict = std::env::var("M68K_LENIENT").is_err();
    let forms = std::env::var("M68K_FORMS").is_ok();
    let mut form_fail: std::collections::BTreeMap<String, (usize, String)> = Default::default();
    let mut form_cyc: std::collections::BTreeMap<String, (usize, String)> = Default::default();

    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".json.bin"))
        .collect();
    files.sort();

    let mut bus = TestBus {
        mem: vec![0; 1 << 24],
        dirty: Vec::new(),
    };
    let (mut tot, mut tot_state, mut tot_cyc) = (0usize, 0usize, 0usize);
    let mut bad_files = Vec::new();
    let mut bad_cycles = Vec::new();
    println!(
        "{:<18} {:>6} {:>8} {:>8}",
        "file", "tests", "state", "cycles"
    );
    for f in &files {
        let fname = f
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace(".json.bin", "");
        if filter
            .as_ref()
            .is_some_and(|flt| !fname.contains(flt.as_str()))
        {
            continue;
        }
        let bytes = std::fs::read(f).unwrap();
        let tests = parse(&bytes);
        let (mut ok_state, mut ok_cyc, mut shown, mut shown_cyc) = (0, 0, 0, 0);
        for t in &tests {
            let (errs, cycles) = run_one(&mut bus, t);
            if !errs.is_empty() && forms {
                let e = form_fail
                    .entry(norm_form(&t.name))
                    .or_insert((0, String::new()));
                e.0 += 1;
                if e.1.is_empty() {
                    e.1 = format!(
                        "[{}] sr={:04x} {}",
                        t.name,
                        t.init.regs[17],
                        errs.join(", ")
                    );
                }
            }
            if errs.is_empty() {
                ok_state += 1;
            } else if shown < show {
                shown += 1;
                println!(
                    "  FAIL {} [{}] sr={:04x} pf={:04x} {:04x}: {}",
                    fname,
                    t.name,
                    t.init.regs[17],
                    t.init.prefetch[0],
                    t.init.prefetch[1],
                    errs.join(", ")
                );
            }
            if cycles != t.length && forms {
                let e = form_cyc
                    .entry(norm_form(&t.name))
                    .or_insert((0, String::new()));
                e.0 += 1;
                if e.1.len() < 200 {
                    e.1 += &format!(
                        "[{} sr={:04x} got {} want {}] ",
                        t.name, t.init.regs[17], cycles, t.length
                    );
                }
            }
            if cycles == t.length {
                ok_cyc += 1;
            } else if shown_cyc < show_cyc {
                shown_cyc += 1;
                println!(
                    "  CYC  {} [{}] got {} want {}",
                    fname, t.name, cycles, t.length
                );
            }
        }
        println!(
            "{:<18} {:>6} {:>8} {:>8}",
            fname,
            tests.len(),
            ok_state,
            ok_cyc
        );
        tot += tests.len();
        tot_state += ok_state;
        tot_cyc += ok_cyc;
        if ok_cyc != tests.len() {
            bad_cycles.push(fname.clone());
        }
        if ok_state != tests.len() {
            bad_files.push(fname);
        }
    }
    println!(
        "TOTAL {tot} tests: state {tot_state} ({:.3}%), cycles {tot_cyc} ({:.3}%)",
        100.0 * tot_state as f64 / tot.max(1) as f64,
        100.0 * tot_cyc as f64 / tot.max(1) as f64
    );
    if forms {
        let mut v: Vec<_> = form_fail.into_iter().collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1.0));
        for (f, (n, ex)) in v {
            println!("FORM {n:>5} {f:<36} e.g. {ex}");
        }
        let mut v: Vec<_> = form_cyc.into_iter().collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1.0));
        for (f, (n, ex)) in v {
            println!("CYCF {n:>5} {f:<36} e.g. {ex}");
        }
    }
    if strict {
        assert!(bad_files.is_empty(), "state mismatches in: {bad_files:?}");
        assert!(bad_cycles.is_empty(), "cycle mismatches in: {bad_cycles:?}");
    }
}
