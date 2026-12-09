//! First frame where a scroll2 route is learned, with a screenshot of
//! that frame and scroll2 alone: `learnat <set.zip> <frames> <out-prefix> [stop-at]` — with `stop-at`
//! (a substring of the learned routes) it also renders scroll2 with
//! static routing at that frame and stops.
use aruancpsx::cps1::{video, Cps1};
use std::io::BufWriter;

fn save_png(path: &str, px: &[u32]) {
    let f = std::fs::File::create(path).unwrap();
    let mut e = png::Encoder::new(BufWriter::new(f), video::WIDTH as u32, video::HEIGHT as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let mut w = e.write_header().unwrap();
    let data: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    w.write_image_data(&data).unwrap();
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let frames: u64 = a[2].parse().unwrap();
    let mut m = Cps1::new(roms);
    let mut last = String::new();
    for f in 1..=frames {
        m.run_frame();
        let r = m.bus.video.route_votes_report();
        let learned: String = r.lines().map(|l| l.split(" (").next().unwrap_or("")).collect::<Vec<_>>().join("; ");
        if learned != last {
            println!("frame {f}: {r}");
            save_png(&format!("{}_{f:05}.png", a[3]), m.framebuffer());
            save_png(&format!("{}_{f:05}_s2.png", a[3]), &m.render_layers(4));
            last = learned.clone();
            if a.get(4).is_some_and(|p| learned.contains(p.as_str())) {
                m.bus.video.forget_routes();
                save_png(&format!("{}_{f:05}_s2static.png", a[3]), &m.render_layers(4));
                return;
            }
        }
    }
}
