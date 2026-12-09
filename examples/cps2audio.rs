//! Audio level per second of a CPS-2 set's attract mode, and a WAV of
//! it: `cps2audio <zip> <seconds> <out.wav>`.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = aruancpsx::cps2::Cps2::new(aruancpsx::cps2rom::load_cps2(std::path::Path::new(&a[1])).unwrap());
    m.enable_sound();
    let secs: usize = a[2].parse().unwrap();
    let mut all = Vec::new();
    for s in 0..secs {
        let mut sec = Vec::new();
        for _ in 0..60 {
            m.run_frame();
            sec.extend(m.take_audio());
        }
        let rms = (sec.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / sec.len().max(1) as f64).sqrt();
        println!("{s:3}s: rms {rms:7.1} samples {}", sec.len());
        all.extend(sec);
    }
    let rate = aruancpsx::cps1::AUDIO_HZ;
    let mut w = Vec::new();
    let data_len = (all.len() * 2) as u32;
    w.extend(b"RIFF"); w.extend((36 + data_len).to_le_bytes()); w.extend(b"WAVEfmt ");
    w.extend(16u32.to_le_bytes()); w.extend(1u16.to_le_bytes()); w.extend(2u16.to_le_bytes());
    w.extend(rate.to_le_bytes()); w.extend((rate * 4).to_le_bytes()); w.extend(4u16.to_le_bytes()); w.extend(16u16.to_le_bytes());
    w.extend(b"data"); w.extend(data_len.to_le_bytes());
    for v in all { w.extend(v.to_le_bytes()); }
    std::fs::write(&a[3], w).unwrap();
}
