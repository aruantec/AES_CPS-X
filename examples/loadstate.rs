//! Load an AES savestate (AESSTATE container or a raw core state) and
//! render: loadstate <zip> <state file> <frames> <out prefix> [--hide N]
//! Writes <prefix>_thumb.png (the embedded screenshot), <prefix>_0.png
//! (right after the load) and <prefix>_<frames>.png.
use aruancpsx::cps1::{video, Cps1};
use std::io::BufWriter;

fn save_png(path: &str, px: &[u32]) {
    let f = std::fs::File::create(path).unwrap();
    let mut e = png::Encoder::new(BufWriter::new(f), video::WIDTH as u32, video::HEIGHT as u32);
    e.set_color(png::ColorType::Rgb);
    e.set_depth(png::BitDepth::Eight);
    let mut w = e.write_header().unwrap();
    w.write_image_data(&px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect::<Vec<_>>()).unwrap();
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    if roms.is_qsound() {
        roms.kabuki = aruancpsx::kabuki::recover(&roms.z80);
    }
    let bytes = std::fs::read(&a[2]).unwrap();
    let core = if bytes.len() > 16 && &bytes[..8] == b"AESSTATE" {
        let n = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        std::fs::write(format!("{}_thumb.png", a[4]), &bytes[16..16 + n]).unwrap();
        &bytes[16 + n..]
    } else {
        &bytes[..]
    };
    let mut m = Cps1::new(roms);
    if let Some(h) = a.iter().position(|x| x == "--hide") {
        m.bus.video.hide = a[h + 1].parse().unwrap();
    }
    m.load_state(core).unwrap();
    // `--break <hex pc | vN>`: stop recording at that PC (vN = the
    // handler of vector N) and print the 68000 trail before it.
    if let Some(i) = a.iter().position(|x| x == "--break") {
        let b = &a[i + 1];
        let pc = if let Some(v) = b.strip_prefix('v') {
            let v: usize = v.parse().unwrap();
            let p = &m.bus.program;
            u32::from_be_bytes([p[v * 4], p[v * 4 + 1], p[v * 4 + 2], p[v * 4 + 3]])
        } else {
            u32::from_str_radix(b, 16).unwrap()
        };
        m.break_at = Some(pc);
    }
    save_png(&format!("{}_0.png", a[4]), m.framebuffer());
    let frames: u32 = a[3].parse().unwrap();
    // `--press start|coin|b1` taps that input at frames 30-35.
    let press = a.iter().position(|x| x == "--press").map(|i| a[i + 1].clone());
    for f in 0..frames {
        let mut i = aruancpsx::cps1::Inputs::default();
        if (30..36).contains(&f) {
            match press.as_deref() {
                Some("start") => i.system = 0x10,
                Some("coin") => i.system = 0x01,
                Some("b1") => i.p1 = 0x10,
                _ => {}
            }
        }
        m.set_inputs(i);
        m.run_frame();
        if let Some((pc, d, ar)) = m.break_hit {
            eprintln!("break at frame +{f}: from pc {pc:06x}
 d {d:08x?}
 a {ar:08x?}
 trail {:06x?}", m.trail);
            break;
        }
    }
    save_png(&format!("{}_{frames}.png", a[4]), m.framebuffer());
    let v = &m.bus.video;
    if a.iter().any(|x| x == "--sprites") {
        for (i, e) in v.obj_latch.chunks(4).enumerate().take_while(|(_, e)| e[3] & 0xFF00 != 0xFF00) {
            eprintln!("obj {i:3}: x {:4} y {:4} code {:04x} attr {:04x} ({}x{} blocks{}{})", e[0] & 0x1FF, e[1] & 0x1FF, e[2], e[3],
                ((e[3] >> 8) & 0xF) + 1, ((e[3] >> 12) & 0xF) + 1, if e[3] & 0x20 != 0 { " fx" } else { "" }, if e[3] & 0x40 != 0 { " fy" } else { "" });
        }
    }
    eprintln!("layer order {:?} cps-b {:04x?}", v.b.layer_order(), &v.b.regs[16..26]);
    eprintln!("cps-a {:04x?}", &v.a[..0x12]);
}
