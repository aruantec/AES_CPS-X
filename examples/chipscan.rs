//! Per-chip content scores for loader calibration.
use aruancpsx::rom::*;
fn main() {
    for p in std::env::args().skip(1) {
        let chips = read_zip(std::path::Path::new(&p)).unwrap();
        println!("== {p}");
        for c in &chips {
            let sw: Vec<u8> = c.data.chunks_exact(2).flat_map(|w| [w[1], w[0]]).collect();
            println!("  {:16} {:>5}K code {:7.3} / swapped {:7.3}", c.name, c.data.len() / 1024, m68k_code_score(&c.data), m68k_code_score(&sw));
        }
    }
}
