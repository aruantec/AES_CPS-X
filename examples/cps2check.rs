//! Load every CPS-2 set in a directory and print the loader's log:
//! `cps2check <dir>`.
fn main() {
    let dir = std::env::args().nth(1).expect("usage: cps2check <dir>");
    let mut paths: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    for p in paths.iter().filter(|p| p.extension().is_some_and(|e| e == "zip")) {
        let name = p.file_stem().unwrap().to_string_lossy();
        match aruancpsx::cps2rom::load_cps2(p) {
            Ok(r) => {
                let rts = r.opcodes.chunks_exact(2).filter(|w| w == &[0x4E, 0x75]).count();
                println!("{name}: OK gfx {}K qs {}K z80 {}K, RTS {rts}", r.gfx.len() / 1024, r.qsound.len() / 1024, r.z80.len() / 1024);
                for l in &r.log {
                    println!("    {l}");
                }
            }
            Err(e) => println!("{name}: FAIL {e}"),
        }
    }
}
