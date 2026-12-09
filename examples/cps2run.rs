//! Boot a CPS-2 set headless: `cps2run <zip> <frames> <every> <out-prefix>`
//! — PNGs every `every` frames, then the unmapped-access log.
use aruancpsx::cps1::video;
use aruancpsx::cps2::Cps2;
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
    let roms = aruancpsx::cps2rom::load_cps2(std::path::Path::new(&a[1])).unwrap();
    let mut m = Cps2::new(roms);
    // `--state <file>`: start from an AES savestate (AESSTATE container)
    // or a raw core state (F9 dump `core.state`).
    if let Some(i) = a.iter().position(|x| x == "--state") {
        let bytes = std::fs::read(&a[i + 1]).unwrap();
        let core = if bytes.len() > 16 && &bytes[..8] == b"AESSTATE" {
            let n = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
            bytes[16 + n..].to_vec()
        } else {
            bytes
        };
        m.load_state(&core).unwrap();
    }
    let frames: u64 = a[2].parse().unwrap();
    let every: u64 = a[3].parse().unwrap();
    // `--sys <frame> <hex>`: drive 0x804020 to <hex> for 6 frames there.
    let sys: Vec<(u64, u16)> = a.iter().enumerate().filter(|(_, x)| *x == "--sys").map(|(i, _)| (a[i + 1].parse::<u64>().unwrap(), u16::from_str_radix(&a[i + 2], 16).unwrap())).collect();
    // `--find <hex pc>`: trace from boot; at the first frame that executes
    // that PC, print the 24 PCs before it and stop.
    if let Some(i) = a.iter().position(|x| x == "--find") {
        let target = u32::from_str_radix(&a[i + 1], 16).unwrap();
        for f in 1..=frames {
            m.trace = Some(Vec::new());
            m.run_frame();
            let t = m.trace.take().unwrap();
            if let Some(k) = t.iter().position(|&pc| pc == target) {
                println!("frame {f}: {target:06x} after {:06x?}", &t[k.saturating_sub(24)..k]);
                return;
            }
        }
        println!("not reached");
        return;
    }
    for f in 1..=frames {
        m.bus.sys_override = sys.iter().find(|(at, _)| (*at..*at + 6).contains(&f)).map(|(_, v)| *v);
        m.run_frame();
        if f % every == 0 {
            save_png(&format!("{}_{f:05}.png", a[4]), m.framebuffer());
            if a.iter().any(|x| x == "--layers") {
                for (n, show) in [("spr", 1u8), ("s1", 2), ("s2", 4), ("s3", 8)] {
                    save_png(&format!("{}_{f:05}_{n}.png", a[4]), &m.render_layers(show));
                }
            }
        }
    }
    // `--trace`: one more frame with PC histogram (top 20 PCs by 256-byte page)
    if a.iter().any(|x| x == "--trace") {
        m.trace = Some(Vec::new());
        m.run_frame();
        let t = m.trace.take().unwrap();
        let mut h = std::collections::BTreeMap::new();
        for pc in &t {
            *h.entry(pc & !0xF).or_insert(0u32) += 1;
        }
        let mut v: Vec<_> = h.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        println!("trace {} instructions: {:x?}", t.len(), &v[..v.len().min(20)]);
        // PCs leading into exception handlers (vector table targets < 0x200)
        for (k, w) in t.windows(2).enumerate() {
            if w[1] < 0x200 && w[0] >= 0x200 {
                println!("into {:06x} after {:06x?}", w[1], &t[k.saturating_sub(6)..=k]);
            }
        }
    }
    {
        let v = &m.bus.video;
        let g = m.gfx().len().div_ceil(0x200000);
        for layer in 0..4u8 {
            let r: Vec<String> = (0..g.min(16)).map(|k| format!("{k}->{:x?}", v.tile_addr(k * 0x200000, layer).map(|a| a >> 21))).collect();
            println!("layer {layer} routes: {}", r.join(" "));
        }
        print!("{}", v.route_votes_report());
    }
    if a.iter().any(|x| x == "--reglog") {
        m.bus.reg_log = Some(Vec::new());
        m.run_frame();
        for (line, addr, v) in m.bus.reg_log.take().unwrap() {
            if !(0x800100..0x800108).contains(&addr) {
                println!("line {line:3}: {addr:06x} = {v:04x}");
            }
        }
    }
    if a.iter().any(|x| x == "--pal") {
        let p = &m.bus.video.palette;
        for page in 0..6 {
            let last: Vec<String> = (0..32).map(|k| format!("{:06x}", p[page * 512 + 480 + k])).collect();
            println!("page {page} entries 480..511: {}", last.join(" "));
        }
    }
    println!("pc {:06x} sr {:04x} z80 pc {:04x}", m.cpu.pc, m.cpu.sr, m.z80.pc);
    println!("cps-a {:04x?}", &m.bus.video.a[..0x12]);
    println!("cps-b {:04x?}", &m.bus.video.b.regs);
    println!("oregs {:04x?}", m.bus.oregs);
    if a.iter().any(|x| x == "--objsum") {
        let l = m.bus.video.cps2_objs.clone().unwrap_or_default();
        let mut run: Option<(usize, u16, usize)> = None;
        let flush = |r: Option<(usize, u16, usize)>| if let Some((s, p, n)) = r { println!("  entries {s}..{}: prio {p}", s + n) };
        for (i, e) in l.iter().enumerate() {
            let p = e[0] >> 13;
            match run.as_mut() {
                Some(r) if r.1 == p => r.2 += 1,
                _ => { flush(run.take()); run = Some((i, p, 1)); }
            }
        }
        flush(run);
        for (i, e) in l.iter().enumerate().filter(|(i, _)| i % 8 == 0) {
            println!("  {i:3}: x {:3} y {:3} code {:05x} attr {:04x} prio {}", (e[0] & 0x3FF) as i32 - 64, (e[1] & 0x3FF) as i32 - 16, e[2] as u32 | ((e[1] as u32 >> 13) & 1) << 16, e[3], e[0] >> 13);
        }
    }
    if a.iter().any(|x| x == "--obj") {
        for b in 0..2 {
            let o = &m.bus.objram[b];
            let n = o.chunks(4).position(|e| e[1] & 0x8000 != 0 || e[3] & 0xFF00 == 0xFF00).unwrap_or(1024);
            println!("objram bank {b}: {n} entries before a marker; first 24:");
            for (i, e) in o.chunks(4).take(24).enumerate() {
                println!("  {i:3}: {:04x} {:04x} {:04x} {:04x}", e[0], e[1], e[2], e[3]);
            }
        }
    }
    if a.iter().any(|x| x == "--objwrites") {
        m.bus.watch = Some((0x700000, 0x720000));
        m.bus.watch_hits.clear();
        m.run_frame();
        let mut h = std::collections::BTreeMap::new();
        for w in &m.bus.watch_hits {
            *h.entry(w.1 & !0xFFF).or_insert(0u32) += 1;
        }
        println!("object writes by 4K page: {:x?} (bank {})", h, m.bus.obj_bank);
        let o = &m.bus.objram[m.bus.obj_bank];
        for (i, e) in o.chunks(4).enumerate().skip(100).take(8) {
            println!("  {i:3}: {:04x} {:04x} {:04x} {:04x}", e[0], e[1], e[2], e[3]);
        }
    }
    for (a, u) in &m.bus.unmapped {
        println!("{a:06x}: pc {:06x} r {} w {} last {:04x}", u.pc, u.reads, u.writes, u.last_write);
    }
}
