//! `cps3wav <zip> <from> <to> <out.wav>`: run with sound and write the
//! audio between two frames as a 48 kHz stereo WAV.
use aruancpsx::cps3::Cps3;
use std::io::Write;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Cps3::new(aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap());
    m.enable_sound();
    let (from, to): (u64, u64) = (a[2].parse().unwrap(), a[3].parse().unwrap());
    let mut pcm: Vec<i16> = Vec::new();
    while m.frame_count() < to {
        m.run_frame();
        let s = m.take_audio();
        if m.frame_count() > from {
            pcm.extend(s);
        }
        if m.frame_count() % 600 == 0 && m.frame_count() > from {
            let w = &pcm[pcm.len().saturating_sub(96_000 * 10 / 2 * 2 / 2)..];
            let rms = (w.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / w.len().max(1) as f64).sqrt();
            println!("frame {}: rms {rms:.0}", m.frame_count());
        }
    }
    let peak = pcm.iter().map(|s| (*s as i32).abs()).max().unwrap_or(0);
    let rms = (pcm.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / pcm.len().max(1) as f64).sqrt();
    let clip = pcm.iter().filter(|s| s.abs() >= 32767).count();
    println!("samples {} peak {peak} rms {rms:.0} clipped {clip}", pcm.len());
    let mut f = std::fs::File::create(&a[4]).unwrap();
    let data: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    let hz = aruancpsx::cps1::AUDIO_HZ;
    let mut h = Vec::new();
    h.extend(b"RIFF");
    h.extend((36 + data.len() as u32).to_le_bytes());
    h.extend(b"WAVEfmt ");
    h.extend(16u32.to_le_bytes());
    h.extend(1u16.to_le_bytes());
    h.extend(2u16.to_le_bytes());
    h.extend(hz.to_le_bytes());
    h.extend((hz * 4).to_le_bytes());
    h.extend(4u16.to_le_bytes());
    h.extend(16u16.to_le_bytes());
    h.extend(b"data");
    h.extend((data.len() as u32).to_le_bytes());
    f.write_all(&h).unwrap();
    f.write_all(&data).unwrap();
}
