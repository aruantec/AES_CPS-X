//! Focused unit tests for areas the per-instruction vectors cannot
//! reach (interrupts, trace, STOP, RESET) or that are easy to break
//! (exception frames, MOVEM ordering).

use super::*;

struct TBus {
    mem: Vec<u8>,
    resets: u32,
    ack: Option<u8>,
    acked: Vec<u8>,
}

impl TBus {
    fn new() -> Self {
        TBus {
            mem: vec![0; 1 << 24],
            resets: 0,
            ack: None,
            acked: Vec::new(),
        }
    }
    fn w16(&mut self, a: u32, v: u16) {
        self.mem[a as usize] = (v >> 8) as u8;
        self.mem[a as usize + 1] = v as u8;
    }
    fn w32(&mut self, a: u32, v: u32) {
        self.w16(a, (v >> 16) as u16);
        self.w16(a + 2, v as u16);
    }
    fn r16(&self, a: u32) -> u16 {
        (self.mem[a as usize] as u16) << 8 | self.mem[a as usize + 1] as u16
    }
    fn r32(&self, a: u32) -> u32 {
        (self.r16(a) as u32) << 16 | self.r16(a + 2) as u32
    }
    /// Place program words at `at`.
    fn code(&mut self, at: u32, words: &[u16]) {
        for (i, &w) in words.iter().enumerate() {
            self.w16(at + 2 * i as u32, w);
        }
    }
}

impl Bus for TBus {
    fn read8(&mut self, addr: u32) -> u8 {
        assert!(addr <= AMASK);
        self.mem[addr as usize]
    }
    fn read16(&mut self, addr: u32) -> u16 {
        assert!(addr <= AMASK && addr & 1 == 0);
        self.r16(addr)
    }
    fn write8(&mut self, addr: u32, val: u8) {
        assert!(addr <= AMASK);
        self.mem[addr as usize] = val;
    }
    fn write16(&mut self, addr: u32, val: u16) {
        assert!(addr <= AMASK && addr & 1 == 0);
        self.w16(addr, val);
    }
    fn int_ack(&mut self, level: u8) -> Option<u8> {
        self.acked.push(level);
        self.ack
    }
    fn reset_devices(&mut self) {
        self.resets += 1;
    }
}

/// Supervisor CPU at 0x400, SSP 0x1000, USP 0x3000, mask 7.
fn cpu() -> M68000 {
    let mut c = M68000::new();
    c.sr = 0x2700;
    c.a[7] = 0x1000;
    c.other_sp = 0x3000;
    c.pc = 0x400;
    c
}

#[test]
fn reset_loads_ssp_and_pc() {
    let mut b = TBus::new();
    b.w32(0, 0x0000_8000);
    b.w32(4, 0x0000_0500);
    let mut c = M68000::new();
    c.sr = 0x0000; // user mode before reset
    c.a[7] = 0x1234;
    c.reset(&mut b);
    assert_eq!(c.sr, 0x2700);
    assert_eq!(c.a[7], 0x8000);
    assert_eq!(c.other_sp, 0x1234, "USP keeps the old user stack");
    assert_eq!(c.pc, 0x500);
}

#[test]
fn trap_from_user_mode_builds_frame_on_ssp() {
    let mut b = TBus::new();
    b.w32((32 + 3) * 4, 0x5000);
    b.code(0x400, &[0x4E43]); // TRAP #3
    let mut c = cpu();
    c.set_sr(0x0015); // user mode, X Z C
    assert_eq!(c.a[7], 0x3000);
    let cyc = c.step(&mut b);
    assert_eq!(cyc, 34);
    assert_eq!(c.pc, 0x5000);
    assert_eq!(c.sr, 0x2015);
    assert_eq!(c.a[7], 0x1000 - 6);
    assert_eq!(c.other_sp, 0x3000);
    assert_eq!(b.r16(0x0FFA), 0x0015, "stacked SR");
    assert_eq!(b.r32(0x0FFC), 0x402, "stacked PC = next instruction");
}

#[test]
fn illegal_and_privilege_stack_instruction_address() {
    let mut b = TBus::new();
    b.w32(4 * 4, 0x6000);
    b.w32(8 * 4, 0x7000);
    b.code(0x400, &[0x4AFC]); // ILLEGAL
    let mut c = cpu();
    assert_eq!(c.step(&mut b), 34);
    assert_eq!(c.pc, 0x6000);
    assert_eq!(b.r32(0x0FFC), 0x400);

    b.code(0x400, &[0x4E70]); // RESET in user mode
    let mut c = cpu();
    c.set_sr(0x0000);
    assert_eq!(c.step(&mut b), 34);
    assert_eq!(c.pc, 0x7000);
    assert_eq!(b.r32(0x0FFC), 0x400);
    assert_eq!(b.resets, 0);
}

#[test]
fn address_error_frame() {
    let mut b = TBus::new();
    b.w32(3 * 4, 0x6000);
    b.code(0x400, &[0x3080]); // MOVE.W D0,(A0)
    let mut c = cpu();
    c.sr = 0xA704; // T set, Z set
    c.d[0] = 0x1234;
    c.a[0] = 0x0080_1001; // odd
    let cyc = c.step(&mut b);
    assert_eq!(cyc, 58);
    assert_eq!(c.pc, 0x6000);
    assert_eq!(
        c.sr, 0x2700,
        "T cleared, S set; MOVE.W set flags before the fault"
    );
    let sp = 0x1000 - 14;
    assert_eq!(c.a[7], sp);
    // status: IR bits 15..5, R/W=0 (write), I/N=0, FC=5 (supervisor data)
    assert_eq!(b.r16(sp), 0x3085);
    assert_eq!(b.r32(sp + 2), 0x0080_1001, "access address");
    assert_eq!(b.r16(sp + 6), 0x3080, "IR");
    assert_eq!(b.r16(sp + 8), 0xA700, "SR at the fault");
    assert_eq!(b.r32(sp + 10), 0x404, "PC (prefetch ran ahead)");
    assert_eq!(b.r16(0x801000), 0, "nothing written");
}

#[test]
fn double_fault_halts() {
    let mut b = TBus::new();
    b.code(0x400, &[0x3080]); // MOVE.W D0,(A0)
    let mut c = cpu();
    c.a[0] = 1;
    c.a[7] = 0x1001; // odd SSP: the frame push faults too
    c.step(&mut b);
    assert!(c.halted);
    assert_eq!(c.step(&mut b), 4);
}

#[test]
fn movem_predecrement_order_and_an_in_list() {
    let mut b = TBus::new();
    // MOVEM.L D0-D1/A0,-(A1): predecrement mask has D0 in bit 15.
    b.code(0x400, &[0x48E1, 0xC080]);
    let mut c = cpu();
    c.d[0] = 0x1111_1111;
    c.d[1] = 0x2222_2222;
    c.a[0] = 0x3333_3333;
    c.a[1] = 0x2000;
    assert_eq!(c.step(&mut b), 8 + 3 * 8);
    assert_eq!(c.a[1], 0x2000 - 12);
    assert_eq!(b.r32(0x1FF4), 0x1111_1111);
    assert_eq!(b.r32(0x1FF8), 0x2222_2222);
    assert_eq!(b.r32(0x1FFC), 0x3333_3333);

    // MOVEM.L A1,-(A1): the 68000 stores the initial register value.
    b.code(0x404, &[0x48E1, 0x0040]);
    c.a[1] = 0x2000;
    c.step(&mut b);
    assert_eq!(c.a[1], 0x1FFC);
    assert_eq!(b.r32(0x1FFC), 0x2000);
}

#[test]
fn movem_postincrement_word_sign_extends() {
    let mut b = TBus::new();
    // MOVEM.W (A0)+,D0/A1
    b.code(0x400, &[0x4C98, 0x0201]);
    b.w16(0x3000, 0x8001);
    b.w16(0x3002, 0x7FFF);
    let mut c = cpu();
    c.a[0] = 0x3000;
    c.d[0] = 0xAAAA_AAAA;
    assert_eq!(c.step(&mut b), 12 + 2 * 4);
    assert_eq!(
        c.d[0], 0xFFFF_8001,
        "word loads sign-extend data registers too"
    );
    assert_eq!(c.a[1], 0x0000_7FFF);
    assert_eq!(c.a[0], 0x3004);
}

#[test]
fn interrupt_priority_masking_and_autovector() {
    let mut b = TBus::new();
    b.code(0x400, &[0x4E71, 0x4E71, 0x4E71]); // NOPs
    b.w32((24 + 4) * 4, 0x8000);
    let mut c = cpu();
    c.sr = 0x2300;
    c.set_irq(3); // equal to the mask: ignored
    assert_eq!(c.step(&mut b), 4);
    assert_eq!(c.pc, 0x402);
    c.set_irq(4);
    assert_eq!(c.step(&mut b), 44);
    assert_eq!(c.pc, 0x8000);
    assert_eq!(c.sr, 0x2400, "mask raised to the serviced level");
    assert_eq!(b.acked, vec![4]);
    assert_eq!(b.r16(c.a[7]), 0x2300);
    assert_eq!(b.r32(c.a[7] + 2), 0x402);
    // Same level again while it is being serviced: masked.
    b.code(0x8000, &[0x4E71]);
    assert_eq!(c.step(&mut b), 4);
    assert_eq!(c.pc, 0x8002);
}

#[test]
fn vectored_interrupt_uses_ack_vector() {
    let mut b = TBus::new();
    b.code(0x400, &[0x4E71]);
    b.w32(0x40 * 4, 0x9000);
    b.ack = Some(0x40);
    let mut c = cpu();
    c.sr = 0x2000;
    c.set_irq(2);
    c.step(&mut b);
    assert_eq!(c.pc, 0x9000);
    assert_eq!(c.sr & 0x0700, 0x0200);
}

#[test]
fn level7_is_edge_triggered_and_ignores_mask() {
    let mut b = TBus::new();
    b.code(0x400, &[0x4E71; 8]);
    b.w32((24 + 7) * 4, 0x400); // handler = the NOP run
    let mut c = cpu(); // mask 7
    c.set_irq(6);
    c.step(&mut b);
    assert_eq!(c.pc, 0x402, "level 6 masked by mask 7");
    c.set_irq(7);
    assert_eq!(c.step(&mut b), 44, "NMI taken despite mask 7");
    assert_eq!(c.pc, 0x400);
    // Still held at 7: no retrigger.
    c.step(&mut b);
    c.step(&mut b);
    assert_eq!(c.pc, 0x404);
    // New edge.
    c.set_irq(0);
    c.step(&mut b);
    c.set_irq(7);
    assert_eq!(c.step(&mut b), 44);
    assert_eq!(c.pc, 0x400);
}

#[test]
fn stop_waits_for_interrupt() {
    let mut b = TBus::new();
    b.code(0x400, &[0x4E72, 0x2000]); // STOP #$2000
    b.w32((24 + 1) * 4, 0x8000);
    let mut c = cpu();
    c.step(&mut b);
    assert!(c.stopped);
    assert_eq!(c.sr, 0x2000);
    assert_eq!(c.pc, 0x404);
    assert_eq!(c.step(&mut b), 4);
    assert!(c.stopped);
    c.set_irq(1);
    assert_eq!(c.step(&mut b), 44);
    assert!(!c.stopped);
    assert_eq!(c.pc, 0x8000);
    assert_eq!(b.r32(c.a[7] + 2), 0x404, "resumes after STOP");
}

#[test]
fn reset_instruction_pulses_devices() {
    let mut b = TBus::new();
    b.code(0x400, &[0x4E70]);
    let mut c = cpu();
    assert_eq!(c.step(&mut b), 132);
    assert_eq!(b.resets, 1);
    assert_eq!(c.pc, 0x402);
}

#[test]
fn divide_by_zero_traps() {
    let mut b = TBus::new();
    b.code(0x400, &[0x80C1]); // DIVU D1,D0
    b.w32(5 * 4, 0x6000);
    let mut c = cpu();
    c.d[0] = 1234;
    c.d[1] = 0;
    assert_eq!(c.step(&mut b), 38);
    assert_eq!(c.pc, 0x6000);
    assert_eq!(c.d[0], 1234);
    assert_eq!(b.r32(c.a[7] + 2), 0x402);
}

#[test]
fn addresses_are_masked_to_24_bits() {
    let mut b = TBus::new();
    b.code(0x400, &[0x3039, 0xFF00, 0x1000]); // MOVE.W ($FF001000).L,D0
    b.w16(0x1000, 0xBEEF);
    let mut c = cpu();
    c.step(&mut b);
    assert_eq!(c.d[0] & 0xFFFF, 0xBEEF);
    // The PC register itself keeps all 32 bits.
    let mut b = TBus::new();
    b.code(0x400, &[0x4EF9, 0xAB00, 0x0500]); // JMP ($AB000500).L
    b.code(0x500, &[0x4E71]);
    let mut c = cpu();
    c.step(&mut b);
    assert_eq!(c.pc, 0xAB00_0500);
    c.step(&mut b);
    assert_eq!(c.pc, 0xAB00_0502);
}

#[test]
fn trace_exception_follows_traced_instruction() {
    let mut b = TBus::new();
    b.code(0x400, &[0x4E71, 0x4E71]);
    b.w32(9 * 4, 0x7000);
    let mut c = cpu();
    c.sr = 0xA700;
    assert_eq!(c.step(&mut b), 4);
    assert_eq!(c.pc, 0x402);
    assert_eq!(c.step(&mut b), 34, "trace exception");
    assert_eq!(c.pc, 0x7000);
    assert_eq!(c.sr, 0x2700);
    assert_eq!(b.r16(c.a[7]), 0xA700);
    assert_eq!(b.r32(c.a[7] + 2), 0x402);
}

#[test]
fn usp_switches_with_s_bit() {
    let mut b = TBus::new();
    // MOVE #$0000,SR (drop to user), then MOVE.L A7,D0
    b.code(0x400, &[0x46FC, 0x0000, 0x200F]);
    let mut c = cpu();
    c.step(&mut b);
    assert_eq!(c.sr, 0);
    assert_eq!(c.a[7], 0x3000);
    assert_eq!(c.other_sp, 0x1000);
    c.step(&mut b);
    assert_eq!(c.d[0], 0x3000);
    assert_eq!(c.usp(), 0x3000);
    assert_eq!(c.ssp(), 0x1000);
}

/// Rough throughput check: `cargo test --release -p aruan-m68k -- --ignored --nocapture`.
#[test]
#[ignore]
fn throughput() {
    let mut b = TBus::new();
    // loop: MOVE.L (A0)+,(A1)+ ; ADD.L D1,D2 ; MULU D3,D4 ; DBF D0,loop ; BRA start
    b.code(
        0x400,
        &[
            0x203C, 0x0000, 0xFFFF, 0x41F8, 0x2000, 0x43F8, 0x4000, 0x22D8, 0xD481, 0xC8C3, 0x51C8,
            0xFFF8, 0x60E8,
        ],
    );
    let mut c = cpu();
    let t = std::time::Instant::now();
    let (mut n, mut cyc) = (0u64, 0u64);
    while t.elapsed().as_millis() < 1000 {
        for _ in 0..100_000 {
            cyc += c.step(&mut b) as u64;
            n += 1;
        }
    }
    let s = t.elapsed().as_secs_f64();
    println!(
        "{:.1} M instr/s, {:.1} emulated MHz",
        n as f64 / s / 1e6,
        cyc as f64 / s / 1e6
    );
}

/// A bus that records `access_at` offsets and can refuse TAS write-back.
struct HookBus {
    inner: TBus,
    at: Vec<u32>,
    tas_wb: bool,
}

impl Bus for HookBus {
    fn read8(&mut self, addr: u32) -> u8 {
        self.inner.read8(addr)
    }
    fn read16(&mut self, addr: u32) -> u16 {
        self.inner.read16(addr)
    }
    fn write8(&mut self, addr: u32, val: u8) {
        self.inner.write8(addr, val)
    }
    fn write16(&mut self, addr: u32, val: u16) {
        self.inner.write16(addr, val)
    }
    fn access_at(&mut self, cycles: u32) {
        self.at.push(cycles);
    }
    fn tas_writes_back(&mut self) -> bool {
        self.tas_wb
    }
}

#[test]
fn access_at_reports_the_offset_of_each_data_access() {
    let mut b = HookBus { inner: TBus::new(), at: Vec::new(), tas_wb: true };
    // MOVE.W (A0),(A1): opcode fetch, read, write.
    b.inner.code(0x400, &[0x3290]);
    b.inner.w16(0x2000, 0xBEEF);
    let mut c = cpu();
    c.a[0] = 0x2000;
    c.a[1] = 0x2100;
    let cyc = c.step(&mut b);
    assert_eq!(cyc, 12);
    assert_eq!(b.at, vec![4, 8], "read after the opcode word, write after the read");
    assert_eq!(b.inner.r16(0x2100), 0xBEEF);
    // Fetches alone report nothing.
    b.at.clear();
    b.inner.code(0x402, &[0x4E71]); // NOP
    c.step(&mut b);
    assert!(b.at.is_empty());
}

#[test]
fn tas_without_write_back_sets_flags_and_keeps_memory() {
    for wb in [true, false] {
        let mut b = HookBus { inner: TBus::new(), at: Vec::new(), tas_wb: wb };
        b.inner.code(0x400, &[0x4AD0]); // TAS (A0)
        b.inner.mem[0x2000] = 0x00;
        let mut c = cpu();
        c.a[0] = 0x2000;
        let cyc = c.step(&mut b);
        assert_eq!(cyc, 14, "same timing either way");
        assert_ne!(c.sr & ZF, 0, "Z from the value read");
        assert_eq!(b.inner.mem[0x2000], if wb { 0x80 } else { 0x00 });
    }
    // A data register operand is always written.
    let mut b = HookBus { inner: TBus::new(), at: Vec::new(), tas_wb: false };
    b.inner.code(0x400, &[0x4AC0]); // TAS D0
    let mut c = cpu();
    c.d[0] = 0x12;
    c.step(&mut b);
    assert_eq!(c.d[0], 0x92);
}
