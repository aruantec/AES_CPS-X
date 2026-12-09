//! Runs of >=3 consecutive `MOVE.W <ea>,$8001xx` writes: `cpsbseq <zip>`.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let r = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let p = &r.program;
    let w = |o: usize| p.get(o..o + 2).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]));
    // Length of the source extension for a MOVE.W src,abs.l.
    let src_ext = |op: u16| -> Option<usize> {
        let (mode, reg) = ((op >> 3) & 7, op & 7);
        Some(match (mode, reg) { (0..=4, _) => 0, (5, _) | (6, _) => 2, (7, 0) => 2, (7, 1) => 4, (7, 2) | (7, 3) => 2, (7, 4) => 2, _ => return None })
    };
    let mut o = 0;
    let mut seen = std::collections::BTreeSet::new();
    while o + 8 < p.len() {
        let mut q = o;
        let mut run = Vec::new();
        loop {
            let op = w(q);
            if op & 0xFFC0 != 0x33C0 { break; }
            let Some(ext) = src_ext(op) else { break };
            let at = q + 2 + ext;
            if w(at) != 0x0080 || !(0x140..0x180).contains(&w(at + 2)) { break; }
            let src = if ext == 2 { format!("{:04x}", w(q + 2)) } else if ext == 4 { format!("{:04x}{:04x}", w(q + 2), w(q + 4)) } else { String::new() };
            run.push(format!("{:02x}<-[{:04x} {src}]", (w(at + 2) - 0x140) / 2, op));
            q = at + 4;
        }
        if run.len() >= 3 && seen.insert(run.join(" ")) {
            println!("{o:06x}: {}", run.join(" "));
        }
        o += 2;
    }
}
