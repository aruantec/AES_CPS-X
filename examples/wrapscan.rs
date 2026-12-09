//! Count sprite blocks whose rows cross y 511 into the visible area
//! (vertical wrap) over a run: `wrapscan <zip> <frames>`.
use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps1::new(roms);
    let (mut frames_hit, mut blocks, mut examples) = (0, 0, Vec::new());
    for f in 0..a[2].parse::<u32>().unwrap() {
        let system = if (900..906).contains(&f) { 0x01 } else if (960..966).contains(&f) { 0x10 } else { 0 };
        let p1 = if f > 1000 && (f / 40) % 3 == 0 { 0x10 | if (f / 120) % 2 == 0 { 0x01 } else { 0x02 } } else { 0 };
        m.set_inputs(aruancpsx::cps1::Inputs { system, p1, ..Default::default() });
        m.run_frame();
        let l = &m.bus.video.obj_latch;
        let mut hit = false;
        for e in l.chunks(4).take_while(|e| e[3] & 0xFF00 != 0xFF00) {
            let (y, attr) = (e[1] as i32 & 0x1FF, e[3]);
            let ny = ((attr >> 12) & 0xF) as i32 + 1;
            for j in 0..ny {
                let top = y + 16 * j;
                // rows of this block past 511 that wrap into lines 16..239
                if top + 15 >= 512 && (top + 15) - 512 >= 16 {
                    blocks += 1;
                    hit = true;
                    if examples.len() < 3 {
                        examples.push(format!("f{f} y {y} code {:04x} attr {attr:04x}", e[2]));
                    }
                }
            }
        }
        frames_hit += hit as u32;
    }
    println!("frames {frames_hit} blocks {blocks} {:?}", examples);
}
