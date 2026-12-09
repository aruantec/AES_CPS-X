//! Load every CPS-1 set in a directory and print the loader's
//! decisions: `cargo run --release --example romcheck -- <dir>`.
fn main() {
    let dir = std::env::args().nth(1).expect("usage: romcheck <dir>");
    let mut paths: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    for p in paths.iter().filter(|p| p.extension().is_some_and(|e| e == "zip")) {
        let name = p.file_stem().unwrap().to_string_lossy();
        match aruancpsx::rom::load_cps1(p) {
            Ok(r) => {
                println!(
                    "{name}: OK prog {}K gfx {}K z80 {}K oki {}K qs {}K",
                    r.program.len() / 1024, r.gfx.len() / 1024, r.z80.len() / 1024, r.oki.len() / 1024, r.qsound.len() / 1024
                );
                for l in &r.log {
                    println!("    {l}");
                }
            }
            Err(e) => println!("{name}: FAIL {e}"),
        }
    }
}
