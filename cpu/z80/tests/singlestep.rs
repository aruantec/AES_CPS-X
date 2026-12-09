//! SingleStepTests/z80 vectors (https://github.com/SingleStepTests/z80).
//!
//! Data lives outside the repo, in
//! `%LOCALAPPDATA%\AruanCPSX\testdata\z80\v1` (or `...\z80\z80-main\v1`,
//! the layout of the GitHub zip), or wherever `Z80_SST_DIR` points.
//! Absent data skips the test with a note.

use aruan_z80::{Bus, Z80};
use serde::Deserialize;
use std::collections::VecDeque;
use std::path::PathBuf;

#[derive(Deserialize)]
struct State {
    pc: u16,
    sp: u16,
    a: u8,
    b: u8,
    c: u8,
    d: u8,
    e: u8,
    f: u8,
    h: u8,
    l: u8,
    i: u8,
    r: u8,
    ei: u8,
    wz: u16,
    ix: u16,
    iy: u16,
    af_: u16,
    bc_: u16,
    de_: u16,
    hl_: u16,
    im: u8,
    p: u8,
    q: u8,
    iff1: u8,
    iff2: u8,
    ram: Vec<(u16, u8)>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    initial: State,
    #[serde(rename = "final")]
    fin: State,
    cycles: Vec<serde_json::Value>,
    #[serde(default)]
    ports: Vec<(u16, u8, String)>,
}

struct TestBus {
    mem: Vec<u8>,
    reads: VecDeque<u8>,
    writes: Vec<(u16, u8)>,
}

impl Bus for TestBus {
    fn read(&mut self, addr: u16) -> u8 {
        self.mem[addr as usize]
    }
    fn write(&mut self, addr: u16, val: u8) {
        self.mem[addr as usize] = val;
    }
    fn port_in(&mut self, _port: u16) -> u8 {
        self.reads.pop_front().unwrap_or(0xFF)
    }
    fn port_out(&mut self, port: u16, val: u8) {
        self.writes.push((port, val));
    }
}

fn data_dir() -> Option<PathBuf> {
    if let Ok(d) = std::env::var("Z80_SST_DIR") {
        return Some(PathBuf::from(d));
    }
    let base = PathBuf::from(std::env::var("LOCALAPPDATA").ok()?).join("AruanCPSX/testdata/z80");
    [base.join("v1"), base.join("z80-main/v1")].into_iter().find(|p| p.is_dir())
}

fn load(cpu: &mut Z80, s: &State) {
    cpu.pc = s.pc;
    cpu.sp = s.sp;
    cpu.a = s.a;
    cpu.f = s.f;
    cpu.b = s.b;
    cpu.c = s.c;
    cpu.d = s.d;
    cpu.e = s.e;
    cpu.h = s.h;
    cpu.l = s.l;
    cpu.i = s.i;
    cpu.r = s.r;
    cpu.ei_delay = s.ei != 0;
    cpu.wz = s.wz;
    cpu.ix = s.ix;
    cpu.iy = s.iy;
    cpu.a_ = (s.af_ >> 8) as u8;
    cpu.f_ = s.af_ as u8;
    cpu.b_ = (s.bc_ >> 8) as u8;
    cpu.c_ = s.bc_ as u8;
    cpu.d_ = (s.de_ >> 8) as u8;
    cpu.e_ = s.de_ as u8;
    cpu.h_ = (s.hl_ >> 8) as u8;
    cpu.l_ = s.hl_ as u8;
    cpu.im = s.im;
    cpu.p = s.p != 0;
    cpu.q = s.q;
    cpu.iff1 = s.iff1 != 0;
    cpu.iff2 = s.iff2 != 0;
    cpu.halted = false;
}

/// Returns a description of every mismatching field.
fn diff(cpu: &Z80, bus: &TestBus, s: &State) -> Vec<String> {
    let mut out = Vec::new();
    macro_rules! chk {
        ($name:expr, $got:expr, $want:expr) => {
            if ($got as u32) != ($want as u32) {
                out.push(format!("{}: got {:#x} want {:#x}", $name, $got as u32, $want as u32));
            }
        };
    }
    chk!("pc", cpu.pc, s.pc);
    chk!("sp", cpu.sp, s.sp);
    chk!("a", cpu.a, s.a);
    chk!("f", cpu.f, s.f);
    chk!("b", cpu.b, s.b);
    chk!("c", cpu.c, s.c);
    chk!("d", cpu.d, s.d);
    chk!("e", cpu.e, s.e);
    chk!("h", cpu.h, s.h);
    chk!("l", cpu.l, s.l);
    chk!("i", cpu.i, s.i);
    chk!("r", cpu.r, s.r);
    chk!("ei", cpu.ei_delay, s.ei);
    chk!("wz", cpu.wz, s.wz);
    chk!("ix", cpu.ix, s.ix);
    chk!("iy", cpu.iy, s.iy);
    chk!("af_", (cpu.a_ as u16) << 8 | cpu.f_ as u16, s.af_);
    chk!("bc_", (cpu.b_ as u16) << 8 | cpu.c_ as u16, s.bc_);
    chk!("de_", (cpu.d_ as u16) << 8 | cpu.e_ as u16, s.de_);
    chk!("hl_", (cpu.h_ as u16) << 8 | cpu.l_ as u16, s.hl_);
    chk!("im", cpu.im, s.im);
    chk!("p", cpu.p, s.p);
    chk!("q", cpu.q, s.q);
    chk!("iff1", cpu.iff1, s.iff1);
    chk!("iff2", cpu.iff2, s.iff2);
    for &(addr, val) in &s.ram {
        if bus.mem[addr as usize] != val {
            out.push(format!("ram[{addr:#06x}]: got {:#04x} want {val:#04x}", bus.mem[addr as usize]));
        }
    }
    out
}

#[derive(Default)]
struct FileResult {
    total: usize,
    state_fail: usize,
    cycle_fail: usize,
    first: Option<String>,
    first_cycle: Option<String>,
}

fn run_file(path: &PathBuf) -> FileResult {
    let text = std::fs::read_to_string(path).unwrap();
    let cases: Vec<Case> = serde_json::from_str(&text).unwrap();
    let mut res = FileResult::default();
    let mut cpu = Z80::new();
    let mut bus = TestBus { mem: vec![0; 0x10000], reads: VecDeque::new(), writes: Vec::new() };
    for case in &cases {
        res.total += 1;
        load(&mut cpu, &case.initial);
        bus.mem.fill(0);
        for &(a, v) in &case.initial.ram {
            bus.mem[a as usize] = v;
        }
        bus.reads = case.ports.iter().filter(|p| p.2 == "r").map(|p| p.1).collect();
        bus.writes.clear();
        let cyc = cpu.step(&mut bus);
        let mut errs = diff(&cpu, &bus, &case.fin);
        let want_writes: Vec<(u16, u8)> =
            case.ports.iter().filter(|p| p.2 == "w").map(|p| (p.0, p.1)).collect();
        if want_writes != bus.writes {
            errs.push(format!("port writes: got {:x?} want {:x?}", bus.writes, want_writes));
        }
        if !errs.is_empty() {
            res.state_fail += 1;
            if res.first.is_none() {
                res.first = Some(format!("{}: {}", case.name, errs.join(", ")));
            }
        }
        if cyc as usize != case.cycles.len() {
            res.cycle_fail += 1;
            if res.first_cycle.is_none() {
                res.first_cycle = Some(format!("{}: got {} want {}", case.name, cyc, case.cycles.len()));
            }
        }
    }
    res
}

#[test]
fn singlestep_tests() {
    let Some(dir) = data_dir() else {
        eprintln!("NOTE: SingleStepTests z80 data not found (set Z80_SST_DIR or extract to %LOCALAPPDATA%\\AruanCPSX\\testdata\\z80\\v1); skipping");
        return;
    };
    let filter = std::env::var("Z80_SST_FILTER").ok();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter(|p| {
            filter.as_ref().is_none_or(|f| p.file_name().unwrap().to_string_lossy().starts_with(f.as_str()))
        })
        .collect();
    files.sort();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let chunk = files.len().div_ceil(threads).max(1);
    let results: Vec<(PathBuf, FileResult)> = std::thread::scope(|s| {
        let handles: Vec<_> = files
            .chunks(chunk)
            .map(|c| s.spawn(move || c.iter().map(|p| (p.clone(), run_file(p))).collect::<Vec<_>>()))
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    let (mut total, mut sfail, mut cfail) = (0, 0, 0);
    for (path, r) in &results {
        total += r.total;
        sfail += r.state_fail;
        cfail += r.cycle_fail;
        let name = path.file_name().unwrap().to_string_lossy();
        if r.state_fail > 0 {
            println!("STATE {name}: {}/{} fail; first: {}", r.state_fail, r.total, r.first.as_ref().unwrap());
        }
        if r.cycle_fail > 0 {
            println!("CYCLES {name}: {}/{} fail; first: {}", r.cycle_fail, r.total, r.first_cycle.as_ref().unwrap());
        }
    }
    println!(
        "SingleStepTests: {} files, {total} cases; state {}/{total} pass ({:.4}%), cycles {}/{total} pass ({:.4}%)",
        results.len(),
        total - sfail,
        100.0 * (total - sfail) as f64 / total.max(1) as f64,
        total - cfail,
        100.0 * (total - cfail) as f64 / total.max(1) as f64,
    );
    assert_eq!(sfail, 0, "state mismatches");
    assert_eq!(cfail, 0, "cycle mismatches");
}
