//! Which VRAM pages of a saved state look like sprite tables (entries
//! up to the 0xFF00 end marker): `objscan <zip> <state file>`.
use aruancpsx::cps1::Cps1;

fn main() {
    let a: Vec<String> = std::env::args().collect();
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
    println!("obj base reg {:04x}", m.bus.video.a[0]);
    let vram = &m.bus.vram;
    for page in (0..vram.len()).step_by(0x400) {
        let e = &vram[page..page + 0x400];
        let nz = e.iter().filter(|&&w| w != 0).count();
        let end = e.chunks(4).position(|c| c[3] & 0xFF00 == 0xFF00);
        if nz > 0 {
            println!("{:06x}: nonzero {nz:4} end {:?} first {:04x?}", 0x900000 + page * 2, end, &e[..8]);
        }
    }
}
