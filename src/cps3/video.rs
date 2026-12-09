//! CPS-3 video: the object list in sprite RAM (sprites and tilemap
//! bands), drawn from character RAM, then the fixed "SS" text layer.
//!
//! Layout as read off the games' object RAM:
//! - Master list at 0x0, 16-byte entries until bits 28-31 = 8: word 0 =
//!   position-register select (bits 28-30), sprite count (bits 16-24),
//!   sub-list start (bits 4-14, × 0x100 bytes); word 1 = x (bits 16-25)
//!   / y (bits 0-9); word 2 = global attributes (bit 30 use global
//!   6-bit flag, 29 use global palette, 28 / 27 flip every sprite's
//!   pixels x / y (places stay as stored), 25 global
//!   6-bit flag, 16-24 global palette).
//! - Sub-list entries, 16 bytes: word 0 = tile (bits 17-31), flip x / y
//!   (12 / 11), 6-bit pixels (9), palette (0-8); word 1 = x / y of the
//!   sprite's centre less 8 (a 16-pixel sprite's corner); word 2
//!   = draw height - 1 (bits 24-30), draw width - 1 (16-22), tiles
//!   high (bits 2-3) / wide (0-1) as 8, 1, 2, 4. Wide code 0 marks a
//!   tilemap band instead: layer in bits 4-5.
//! - Tiles are 16x16 8-bit pixels (256 bytes) in character RAM, a
//!   sprite's tiles column-major. Pixel 0 is transparent; 6-bit tiles
//!   use 64-colour palettes, 8-bit ones 256.
//! - Sprite space is 1024x1024 with y pointing up: an object at y
//!   covers screen rows -y - height .. -y.

use super::Bus3;

/// Visible size from the CRTC registers (0x040C0060-0x76).
pub fn screen_size(b: &Bus3) -> (usize, usize) {
    let v = |o: usize| u16::from_be_bytes([b.vregs[o], b.vregs[o + 1]]) as usize;
    let w = v(0x64).saturating_sub(v(0x62));
    let h = v(0x74).saturating_sub(v(0x72));
    let w = if (256..=512).contains(&w) { w } else { 384 };
    let h = if (192..=256).contains(&h) { h } else { 224 };
    (w, h)
}

fn rd32(m: &[u8], i: usize) -> u32 {
    let i = i & (m.len() - 1) & !3;
    u32::from_be_bytes([m[i], m[i + 1], m[i + 2], m[i + 3]])
}

/// A 10-bit sprite-space coordinate as a signed offset.
fn wrap(v: i32) -> i32 {
    let v = v & 0x3FF;
    if v >= 0x200 { v - 0x400 } else { v }
}

struct Frame<'a> {
    px: &'a mut [u32],
    w: i32,
    h: i32,
    /// Screen line of the buffer's first row (negative: the zoomed
    /// source area starts above the visible screen).
    top: i32,
    pal: &'a [u8],
}

/// Where a sprite-space coordinate `v` (with `size` pixels after it)
/// lands in a buffer starting at `origin`: coordinates wrap at 1024, an
/// object straddling the buffer's start comes out negative.
fn place(v: i32, origin: i32, size: i32) -> i32 {
    let r = (v - origin) & 0x3FF;
    if r > 0x400 - size { r - 0x400 } else { r }
}

/// The full-screen zoom (CRTC words 0x6E / 0x7E, 0x40 = 1:1): screen
/// pixel (x, y) shows the picture at (x * zx / 64, (y + 16) * zy / 64 -
/// 16) — anchored 16 lines above the visible top. Read off Red Earth's
/// intro zoom, where the game re-centres its objects by exactly
/// 192 * (1 - z / 64) across and 128 * (1 - z / 64) down. The text layer
/// is not zoomed.
pub fn zoom(b: &Bus3) -> (u32, u32) {
    let v = |o: usize| u32::from(u16::from_be_bytes([b.vregs[o], b.vregs[o + 1]]));
    (v(0x6E), v(0x7E))
}

/// Lines above the visible screen the zoom is anchored at.
const ZOOM_TOP: i32 = 16;

impl Frame<'_> {
    fn colour(&self, i: usize) -> u32 {
        let i = (i & 0x1_FFFF) * 2;
        let c = u16::from_be_bytes([self.pal[i], self.pal[i + 1]]) as u32;
        // xBGR555: red in the low bits (Ryu's skin and gloves come out
        // tan and red only this way; RGB order paints them blue).
        let ex = |v: u32| (v << 3) | (v >> 2);
        ex(c & 31) << 16 | ex(c >> 5 & 31) << 8 | ex(c >> 10 & 31)
    }
}

/// One sprite (or band) after the master entry is applied.
struct Obj {
    tile: u32,
    pal: usize,
    six: bool,
    flip_x: bool,
    flip_y: bool,
    /// Top-left in the buffer.
    x: i32,
    y: i32,
    /// Drawn size.
    dw: i32,
    dh: i32,
    /// Tiles across / down.
    tw: i32,
    th: i32,
}

const TILES: [i32; 4] = [8, 1, 2, 4];

pub fn render(b: &Bus3, px: &mut [u32]) -> (usize, usize) {
    render_layers(b, px, 7)
}

/// `render` limited to some layers: bit 0 sprites, 1 tilemap bands,
/// 2 the text layer (debug views).
pub fn render_layers(b: &Bus3, px: &mut [u32], show: u8) -> (usize, usize) {
    let (w, h) = screen_size(b);
    let (zx, zy) = zoom(b);
    if (zx, zy) == (0x40, 0x40) {
        let px = &mut px[..w * h];
        px.fill(0);
        let mut f = Frame { px, w: w as i32, h: h as i32, top: 0, pal: &b.palram };
        draw_objects(b, &mut f, show);
        if show & 4 != 0 {
            draw_text(b, &mut f);
        }
        return (w, h);
    }
    // Zoomed: draw the source area 1:1 off screen, then scale it.
    let sw = ((w as u32 * zx).div_ceil(64)).clamp(1, 1024) as usize;
    let sh = (((h as u32 + ZOOM_TOP as u32) * zy).div_ceil(64)).clamp(1, 1024) as usize;
    let mut src = vec![0u32; sw * sh];
    {
        let mut f = Frame { px: &mut src, w: sw as i32, h: sh as i32, top: -ZOOM_TOP, pal: &b.palram };
        draw_objects(b, &mut f, show);
    }
    for y in 0..h {
        let sy = (((y as u32 + ZOOM_TOP as u32) * zy / 64) as usize).min(sh - 1);
        for x in 0..w {
            let sx = ((x as u32 * zx / 64) as usize).min(sw - 1);
            px[y * w + x] = src[sy * sw + sx];
        }
    }
    if show & 4 != 0 {
        let mut f = Frame { px: &mut px[..w * h], w: w as i32, h: h as i32, top: 0, pal: &b.palram };
        draw_text(b, &mut f);
    }
    (w, h)
}

/// The object list (sprites and tilemap bands) into `f`.
fn draw_objects(b: &Bus3, f: &mut Frame, show: u8) {
    let obj = &b.objram;
    for m in 0..0x200 {
        let e = m * 16;
        let (w0, w1, w2) = (rd32(obj, e), rd32(obj, e + 4), rd32(obj, e + 8));
        if w0 >> 28 == 8 {
            break;
        }
        let count = (w0 >> 16 & 0x1FF) as usize;
        let start = ((w0 >> 4 & 0x7FF) as usize) * 0x100;
        let g = (w0 >> 28 & 7) as usize * 4;
        let gs = u32::from_be_bytes([b.vregs[g], b.vregs[g + 1], b.vregs[g + 2], b.vregs[g + 3]]);
        let mx = (w1 >> 16 & 0x3FF) as i32 + (gs >> 16 & 0x3FF) as i32;
        let my = (w1 & 0x3FF) as i32 + (gs & 0x3FF) as i32;
        let (g_six_sel, g_pal_sel) = (w2 & 0x4000_0000 != 0, w2 & 0x2000_0000 != 0);
        let (g_fx, g_fy) = (w2 & 0x1000_0000 != 0, w2 & 0x0800_0000 != 0);
        let g_six = w2 & 0x0200_0000 != 0;
        let g_pal = (w2 >> 16 & 0x1FF) as usize;
        for k in 0..count {
            let s = start + k * 16;
            let (a, p, c) = (rd32(obj, s), rd32(obj, s + 4), rd32(obj, s + 8));
            let dw = (c >> 16 & 0x7F) as i32 + 1;
            let dh = (c >> 24 & 0x7F) as i32 + 1;
            // Positions name a sprite's centre less 8 (so a 16-pixel
            // sprite's corner): pieces of 16, 32 and 64 pixels assembled
            // from one master tile up seamlessly only this way.
            let sx = wrap((p >> 16) as i32) + 8;
            let sy = wrap(p as i32) + 8;
            // The group flips turn each sprite's pixels around and leave
            // the places as stored — the games store a flipped group's
            // places already mirrored (mirroring them again shatters
            // the fighters). The art faces left: a P1 fighter on the
            // left carries the flip to face right.
            if c & 3 == 0 {
                if show & 2 == 0 {
                    continue;
                }
                // A band's y is its top line (sprite space points up).
                let top = place(-(my + wrap(p as i32)), f.top, dh);
                draw_band(b, f, (c >> 4 & 3) as usize, top, dh);
                continue;
            }
            let x = place(mx + sx - dw / 2, 0, dw);
            let y = place(-(my + sy) - dh / 2, f.top, dh);
            let o = Obj {
                tile: a >> 17,
                pal: if g_pal_sel { g_pal } else { (a & 0x1FF) as usize },
                six: if g_six_sel { g_six } else { a & 0x200 != 0 },
                flip_x: (a & 0x1000 != 0) ^ g_fx,
                flip_y: (a & 0x800 != 0) ^ g_fy,
                x,
                y,
                dw,
                dh,
                tw: TILES[(c & 3) as usize],
                th: TILES[(c >> 2 & 3) as usize],
            };
            if show & 1 != 0 {
                draw_obj(b, f, &o);
            }
        }
    }
}

fn draw_obj(b: &Bus3, f: &mut Frame, o: &Obj) {
    let (sw, sh) = (o.tw * 16, o.th * 16);
    let base = if o.six { o.pal * 64 } else { o.pal * 256 };
    for dy in 0..o.dh {
        let y = o.y + dy;
        if !(0..f.h).contains(&y) {
            continue;
        }
        let mut v = dy * sh / o.dh;
        if o.flip_y {
            v = sh - 1 - v;
        }
        for dx in 0..o.dw {
            let x = o.x + dx;
            if !(0..f.w).contains(&x) {
                continue;
            }
            let mut u = dx * sw / o.dw;
            if o.flip_x {
                u = sw - 1 - u;
            }
            let t = o.tile as i32 + (u / 16) * o.th + v / 16;
            let pix = b.charram[((t as usize) * 256 + (v as usize % 16) * 16 + u as usize % 16) & (super::CHAR_RAM - 1)];
            let pix = if o.six { pix & 0x3F } else { pix };
            if pix != 0 {
                f.px[(y * f.w + x) as usize] = f.colour(base + pix as usize);
            }
        }
    }
}

/// A tilemap band: buffer rows y .. y + h of layer `n` (64x64 16x16
/// cells at object RAM (reg 2 bits 16-22) << 12, scroll in reg 0, on
/// when reg 1 bit 15; bit 14 adds per-line x scroll from (reg 2 bits
/// 24-30) << 12).
fn draw_band(b: &Bus3, f: &mut Frame, n: usize, y: i32, h: i32) {
    let r = 0x20 + n * 0x10;
    let reg = |i: usize| u32::from_be_bytes([b.vregs[r + i], b.vregs[r + i + 1], b.vregs[r + i + 2], b.vregs[r + i + 3]]);
    let (r0, r1, r2) = (reg(0), reg(4), reg(8));
    if r1 & 0x8000 == 0 {
        return;
    }
    let map = ((r2 >> 16 & 0x7F) as usize) << 12;
    let lines = ((r2 >> 24 & 0x7F) as usize) << 12;
    let (scx, scy) = ((r0 >> 16) as i32, (r0 & 0xFFFF) as i32);
    for dy in 0..h {
        let sy = y + dy;
        if !(0..f.h).contains(&sy) {
            continue;
        }
        // Scroll counts from 4 lines above the screen: the games scroll
        // full-screen maps to 0x2FC so that the screen starts on tile row
        // 0x300 — without the 4 a parked picture's last lines showed at
        // the top of 3rd Strike's title.
        let row = (sy + f.top + scy + 4) & 0x3FF;
        let mut lx = scx;
        if r1 & 0x4000 != 0 {
            lx += (rd32(&b.objram, lines + (row as usize) * 4) >> 16) as i32;
        }
        for sx in 0..f.w {
            let col = (sx + lx) & 0x3FF;
            let cell = rd32(&b.objram, map + ((row as usize / 16) * 64 + col as usize / 16) * 4);
            let six = cell & 0x200 != 0;
            let (mut u, mut v) = (col % 16, row % 16);
            if cell & 0x1000 != 0 {
                u = 15 - u;
            }
            if cell & 0x800 != 0 {
                v = 15 - v;
            }
            let t = (cell >> 17) as usize;
            let pix = b.charram[(t * 256 + v as usize * 16 + u as usize) & (super::CHAR_RAM - 1)];
            let pix = if six { pix & 0x3F } else { pix };
            if pix != 0 {
                let pal = (cell & 0x1FF) as usize;
                let base = if six { pal * 64 } else { pal * 256 };
                f.px[(sy * f.w + sx) as usize] = f.colour(base + pix as usize);
            }
        }
    }
}

/// The text layer's first 16-colour palette: bank register 0x05050024
/// × 512 colours (3rd Strike sets 0xFF — colour 0x1FE00, where its boot
/// DMA loads them; JoJo's Venture 0xBF).
pub fn text_pal(b: &Bus3) -> usize {
    usize::from(b.ssregs[0x25]) * 32
}

/// The text layer's first visible line: (scroll register 0x05050020 +
/// 0x18) mod 512 — attract screens set 0xFEE8 (line 256: their credit
/// text sits in rows 32-59), fights 0xFFE8 (line 0: the HUD in rows
/// 0-27, with rows 32+ a solid black mask that must stay off screen).
pub fn text_line0(b: &Bus3) -> usize {
    let scroll = u16::from_be_bytes([b.ssregs[0x20], b.ssregs[0x21]]);
    usize::from(scroll.wrapping_add(0x18)) & 0x1FF
}

/// The SS text layer: 64x64 cells of (code, attribute) at 0x05040000,
/// 8x8 4-bit tiles at 0x05048000 (two pixels per word's low byte, left
/// pixel in the low nibble). Attribute bits 1-5 pick the palette
/// (`text_pal`), bit 7 flips the cell left-right (the fight HUD's right
/// half mirrors its left with it); bits 0 and 6 are not known.
fn draw_text(b: &Bus3, f: &mut Frame) {
    let ss = &b.ssram;
    let line0 = text_line0(b);
    let pal0 = text_pal(b);
    for sy in 0..f.h {
        let line = (sy as usize + line0) & 0x1FF;
        let row = line / 8;
        for sx in 0..f.w {
            let col = (sx as usize / 8) & 63;
            let c = (row * 64 + col) * 4;
            let code = u16::from_be_bytes([ss[c], ss[c + 1]]) as usize;
            let attr = u16::from_be_bytes([ss[c + 2], ss[c + 3]]) as usize;
            if code >= 512 {
                continue;
            }
            let (mut x, y) = (sx as usize % 8, line % 8);
            if attr & 0x80 != 0 {
                x = 7 - x;
            }
            let byte = ss[0x8000 + code * 64 + y * 8 + (x / 2) * 2 + 1];
            let v = (byte >> (4 * (x % 2))) & 15;
            if v != 0 {
                let pal = pal0 + (attr >> 1 & 0x1F);
                f.px[(sy * f.w + sx) as usize] = f.colour(pal * 16 + v as usize);
            }
        }
    }
}
