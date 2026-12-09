//! Program CRC per set: progcrc <dir>
fn main() {
    let dir = std::env::args().nth(1).unwrap();
    let mut v: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "zip")).collect();
    v.sort();
    for p in v {
        match aruancpsx::rom::load_cps1(&p) {
            Ok(r) => println!("{} {:08x}", p.file_name().unwrap().to_string_lossy(), crc32fast::hash(&r.program)),
            Err(_) => println!("{} fail", p.file_name().unwrap().to_string_lossy()),
        }
    }
}
