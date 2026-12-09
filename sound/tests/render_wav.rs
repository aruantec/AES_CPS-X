//! Listening renders. Run with
//! `cargo test --release -p aruan-sound --test render_wav -- --ignored`
//! Output: %LOCALAPPDATA%\AruanCPSX\testdata\sound\*.wav

use aruan_sound::okim6295::{Msm6295, OkiAdpcm};
use aruan_sound::ym2151::Ym2151;
use std::path::PathBuf;

const YM_CLK: u32 = 3_579_545;

fn out_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let d = base.join("AruanCPSX").join("testdata").join("sound");
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write_wav(name: &str, rate: u32, channels: u16, samples: &[i16]) -> PathBuf {
    let path = out_dir().join(name);
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&channels.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
    b.extend_from_slice(&(channels * 2).to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(&path, b).unwrap();
    println!("wrote {}", path.display());
    path
}

fn w(y: &mut Ym2151, r: u8, v: u8) {
    y.write(0, r);
    y.write(1, v);
}

fn render(y: &mut Ym2151, secs: f64, buf: &mut Vec<i16>) {
    let n = (secs * y.sample_rate() as f64) as usize;
    let mut tmp = vec![(0, 0); n];
    y.generate(&mut tmp);
    for (l, r) in tmp {
        buf.push(l.clamp(-32768, 32767) as i16);
        buf.push(r.clamp(-32768, 32767) as i16);
    }
}

/// A simple patch for channel `ch` on algorithm `alg`.
fn patch(y: &mut Ym2151, ch: u8, alg: u8) {
    w(y, 0x20 + ch, 0xC0 | (5 << 3) | alg); // L+R, FB 5
    w(y, 0x38 + ch, 0);
    // Carriers per algorithm (register slot order M1, M2, C1, C2).
    let carriers: [bool; 4] = match alg {
        0..=3 => [false, false, false, true],
        4 => [false, false, true, true],
        5 | 6 => [false, true, true, true],
        _ => [true, true, true, true],
    };
    let mul = [1u8, 3, 2, 1];
    for slot in 0..4u8 {
        let o = slot * 8 + ch;
        let car = carriers[slot as usize];
        w(y, 0x40 + o, mul[slot as usize]);
        w(y, 0x60 + o, if car { 8 } else { 34 });
        w(y, 0x80 + o, 0x40 | 31);
        w(y, 0xA0 + o, 8);
        w(y, 0xC0 + o, 3);
        w(y, 0xE0 + o, 0x48);
    }
}

const SCALE_KC: [u8; 8] = [0x3E, 0x41, 0x44, 0x45, 0x48, 0x4A, 0x4D, 0x4E]; // C4..C5

#[test]
#[ignore]
fn render_ym2151_algorithm_scales() {
    let mut y = Ym2151::new(YM_CLK);
    let rate = y.sample_rate();
    let mut all = Vec::new();
    for alg in 0..8u8 {
        let mut y2 = Ym2151::new(YM_CLK);
        patch(&mut y2, 0, alg);
        let mut buf = Vec::new();
        for &kc in &SCALE_KC {
            w(&mut y2, 0x28, kc);
            w(&mut y2, 0x08, 0x78);
            render(&mut y2, 0.22, &mut buf);
            w(&mut y2, 0x08, 0x00);
            render(&mut y2, 0.06, &mut buf);
        }
        render(&mut y2, 0.3, &mut buf);
        write_wav(&format!("ym2151_alg{alg}_scale.wav"), rate, 2, &buf);
        all.extend_from_slice(&buf);
    }
    write_wav("ym2151_all_algorithms.wav", rate, 2, &all);

    // LFO vibrato + tremolo demo, and the noise channel.
    patch(&mut y, 0, 4);
    w(&mut y, 0x38, 0x52); // PMS 5, AMS 2
    for slot in [2u8, 3] {
        w(&mut y, 0xA0 + slot * 8, 0x80 | 2);
    }
    w(&mut y, 0x18, 0xC8);
    w(&mut y, 0x19, 0x60); // AMD
    w(&mut y, 0x19, 0xC0); // PMD
    w(&mut y, 0x1B, 2); // triangle
    w(&mut y, 0x28, 0x4A);
    w(&mut y, 0x08, 0x78);
    let mut buf = Vec::new();
    render(&mut y, 1.5, &mut buf);
    w(&mut y, 0x08, 0x00);
    render(&mut y, 0.3, &mut buf);
    // noise on ch 8 C2, sweeping NFRQ
    w(&mut y, 0x27, 0xC7);
    w(&mut y, 0x9F, 0x1F);
    w(&mut y, 0x7F, 0x10);
    w(&mut y, 0xBF, 0x00);
    w(&mut y, 0xFF, 0x0F);
    w(&mut y, 0x08, 0x47);
    for nf in (0..32u8).step_by(4) {
        w(&mut y, 0x0F, 0x80 | nf);
        render(&mut y, 0.15, &mut buf);
    }
    w(&mut y, 0x08, 0x07);
    render(&mut y, 0.3, &mut buf);
    write_wav("ym2151_lfo_noise.wav", rate, 2, &buf);
}

#[test]
#[ignore]
fn render_msm6295_phrases() {
    let mut rom = vec![0u8; 0x40000];
    let rate = 1_000_000 / 132;
    let mut next = 0x400u32;
    let mut add_phrase = |rom: &mut Vec<u8>, n: usize, pcm: &[i32]| {
        let mut enc = OkiAdpcm::new();
        let start = next;
        let mut addr = start as usize;
        for pair in pcm.chunks(2) {
            let hi = enc.encode(pair[0]);
            let lo = enc.encode(*pair.get(1).unwrap_or(&0));
            rom[addr] = hi << 4 | lo;
            addr += 1;
        }
        let end = addr as u32 - 1;
        next = addr as u32;
        let e = n * 8;
        rom[e..e + 6].copy_from_slice(&[
            (start >> 16) as u8,
            (start >> 8) as u8,
            start as u8,
            (end >> 16) as u8,
            (end >> 8) as u8,
            end as u8,
        ]);
    };
    // Phrase 1: 440 Hz sine with decay, 0.8 s.
    let sine: Vec<i32> = (0..(rate as usize * 8 / 10))
        .map(|i| {
            let t = i as f64 / rate as f64;
            (1800.0 * (-2.5 * t).exp() * (2.0 * std::f64::consts::PI * 440.0 * t).sin()) as i32
        })
        .collect();
    add_phrase(&mut rom, 1, &sine);
    // Phrase 2: decaying noise burst (snare-ish), 0.3 s.
    let mut x = 12345u32;
    let noise: Vec<i32> = (0..(rate as usize * 3 / 10))
        .map(|i| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let t = i as f64 / rate as f64;
            ((x as i32 >> 20) as f64 * (-12.0 * t).exp()) as i32
        })
        .collect();
    add_phrase(&mut rom, 2, &noise);

    let mut c = Msm6295::new(rom, 1_000_000, true);
    let mut buf: Vec<i16> = Vec::new();
    let play = |c: &mut Msm6295, secs: f64, buf: &mut Vec<i16>| {
        let mut tmp = vec![0i32; (secs * rate as f64) as usize];
        c.generate(&mut tmp);
        buf.extend(tmp.iter().map(|&s| s.clamp(-32768, 32767) as i16));
    };
    // Phrase 1 at each attenuation level on voice 1.
    for att in 0..9u8 {
        c.write(0x81);
        c.write(0x10 | att);
        play(&mut c, 0.5, &mut buf);
        c.write(0x08); // stop voice 1
    }
    // Snare pattern on voice 2 over the sine on voice 1.
    c.write(0x81);
    c.write(0x10);
    for _ in 0..4 {
        c.write(0x82);
        c.write(0x20);
        play(&mut c, 0.2, &mut buf);
    }
    play(&mut c, 0.6, &mut buf);
    write_wav("msm6295_phrases.wav", rate, 1, &buf);
}
