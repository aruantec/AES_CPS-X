//! CPS-1 boot regressions against real romsets. Skips (passes with a
//! note) when the sets are absent; `CPS1_ROMS` names the folder.

use aruancpsx::cps1::Cps1;
use std::path::PathBuf;

fn set(name: &str) -> Option<PathBuf> {
    // The romset folder comes from the environment (locally set in
    // the uncommitted `.cargo/config.toml`); unset = skip.
    let Ok(dir) = std::env::var("CPS1_ROMS") else {
        eprintln!("skipping: CPS1_ROMS not set");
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

fn boot(name: &str, frames: u32) -> Option<Cps1> {
    let roms = aruancpsx::rom::load_cps1(&set(name)?).expect("romset assembles");
    let mut m = Cps1::new(roms);
    for _ in 0..frames {
        m.run_frame();
    }
    Some(m)
}

/// Distinct colours in the last frame — a stuck/blank/garbled-palette
/// screen has very few.
fn colours(m: &Cps1) -> usize {
    let mut c: Vec<u32> = m.framebuffer().to_vec();
    c.sort_unstable();
    c.dedup();
    c.len()
}

/// Final Fight halts in `BRA *` unless the CPS-B ID register answers
/// the value its own code compares against (found by scanning the
/// program, not from a table) — and its palettes live in the
/// data-only 32m.8h word chip, which must load byte-swapped (stored
/// order turned every colour green).
#[test]
fn ffight_passes_board_id_and_has_real_palette() {
    let Some(m) = boot("ffight", 1800) else { return };
    assert_eq!(m.bus.video.b.map.id, Some((0x10, 0x0004)));
    // A palette entry in 0xFRGB form: brightness nibble F, green not
    // pinned at F across the board.
    let greens = m.bus.video.palette[512..1024].iter().filter(|&&c| (c >> 8 & 0xFF) == 0xFF).count();
    assert!(greens < 256, "{greens} scroll1 colours have full green");
    assert!(colours(&m) > 16);
}

/// SF2's scroll layers address group 0 while their art sits in
/// group 2 — the content-derived routing must find it (the select
/// screen's world map and portraits).
#[test]
fn sf2_select_screen_routes_tile_banks() {
    // The select screen shows around frame 3000 of attract (it came
    // earlier while the unwritten player-3/4 port read as "pressed").
    let Some(m) = boot("sf2", 3000) else { return };
    assert!(colours(&m) > 64, "only {} colours", colours(&m));
}

/// Strider's scroll1 filler (code 0) lies in a 32×32 region of the
/// group its codes address; the group holds 8×8 art too, so it maps to
/// itself and the filler stays blank (routing it elsewhere drew
/// stripes over the whole stage).
#[test]
fn strider_scroll1_filler_stays_blank() {
    let Some(m) = boot("strider", 2400) else { return };
    let fb = m.framebuffer();
    // Count columns whose colour flips on most rows — the stripe pattern.
    let w = aruancpsx::cps1::video::WIDTH;
    let flips = (0..aruancpsx::cps1::video::HEIGHT)
        .map(|y| (1..w).filter(|&x| fb[y * w + x] != fb[y * w + x - 1]).count())
        .sum::<usize>();
    assert!(flips < 30_000, "{flips} horizontal colour changes (striped)");
}

/// Savestates must restore the machine exactly: running N frames
/// after a load reproduces the same pictures and audio as running
/// them straight after the save. Sound is on so the Z80 + YM2151 +
/// OKI state is covered, and the input changes mid-run.
#[test]
fn savestate_round_trip_is_deterministic() {
    let Some(p) = set("ffight") else { return };
    let mut m = Cps1::new(aruancpsx::rom::load_cps1(&p).unwrap());
    m.enable_sound();
    // Coin + start (Final Fight ignores coins until ~frame 700 of
    // boot) so the stage music is playing at the save point.
    for f in 0..1300u32 {
        let system = match f {
            900..906 => 0x01,
            1000..1006 => 0x10,
            _ => 0,
        };
        m.set_inputs(aruancpsx::cps1::Inputs { system, ..Default::default() });
        m.run_frame();
    }
    m.take_audio();
    let shown = m.framebuffer().to_vec();
    let state = m.save_state();
    let run = |m: &mut Cps1| {
        let mut frames = Vec::new();
        for f in 0..120u32 {
            m.set_inputs(aruancpsx::cps1::Inputs {
                system: if (10..14).contains(&f) { 0x01 } else { 0 },
                ..Default::default()
            });
            m.run_frame();
            frames.push(m.framebuffer().to_vec());
        }
        (frames, m.take_audio())
    };
    let (f1, a1) = run(&mut m);
    m.load_state(&state).expect("state loads");
    // A load shows the frame that was on screen when the state was saved.
    assert!(m.framebuffer() == &shown[..], "the saved frame is restored");
    let (f2, a2) = run(&mut m);
    assert!(f1 == f2, "frames diverge after load");
    assert!(a1 == a2, "audio diverges after load");
    assert!(a1.iter().any(|&s| s.unsigned_abs() > 1000), "in-game audio should not be silent");

    // A state only loads into the set it came from, and garbage is refused.
    let Some(other) = set("sf2") else { return };
    let mut o = Cps1::new(aruancpsx::rom::load_cps1(&other).unwrap());
    assert!(o.load_state(&state).is_err());
    assert!(m.load_state(b"garbage").is_err());
    assert!(m.load_state(&state[..state.len() / 2]).is_err());
}

/// Coin/start are byte-read from the even address 0x800018 — the
/// high byte lane. With the port only on the low lane no coin ever
/// registered, start never began a game, and the game never sent a
/// sound command. The mix must also stay below clipping.
#[test]
fn coin_registers_and_sound_plays() {
    let Some(p) = set("ffight") else { return };
    let mut m = Cps1::new(aruancpsx::rom::load_cps1(&p).unwrap());
    m.enable_sound();
    let mut peak = 0u16;
    let mut clipped = 0usize;
    let mut cmds = std::collections::BTreeSet::new();
    for f in 0..1400u32 {
        let system = match f {
            900..906 => 0x01,
            1000..1006 => 0x10,
            _ => 0,
        };
        m.set_inputs(aruancpsx::cps1::Inputs { system, ..Default::default() });
        m.run_frame();
        cmds.insert(m.bus.latch[0]);
        if f >= 900 {
            let a = m.take_audio();
            clipped += a.iter().filter(|s| s.unsigned_abs() >= 32767).count();
            peak = peak.max(a.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0));
        } else {
            m.take_audio();
        }
    }
    assert!(cmds.iter().any(|&c| c != 0 && c < 0xF0), "no sound command after coin: {cmds:02X?}");
    assert!(peak > 2000, "coin + start produced no audio (peak {peak})");
    assert_eq!(clipped, 0, "mix clips");
}

/// Vertical-monitor games are recognised from their own text layer —
/// no per-game table. 1941/Varth text runs down the screen; Final
/// Fight/SF2 across it.
#[test]
fn orientation_detected_from_text() {
    for (name, want, frames) in [("1941", true, 600), ("varth", true, 600), ("ffight", false, 600), ("sf2", false, 600)] {
        let Some(m) = boot(name, frames) else { continue };
        assert_eq!(m.vertical(), Some(want), "{name}");
    }
}

/// Demo sounds default on (DSW C bit 5 cleared): attract mode plays
/// audio with no coin inserted. With every switch off it was silent.
#[test]
fn attract_mode_has_sound() {
    let Some(p) = set("sf2") else { return };
    let mut m = Cps1::new(aruancpsx::rom::load_cps1(&p).unwrap());
    m.enable_sound();
    let mut peak = 0u16;
    for _ in 0..2400 {
        m.run_frame();
        peak = peak.max(m.take_audio().iter().map(|s| s.unsigned_abs()).max().unwrap_or(0));
    }
    assert!(peak > 2000, "attract audio peak {peak}");
}

/// Coin at 900, start at 1000/1200, then walk right mashing button 1.
fn play(name: &str, frames: u32, hide: u8) -> Option<Cps1> {
    let mut m = Cps1::new(aruancpsx::rom::load_cps1(&set(name)?).expect("romset assembles"));
    m.bus.video.hide = hide;
    for f in 0..frames {
        let mut i = aruancpsx::cps1::Inputs::default();
        match f {
            900..906 => i.system = 0x01,
            1000..1006 | 1200..1206 => i.system = 0x10,
            1300.. => i.p1 = 0x01 | if f % 20 < 4 { 0x10 } else { 0 },
            _ => {}
        }
        m.set_inputs(i);
        m.run_frame();
    }
    Some(m)
}

/// Pixels that differ from the backdrop colour.
fn ink(m: &Cps1) -> usize {
    let fb = m.framebuffer();
    fb.iter().filter(|&&c| c != m.bus.video.palette[0xBFF]).count()
}

/// The CPS-B units are read off each program's own use of them.
#[test]
fn cps_b_units_found_in_programs() {
    let units = |name: &str| {
        let roms = aruancpsx::rom::load_cps1(&set(name)?).ok()?;
        let m = Cps1::new(roms);
        Some((m.bus.video.b.map.mul, m.bus.video.b.map.prio))
    };
    if let Some((mul, prio)) = units("ffight") {
        assert_eq!(mul, None);
        assert_eq!(prio, Some([Some(0x13), Some(0x18), Some(0x14), Some(0x19)]));
    }
    if let Some((mul, prio)) = units("kod") {
        assert_eq!(mul, Some((15, 14, 12, 13)));
        assert_eq!(prio, Some([Some(0x17), Some(0x16), Some(0x15), Some(0x14)]));
    }
    if let Some((mul, _)) = units("knights") {
        assert_eq!(mul, Some((3, 2, 0, 1)));
    }
    // Product ABOVE the factors (0/1 → lo 2, hi 3): undetected, SF2 CE
    // and Hyper Fighting read a garbage table offset and rebooted
    // between character select and the fight.
    for name in ["sf2ce", "sf2hf"] {
        if let Some((mul, _)) = units(name) {
            assert_eq!(mul, Some((1, 0, 3, 2)), "{name}");
        }
    }
    if let Some((_, prio)) = units("strider") {
        assert_eq!(prio, Some([None, Some(0x15), Some(0x16), Some(0x17)]));
    }
}

/// King of Dragons lays out its stage with the CPS-B multiply unit;
/// with products reading 0 the ground/foreground layer (scroll2)
/// stayed a single filler tile and the forest canopy was flat.
#[test]
fn kod_multiplier_builds_the_stage() {
    // Scroll2 alone (hide sprites, scroll1, scroll3).
    let Some(m) = play("kod", 2400, 0b1011) else { return };
    assert!(ink(&m) > 10_000, "scroll2 nearly empty: {} pixels", ink(&m));
}

/// Share of on-screen sprites (by count) fetching from 16×16 art. A
/// few read as other kinds (placeholder code 0, short misread runs
/// inside a sprite bank); routed to the wrong bank, nearly none do.
fn sprites_on_sprite_art(m: &Cps1) -> (usize, usize) {
    use aruancpsx::rom::GfxKind as K;
    let kinds = aruancpsx::rom::classify_gfx(m.gfx());
    let list = &m.bus.video.obj_latch;
    let (mut good, mut all) = (0, 0);
    // Code 0 is the games' unused-entry placeholder (Strider fills
    // its list with it).
    for e in list.chunks(4).take_while(|e| e[3] & 0xFF00 != 0xFF00).filter(|e| e[2] != 0) {
        let Some(a) = m.bus.video.tile_addr(e[2] as usize * 128, 0) else { continue };
        all += 1;
        good += matches!(kinds[a / aruancpsx::rom::GFX_REGION], K::Sprite16 | K::Tile16 | K::Unknown) as usize;
    }
    (good, all)
}

/// Strider's sprite codes address a bank of 32×32 background art; its
/// sprites live in the next bank (drawn from the wrong one they were
/// confetti).
#[test]
fn strider_sprites_draw_from_the_sprite_bank() {
    let Some(m) = play("strider", 2400, 0) else { return };
    let (good, all) = sprites_on_sprite_art(&m);
    assert!(all > 4 && good * 2 > all, "{good} of {all} sprites fetch sprite art");
}

/// U.N. Squadron clears its text layer with code 0x0020, which points
/// into region 0 — sprite art misread as 8×8 text. It must stay blank
/// instead of tiling a glyph over the stage.
#[test]
fn unsquad_text_filler_stays_blank() {
    let Some(m) = boot("unsquad", 0) else { return };
    let v = &m.bus.video;
    assert_eq!(v.tile_addr(0x0020 * 64, 1), None, "filler code 0x0020 fetches art");
    assert!(v.tile_addr(0x3045 * 64, 1).is_some(), "HUD text code 0x3045 lost");
}

/// Dynasty Wars' sprite codes address a bank of opaque 16×16
/// backgrounds; its soldiers live in the sprite bank after it.
#[test]
fn dynwar_sprites_draw_from_the_sprite_bank() {
    let Some(m) = play("dynwar", 2000, 0) else { return };
    let (good, all) = sprites_on_sprite_art(&m);
    assert!(all > 4 && good * 2 > all, "{good} of {all} sprites fetch sprite art");
}

/// 3 Wonders self-tests the multiply unit (`5 * 15`, compared with
/// `CMPI #$4B`) before its real board-ID check on register 0x19. The
/// self-test was mistaken for the ID check, the multiplier answered
/// 0x4B... and the real ID read idle bus: the game sat in `BRA *`
/// with the screen black.
#[test]
fn three_wonders_passes_multiplier_self_test_and_boots() {
    let Some(m) = boot("3wonders", 500) else { return }; // warning screen
    assert_eq!(m.bus.video.b.map.mul, Some((7, 6, 4, 5)));
    assert_eq!(m.bus.video.b.map.id, Some((0x19, 0x0800)));
    // Hung, the screen is one colour; the warning text has ~10.
    assert!(colours(&m) > 4, "only {} colours", colours(&m));
}

// ------------------------------------------------------------------
// QSound boards
// ------------------------------------------------------------------

/// A QSound set's ROMs with its Kabuki key recovered once per test
/// run (recovery takes seconds).
fn qs_roms(name: &str) -> Option<aruancpsx::rom::Cps1Roms> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static KEYS: OnceLock<Mutex<HashMap<String, aruancpsx::kabuki::Key>>> = OnceLock::new();
    let mut roms = aruancpsx::rom::load_cps1(&set(name)?).expect("romset assembles");
    let keys = KEYS.get_or_init(Default::default);
    let cached = keys.lock().unwrap().get(name).copied();
    let key = match cached {
        Some(k) => k,
        None => {
            let k = aruancpsx::kabuki::recover(&roms.z80).expect("key recovered");
            keys.lock().unwrap().insert(name.into(), k);
            k
        }
    };
    roms.kabuki = Some(key);
    Some(roms)
}

/// The Kabuki key comes out of the ROM itself (no key table): the
/// recovered key must decrypt each sound program's reset code into
/// the Z80 start-up every Capcom QSound driver begins with — DI,
/// IM 1, LD SP,$FFFF — with opcodes and operands decoded through
/// their two different selects. Punisher's search used to settle one
/// select-bit relabelling away from the right key.
#[test]
fn kabuki_keys_recovered_from_the_roms() {
    for name in ["dino", "punisher", "wof", "slammast"] {
        let Some(roms) = qs_roms(name) else { continue };
        let (ops, data) = roms.kabuki.unwrap().decode(&roms.z80);
        assert_eq!(&ops[0..4], &[0xF3, 0xED, 0x56, 0x31], "{name}: DI / IM 1 / LD SP,nn");
        assert_eq!(&data[4..6], &[0xFF, 0xFF], "{name}: LD SP,$FFFF");
        assert_eq!(&ops[17..19], &[0xED, 0xB0], "{name}: LDIR clearing work RAM");
    }
}

/// QSound boards run: the 68000 waits for the sound CPU's handshake,
/// coins register, and the DSP plays (no clipping).
#[test]
fn qsound_board_boots_and_plays() {
    let Some(roms) = qs_roms("dino") else { return };
    let mut m = Cps1::new(roms);
    m.enable_sound();
    let (mut peak, mut clipped) = (0u16, 0usize);
    for f in 0..1400u32 {
        let system = match f {
            900..906 => 0x01,
            1000..1006 => 0x10,
            _ => 0,
        };
        m.set_inputs(aruancpsx::cps1::Inputs { system, ..Default::default() });
        m.run_frame();
        let a = m.take_audio();
        peak = peak.max(a.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0));
        clipped += a.iter().filter(|s| s.unsigned_abs() >= 32767).count();
    }
    assert!(colours(&m) > 16, "only {} colours", colours(&m));
    assert!(peak > 2000, "no QSound audio (peak {peak})");
    assert_eq!(clipped, 0, "QSound mix clips");
}

/// Slammasters checksums the sound CPU's (encrypted) ROM through the
/// 68000 window at 0xF00000 and builds a table pointer from the sum;
/// unmapped, the pointer was garbage and attract mode died with an
/// address error. It also validates its EEPROM (128 × 8, 11-bit
/// commands): with a wrong organisation it stopped at "EEPROM ERROR".
#[test]
fn slammast_passes_rom_checksum_and_eeprom() {
    let Some(roms) = qs_roms("slammast") else { return };
    let p = roms.program.clone();
    let mut m = Cps1::new(roms);
    let handler = u32::from_be_bytes([p[12], p[13], p[14], p[15]]);
    m.break_at = Some(handler);
    for _ in 0..1200 {
        m.run_frame();
    }
    assert!(m.break_hit.is_none(), "address error from {:06x?}", m.break_hit.map(|h| h.0));
    assert!(colours(&m) > 16, "only {} colours", colours(&m));
}

/// QSound savestates restore the sound side exactly (shared RAM,
/// DSP voices, EEPROM, bank) — frames and audio match after a reload.
#[test]
fn qsound_savestate_round_trip() {
    let Some(roms) = qs_roms("wof") else { return };
    let mut m = Cps1::new(roms);
    m.enable_sound();
    for _ in 0..600 {
        m.run_frame();
    }
    m.take_audio();
    let shown = m.framebuffer().to_vec();
    let state = m.save_state();
    let run = |m: &mut Cps1| {
        let mut audio = Vec::new();
        for _ in 0..120 {
            m.run_frame();
            audio.extend(m.take_audio());
        }
        (m.framebuffer().to_vec(), audio)
    };
    let first = run(&mut m);
    m.load_state(&state).unwrap();
    assert!(m.framebuffer() == &shown[..], "the saved frame is restored");
    m.take_audio();
    let second = run(&mut m);
    assert!(first.0 == second.0, "frames differ after reload");
    assert!(first.1 == second.1, "audio differs after reload");
}

/// Byte-wide graphics boards: 8 chips of 128 KiB, one byte lane each,
/// after the 4 word-wide mask ROMs. They used to be refused outright.
/// Willow's scroll2 codes address bank 0, which holds one stray
/// region that reads as 16×16 art — a bank needs at least two such
/// regions to keep the layer, so it goes to the byte-wide bank of
/// 16×16 art (it drew sprite fragments as its forest before).
#[test]
fn byte_wide_boards_load_and_route() {
    for name in ["willow", "mercs"] {
        let Some(p) = set(name) else { continue };
        let roms = aruancpsx::rom::load_cps1(&p).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(roms.gfx.len(), 3 << 20, "{name}: 2 MiB word + 1 MiB byte-wide graphics");
        let seam = roms.log.iter().find(|l| l.contains("byte chips")).cloned().unwrap_or_default();
        let s: f32 = seam.rsplit(' ').next().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        assert!(s > 0.9, "{name}: byte lanes out of order ({seam})");
    }
    let Some(m) = boot("willow", 0) else { return };
    let a = m.bus.video.tile_addr(0x0010 * 128, 2).expect("scroll2 tile");
    assert!(a >= 0x200000, "scroll2 fetches bank 0 at {a:06x}");
}

/// The debug-dump API (AES's F9): each layer renders alone, the report
/// carries the registers, learned map and sprite list.
#[test]
fn debug_dump_api() {
    let Some(m) = boot("ffight", 1200) else { return };
    let report = m.debug_report();
    for needle in ["CPS-A regs", "CPS-B map", "priority masks", "gfx regions", "sprites (x y code attr)"] {
        assert!(report.contains(needle), "report lacks {needle}");
    }
    let all = m.render_layers(0x0F);
    assert_eq!(all, m.framebuffer(), "all layers = the frame");
    let none = m.render_layers(0);
    assert!(none.iter().all(|&p| p == none[0]), "no layers = backdrop only");
}

/// Willow's after-coin "PRESS START BUTTON" screen: its font region
/// reads as 16×16 art (a lone misread inside the text block) and its
/// mask ROMs are numbered against board position (wlm-1 at 5a, wlm-3
/// at 3a). Both broke it — the screen was black, and once drawn the
/// text came out in the wrong bit-planes (red/white/green fragments:
/// the palette's black and test-colour entries instead of its
/// lavender gradient).
#[test]
fn willow_text_screen_draws_in_its_palette() {
    let Some(p) = set("willow") else { return };
    let mut m = Cps1::new(aruancpsx::rom::load_cps1(&p).unwrap());
    for f in 0..960u32 {
        let system = if (900..906).contains(&f) { 1 } else { 0 };
        m.set_inputs(aruancpsx::cps1::Inputs { system, ..Default::default() });
        m.run_frame();
    }
    let text = m.render_layers(2);
    let ink: Vec<u32> = text.iter().copied().filter(|&c| c != text[0]).collect();
    assert!(ink.len() > 1000, "text layer nearly empty ({} pixels)", ink.len());
    let wrong = ink.iter().filter(|&&c| c == 0xFF0000 || c == 0x00FF00 || c == 0xFFFFFF).count();
    assert!(wrong * 20 < ink.len(), "{wrong} of {} text pixels in test colours", ink.len());
}

/// Slam Masters' title art (scroll2 codes 0x5Bxx) lives in the bank
/// its codes address, although that bank reads as "sprite" art — the
/// static rule sent it to the 16×16 bank (wrestler fragments behind
/// the logo). Scroll2 routes are learned from the tilemap's edge
/// continuity; SF2's opposite case (codes address sprite art, the
/// backgrounds sit in bank 2) must still route away.
#[test]
fn scroll2_routes_learned_from_tile_continuity() {
    if let Some(roms) = qs_roms("slammast") {
        let mut m = Cps1::new(roms);
        for _ in 0..1400 {
            m.run_frame();
        }
        let a = m.bus.video.tile_addr(0x5B10 * 128, 2).unwrap();
        assert_eq!(a >> 21, 1, "title art fetched from bank {}\n{}", a >> 21, m.bus.video.route_votes_report());
    }
    if let Some(m) = boot("sf2", 3000) {
        let a = m.bus.video.tile_addr(0x0400 * 128, 2).unwrap();
        assert_eq!(a >> 21, 2, "sf2 scroll2 fetched from bank {}", a >> 21);
    }
}


/// Little Nemo's data-only word ROM (nm-32m.8h) looks like a 68000
/// vector table in stored order; that alone un-swapped it, and every
/// tilemap table in it came out byte-swapped — the title logo was
/// fragments, the stage backgrounds purple garbage. A vector table now
/// needs code in the same orientation. The title's tilemap table at
/// 0x0E1000 starts with the font's space (0x0020, +0x4000 bank).
#[test]
fn nemo_data_rom_keeps_the_board_byte_order() {
    let Some(p) = set("nemo") else { return };
    let roms = aruancpsx::rom::load_cps1(&p).unwrap();
    assert_eq!(&roms.program[0xE1000..0xE1004], &[0x00, 0x20, 0x00, 0x00]);
    let mut m = Cps1::new(roms);
    for f in 0..1100u32 {
        let system = if (900..906).contains(&f) { 1 } else { 0 };
        m.set_inputs(aruancpsx::cps1::Inputs { system, ..Default::default() });
        m.run_frame();
    }
    // The "NEMO" logo fills the upper half of the after-coin screen.
    let fb = m.framebuffer();
    let w = aruancpsx::cps1::video::WIDTH;
    let ink = fb[..w * 100].iter().filter(|&&c| c != fb[0]).count();
    assert!(ink > 5000, "title logo has {ink} pixels");
}

/// Ghouls'n Ghosts: two graphics masks sit in program rows (dm-07.3f,
/// dm-08.3g — taken by the label run of dm-05/06), its byte-wide
/// graphics are two correlation families spread over two columns
/// (rows a/c/e/g and b/d/f/h), and its data ROM dm-17.7j is NOT
/// byte-swapped (tables step +1 in stored order). It refused to load,
/// then drew noise, then black stages.
#[test]
fn ghouls_loads_and_draws_its_stage() {
    let Some(p) = set("ghouls") else { return };
    let roms = aruancpsx::rom::load_cps1(&p).expect("ghouls assembles");
    assert_eq!(roms.gfx.len(), 3 << 20);
    let mut m = Cps1::new(roms);
    for f in 0..2000u32 {
        let mut i = aruancpsx::cps1::Inputs::default();
        match f {
            1500..1506 => i.system = 1,
            1600..1606 | 1800..1806 => i.system = 0x10,
            _ => {}
        }
        m.set_inputs(i);
        m.run_frame();
    }
    let lit = m.framebuffer().iter().filter(|&&c| c != 0).count();
    assert!(lit > 384 * 224 / 2, "stage mostly black ({lit} lit pixels)");
}

/// Pnickj: its byte-wide graphics are two correlation families of 8
/// spread over rows a-h (some in program rows e/f/h), and its OKI
/// samples sit at 12c/13c. It refused to load.
#[test]
fn pnickj_loads_and_draws_its_title() {
    let Some(m) = boot("pnickj", 500) else { return };
    assert_eq!(m.gfx().len(), 2 << 20);
    assert!(colours(&m) > 64, "title has {} colours", colours(&m));
}

/// Forgotten Worlds mixes 16-bit masks and byte chips in the same
/// 64-bit rows: masks feed two byte lanes per depth half, byte
/// families of 6 and 4 complete with them (four mixed groups). Its
/// data ROM lw-07.10g is program, and its 11c chip is graphics, not
/// OKI samples (those are lw-03u/04u). It refused to load.
#[test]
fn forgottn_assembles_mixed_groups() {
    let Some(p) = set("forgottn") else { return };
    let roms = aruancpsx::rom::load_cps1(&p).expect("forgottn assembles");
    assert_eq!(roms.gfx.len(), 4 << 20);
    assert!(roms.log.iter().filter(|l| l.contains("mixed group")).count() == 4, "{:#?}", roms.log);
    let mut m = Cps1::new(roms);
    for _ in 0..600 {
        m.run_frame();
    }
    // 27 on the clean title; the old > 32 counted the parked sprite
    // garbage wrapped into the top-left corner.
    assert!(colours(&m) > 20, "title has {} colours", colours(&m));
}

/// Pang! 3: one program block has every word's low byte through an
/// affine byte substitution, recovered from the block itself (anchors
/// from opcode contexts + structure + code likelihood, finalists
/// confirmed by booting); its graphics are two 2 MiB masks acting as
/// four 1 MiB lanes; its EEPROM is 64 × 16 on CPS-B register 0x1D.
/// Before: "no valid reset vector", then illegal instructions, then a
/// black screen waiting on the EEPROM.
#[test]
fn pang3_decrypts_and_boots() {
    let Some(p) = set("pang3") else { return };
    let roms = aruancpsx::rom::load_cps1(&p).expect("pang3 assembles");
    assert!(roms.log.iter().any(|l| l.contains("low-byte cipher")), "{:#?}", roms.log);
    assert_eq!(roms.gfx.len(), 4 << 20);
    let p = &roms.program;
    let handlers: Vec<u32> = (2..=8).chain(10..=11).map(|v| u32::from_be_bytes([p[v * 4], p[v * 4 + 1], p[v * 4 + 2], p[v * 4 + 3]])).collect();
    let mut m = Cps1::new(roms);
    m.break_set = handlers;
    for _ in 0..900 {
        m.run_frame();
    }
    assert!(m.break_hit.is_none(), "68000 exception after {:06x?}", m.break_hit.map(|h| h.0));
    assert!(colours(&m) > 64, "title has {} colours", colours(&m));
    assert_eq!(m.bus.eeprom_port, Some(0x80017A));
}

/// The loader only detects Pang! 3's cipher (it must stay fast — the
/// seconds-long key search runs where the caller can show progress),
/// and a cached key decrypts to exactly what the search recovers.
#[test]
fn pang3_cipher_is_deferred_and_cacheable() {
    let Some(p) = set("pang3") else { return };
    let mut roms = aruancpsx::rom::load_cps1(&p).expect("pang3 assembles");
    assert!(roms.cipher_pending());
    assert!(roms.cipher_keys().is_empty());
    let cipher = roms.program.clone();
    let last = std::cell::Cell::new(-1.0f32);
    assert!(roms.recover_cipher(&|f| {
        assert!(f >= last.get() - 1e-6, "progress went back {} -> {f}", last.get());
        last.set(f);
        true
    }));
    assert_eq!(last.get(), 1.0);
    assert!(!roms.cipher_pending());
    let keys = roms.cipher_keys();
    assert_eq!(keys.len(), 1);
    let text: Vec<String> = keys.iter().map(aruancpsx::lowcipher::encode_key).collect();
    let mut cached = aruancpsx::rom::load_cps1(&p).unwrap();
    assert_eq!(cached.program, cipher);
    let parsed: Vec<[u8; 256]> = text.iter().map(|t| aruancpsx::lowcipher::parse_key(t).unwrap()).collect();
    assert!(cached.set_cipher_keys(&parsed));
    assert_eq!(cached.program, roms.program);
    // A cancelled search settles nothing.
    let mut c2 = aruancpsx::rom::load_cps1(&p).unwrap();
    assert!(!c2.recover_cipher(&|_| false));
    assert!(c2.cipher_pending());
}

/// Mega Man's 16 mask ROMs form consecutive groups (01-04, 05-08,
/// 10-13, 14-17 — every pair inside a group correlates, 01 and 05 at
/// 0.00). The interleaved grouping (01,03,05,07 / …) seamed slightly
/// better and won: text was scrambled and the art mixed groups.
#[test]
fn megaman_groups_its_masks_by_correlation() {
    let Some(p) = set("megaman") else { return };
    let roms = aruancpsx::rom::load_cps1(&p).expect("megaman assembles");
    assert_eq!(roms.gfx.len(), 8 << 20);
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&p).unwrap()).unwrap();
    let mut chip = |name: &str| {
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name(name).unwrap(), &mut v).unwrap();
        v
    };
    let groups = [["rcm_01.3a", "rcm_02.4a", "rcm_03.5a", "rcm_04.6a"], ["rcm_05.7a", "rcm_06.8a", "rcm_07.9a", "rcm_08.10a"], ["rcm_10.3c", "rcm_11.4c", "rcm_12.5c", "rcm_13.6c"], ["rcm_14.7c", "rcm_15.8c", "rcm_16.9c", "rcm_17.10c"]];
    for (g, names) in groups.iter().enumerate() {
        let block = &roms.gfx[g * 0x200000..(g + 1) * 0x200000];
        let mut found: Vec<&str> = (0..4)
            .map(|lane| {
                let words: Vec<u8> = block.chunks_exact(8).flat_map(|w| [w[lane * 2], w[lane * 2 + 1]]).collect();
                *names.iter().find(|n| chip(n) == words).unwrap_or_else(|| panic!("group {g} lane {lane} is not one of {names:?}"))
            })
            .collect();
        found.sort();
        assert_eq!(found, names.to_vec());
    }
}

/// Mega Man's attract mode fills scroll2 with distinct blank codes
/// around the FBI seal; bank 0's junk matched a fifth of their edges
/// and route learning locked group 2 onto it (every later background
/// was garbage). Pairs blank along the edge in the current bank carry
/// no evidence; group 2 keeps its own bank.
#[test]
fn megaman_keeps_scroll2_in_its_own_bank() {
    let Some(p) = set("megaman") else { return };
    let mut m = Cps1::new(aruancpsx::rom::load_cps1(&p).unwrap());
    for _ in 0..1300 {
        m.run_frame();
    }
    let r = m.bus.video.route_votes_report();
    assert!(r.contains("group 2 -> Some(2)"), "{r}");
    assert!(!r.contains("-> Some(0)"), "{r}");
}

/// Forgotten Worlds parks all 256 sprite entries at y 384 with 6×14
/// blocks (its boot fill takes code/attr from leftover palette data);
/// wrapped past line 511 they littered the warning screen's top-left.
#[test]
fn forgottn_warning_screen_has_no_sprites() {
    let Some(p) = set("forgottn") else { return };
    let mut m = Cps1::new(aruancpsx::rom::load_cps1(&p).unwrap());
    for _ in 0..430 {
        m.run_frame();
    }
    let s = m.render_layers(1);
    let bg = m.render_layers(0);
    assert_eq!(s.iter().zip(&bg).filter(|(a, b)| a != b).count(), 0);
}

/// Dynasty Wars' intro: from frame ~630 the game writes 0x12CA (text +
/// scroll3). Its scroll2 page holds a half-copied arm (columns 7-15
/// right, then the same tiles again 16 columns on) that drew over the
/// horsemen; scroll2's own bit (0x04) only comes on at the next scene.
#[test]
fn dynwar_hides_scroll2_in_the_intro() {
    let Some(p) = set("dynwar") else { return };
    let mut m = Cps1::new(aruancpsx::rom::load_cps1(&p).unwrap());
    // First 0x0A frames: the game hasn't shown its lone text bit yet
    // (the user's second dump, frame 601) — scroll2 is already off.
    for _ in 0..650 {
        m.run_frame();
    }
    let b = &m.bus.video.b;
    assert_eq!(b.regs[b.map.layer_ctrl.unwrap()] & 0x3E, 0x0A, "{}", b.enable_report());
    assert!(b.scroll_enabled(3) && !b.scroll_enabled(2), "{}", b.enable_report());
    for _ in 650..700 {
        m.run_frame();
    }
    let b = &m.bus.video.b;
    assert_eq!(b.regs[b.map.layer_ctrl.unwrap()] & 0x3E, 0x0A, "{}", b.enable_report());
    assert!(b.scroll_enabled(3) && !b.scroll_enabled(2), "{}", b.enable_report());
}
