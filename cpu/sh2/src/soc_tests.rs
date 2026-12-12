use super::*;

/// 1 MiB of RAM at 0, a wait count per external access, DREQ lines.
struct Ram {
    mem: Vec<u8>,
    wait: u32,
    reads: u32,
    dreq: [u32; 2],
    sent: Vec<u8>,
    irl: u8,
}

impl Ram {
    fn new() -> Ram {
        Ram {
            mem: vec![0; 1 << 20],
            wait: 0,
            reads: 0,
            dreq: [0; 2],
            sent: Vec::new(),
            irl: 0,
        }
    }
    fn i(a: u32) -> usize {
        a as usize & 0xF_FFFF
    }
    fn put16(&mut self, a: u32, v: u16) {
        let i = Self::i(a);
        self.mem[i..i + 2].copy_from_slice(&v.to_be_bytes());
    }
    fn put32(&mut self, a: u32, v: u32) {
        let i = Self::i(a);
        self.mem[i..i + 4].copy_from_slice(&v.to_be_bytes());
    }
    fn get32(&self, a: u32) -> u32 {
        let i = Self::i(a);
        u32::from_be_bytes(self.mem[i..i + 4].try_into().unwrap())
    }
}

impl Board for Ram {
    fn read8(&mut self, a: u32) -> u8 {
        self.reads += 1;
        self.wait += 2;
        self.mem[Self::i(a)]
    }
    fn read16(&mut self, a: u32) -> u16 {
        self.reads += 1;
        self.wait += 2;
        let i = Self::i(a);
        u16::from_be_bytes([self.mem[i], self.mem[i + 1]])
    }
    fn read32(&mut self, a: u32) -> u32 {
        self.reads += 1;
        self.wait += 2;
        self.get32(a)
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.wait += 1;
        self.mem[Self::i(a)] = v;
    }
    fn write16(&mut self, a: u32, v: u16) {
        self.wait += 1;
        self.put16(a, v);
    }
    fn write32(&mut self, a: u32, v: u32) {
        self.wait += 1;
        self.put32(a, v);
    }
    fn take_wait(&mut self) -> u32 {
        std::mem::take(&mut self.wait)
    }
    fn irl(&mut self) -> u8 {
        self.irl
    }
    fn dreq(&mut self, ch: usize) -> bool {
        self.dreq[ch] > 0
    }
    fn dack(&mut self, ch: usize) {
        self.dreq[ch] -= 1;
    }
    fn sci_out(&mut self, byte: u8) {
        self.sent.push(byte);
    }
}

/// A chip running `code` at 0x1000 (stack at 0x8000, VBR 0).
fn chip(code: &[u16]) -> (Sh7604, Ram) {
    let mut ram = Ram::new();
    ram.put32(0, 0x1000);
    ram.put32(4, 0x8000);
    for (i, &w) in code.iter().enumerate() {
        ram.put16(0x1000 + i as u32 * 2, w);
    }
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    (c, ram)
}

fn run(c: &mut Sh7604, ram: &mut Ram, n: usize) {
    for _ in 0..n {
        c.step(ram);
    }
}

/// MOV.L @(disp,PC) literal loader: puts `v` at `at` and returns the
/// opcode loading it into `rn` from an instruction at `pc`.
fn lit(ram: &mut Ram, pc: u32, at: u32, rn: u16, v: u32) -> u16 {
    ram.put32(at, v);
    let disp = (at - ((pc + 4) & !3)) / 4;
    0xD000 | rn << 8 | disp as u16
}

#[test]
fn bcr1_reports_master_or_slave() {
    let mut ram = Ram::new();
    let mut m = Sh7604::new(false);
    let mut s = Sh7604::new(true);
    m.reset(&mut ram);
    s.reset(&mut ram);
    assert_eq!(m.io.read16(0xFFFF_FFE2) & 0x8000, 0);
    assert_eq!(s.io.read16(0xFFFF_FFE2) & 0x8000, 0x8000);
}

#[test]
fn cache_fills_lines_and_writes_through() {
    let mut ram = Ram::new();
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    ram.put32(0x2000, 0x1122_3344);
    ram.put32(0x2004, 0x5566_7788);
    c.cache.write_ccr(0x11); // purge + enable
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    assert_eq!(m.read32(0x2000), 0x1122_3344);
    m.b.reads = 0;
    // Same line: a hit, no external read.
    assert_eq!(m.read16(0x2006), 0x7788);
    assert_eq!(m.b.reads, 0);
    // Another master changes memory: the cached copy is stale...
    m.b.put32(0x2004, 0xAAAA_BBBB);
    assert_eq!(m.read32(0x2004), 0x5566_7788);
    // ...the cache-through alias sees memory...
    assert_eq!(m.read32(0x2000_2004), 0xAAAA_BBBB);
    // ...and an associative purge drops the line.
    m.write32(0x4000_2000, 0);
    assert_eq!(m.read32(0x2004), 0xAAAA_BBBB);
    // Write-through: a cached write reaches memory and the line.
    m.write32(0x2000, 0xDEAD_BEEF);
    assert_eq!(m.b.get32(0x2000), 0xDEAD_BEEF);
    m.b.reads = 0;
    assert_eq!(m.read32(0x2000), 0xDEAD_BEEF);
    assert_eq!(m.b.reads, 0);
}

#[test]
fn cache_replaces_by_pseudo_lru() {
    let mut ram = Ram::new();
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    c.cache.write_ccr(0x11);
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    // Five lines on the same entry (address bits 9-4 equal).
    let lines: Vec<u32> = (0..5).map(|i| 0x1_0000 * (i + 1)).collect();
    for &a in &lines[..4] {
        m.read32(a);
    }
    // After a purge the order is 3, 2, 1, 0: way 3 filled first.
    assert_eq!(m.cache.find(lines[0]), Some(3));
    assert_eq!(m.cache.find(lines[3]), Some(0));
    // Touch the oldest again; the fifth line evicts the next oldest.
    m.read32(lines[0]);
    m.read32(lines[4]);
    assert!(m.cache.find(lines[0]).is_some());
    assert!(m.cache.find(lines[1]).is_none());
}

#[test]
fn address_and_data_arrays_are_mapped() {
    let mut ram = Ram::new();
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    c.cache.write_ccr(0x11);
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    m.b.put32(0x3450, 0xCAFE_F00D);
    m.read32(0x3450);
    // Way 3 holds it (first fill after a purge).
    m.cache.ccr = (m.cache.ccr & 0x3F) | 3 << 6;
    let e = m.read32(0x6000_0050);
    assert_eq!(e & TAG_MASK, 0x3450 & TAG_MASK);
    assert_eq!(e & 4, 4);
    assert_eq!(m.read32(0xC000_0C50), 0xCAFE_F00D);
    // Writing the address array with V = 0 invalidates it.
    m.write32(0x6000_0050, 0);
    assert!(m.cache.find(0x3450).is_none());
}

#[test]
fn two_way_mode_gives_ram_at_data_array() {
    let mut ram = Ram::new();
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    c.cache.write_ccr(0x19); // purge, two-way, enable
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    m.write32(0xC000_0100, 0x1234_5678);
    // Cached reads only replace ways 2 and 3, so the RAM survives.
    for i in 0..8 {
        m.read32(0x1_0100 + i * 0x400);
    }
    assert_eq!(m.read32(0xC000_0100), 0x1234_5678);
}

#[test]
fn division_unit_divides_and_stalls_readers() {
    let mut ram = Ram::new();
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 100,
        extra: 0,
    };
    m.write32(0xFFFF_FF00, (-7i32) as u32);
    m.write32(0xFFFF_FF04, 100);
    assert_eq!(m.read32(0xFFFF_FF04) as i32, -14);
    assert_eq!(m.read32(0xFFFF_FF10) as i32, 2);
    // The read waited for the 39-cycle operation.
    assert!(m.extra >= 38, "waited {}", m.extra);
    // 64 / 32.
    m.write32(0xFFFF_FF00, 1000);
    m.write32(0xFFFF_FF10, 1);
    m.write32(0xFFFF_FF14, 0);
    assert_eq!(m.read32(0xFFFF_FF14), ((1u64 << 32) / 1000) as u32);
    assert_eq!(m.read32(0xFFFF_FF10), ((1u64 << 32) % 1000) as u32);
    // Mirror at +$20.
    assert_eq!(m.read32(0xFFFF_FF34), ((1u64 << 32) / 1000) as u32);
}

#[test]
fn division_overflow_saturates_and_flags() {
    let mut ram = Ram::new();
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    m.write32(0xFFFF_FF00, 0);
    m.write32(0xFFFF_FF04, 5);
    assert_eq!(m.read32(0xFFFF_FF04), 0x7FFF_FFFF);
    assert_eq!(m.read32(0xFFFF_FF08) & 1, 1);
    m.write32(0xFFFF_FF08, 0);
    m.write32(0xFFFF_FF00, 1);
    m.write32(0xFFFF_FF10, 0xFFFF_FFF0);
    m.write32(0xFFFF_FF14, 0);
    assert_eq!(m.read32(0xFFFF_FF14), 0x8000_0000);
    assert_eq!(m.read32(0xFFFF_FF08) & 1, 1);
}

#[test]
fn frt_compare_match_interrupts_with_vector() {
    // Handler at 0x1100: MOV #1,R7; then spin.
    let code = [0x0009u16; 64];
    let (mut c, mut ram) = chip(&code);
    ram.put16(0x1100, 0xE701);
    ram.put16(0x1102, 0xAFFE); // BRA self
    ram.put16(0x1104, 0x0009);
    ram.put32(0x50 * 4, 0x1100);
    c.cpu.sr = 0;
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    m.write16(0xFFFF_FE60, 0x0A00); // IPRB: FRT level 10
    m.write16(0xFFFF_FE66, 0x0050); // VCRC: OCI vector $50
    m.write8(0xFFFF_FE14, 0x00); // OCRA = 4
    m.write8(0xFFFF_FE15, 0x04);
    m.write8(0xFFFF_FE10, 0x08 | 1); // OCIAE
    m.write8(0xFFFF_FE16, 0); // clock / 8
    // 4 counts = 32 clocks: well within 40 NOPs.
    run(&mut c, &mut ram, 40);
    assert_eq!(c.cpu.r[7], 1);
    assert_eq!((c.cpu.sr >> 4) & 15, 10);
    assert_ne!(c.io.frt.ftcsr & 0x08, 0);
}

#[test]
fn frt_counter_reads_through_temp() {
    let mut ram = Ram::new();
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    m.write8(0xFFFF_FE12, 0xAA);
    m.write8(0xFFFF_FE13, 0x55);
    assert_eq!(m.io.frt.frc, 0xAA55);
    assert_eq!(m.read8(0xFFFF_FE12), 0xAA);
    m.io.frt.frc = 0x1234;
    // The low byte comes from TEMP, latched by the high-byte read.
    assert_eq!(m.read8(0xFFFF_FE13), 0x55);
}

#[test]
fn watchdog_interval_timer_interrupts() {
    let (mut c, mut ram) = chip(&[0x0009u16; 400]);
    ram.put32(0x60 * 4, 0x1200);
    ram.put16(0x1200, 0xE802); // MOV #2,R8
    ram.put16(0x1202, 0xAFFE);
    ram.put16(0x1204, 0x0009);
    c.cpu.sr = 0;
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    m.write16(0xFFFF_FEE2, 0x0050); // IPRA: WDT level 5
    m.write16(0xFFFF_FEE4, 0x6000); // VCRWDT: ITI vector $60
    m.write16(0xFFFF_FE80, 0x5AF0); // WTCNT = $F0
    m.write16(0xFFFF_FE80, 0xA520); // interval mode, enable, clock / 2
    run(&mut c, &mut ram, 60);
    assert_eq!(c.cpu.r[8], 2);
}

#[test]
fn dma_auto_request_copies_and_signals_end() {
    let (mut c, mut ram) = chip(&[0x0009u16; 200]);
    for i in 0..16u32 {
        ram.put32(0x4000 + i * 4, 0x0101_0101 * i);
    }
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    m.write32(0xFFFF_FF80, 0x4000);
    m.write32(0xFFFF_FF84, 0x6000);
    m.write32(0xFFFF_FF88, 16);
    // DM inc, SM inc, longword, auto request, DE.
    m.write32(0xFFFF_FF8C, 0x5000 | 0x0800 | 0x0200 | 1);
    m.write32(0xFFFF_FFB0, 1);
    run(&mut c, &mut ram, 100);
    for i in 0..16u32 {
        assert_eq!(ram.get32(0x6000 + i * 4), 0x0101_0101 * i);
    }
    assert_eq!(c.io.dma.chcr[0] & 2, 2);
    assert_eq!(c.io.dma.tcr[0], 0);
}

#[test]
fn dma_waits_for_dreq() {
    let (mut c, mut ram) = chip(&[0x0009u16; 200]);
    ram.put16(0x5000, 0xBEEF);
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    m.write32(0xFFFF_FF80, 0x5000);
    m.write32(0xFFFF_FF84, 0x7000);
    m.write32(0xFFFF_FF88, 4);
    // DM inc, SM fixed, word, external request (edge, high).
    m.write32(0xFFFF_FF8C, 0x44E1);
    m.write32(0xFFFF_FFB0, 1);
    run(&mut c, &mut ram, 20);
    assert_eq!(c.io.dma.tcr[0], 4);
    ram.dreq[0] = 2;
    run(&mut c, &mut ram, 20);
    assert_eq!(c.io.dma.tcr[0], 2);
    assert_eq!(ram.dreq[0], 0);
    assert_eq!(ram.mem[0x7000..0x7004], [0xBE, 0xEF, 0xBE, 0xEF]);
}

#[test]
fn sci_shifts_characters_out() {
    let (mut c, mut ram) = chip(&[0x0009u16; 400]);
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    m.write8(0xFFFF_FE00, 0x80); // clocked sync, clock / 4
    m.write8(0xFFFF_FE01, 0);
    m.write8(0xFFFF_FE02, 0x20); // TE
    m.write8(0xFFFF_FE03, 0x5A);
    let ssr = m.read8(0xFFFF_FE04);
    m.write8(0xFFFF_FE04, ssr & !0x80);
    run(&mut c, &mut ram, 100);
    assert_eq!(ram.sent, vec![0x5A]);
    assert_eq!(c.io.sci.ssr & 0x84, 0x84);
    // Receiving side.
    let mut r = Sh7604::new(true);
    r.io.sci.scr = 0x50; // RIE + RE
    r.io.iprb = 0x3000;
    r.io.vcra = 0x0045;
    r.sci_in(0x5A);
    assert_eq!(r.io.sci.rdr, 0x5A);
    assert_eq!(r.io.irq, (3, 0x45));
}

#[test]
fn irl_beats_onchip_interrupt_of_same_level() {
    let mut ram = Ram::new();
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    c.io.irq = (6, 0x50);
    assert_eq!(c.pending(6), (6, None));
    assert_eq!(c.pending(4), (6, Some(0x50)));
}

#[test]
fn literal_helper_loads() {
    let mut ram = Ram::new();
    let op = lit(&mut ram, 0x1000, 0x1010, 3, 0x1234_5678);
    let mut code = vec![op];
    code.resize(8, 0x0009);
    let (mut c, mut r2) = chip(&code);
    r2.put32(0x1010, 0x1234_5678);
    run(&mut c, &mut r2, 1);
    assert_eq!(c.cpu.r[3], 0x1234_5678);
}

#[test]
fn savestate_round_trip() {
    let (mut c, mut ram) = chip(&[0x7001u16; 50]);
    c.cache.write_ccr(0x11);
    run(&mut c, &mut ram, 20);
    let mut w = Writer::new();
    c.save(&mut w);
    let mut d = Sh7604::new(false);
    d.load(&mut Reader::new(&w.buf)).unwrap();
    assert_eq!(d.cpu.r[0], c.cpu.r[0]);
    assert_eq!(d.cpu.pc, c.cpu.pc);
    assert_eq!(d.clock, c.clock);
    assert_eq!(d.cache.ccr, c.cache.ccr);
    assert_eq!(d.cache.tag, c.cache.tag);
}

/// Unassigned on-chip addresses read 0 at every size (they used to
/// bounce between the byte and longword readers forever).
#[test]
fn unassigned_onchip_registers_read_zero() {
    let mut ram = Ram::new();
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    for a in [
        0xFFFF_FE20u32,
        0xFFFF_FEA0,
        0xFFFF_FF50,
        0xFFFF_FFC0,
        0xFFFF_FE96,
    ] {
        assert_eq!(m.read8(a), 0);
        assert_eq!(m.read16(a), 0);
        assert_eq!(m.read32(a), 0);
    }
    assert_eq!(m.read8(0xFFFF_FE91), 0);
}

/// CCR reads back what was written: the usual "read CCR, OR in the
/// purge bit, write it back" kept the cache enabled only if the read
/// returned CE (Kolibri's slave disabled its cache this way).
#[test]
fn ccr_reads_back_for_read_modify_write_purges() {
    let mut ram = Ram::new();
    let mut c = Sh7604::new(false);
    c.reset(&mut ram);
    let mut m = Mem {
        cache: &mut c.cache,
        io: &mut c.io,
        b: &mut ram,
        now: 0,
        extra: 0,
    };
    m.write8(0xFFFF_FE92, 0x11);
    let v = m.read8(0xFFFF_FE92);
    assert_eq!(v, 0x01);
    m.write8(0xFFFF_FE92, v | 0x10);
    assert!(m.cache.enabled());
}

/// A batched run executes the same instructions as single steps.
#[test]
fn batched_run_matches_steps() {
    let code = [0x7001u16, 0x7102, 0x7203, 0xAFFA, 0x0009];
    let (mut a, mut ra) = chip(&code);
    let (mut b, mut rb) = chip(&code);
    let mut used = 0;
    while used < 1000 {
        used += a.step(&mut ra);
    }
    let mut used_b = 0;
    while used_b < 1000 {
        used_b += b.run(&mut rb, 64);
    }
    // Same work done for the same time (runs may overshoot a little).
    let per = |c: &Sh7604| c.cpu.r[0] + c.cpu.r[1] / 2 + c.cpu.r[2] / 3;
    assert!((per(&a) as i64 - per(&b) as i64).abs() <= 3 * 10);
    assert_eq!(a.cpu.r[0] * 2, a.cpu.r[1]);
    assert_eq!(b.cpu.r[0] * 2, b.cpu.r[1]);
}
