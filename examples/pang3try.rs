//! Try a low-byte substitution on Pang! 3's second program half:
//! pang3try <zip> <sinv.bin> <frames> <every> <prefix>
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let sinv = std::fs::read(&a[2]).unwrap();
    for i in (0x80001..0x100000).step_by(2) {
        roms.program[i] = sinv[roms.program[i] as usize];
    }
    let mut m = aruancpsx::cps1::Cps1::new(roms);
    let frames: u32 = a[3].parse().unwrap();
    let every: u32 = a[4].parse().unwrap();
    for f in 1..=frames {
        let mut i = aruancpsx::cps1::Inputs::default();
        if (900..906).contains(&f) { i.system = 1; }
        if (1000..1006).contains(&f) { i.system = 0x10; }
        m.set_inputs(i);
        m.run_frame();
        if f % every == 0 {
            let px = m.framebuffer();
            let file = std::fs::File::create(format!("{}_{f:05}.png", a[5])).unwrap();
            let mut e = png::Encoder::new(std::io::BufWriter::new(file), 384, 224);
            e.set_color(png::ColorType::Rgb);
            let mut w = e.write_header().unwrap();
            w.write_image_data(&px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect::<Vec<_>>()).unwrap();
        }
    }
    std::fs::write(format!("{}_report.txt", a[5]), m.debug_report()).unwrap();
    for (name, show) in [("sprites", 1u8), ("scroll1", 2), ("scroll2", 4), ("scroll3", 8)] {
        let px = m.render_layers(show);
        let file = std::fs::File::create(format!("{}_{name}.png", a[5])).unwrap();
        let mut e = png::Encoder::new(std::io::BufWriter::new(file), 384, 224);
        e.set_color(png::ColorType::Rgb);
        let mut w = e.write_header().unwrap();
        w.write_image_data(&px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect::<Vec<_>>()).unwrap();
    }
    let mut c: Vec<u32> = m.framebuffer().to_vec();
    c.sort_unstable();
    c.dedup();
    println!("{} colours {} pc {:06x}", a[2], c.len(), m.cpu.pc);
}
