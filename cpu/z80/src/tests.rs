use super::*;

struct Ram {
    mem: Vec<u8>,
    vector: u8,
    outs: Vec<(u16, u8)>,
}

impl Ram {
    fn new(prog: &[(u16, &[u8])]) -> Self {
        let mut mem = vec![0u8; 0x10000];
        for &(at, bytes) in prog {
            mem[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
        }
        Ram { mem, vector: 0xFF, outs: Vec::new() }
    }
}

impl Bus for Ram {
    fn read(&mut self, addr: u16) -> u8 {
        self.mem[addr as usize]
    }
    fn write(&mut self, addr: u16, val: u8) {
        self.mem[addr as usize] = val;
    }
    fn port_in(&mut self, _port: u16) -> u8 {
        0xFF
    }
    fn port_out(&mut self, port: u16, val: u8) {
        self.outs.push((port, val));
    }
    fn int_vector(&mut self) -> u8 {
        self.vector
    }
}

#[test]
fn im1_accept_after_ei_delay() {
    // EI ; NOP ; NOP  with IRQ held: accepted after the NOP following EI.
    let mut bus = Ram::new(&[(0x0000, &[0xFB, 0x00, 0x00])]);
    let mut cpu = Z80::new();
    cpu.sp = 0x8000;
    cpu.im = 1;
    cpu.set_irq(true);
    assert_eq!(cpu.step(&mut bus), 4); // EI
    assert_eq!(cpu.pc, 1);
    assert_eq!(cpu.step(&mut bus), 4); // NOP (interrupt blocked)
    assert_eq!(cpu.pc, 2);
    assert_eq!(cpu.step(&mut bus), 13); // acceptance
    assert_eq!(cpu.pc, 0x38);
    assert_eq!(bus.mem[0x7FFE], 0x02);
    assert_eq!(bus.mem[0x7FFF], 0x00);
    assert!(!cpu.iff1 && !cpu.iff2);
}

#[test]
fn im2_reads_vector_table() {
    let mut bus = Ram::new(&[(0x0000, &[0x00]), (0x40F0, &[0x34, 0x12])]);
    bus.vector = 0xF0;
    let mut cpu = Z80::new();
    cpu.sp = 0x8000;
    cpu.im = 2;
    cpu.i = 0x40;
    cpu.iff1 = true;
    cpu.iff2 = true;
    cpu.set_irq(true);
    assert_eq!(cpu.step(&mut bus), 19);
    assert_eq!(cpu.pc, 0x1234);
    assert_eq!(cpu.wz, 0x1234);
}

#[test]
fn im0_rst_from_bus() {
    let mut bus = Ram::new(&[]);
    bus.vector = 0xD7; // RST 10h
    let mut cpu = Z80::new();
    cpu.sp = 0x8000;
    cpu.iff1 = true;
    cpu.set_irq(true);
    assert_eq!(cpu.step(&mut bus), 13);
    assert_eq!(cpu.pc, 0x10);
}

#[test]
fn halt_waits_then_interrupt_resumes_after_halt() {
    let mut bus = Ram::new(&[(0x0000, &[0x76, 0x00])]);
    let mut cpu = Z80::new();
    cpu.sp = 0x8000;
    cpu.im = 1;
    cpu.iff1 = true;
    assert_eq!(cpu.step(&mut bus), 4);
    assert!(cpu.halted);
    let r0 = cpu.r;
    for _ in 0..5 {
        assert_eq!(cpu.step(&mut bus), 4);
    }
    assert_eq!(cpu.pc, 1);
    assert_eq!(cpu.r, r0 + 5);
    cpu.set_irq(true);
    assert_eq!(cpu.step(&mut bus), 13);
    assert!(!cpu.halted);
    // Return address is the instruction after HALT.
    assert_eq!(bus.mem[0x7FFE], 0x01);
}

#[test]
fn nmi_ignores_iff_and_keeps_iff2() {
    let mut bus = Ram::new(&[(0x0000, &[0x00])]);
    let mut cpu = Z80::new();
    cpu.sp = 0x8000;
    cpu.iff1 = true;
    cpu.iff2 = true;
    cpu.nmi();
    assert_eq!(cpu.step(&mut bus), 11);
    assert_eq!(cpu.pc, 0x66);
    assert!(!cpu.iff1);
    assert!(cpu.iff2);
    // RETN restores IFF1 from IFF2.
    bus.mem[0x66] = 0xED;
    bus.mem[0x67] = 0x45;
    assert_eq!(cpu.step(&mut bus), 14);
    assert_eq!(cpu.pc, 0);
    assert!(cpu.iff1);
}

#[test]
fn irq_ignored_while_disabled() {
    let mut bus = Ram::new(&[(0x0000, &[0x00, 0x00])]);
    let mut cpu = Z80::new();
    cpu.set_irq(true);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.pc, 1);
}

#[test]
fn r_register_keeps_bit7() {
    let mut bus = Ram::new(&[]);
    let mut cpu = Z80::new();
    cpu.r = 0xFF;
    cpu.step(&mut bus);
    assert_eq!(cpu.r, 0x80);
}

#[test]
fn prefix_chain_last_wins() {
    // DD FD 21 34 12 : LD IY,1234h, 4+4+10 T.
    let mut bus = Ram::new(&[(0x0000, &[0xDD, 0xFD, 0x21, 0x34, 0x12])]);
    let mut cpu = Z80::new();
    assert_eq!(cpu.step(&mut bus), 18);
    assert_eq!(cpu.iy, 0x1234);
    assert_eq!(cpu.ix, 0);
    assert_eq!(cpu.r, 3);
}

#[test]
fn ldir_repeats_with_21_then_16() {
    // LD BC,3 ; LDIR from 0x100 to 0x200
    let mut bus = Ram::new(&[(0x0000, &[0xED, 0xB0]), (0x0100, &[1, 2, 3])]);
    let mut cpu = Z80::new();
    cpu.set_hl(0x100);
    cpu.set_de(0x200);
    cpu.set_bc(3);
    assert_eq!(cpu.step(&mut bus), 21);
    assert_eq!(cpu.step(&mut bus), 21);
    assert_eq!(cpu.step(&mut bus), 16);
    assert_eq!(&bus.mem[0x200..0x203], &[1, 2, 3]);
    assert_eq!(cpu.pc, 2);
}
