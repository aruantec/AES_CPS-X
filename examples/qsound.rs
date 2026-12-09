//! QSound board audio run: `qsound <zip> <frames> <out.wav> [log]` —
//! coin at 900, start at 1000; writes a 48 kHz stereo WAV and,
//! with `log`, a DSP register-write summary.
use aruancpsx::cps1::{Cps1, Inputs, AUDIO_HZ};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let roms = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let frames: u32 = a[2].parse().unwrap();
    let mut m = Cps1::new(roms);
    eprintln!("kabuki {:?}", m.kabuki_key());
    m.enable_sound();
    let log = a.get(4).is_some_and(|s| s == "log");
    if log { m.qsound.as_mut().unwrap().dsp.log = Some(Vec::new()); }
    let mut pcm: Vec<i16> = Vec::new();
    for f in 0..frames {
        let mut i = Inputs::default();
        if (900..906).contains(&f) { i.system = 1; }
        if (1000..1006).contains(&f) { i.system = 0x10; }
        if f > 1100 { i.p1 = if (f / 90) % 3 == 0 { 2 } else { 1 }; if f % 24 < 4 { i.p1 |= 0x10; } }
        m.set_inputs(i);
        m.run_frame();
        pcm.extend(m.take_audio());
    }
    let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    let clip = pcm.iter().filter(|s| s.unsigned_abs() >= 32767).count();
    eprintln!("{} samples, peak {peak}, clipped {clip}", pcm.len());
    let mut wav = Vec::new();
    let data_len = (pcm.len() * 2) as u32;
    wav.extend(b"RIFF"); wav.extend((36 + data_len).to_le_bytes()); wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes()); wav.extend(1u16.to_le_bytes()); wav.extend(2u16.to_le_bytes());
    wav.extend(AUDIO_HZ.to_le_bytes()); wav.extend((AUDIO_HZ * 4).to_le_bytes()); wav.extend(4u16.to_le_bytes()); wav.extend(16u16.to_le_bytes());
    wav.extend(b"data"); wav.extend(data_len.to_le_bytes());
    for s in &pcm { wav.extend(s.to_le_bytes()); }
    std::fs::write(&a[3], wav).unwrap();
    if log {
        let l = m.qsound.as_ref().unwrap().dsp.log.clone().unwrap();
        let mut count = std::collections::BTreeMap::new();
        for &(r, _) in &l { *count.entry(r).or_insert(0u32) += 1; }
        eprintln!("{} writes; per register: {:02x?}", l.len(), count);
        let first: Vec<String> = l.iter().take(400).map(|(r, v)| format!("{r:02x}={v:04x}")).collect();
        eprintln!("first writes: {}", first.join(" "));
        let tail: Vec<String> = l.iter().skip(l.len().saturating_sub(300)).map(|(r, v)| format!("{r:02x}={v:04x}")).collect();
        eprintln!("last writes: {}", tail.join(" "));
    }
}
