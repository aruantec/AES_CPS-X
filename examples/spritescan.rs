//! Over a scripted play session, count sprite codes whose routed fetch
//! lands in non-sprite art: spritescan <zip> <frames>
use aruancpsx::cps1::{Cps1, Inputs};
use aruancpsx::rom::GfxKind as K;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    if roms.is_qsound() { roms.kabuki = aruancpsx::kabuki::recover(&roms.z80); }
    let kinds = aruancpsx::rom::classify_gfx(&roms.gfx);
    let mut m = Cps1::new(roms);
    let mut bad = std::collections::BTreeMap::new();
    for f in 0..a[2].parse::<u32>().unwrap() {
        let mut i = Inputs::default();
        if (900..906).contains(&f) { i.system = 1; }
        if (1000..1006).contains(&f) || (1200..1206).contains(&f) { i.system = 0x10; }
        if f > 1300 { i.p1 = if (f / 120) % 3 == 2 { 2 } else { 1 }; if f % 20 < 4 { i.p1 |= 0x10; } }
        m.set_inputs(i);
        m.run_frame();
        if f % 10 != 0 { continue; }
        let l = &m.bus.video.obj_latch;
        for e in l.chunks(4).take_while(|e| e[3] & 0xFF00 != 0xFF00).filter(|e| e[2] != 0) {
            let nx = ((e[3] >> 8) & 0xF) as usize + 1;
            let ny = ((e[3] >> 12) & 0xF) as usize + 1;
            for j in 0..ny { for i in 0..nx {
                let code = e[2] as usize;
                let t = (code & !0xF) + ((code + i) & 0xF) + 0x10 * j;
                let Some(ad) = m.bus.video.tile_addr(t * 128, 0) else { continue };
                let k = kinds[ad / aruancpsx::rom::GFX_REGION];
                if !matches!(k, K::Sprite16 | K::Tile16 | K::Unknown) {
                    *bad.entry((t >> 8, format!("{k:?}"), ad >> 16)).or_insert(0u32) += 1;
                }
            }}
        }
    }
    for ((hi, k, r), n) in bad { println!("tiles {hi:03x}xx -> region {r:02x} {k}: {n}"); }
}
