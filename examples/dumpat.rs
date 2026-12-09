//! Scripted run (coin at <coin>, start +100/+300, walk right, mash b1)
//! then an F9-style dump at frame N: dumpat <zip> <N> <coin> <outdir>
use aruancpsx::cps1::{Cps1, Inputs};
fn png(path: &str, px: &[u32]) {
    let f = std::fs::File::create(path).unwrap();
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), 384, 224);
    e.set_color(png::ColorType::Rgb);
    let mut w = e.write_header().unwrap();
    w.write_image_data(&px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect::<Vec<_>>()).unwrap();
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    if roms.is_qsound() { roms.kabuki = aruancpsx::kabuki::recover(&roms.z80); }
    let n: u64 = a[2].parse().unwrap();
    let coin: u64 = a[3].parse().unwrap();
    let dir = &a[4];
    std::fs::create_dir_all(dir).unwrap();
    let mut m = Cps1::new(roms);
    for f in 0..n {
        let mut i = Inputs::default();
        if (coin..coin + 6).contains(&f) { i.system = 1; }
        if (coin + 100..coin + 106).contains(&f) || (coin + 300..coin + 306).contains(&f) { i.system = 0x10; }
        if f > coin + 400 { i.p1 = if (f / 120) % 3 == 2 { 2 } else { 1 }; if f % 20 < 4 { i.p1 |= 0x10; } }
        m.set_inputs(i);
        m.run_frame();
    }
    std::fs::write(format!("{dir}/core.state"), m.save_state()).unwrap();
    png(&format!("{dir}/frame.png"), m.framebuffer());
    for (name, show) in [("sprites", 1u8), ("scroll1", 2), ("scroll2", 4), ("scroll3", 8)] {
        png(&format!("{dir}/{name}.png"), &m.render_layers(show));
    }
    std::fs::write(format!("{dir}/report.txt"), m.debug_report()).unwrap();
}
