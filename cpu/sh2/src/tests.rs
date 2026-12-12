use super::*;

/// Flat 64 KiB RAM at 0.
struct Ram(Vec<u8>);

impl Bus for Ram {
    fn read8(&mut self, a: u32) -> u8 {
        self.0[a as usize & 0xFFFF]
    }
    fn read16(&mut self, a: u32) -> u16 {
        let a = a as usize & 0xFFFF;
        u16::from_be_bytes([self.0[a], self.0[a + 1]])
    }
    fn read32(&mut self, a: u32) -> u32 {
        let a = a as usize & 0xFFFF;
        u32::from_be_bytes([self.0[a], self.0[a + 1], self.0[a + 2], self.0[a + 3]])
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.0[a as usize & 0xFFFF] = v;
    }
    fn write16(&mut self, a: u32, v: u16) {
        let a = a as usize & 0xFFFF;
        self.0[a..a + 2].copy_from_slice(&v.to_be_bytes());
    }
    fn write32(&mut self, a: u32, v: u32) {
        let a = a as usize & 0xFFFF;
        self.0[a..a + 4].copy_from_slice(&v.to_be_bytes());
    }
}

/// Program at 0x100; PC there, stack at 0x8000.
fn cpu(code: &[u16]) -> (Sh2, Ram) {
    let mut ram = Ram(vec![0; 0x10000]);
    ram.write32(0, 0x100);
    ram.write32(4, 0x8000);
    for (i, &w) in code.iter().enumerate() {
        ram.write16(0x100 + i as u32 * 2, w);
    }
    let mut c = Sh2::new();
    c.reset(&mut ram);
    (c, ram)
}

fn run(c: &mut Sh2, ram: &mut Ram, steps: usize) {
    for _ in 0..steps {
        c.step(ram);
    }
}

#[test]
fn moves_adds_and_delay_slot() {
    // MOV #5,R0; MOV #7,R1; ADD R0,R1; BRA +2 (to 0x10E); ADD #1,R1 (slot); MOV #9,R2 (skipped); NOP; ADD #1,R1
    let (mut c, mut ram) = cpu(&[0xE005, 0xE107, 0x310C, 0xA001, 0x7101, 0xE209, 0x0009, 0x7101]);
    run(&mut c, &mut ram, 5); // MOV, MOV, ADD, BRA+slot, NOP at the target
    assert_eq!(c.r[1], 13);
    run(&mut c, &mut ram, 1);
    assert_eq!(c.r[1], 14);
    assert_eq!(c.r[2], 0);
    assert_eq!(c.pc, 0x110);
}

#[test]
fn bsr_rts_and_pc_relative_loads() {
    // 0x100 BSR +3 → 0x10C; 0x102 NOP (slot); 0x104 MOV.L @(1,PC),R3 → (0x108&~3)+4 = 0x10C... 
    // Use: 0x100 MOV.L @(0,PC),R3 → reads 0x104; 0x102 BRA +1 → 0x108; 0x104/0x106 = data; slot at 0x104?
    // Keep it simple: MOV.W @(1,PC),R4 at 0x100 reads 0x100+4+2 = 0x106.
    let (mut c, mut ram) = cpu(&[0x9401, 0x0009, 0x0009, 0x8123]);
    run(&mut c, &mut ram, 1);
    assert_eq!(c.r[4], 0xFFFF8123);
    // BSR to a subroutine that sets R5 and returns.
    let (mut c, mut ram) = cpu(&[0xB002, 0x0009, 0xE601, 0x0009, 0x0009, 0xE563, 0x000B, 0x0009]);
    // 0x100 BSR +2 → 0x108 (disp*2 + 4: 0x100+4+4); slot NOP; 0x108 = index 4
    run(&mut c, &mut ram, 1);
    assert_eq!(c.pc, 0x108);
    assert_eq!(c.pr, 0x104);
    run(&mut c, &mut ram, 3); // NOP, MOV #0x63,R5, RTS(+slot)
    assert_eq!(c.r[5], 0x63);
    assert_eq!(c.pc, 0x104);
}

/// 32-by-16-bit unsigned division the way compilers emit it: DIV0U,
/// then DIV1 ×16 with ROTCL feeding the quotient bits.
#[test]
fn div1_divides() {
    for (dividend, divisor) in [(1000u32, 7u32), (65535, 255), (123456, 1000), (5, 9)] {
        // R1 = divisor << 16, R0 = dividend; DIV0U; 16 × (ROTCL R0; DIV1 R1,R0)... use the manual's form:
        // DIV0U; (DIV1 R1,R0) x16 with ROTCL R2 collecting? Simplest: the standard 32/16 form.
        let mut code = vec![0x0019]; // DIV0U
        for _ in 0..16 {
            code.push(0x3014); // DIV1 R1,R0
        }
        code.push(0x4024); // ROTCL R0
        code.push(0x600D); // EXTU.W R0,R0
        let (mut c, mut ram) = cpu(&code);
        c.r[0] = dividend;
        c.r[1] = divisor << 16;
        run(&mut c, &mut ram, code.len());
        assert_eq!(c.r[0], dividend / divisor, "{dividend}/{divisor}");
    }
}

#[test]
fn interrupt_pushes_and_rte_returns() {
    // VBR table: vector 64+6 (level 12 autovector) → 0x200 handler: MOV #1,R7; RTE; NOP
    let (mut c, mut ram) = cpu(&[0x0009, 0x0009, 0x0009]);
    ram.write32((64 + 6) * 4, 0x200);
    ram.write16(0x200, 0xE701);
    ram.write16(0x202, 0x002B);
    ram.write16(0x204, 0x0009);
    c.sr = 0; // unmask
    c.set_irq(12, None);
    c.step(&mut ram); // take it
    assert_eq!(c.pc, 0x200);
    assert_eq!((c.sr >> 4) & 0xF, 12);
    c.set_irq(0, None);
    run(&mut c, &mut ram, 2);
    assert_eq!(c.r[7], 1);
    assert_eq!(c.pc, 0x100);
    assert_eq!((c.sr >> 4) & 0xF, 0);
}

/// A PC-relative load in a delay slot counts from the branch
/// destination (the PC has changed when the slot runs). After Burner's
/// 32X code loads its palette-update masks this way.
#[test]
fn delay_slot_pc_relative_uses_the_destination() {
    // 0x100 BRA +6 (-> 0x110); slot MOV.W @(2,PC),R1 reads 0x110+4+4 = 0x118.
    let (mut c, mut ram) = cpu(&[0xA006, 0x9102]);
    ram.write16(0x108, 0x1111); // what the slot's own address would give
    ram.write16(0x118, 0x0A00);
    ram.write16(0x110, 0x0009);
    run(&mut c, &mut ram, 1);
    assert_eq!(c.pc, 0x110);
    assert_eq!(c.r[1], 0x0A00);
}
