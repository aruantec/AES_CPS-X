//! CPS-3 regressions against real romsets (skipped when absent;
//! `CPS3_ROMS` names the folder).

use std::path::PathBuf;

fn set(name: &str) -> Option<PathBuf> {
    // The romset folder comes from the environment (locally set in
    // the uncommitted `.cargo/config.toml`); unset = skip.
    let Ok(dir) = std::env::var("CPS3_ROMS") else {
        eprintln!("skipping: CPS3_ROMS not set");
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

/// Every set's derived key decrypts its BIOS to the shared vector
/// table (reset PC 0x400, SP 0x02080000) and its program SIMM header to
/// an entry point in program flash.
#[test]
fn derived_keys_decrypt_every_bios() {
    for g in ["sfiii", "sfiii2", "sfiii3", "jojo", "jojoba", "redearth"] {
        let Some(p) = set(g) else { continue };
        let r = aruancpsx::cps3rom::load_cps3(&p).unwrap_or_else(|e| panic!("{g}: {e}"));
        let w = |d: &[u8], i: usize| u32::from_be_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
        assert_eq!((w(&r.bios, 0), w(&r.bios, 4)), (0x400, 0x0208_0000), "{g}");
    }
}

/// The BIOS runs on the SH-2 (deciphered fetches from the on-chip
/// cache RAM, on-chip DMA, the level-12 frame interrupt acknowledged at
/// 0x05100000) far enough to write its text screen into the SS layer.
#[test]
fn sfiii3_bios_writes_text() {
    let Some(p) = set("sfiii3") else { return };
    let mut m = aruancpsx::cps3::Cps3::new(aruancpsx::cps3rom::load_cps3(&p).unwrap());
    for _ in 0..300 {
        m.run_frame();
    }
    let text: String = m.bus.ssram.chunks_exact(4).map(|c| {
        let code = u16::from_be_bytes([c[0], c[1]]);
        if (0x20..0x7F).contains(&code) { code as u8 as char } else { ' ' }
    }).collect();
    assert!(text.contains("CO.,LTD."), "no BIOS text yet");
}

fn ss_text(m: &aruancpsx::cps3::Cps3) -> String {
    m.bus.ssram[..0x4000].chunks_exact(4).map(|c| {
        let code = u16::from_be_bytes([c[0], c[1]]);
        if (0x20..0x7F).contains(&code) { code as u8 as char } else { ' ' }
    }).collect()
}

/// No-CD boot: the BIOS's first SCSI select hands over to the installed
/// program, which then passes its EEPROM check (cart EEPROM controller)
/// and sound-register write-verify loops and reaches attract mode.
fn reaches_insert_coin(g: &str) {
    let Some(p) = set(g) else { return };
    let mut m = aruancpsx::cps3::Cps3::new(aruancpsx::cps3rom::load_cps3(&p).unwrap());
    // "INSERT COIN(S)" blinks: look every few frames.
    let mut seen = false;
    for f in 0..2400 {
        m.run_frame();
        if f % 8 == 0 {
            let t = ss_text(&m);
            assert!(!t.contains("EEPROM"), "{g}: EEPROM error");
            if t.contains("INSERT") {
                seen = true;
                break;
            }
        }
    }
    assert!(m.booted, "{g}: never entered the program");
    assert!(seen, "{g}: no attract text");
}

#[test]
fn sfiii3_boots_without_cd() {
    reaches_insert_coin("sfiii3");
}

/// 2nd Impact's flash holds enciphered opcodes but plain data.
#[test]
fn sfiii2_opcode_only_cipher_boots() {
    reaches_insert_coin("sfiii2");
}

fn machine(g: &str) -> Option<aruancpsx::cps3::Cps3> {
    set(g).map(|p| aruancpsx::cps3::Cps3::new(aruancpsx::cps3rom::load_cps3(&p).unwrap()))
}

fn colours(px: &[u32]) -> usize {
    px.iter().collect::<std::collections::HashSet<_>>().len()
}

/// Character DMA (decompression into character RAM), palette DMA and
/// the object renderer: 3rd Strike's VS screen (two portraits, the VS
/// logo, move names) is hundreds of colours, not a blank frame.
#[test]
fn sfiii3_vs_screen_renders_graphics() {
    let Some(mut m) = machine("sfiii3") else { return };
    while m.frame_count() < 4600 {
        m.run_frame();
    }
    let n = colours(m.framebuffer());
    assert!(n > 500, "only {n} colours");
}

/// JoJo builds its character-DMA list in character RAM bank 7 (the
/// CPU window bank register 0x040C0086): without the bank the list
/// reads as garbage and the screen stays black.
#[test]
fn jojo_char_ram_bank_feeds_the_dma() {
    let Some(mut m) = machine("jojo") else { return };
    // Frame 1200: the score ranking (Jotaro, his Stand, the map).
    while m.frame_count() < 1200 {
        m.run_frame();
    }
    assert!(m.bus.char_dma_log.iter().any(|&(at, n)| at == 0x7F_E000 && n < 0x1000), "{:x?}", &m.bus.char_dma_log[..m.bus.char_dma_log.len().min(4)]);
    let n = colours(m.framebuffer());
    assert!(n > 100, "only {n} colours");
}

/// The panel map: two coins on coin 1 then 1P start (through the host
/// `set_inputs` layout) start a game — the other side offers JOIN IN.
#[test]
fn sfiii3_coin_and_start_begin_a_game() {
    let Some(mut m) = machine("sfiii3") else { return };
    let press = |f: u64, at: u64| f >= at && f < at + 10;
    while m.frame_count() < 2400 {
        let f = m.frame_count();
        let mut system = 0;
        if press(f, 2000) || press(f, 2040) {
            system |= 0x01;
        }
        if press(f, 2100) {
            system |= 0x10;
        }
        m.set_inputs(aruancpsx::cps2::Inputs { p1: 0, p2: 0, system });
        m.run_frame();
    }
    assert!(ss_text(&m).contains("JOIN IN"), "{}", ss_text(&m).trim());
}

/// A savestate restores the exact machine: the same frames follow.
#[test]
fn cps3_state_round_trip() {
    let Some(mut m) = machine("sfiii3") else { return };
    m.enable_sound();
    while m.frame_count() < 1500 {
        m.run_frame();
    }
    m.take_audio();
    let st = m.save_state();
    let run = |m: &mut aruancpsx::cps3::Cps3| {
        for _ in 0..30 {
            m.run_frame();
        }
        (crc32fast::hash(&m.framebuffer().iter().flat_map(|p| p.to_le_bytes()).collect::<Vec<u8>>()), m.take_audio())
    };
    let a = run(&mut m);
    m.load_state(&st).unwrap();
    let b = run(&mut m);
    assert_eq!(a.0, b.0);
    assert_eq!(a.1, b.1);
}
