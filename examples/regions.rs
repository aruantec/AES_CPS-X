fn main() {
    let a: Vec<String> = std::env::args().collect();
    let r = aruancpsx::rom::load_cps1(std::path::Path::new(&a[1])).unwrap();
    let k = aruancpsx::rom::classify_gfx(&r.gfx);
    let mut line = String::new();
    for (i, kind) in k.iter().enumerate() {
        let c = match kind { aruancpsx::rom::GfxKind::Tile8 => '8', aruancpsx::rom::GfxKind::Tile16 => 'B', aruancpsx::rom::GfxKind::Sprite16 => 'S', aruancpsx::rom::GfxKind::Tile32 => 'L', _ => '.' };
        line.push(c);
        if i % 16 == 15 { line.push(' '); }
    }
    println!("{} MB: {line}", r.gfx.len() >> 20);
}
