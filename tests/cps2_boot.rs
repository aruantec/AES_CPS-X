//! CPS-2 regressions against real romsets. Skips (passes with a note)
//! when the sets are absent; `CPS2_ROMS` names the folder.

use aruancpsx::cps2::{Cps2, Inputs};
use std::path::PathBuf;

fn set(name: &str) -> Option<PathBuf> {
    // The romset folder comes from the environment (locally set in
    // the uncommitted `.cargo/config.toml`); unset = skip.
    let Ok(dir) = std::env::var("CPS2_ROMS") else {
        eprintln!("skipping: CPS2_ROMS not set");
        return None;
    };
    let p = PathBuf::from(dir).join(format!("{name}.zip"));
    if p.is_file() {
        Some(p)
    } else {
        eprintln!("skipping: {} not found", p.display());
        None
    }
}

fn boot(name: &str, frames: u32) -> Option<Cps2> {
    let roms = aruancpsx::cps2rom::load_cps2(&set(name)?).expect("assembles");
    let mut m = Cps2::new(roms);
    for _ in 0..frames {
        m.run_frame();
    }
    Some(m)
}

fn colours(px: &[u32]) -> usize {
    let mut c = px.to_vec();
    c.sort_unstable();
    c.dedup();
    c.len()
}

/// The key file decodes to the cipher key; deciphered, the program's
/// encrypted range is full of RTS words (it had 0 before) and the reset
/// vectors — fetched through the instruction path — are valid.
#[test]
fn sfa_program_deciphers() {
    let Some(p) = set("sfa") else { return };
    let r = aruancpsx::cps2rom::load_cps2(&p).unwrap();
    assert_eq!(r.key.master, [0x0f89_5d6e, 0xc427_3a1b]);
    assert_eq!((r.key.lower, r.key.upper), (0, 0x100000));
    let rts = |d: &[u8]| d[..0x100000].chunks_exact(2).filter(|w| w == &[0x4E, 0x75]).count();
    assert_eq!(rts(&r.program), 0);
    assert!(rts(&r.opcodes) > 2000, "{}", rts(&r.opcodes));
    assert_eq!(&r.opcodes[..8], &[0x00, 0xFF, 0x80, 0x00, 0x00, 0x00, 0x09, 0x88]);
}

/// SFA reaches its attract fight: scroll layers, palette, and CPS-2
/// objects (from the displayed bank) all drawn; PC-relative tables are
/// read through the deciphered view (they were garbage as data and the
/// boot text writer took an address error).
#[test]
fn sfa_reaches_attract_with_sprites() {
    let Some(m) = boot("sfa", 1500) else { return };
    let objs = m.bus.video.cps2_objs.as_ref().map_or(0, |o| o.len());
    assert!(objs > 50, "only {objs} objects");
    assert!(colours(m.framebuffer()) > 100, "{} colours", colours(m.framebuffer()));
    assert!(colours(&m.render_layers(1)) > 50);
}

/// Coins and starts on the system port (bit 12 coin 1, bit 8 start 1,
/// found by pulsing each bit): a coin and a start leave attract mode,
/// so the picture departs from an untouched run's.
#[test]
fn sfa_coin_and_start() {
    let (Some(mut m), Some(mut idle)) = (boot("sfa", 1000), boot("sfa", 1000)) else { return };
    for f in 0..200 {
        let system = if f < 6 { 0x01 } else if (100..106).contains(&f) { 0x10 } else { 0 };
        m.set_inputs(Inputs { system, ..Default::default() });
        m.run_frame();
        idle.run_frame();
    }
    assert_ne!(m.framebuffer(), idle.framebuffer());
}

/// Scroll tile addresses have bit 23 forced on (not offset by 8 MiB):
/// HSF2's scroll3 codes × 512 already reach 11 MiB of its 32 MiB and
/// must stay there (added, they landed in sprite art — the striped
/// "HYPER" title).
#[test]
fn hsf2_scroll_tiles_stay_in_the_upper_half() {
    let Some(m) = boot("hsf2", 2400) else { return };
    assert_eq!(m.bus.video.tile_addr(0x5600 * 512, 3), Some(0xAC0000));
    assert_eq!(m.bus.video.tile_addr(0x700 * 512, 3), Some(0x8E0000));
}

/// The Z80 is held in reset until the 68000 sets bit 3 of 0x804040:
/// 1944 polls for the Z80's ready byte (0x77 at shared 0xCFFF, written
/// right after reset) — run from power-on the 68000's RAM test wiped it
/// and 1944 hung on a black screen.
#[test]
fn n1944_waits_for_the_sound_cpu() {
    let Some(m) = boot("1944", 600) else { return };
    assert!(m.cpu.pc > 0x800, "stuck at {:06x}", m.cpu.pc);
    assert_ne!(m.bus.out_port & 8, 0);
}

/// The CPS-2 CPS-B multiplier (factors 0x804140/0x804142, product
/// 0x804144): Armored Warriors' text writer multiplies through it; the
/// product read as 0xFFFF gave an odd VRAM address and its own
/// "ADDRESS ERROR" screen.
#[test]
fn armwar_uses_the_multiplier() {
    let Some(m) = boot("armwar", 300) else { return };
    assert_ne!(m.cpu.pc, 0x19C, "halted in the exception loop");
}

/// The even graphics family starts at 8 MiB even when the odd one is
/// smaller (19XX: 2 MiB) — the scroll layers' tiles live there.
#[test]
fn n19xx_even_family_at_8mib() {
    let Some(p) = set("19xx") else { return };
    let r = aruancpsx::cps2rom::load_cps2(&p).unwrap();
    assert!(r.log.iter().any(|l| l.contains("19x.14m") && l.contains("at 800000")), "{:#?}", r.log);
}

/// Savestates round-trip.
#[test]
fn sfa_savestate_round_trips() {
    let Some(mut m) = boot("sfa", 900) else { return };
    let shown = m.framebuffer().to_vec();
    let s = m.save_state();
    for _ in 0..60 {
        m.run_frame();
    }
    let after: Vec<u32> = m.framebuffer().to_vec();
    m.load_state(&s).unwrap();
    // A load shows the frame that was on screen when the state was saved.
    assert!(m.framebuffer() == &shown[..], "the saved frame is restored");
    for _ in 0..60 {
        m.run_frame();
    }
    assert_eq!(m.framebuffer(), &after[..]);
}

/// Capcom Sports Club: graphics on a socket grid (63-96, one 64-bit
/// group per column), samples 51-58; each column's first two sockets
/// are swapped against the usual lane order — in number order the
/// scroll3 pitch had 8-pixel stripes of noise (the halves' bitplanes
/// didn't line up).
#[test]
fn csclub_grid_columns_and_lane_order() {
    let Some(p) = set("csclub") else { return };
    let r = aruancpsx::cps2rom::load_cps2(&p).expect("csclub assembles");
    for (k, l) in ["csc.73 csc.63 csc.83 csc.93", "csc.74 csc.64 csc.84 csc.94", "csc.75 csc.65 csc.85 csc.95", "csc.76 csc.66 csc.86 csc.96"].iter().enumerate() {
        assert!(r.log.iter().any(|x| x.contains(l)), "family {k}: {:#?}", r.log);
    }
    assert!(r.log.iter().any(|x| x.contains("qsound: csc.51")), "{:#?}", r.log);
    let mut m = Cps2::new(r);
    for _ in 0..1800 {
        m.run_frame();
    }
    // The pitch: neighbouring pixels mostly agree once the planes line up.
    let px = m.render_layers(8);
    let same = px.chunks(384).map(|row| row.windows(2).filter(|w| w[0] == w[1]).count()).sum::<usize>();
    assert!(same * 10 > px.len() * 3, "scroll3 continuity {same} of {}", px.len());
}

/// Raster counters (CPS-B 7-9 at 0x80014E-0x800153): a written value
/// is the line its level-4 interrupt fires on, every frame (reloaded at
/// line 0); 0 is off. HSF2's Dee Jay stage splits scroll1 at line 148
/// (0x94) — not emulated, a black band and box showed; firing an unset
/// counter at line 0 broke MSH / X-Men COTA / Eco Fighters.
#[test]
fn raster_counters_fire_on_their_line() {
    use aruancpsx::m68k::Bus;
    let Some(mut m) = boot("sfa", 1) else { return };
    let b = &mut m.bus;
    b.line = 240;
    b.write16(0x800152, 0x94);
    b.write16(0x800150, 0x106);
    b.write16(0x80014E, 0);
    for frame in 0..2 {
        let fired: Vec<u32> = (0..262).filter(|&l| b.raster_line(l)).collect();
        assert_eq!(fired, vec![148], "frame {frame}");
    }
    // The handler reads the fired counter back as -3..0 just after.
    for l in 0..=149 {
        b.raster_line(l);
    }
    let v = b.read16(0x800152) as i16;
    assert!((-3..=0).contains(&v), "{v}");
}

/// Each visible line renders with the scroll registers it had: the
/// frame keeps a per-line snapshot (224 lines).
#[test]
fn scroll_registers_are_captured_per_line() {
    let Some(m) = boot("sfa", 600) else { return };
    assert_eq!(m.bus.video.line_scroll.len(), 224);
}

/// SIMM boards (Mighty! Pang, Progear, Puzzle Loop 2): byte-wide chips,
/// module 01 the left 8 pixels' planes, 03 the right, planes from chips
/// c/d/a/b; the other modules are samples. They were refused before.
#[test]
fn simm_sets_assemble_and_boot() {
    for g in ["mpang", "progear", "pzloop2"] {
        let Some(p) = set(g) else { continue };
        let r = aruancpsx::cps2rom::load_cps2(&p).unwrap_or_else(|e| panic!("{g}: {e}"));
        assert_eq!(r.gfx.len(), 16 << 20, "{g}");
        assert!(r.log.iter().any(|l| l.contains("qsound:") && l.contains("simm.05a")), "{g}: {:#?}", r.log);
    }
    // Progear's QSound screen: black background, yellow CAPCOM (the
    // a-d plane order painted it light blue).
    let Some(m) = boot("progear", 600) else { return };
    let px = m.framebuffer();
    let dark = px.iter().filter(|&&c| (c >> 16 & 0xFF) + (c >> 8 & 0xFF) + (c & 0xFF) < 60).count();
    assert!(dark * 10 > px.len() * 7, "{dark} dark of {}", px.len());
}
