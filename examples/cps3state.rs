//! `cps3state <zip> <core.state> <dump dir>`: load an AES debug dump's
//! machine state and write its RAMs like `cps3run --dump`.
use aruancpsx::cps3::Cps3;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = Cps3::new(aruancpsx::cps3rom::load_cps3(std::path::Path::new(&a[1])).unwrap());
    m.load_state(&std::fs::read(&a[2]).unwrap()).unwrap();
    let d = &a[3];
    std::fs::create_dir_all(d).unwrap();
    for (n, b) in [("obj", &m.bus.objram), ("pal", &m.bus.palram), ("vregs", &m.bus.vregs), ("char", &m.bus.charram), ("ss", &m.bus.ssram), ("ssregs", &m.bus.ssregs)] {
        std::fs::write(format!("{d}/{n}.bin"), b).unwrap();
    }
}
