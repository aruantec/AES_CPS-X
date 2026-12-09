//! For each layer-enable bit and scroll layer: frames where the bit is
//! on while the layer shows nothing, over a run: `enprobe <zip> <frames>`.
use aruancpsx::cps1::Cps1;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps1::new(roms);
    let mut on = [0u32; 6];
    let mut empty_when_on = [[0u32; 4]; 6];
    let mut on_and_shows = [[0u32; 4]; 6];
    for f in 0..a[2].parse::<u32>().unwrap() {
        let system = if (900..906).contains(&f) { 0x01 } else if (960..966).contains(&f) { 0x10 } else { 0 };
        m.set_inputs(aruancpsx::cps1::Inputs { system, ..Default::default() });
        m.run_frame();
        if f % 10 != 0 {
            continue;
        }
        let b = &m.bus.video.b;
        let Some(r) = b.map.layer_ctrl else { continue };
        let en = b.regs[r] & 0x3E;
        let bg = m.render_layers(0);
        let shows: Vec<bool> = (1..=3).map(|l| m.render_layers(1 << l).iter().zip(&bg).filter(|(x, y)| x != y).count() > 64).collect();
        for bit in 1..6 {
            if en >> bit & 1 != 0 {
                on[bit] += 1;
                for l in 1..=3 {
                    if shows[l - 1] { on_and_shows[bit][l] += 1 } else { empty_when_on[bit][l] += 1 }
                }
            }
        }
    }
    for bit in 1..6 {
        if on[bit] > 0 {
            println!("bit {:02x} on {:4}: empty s1 {:4} s2 {:4} s3 {:4}", 1 << bit, on[bit], empty_when_on[bit][1], empty_when_on[bit][2], empty_when_on[bit][3]);
        }
    }
}
