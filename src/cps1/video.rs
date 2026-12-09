//! CPS-1 video: the CPS-A (addresses, scroll, palette DMA) and CPS-B
//! (layer order, priority masks, palette page enables) register files
//! and the frame compositor.
//!
//! Hardware coordinates: the visible window is x 64..448, y 16..240
//! of a 512×262 raster. Graphics are in the loader's 64-bit row
//! format (see `rom`): 8 bytes = 16 pixels, bytes 0..3 the left half,
//! byte 0 the lowest bitplane, bit 7 the leftmost pixel. Pen 15 is
//! transparent on every layer.

pub const WIDTH: usize = 384;
pub const HEIGHT: usize = 224;
const X0: i32 = 64;
const Y0: i32 = 16;
const TRANSPARENT: u8 = 15;
/// "No pixel" marker in the priority overlay (colours are 24-bit).
const NO_PIXEL: u32 = u32::MAX;

/// CPS-A register word offsets (from 0x800100).
pub mod a {
    pub const OBJ_BASE: usize = 0x00;
    pub const SCROLL1_BASE: usize = 0x01;
    pub const SCROLL2_BASE: usize = 0x02;
    pub const SCROLL3_BASE: usize = 0x03;
    pub const OTHER_BASE: usize = 0x04;
    pub const PALETTE_BASE: usize = 0x05;
    pub const SCROLL1_X: usize = 0x06;
    pub const SCROLL1_Y: usize = 0x07;
    pub const SCROLL2_X: usize = 0x08;
    pub const SCROLL2_Y: usize = 0x09;
    pub const SCROLL3_X: usize = 0x0A;
    pub const SCROLL3_Y: usize = 0x0B;
    pub const ROWSCROLL_OFFS: usize = 0x10;
    pub const VIDEO_CTRL: usize = 0x11;
}

/// Which CPS-B word registers the board uses for what. Each CPS-B
/// revision puts them at different offsets; they are learned from
/// the game's own writes (see `CpsB::observe_write`).
#[derive(Clone, Copy, Default, Debug)]
pub struct CpsBMap {
    pub layer_ctrl: Option<usize>,
    pub palette_ctrl: Option<usize>,
    /// Board ID register and the value the game checks for.
    pub id: Option<(usize, u16)>,
    /// Multiply unit: (factor, factor, product high word, product low
    /// word) registers.
    pub mul: Option<(usize, usize, usize, usize)>,
    /// Tile priority mask registers for tile groups 0..3 (see
    /// `find_priority_masks`).
    pub prio: Option<[Option<usize>; 4]>,
}

/// Find the tile-priority mask registers: the game copies its four
/// pen masks into CPS-B in one run of four `MOVE.W <ea>,$8001xx`
/// writes, read from four consecutive RAM words (`d16(An)` with
/// displacements d..d+6, or `(An)+`). The source order is the group
/// order — the registers themselves sit in a different, board-specific
/// order (Final Fight: 13/18/14/19, Knights: 13/12/11/10). Some games
/// keep the layer control word first in the same RAM block (Strider,
/// 1941: layer, then groups 1..3); group 0 then has no mask (nothing
/// in it outranks the sprites).
pub fn find_priority_masks(program: &[u8]) -> Option<[Option<usize>; 4]> {
    let w = |o: usize| program.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    // One write at `o`: (register, source displacement or sequence
    // index, instruction length).
    let write = |o: usize, seq: i32| -> Option<(usize, i32, usize)> {
        let op = w(o)?;
        if op & 0xFFC0 != 0x33C0 {
            return None;
        }
        let (key, ext) = match (op >> 3) & 7 {
            3 => (seq * 2, 0),
            5 => (w(o + 2)? as i16 as i32, 2),
            _ => return None,
        };
        let at = o + 2 + ext;
        (w(at)? == 0x0080).then_some(())?;
        let a = w(at + 2)? as usize;
        (0x140..0x180).contains(&a).then_some(((a - 0x140) / 2, key, at + 4 - o))
    };
    // Registers the program loads with an immediate layer-order value.
    let mut layer_regs = [false; 32];
    let mut o = 0;
    while o + 8 <= program.len() {
        if w(o) == Some(0x33FC) && w(o + 4) == Some(0x0080) {
            let (v, a) = (w(o + 2).unwrap_or(0), w(o + 6).unwrap_or(0) as usize);
            if v != 0 && is_layer_order(v) && (0x140..0x180).contains(&a) {
                layer_regs[(a - 0x140) / 2] = true;
            }
        }
        o += 2;
    }
    let mut o = 0;
    while o + 32 <= program.len() {
        let mut run = Vec::with_capacity(4);
        let mut q = o;
        while run.len() < 4 {
            let Some((reg, key, len)) = write(q, run.len() as i32) else { break };
            run.push((key, reg));
            q += len;
        }
        if run.len() == 4 {
            run.sort();
            let consecutive = run.windows(2).all(|p| p[1].0 == p[0].0 + 2);
            let regs = [run[0].1, run[1].1, run[2].1, run[3].1];
            let distinct = (0..4).all(|i| (0..i).all(|j| regs[i] != regs[j]));
            if consecutive && distinct {
                return Some(if layer_regs[regs[0]] {
                    [None, Some(regs[1]), Some(regs[2]), Some(regs[3])]
                } else {
                    regs.map(Some)
                });
            }
        }
        o += 2;
    }
    None
}

/// Find the CPS-B multiply unit in a program: two word writes to
/// adjacent CPS-B registers (`MOVE.W Dn/#imm,$8001xx`) immediately
/// followed by a read (`MOVE.W`/`MOVE.L $8001yy,Dn`) of one of the two
/// registers next to them — the 32-bit product, its low word adjacent
/// to the factors. Each board revision puts the unit elsewhere
/// (Knights: factors 2/3, product hi/lo 0/1; King of Dragons: factors
/// 14/15, product 12/13; SF2 CE/Hyper Fighting: factors 0/1, product
/// lo/hi 2/3 — above the factors), so it is read off the game's own
/// use of it; the most frequent placement wins. Returns (factor,
/// factor, high-word register, low-word register).
pub fn find_multiplier(program: &[u8]) -> Option<(usize, usize, usize, usize)> {
    let w = |o: usize| program.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let reg_at = |o: usize| -> Option<usize> {
        (w(o)? == 0x0080).then_some(())?;
        let a = w(o + 2)? as usize;
        (0x140..0x180).contains(&a).then(|| (a - 0x140) / 2)
    };
    // A CPS-B word write at `o`: (register, instruction length).
    let write = |o: usize| -> Option<(usize, usize)> {
        match w(o)? {
            0x33C0..=0x33C7 => Some((reg_at(o + 2)?, 6)),
            0x33FC => Some((reg_at(o + 4)?, 8)),
            _ => None,
        }
    };
    let mut votes: std::collections::HashMap<(usize, usize, usize, usize), u32> = Default::default();
    let mut o = 0;
    while o + 20 <= program.len() {
        if let Some((a, la)) = write(o) {
            if let Some((b, lb)) = write(o + la) {
                let r = o + la + lb;
                let op = w(r).unwrap_or(0);
                let is_read = op & 0xF1FF == 0x3039 || op & 0xF1FF == 0x2039;
                let (lo_f, hi_f) = (a.min(b), a.max(b));
                if a.abs_diff(b) == 1 && is_read {
                    if let Some(c) = reg_at(r + 2) {
                        if lo_f >= 2 && (c == lo_f - 2 || c == lo_f - 1) {
                            // Below the factors: high word furthest.
                            *votes.entry((hi_f, lo_f, lo_f - 2, lo_f - 1)).or_default() += 1;
                        } else if c == hi_f + 1 || c == hi_f + 2 {
                            // Above the factors.
                            *votes.entry((hi_f, lo_f, hi_f + 2, hi_f + 1)).or_default() += 1;
                        }
                    }
                }
            }
        }
        o += 2;
    }
    votes.into_iter().max_by_key(|&(k, n)| (n, std::cmp::Reverse(k))).map(|(k, _)| k)
}

/// Find the CPS-B ID check in a program: a word read of a CPS-B
/// register into Dn (`MOVE.W $8001xx,Dn`) followed within a few
/// instructions by `CMPI.W #id,Dn`. The game states the ID it expects;
/// answering with it is the board identifying itself.
///
/// Registers in `skip` are passed over: a compare against the
/// multiplier's product register is its self-test (3 Wonders checks
/// `5 * 15 == 0x4B` before its real ID check), not the board ID.
pub fn find_id_check(program: &[u8], skip: &[usize]) -> Option<(usize, u16)> {
    let w = |o: usize| program.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let mut o = 0;
    while o + 6 <= program.len() {
        let op = w(o)?;
        if op & 0xF1FF == 0x3039 && w(o + 2) == Some(0x0080) {
            let addr = w(o + 4)? as usize;
            if (0x140..0x180).contains(&addr) {
                let dn = (op >> 9) & 7;
                // Scan ahead for CMPI.W #imm,Dn (skipping ANDI.W masks).
                let mut q = o + 6;
                while q < o + 6 + 12 {
                    let i = w(q)?;
                    if i == 0x0C40 | dn {
                        let reg = (addr - 0x140) / 2;
                        if skip.contains(&reg) {
                            break;
                        }
                        return Some((reg, w(q + 2)?));
                    }
                    q += if i & 0xFFF8 == 0x0240 { 4 } else { 2 };
                }
            }
        }
        o += 2;
    }
    None
}

pub struct CpsB {
    pub regs: [u16; 32],
    pub map: CpsBMap,
    /// Writes seen per register, for the layer-control heuristic.
    layer_votes: [u16; 32],
    /// Layer-enable bits (layer control bits 1..5) the game has used.
    enable_mask: u16,
    /// The enable bit of the text (scroll1) layer: the lone bit set
    /// when a game shows a text-only screen (boot / warning screens).
    text_bit: u16,
}

impl Default for CpsB {
    fn default() -> Self {
        // Registers the game never writes read back as an idle bus
        // (all ones) — that includes the active-low player 3/4 input
        // ports, which must not read as "every button held".
        Self { regs: [0xFFFF; 32], map: CpsBMap::default(), layer_votes: [0; 32], enable_mask: 0, text_bit: 0 }
    }
}

/// Bits 6..13 of a layer-control value are four 2-bit layer ids
/// (bottom→top) — a permutation of 0..3 on every board.
pub fn is_layer_order(v: u16) -> bool {
    let f = |k: u16| (v >> (6 + 2 * k)) & 3;
    let mut seen = 0u8;
    for k in 0..4 {
        seen |= 1 << f(k);
    }
    seen == 0xF
}

impl CpsB {
    pub fn observe_write(&mut self, reg: usize, v: u16) {
        self.regs[reg] = v;
        if Some(reg) == self.map.id.map(|i| i.0) {
            return;
        }
        if is_layer_order(v) && v != 0 {
            self.layer_votes[reg] = self.layer_votes[reg].saturating_add(1);
            let best = (0..32).max_by_key(|&r| self.layer_votes[r]).unwrap();
            self.map.layer_ctrl = Some(best);
        }
        if self.map.layer_ctrl == Some(reg) {
            // Every write to the identified register counts, valid
            // order or not (Ghouls' 0x1284 leaves scroll3 out of the
            // order and turns only scroll2 on). The all-bits value some
            // boards write at boot says nothing about which bits exist.
            let en = v & 0x3E;
            if en != 0x3E {
                self.enable_mask |= en;
            }
            if en.count_ones() == 1 && self.text_bit == 0 {
                self.text_bit = en;
            }
        } else if v != 0 && v <= 0x3F && self.map.layer_ctrl != Some(reg) && !self.map.prio.is_some_and(|p| p.contains(&Some(reg))) {
            // Palette page enables: a 6-bit mask.
            self.map.palette_ctrl.get_or_insert(reg);
        }
    }

    /// Value the CPU reads from register `reg`.
    pub fn read(&self, reg: usize) -> u16 {
        if let Some((r, v)) = self.map.id {
            if r == reg {
                return v;
            }
        }
        if let Some((fa, fb, hi, lo)) = self.map.mul {
            if reg == hi || reg == lo {
                let p = u32::from(self.regs[fa]) * u32::from(self.regs[fb]);
                return if reg == hi { (p >> 16) as u16 } else { p as u16 };
            }
        }
        self.regs[reg]
    }

    /// Layer order bottom→top: 0 sprites, 1 scroll1, 2 scroll2, 3 scroll3.
    /// The four slots are taken as written once the register is known:
    /// a layer in no slot is not drawn, one in two slots draws once (at
    /// the lower). Ghouls' throne room writes [2, 2, 0, 1] — scroll3
    /// out; read as "invalid", the default order drew stale layers.
    pub fn layer_order(&self) -> Vec<u8> {
        let v = match self.map.layer_ctrl {
            Some(r) if self.regs[r] != 0xFFFF => self.regs[r],
            _ => 0b11_10_01_00 << 6,
        };
        let mut out: Vec<u8> = Vec::with_capacity(4);
        for k in 0..4 {
            let l = (v >> (6 + 2 * k) & 3) as u8;
            if !out.contains(&l) {
                out.push(l);
            }
        }
        out
    }

    /// Whether scroll `layer` (1..=3) is switched on. Each board wires
    /// the enable bits differently; games clear them all for screen
    /// transitions (stale tilemaps must not show then), and a lone bit
    /// is the text layer's. Until the game has used any, everything
    /// is on.
    pub fn scroll_enabled(&self, layer: u8) -> bool {
        let Some(r) = self.map.layer_ctrl else { return true };
        if self.enable_mask == 0 {
            return true;
        }
        let v = self.regs[r] & self.enable_mask;
        match (v, self.text_bit) {
            (0, _) => false,
            (v, 0) => match self.middle_bit() {
                // Text bit not seen yet (Dynasty Wars shows its lone
                // 0x08 only after the intro's first 0x0A scene): with
                // three adjacent bits the text bit is an end one, so
                // scroll2 is the middle; the ends stay shared by
                // scroll1 and scroll3 until the text bit is known.
                Some(mid) if layer == 2 => v & mid != 0,
                Some(mid) => v & !mid != 0,
                None => true,
            },
            (v, t) if layer == 1 => v & t != 0,
            (v, t) => match self.scroll_bits() {
                Some((b2, b3)) => v & if layer == 2 { b2 } else { b3 } != 0,
                None => v & !t != 0,
            },
        }
    }

    /// The middle one of exactly three adjacent enable bits used.
    fn middle_bit(&self) -> Option<u16> {
        let m = self.enable_mask;
        let low = m & m.wrapping_neg();
        (m.count_ones() == 3 && m == low * 7).then_some(low << 1)
    }

    /// Debug: the enable bits learned so far.
    pub fn enable_report(&self) -> String {
        format!("used {:02x}, text {:02x}, scroll2/scroll3 {:02x?}", self.enable_mask, self.text_bit, self.scroll_bits())
    }

    /// The enable bits of scroll2 and scroll3, once the game has used
    /// exactly two besides the text bit: scroll2's is the one nearer the
    /// text bit. Read off the boards' own scenes — Dynasty Wars (text
    /// 0x08; its intro's 0x0A hides the half-copied arm on scroll2 and
    /// keeps the horsemen on scroll3, 0x0E adds the arm), Ghouls (text
    /// 0x02; the throne room's 0x04 is scroll2 alone), Three Wonders
    /// (text 0x20, scroll2 0x08 / scroll3 0x04). Equal distances stay
    /// undecided: both on whenever either is.
    pub fn scroll_bits(&self) -> Option<(u16, u16)> {
        let t = self.text_bit;
        let rest = self.enable_mask & !t;
        if t == 0 || rest.count_ones() != 2 {
            return None;
        }
        let lo = rest & rest.wrapping_neg();
        let hi = rest & !lo;
        let d = |b: u16| (b.trailing_zeros() as i32 - t.trailing_zeros() as i32).abs();
        match d(lo).cmp(&d(hi)) {
            std::cmp::Ordering::Less => Some((lo, hi)),
            std::cmp::Ordering::Greater => Some((hi, lo)),
            std::cmp::Ordering::Equal => None,
        }
    }

    /// Pen mask of tile priority group `g`: pens whose bit is set draw
    /// over the sprites.
    pub fn priority_mask(&self, g: usize) -> u16 {
        // A "mask" register that turns out to be the layer control is
        // a copy run that starts with the layer word (Warriors of
        // Fate: its only immediate layer write, 0x121C at init, isn't a
        // valid layer order, so the static scan can't tell) — that
        // group has no mask.
        // A register still at its power-on idle value (never written)
        // has no mask: U.N. Squadron's select screen runs before it sets
        // any, and 0xFFFF put every background pen over the sprites
        // (planes and the selection marker invisible).
        self.map
            .prio
            .and_then(|p| p[g])
            .filter(|&r| Some(r) != self.map.layer_ctrl && self.regs[r] != 0xFFFF)
            .map_or(0, |r| self.regs[r] & 0x7FFF)
    }

    pub fn palette_pages(&self) -> u16 {
        self.map.palette_ctrl.map_or(0x3F, |r| self.regs[r] & 0x3F)
    }
}

/// 16-bit CPS colour → 0x00RRGGBB. Bits 12-15 brightness, then 4-bit
/// R, G, B. Brightness scales from 15/45 (dimmest) to 45/45.
pub fn rgb(c: u16) -> u32 {
    let bright = 15 + 2 * (c >> 12) as u32;
    let ch = |n: u32| (n * 0x11 * bright / 45).min(255);
    let (r, g, b) = (ch((c >> 8 & 15) as u32), ch((c >> 4 & 15) as u32), ch((c & 15) as u32));
    r << 16 | g << 8 | b
}

pub struct Video {
    pub a: [u16; 32],
    pub b: CpsB,
    /// 6 pages × 512 colours: sprites, scroll1, scroll2, scroll3,
    /// stars 1, stars 2.
    pub palette: Vec<u32>,
    /// Sprite list latched at vblank.
    pub obj_latch: Vec<u16>,
    /// CPS-2: the displayed object list (x, y, code, attr per entry, up
    /// to its end marker) and the object origin (registers 0x400008 /
    /// 0x40000A: the raster position of the visible top-left). When
    /// set it replaces the CPS-1 object list.
    pub cps2_objs: Option<Vec<[u16; 4]>>,
    /// CPS-2: scroll layers' graphics addresses have these bits forced
    /// on (address 23: scroll tiles live in the upper half of the
    /// 16 MiB space — HSF2's scroll3 codes already reach 11 MiB and
    /// stay there, X-Men COTA's start near 0 and land at 8 MiB). No
    /// bank routing.
    pub cps2_scroll_base: Option<usize>,
    pub cps2_origin: (i32, i32),
    /// CPS-2 layer priorities (object register 0x400004): nibble n is
    /// the priority of layer n (1-3 the scroll layers).
    pub cps2_pri: u16,
    /// CPS-2 raster effects: the scroll registers (CPS-A 0x06-0x0B) as
    /// they were on each visible line (raster interrupts rewrite them
    /// mid-frame). Empty = the current registers for every line.
    pub line_scroll: Vec<[u16; 6]>,
    /// Debug: bit n hides layer n (0 sprites, 1-3 scroll layers).
    pub hide: u8,
    /// Tile structure per graphics region (from `rom::classify_gfx`).
    regions: Vec<crate::rom::GfxKind>,
    /// Per layer (0 sprites, 1..=3 scroll) and addressed 2 MiB group: the group
    /// the fetch is routed to (see `tile_addr`).
    routes: [Vec<Option<usize>>; 4],
    /// Per layer and region: whether the layer may draw from it.
    allowed: [Vec<bool>; 4],
    /// Scroll2 bank routes learned from the game's own tilemap (see
    /// `vote_routes`), per addressed 2 MiB group; override `routes`.
    learned: Vec<Option<usize>>,
    /// Sprite fetches landing in a region that is plainly another
    /// layer's art (8×8 text, 32×32) go to the group holding sprite art
    /// at the same offset, per 64 KiB region (see `set_regions`).
    sprite_alt: Vec<Option<usize>>,
    /// Edge-continuity votes: `[addressed group][target group]` =
    /// (matching edge pixels, compared edge pixels).
    votes: Vec<[(u32, u32); 16]>,
}

impl Video {
    /// Serialize register files, the learned CPS-B layout, palette and
    /// the latched sprite list. Graphics routing is derived from the
    /// ROM at construction and isn't saved.
    pub fn save(&self, w: &mut aruan_snap::Writer) {
        w.u16s(&self.a);
        w.u16s(&self.b.regs);
        w.u16s(&self.b.layer_votes);
        w.opt(self.b.map.layer_ctrl);
        w.opt(self.b.map.palette_ctrl);
        w.opt(self.b.map.id.map(|(r, _)| r));
        w.u16(self.b.map.id.map_or(0, |(_, v)| v));
        w.u16(self.b.enable_mask);
        w.u16(self.b.text_bit);
        w.u32s(&self.palette);
        w.u16s(&self.obj_latch);
    }

    /// Restore what `save` wrote.
    pub fn load(&mut self, r: &mut aruan_snap::Reader) -> aruan_snap::Result<()> {
        r.u16s_into(&mut self.a)?;
        r.u16s_into(&mut self.b.regs)?;
        r.u16s_into(&mut self.b.layer_votes)?;
        self.b.map.layer_ctrl = r.opt()?;
        self.b.map.palette_ctrl = r.opt()?;
        let id_reg = r.opt()?;
        let id_val = r.u16()?;
        self.b.map.id = id_reg.map(|reg| (reg, id_val));
        self.b.enable_mask = r.u16()?;
        self.b.text_bit = r.u16()?;
        let pal = r.u32s()?;
        if pal.len() != self.palette.len() {
            return Err("savestate size mismatch".into());
        }
        self.palette = pal;
        self.obj_latch = r.u16s()?;
        Ok(())
    }

    pub fn new() -> Self {
        Self { a: [0; 32], b: CpsB::default(), palette: vec![0; 6 * 512], obj_latch: vec![0; 0x400], cps2_objs: None, cps2_scroll_base: None, cps2_origin: (0, 0), cps2_pri: 0, line_scroll: Vec::new(), hide: 0, regions: Vec::new(), routes: Default::default(), allowed: Default::default(), learned: vec![None; 16], votes: vec![[(0, 0); 16]; 16], sprite_alt: Vec::new() }
    }

    /// Offset into graphics RAM of a CPS-A base register.
    fn base(&self, reg: usize, align: usize) -> usize {
        ((self.a[reg] as usize) << 8) & 0x3FFFF & !(align - 1)
    }

    /// Palette DMA: copy the enabled pages from graphics RAM. Disabled
    /// pages keep their colours and consume no source.
    pub fn load_palette(&mut self, vram: &[u16]) {
        let mut src = self.base(a::PALETTE_BASE, 0x400) / 2;
        let pages = self.b.palette_pages();
        for page in 0..6 {
            if pages >> page & 1 == 0 {
                continue;
            }
            for i in 0..512 {
                let c = vram[src % vram.len()];
                self.palette[page * 512 + i] = rgb(c);
                src += 1;
            }
        }
    }

    pub fn latch_objects(&mut self, vram: &[u16]) {
        let base = self.base(a::OBJ_BASE, 0x800) / 2;
        for i in 0..0x400 {
            self.obj_latch[i] = vram[(base + i) % vram.len()];
        }
    }

    /// Composite one frame into `out` (WIDTH×HEIGHT, 0x00RRGGBB).
    pub fn render(&self, vram: &[u16], gfx: &[u8], out: &mut [u32]) {
        self.render_with(vram, gfx, out, self.hide);
    }

    /// `render` with an explicit layer-hide mask (bit n hides layer n:
    /// 0 sprites, 1-3 scroll layers) — debug views.
    pub fn render_with(&self, vram: &[u16], gfx: &[u8], out: &mut [u32], hide: u8) {
        let backdrop = self.palette[0xBFF];
        out.fill(backdrop);
        if self.cps2_objs.is_some() {
            self.render_cps2(vram, gfx, out, hide);
            return;
        }
        let order = self.b.layer_order();
        let order = order.as_slice();
        // The scroll layer directly under the sprites keeps its
        // priority pens (see `CpsB::priority_mask`) and redraws them
        // over the sprites.
        let under = order.iter().position(|&l| l == 0).filter(|&k| k > 0).map(|k| order[k - 1]);
        let mut over: Vec<u32> = Vec::new();
        for &layer in order {
            if hide >> layer & 1 != 0 {
                continue;
            }
            if layer == 0 {
                self.draw_sprites(gfx, out);
                for (o, &c) in out.iter_mut().zip(&over) {
                    if c != NO_PIXEL {
                        *o = c;
                    }
                }
            } else if self.b.scroll_enabled(layer) {
                if Some(layer) == under && self.b.map.prio.is_some() {
                    over = vec![NO_PIXEL; out.len()];
                }
                let keep = if Some(layer) == under { Some(&mut over[..]) } else { None };
                self.draw_scroll(vram, gfx, out, layer, keep);
            }
        }
    }

    fn draw_scroll(&self, vram: &[u16], gfx: &[u8], out: &mut [u32], layer: u8, mut over: Option<&mut [u32]>) {
        let masks = [0, 1, 2, 3].map(|g| self.b.priority_mask(g));
        if over.as_ref().is_some_and(|o| o.is_empty()) {
            over = None;
        }
        let (base_reg, sx_reg, sy_reg, tile, map_px) = match layer {
            1 => (a::SCROLL1_BASE, a::SCROLL1_X, a::SCROLL1_Y, 8, 512),
            2 => (a::SCROLL2_BASE, a::SCROLL2_X, a::SCROLL2_Y, 16, 1024),
            _ => (a::SCROLL3_BASE, a::SCROLL3_X, a::SCROLL3_Y, 32, 2048),
        };
        let base = self.base(base_reg, 0x4000) / 2;
        let rowscroll = layer == 2 && self.a[a::VIDEO_CTRL] & 1 != 0;
        let other = self.base(a::OTHER_BASE, 0x800) / 2;
        let pal_page = layer as usize * 512;
        for y in 0..HEIGHT as i32 {
            let (sx, sy) = match self.line_scroll.get(y as usize) {
                Some(l) => (l[sx_reg - a::SCROLL1_X] as i32, l[sy_reg - a::SCROLL1_X] as i32),
                None => (self.a[sx_reg] as i32, self.a[sy_reg] as i32),
            };
            let my = (y + Y0 + sy).rem_euclid(map_px);
            let line_sx = if rowscroll {
                // The row-scroll table is indexed by raster line (the
                // visible area starts at line 16), not by tilemap row:
                // indexed by row, SF2's perspective floors and ceilings
                // took other lines' offsets and left stepped holes.
                let r = (self.a[a::ROWSCROLL_OFFS] as usize + (y + Y0) as usize) & 0x3FF;
                sx + vram[(other + r) % vram.len()] as i32
            } else {
                sx
            };
            let row = (my / tile) as usize;
            let ty = (my % tile) as usize;
            for x in 0..WIDTH as i32 {
                let mx = (x + X0 + line_sx).rem_euclid(map_px);
                let col = (mx / tile) as usize;
                let index = match layer {
                    1 => (row & 0x1F) | (col & 0x3F) << 5 | (row & 0x20) << 6,
                    2 => (row & 0x0F) | (col & 0x3F) << 4 | (row & 0x30) << 6,
                    _ => (row & 0x07) | (col & 0x3F) << 3 | (row & 0x38) << 6,
                };
                let e = (base + index * 2) % vram.len();
                let code = vram[e] as usize;
                let attr = vram[(e + 1) % vram.len()];
                let mut px = (mx % tile) as usize;
                let mut py = ty;
                if attr & 0x20 != 0 {
                    px = tile as usize - 1 - px;
                }
                if attr & 0x40 != 0 {
                    py = tile as usize - 1 - py;
                }
                let addr = match layer {
                    1 => code * 64,
                    2 => code * 128,
                    _ => code * 512,
                };
                let Some(addr) = self.tile_addr(addr, layer) else {
                    continue;
                };
                let pen = match layer {
                    // 8×8: 8 rows of 8 bytes; even map columns use the
                    // left half of each row, odd columns the right.
                    1 => tile_pen(gfx, addr + py * 8, px + (col & 1) * 8),
                    2 => tile_pen(gfx, addr + py * 8, px),
                    _ => tile_pen(gfx, addr + py * 16 + (px / 16) * 8, px % 16),
                };
                if pen != TRANSPARENT {
                    let c = self.palette[pal_page + (attr as usize & 0x1F) * 16 + pen as usize];
                    let i = y as usize * WIDTH + x as usize;
                    out[i] = c;
                    if let Some(over) = over.as_deref_mut() {
                        if masks[(attr as usize >> 7) & 3] >> pen & 1 != 0 {
                            over[i] = c;
                        }
                    }
                }
            }
        }
    }

    /// Install the graphics region map and precompute the routing.
    ///
    /// The board enables one 2 MiB ROM group per fetch, decided per
    /// layer and code bank — a whole bank either maps to itself or is
    /// routed to the group holding that layer's art (sf2 keeps its
    /// scroll1/scroll3/scroll2 art in group 2 while the codes point
    /// into group 0). The route is read off the groups' contents:
    /// identity when the addressed group holds any region of the
    /// layer's kind, else the first group that does.
    pub fn set_regions(&mut self, regions: Vec<crate::rom::GfxKind>) {
        use crate::rom::GfxKind as K;
        const PER_GROUP: usize = 0x200000 / crate::rom::GFX_REGION;
        let groups = regions.len().div_ceil(PER_GROUP);
        // Sprites prefer banks with cut-out (transparent) 16×16 art —
        // Dynasty Wars' sprite codes address a bank of opaque 16×16
        // backgrounds and belong to the next one — but a board whose
        // sprite art all reads as opaque still takes 16×16 banks.
        let any_sprite = regions.contains(&K::Sprite16);
        for layer in 0..=3u8 {
            let want = |k: K| match (layer, k) {
                (0, K::Sprite16) => true,
                (0, K::Tile16) => !any_sprite,
                (1, K::Tile8) | (2, K::Tile16) | (3, K::Tile32) => true,
                _ => false,
            };
            // A bank holds a layer's art when at least two of its
            // regions read as that kind — a lone region is a misread
            // (Willow's bank 0: one stray "16×16" region kept scroll2
            // there instead of the byte-wide bank of 16×16 art).
            let has_kind = |g: usize| regions.iter().skip(g * PER_GROUP).take(PER_GROUP).filter(|&&k| want(k)).count() >= 2;
            let first = (0..groups).find(|&t| has_kind(t));
            // Codes reach up to 32 MiB (scroll3: 16-bit code × 512).
            self.routes[layer as usize] = (0..16).map(|g| if g < groups && has_kind(g) { Some(g) } else { first }).collect();
            // A lone region (both neighbours another kind) inside a
            // 256 KiB block that holds the layer's art is a misread
            // of that art: Willow's font region reads as 16×16, which
            // hid every text screen (after-coin "push start", the
            // intro narration). Runs of another kind stay excluded
            // (Strider's/U.N. Squadron's fillers point into those).
            let lone = |i: usize| (i == 0 || regions[i - 1] != regions[i]) && regions.get(i + 1).is_none_or(|&n| n != regions[i]);
            let block_has = |i: usize| regions.iter().skip(i & !3).take(4).any(|&k| want(k));
            self.allowed[layer as usize] =
                regions.iter().enumerate().map(|(i, &k)| k == K::Unknown || want(k) || (lone(i) && block_has(i))).collect();
        }
        // The board's bank mapper decodes code ranges finer than whole
        // groups: Three Wonders' select-screen chariot uses sprite codes
        // that address a run of 32×32 scroll3 art in group 0 — its
        // sprite art sits at the same offset in group 1 (drawn from
        // group 0 it was blocky fragments). Only solid runs of a
        // non-sprite kind redirect (a lone region is a misread).
        let run = |i: usize| (i > 0 && regions[i - 1] == regions[i]) || regions.get(i + 1) == Some(&regions[i]);
        self.sprite_alt = (0..regions.len())
            .map(|i| match regions[i] {
                K::Tile8 | K::Tile32 if run(i) => (0..groups).find(|&g| regions.get(g * PER_GROUP + i % PER_GROUP) == Some(&K::Sprite16)),
                _ => None,
            })
            .collect();
        self.regions = regions;
    }

    /// Where scroll `layer` fetches the tile whose code-derived address
    /// is `addr` (routing above). Inside the routed group, scroll1 and
    /// scroll3 tiles outside a matching region are not drawn (8×8 and
    /// 32×32 regions are unambiguous); scroll2 draws anyway (sprite vs
    /// background art differ only by transparency).
    #[inline]
    pub fn tile_addr(&self, addr: usize, layer: u8) -> Option<usize> {
        const GROUP: usize = 0x200000;
        if let Some(b) = self.cps2_scroll_base {
            return Some(addr | b);
        }
        if self.regions.is_empty() {
            return Some(addr);
        }
        let route = &self.routes[layer as usize];
        let learned = if layer == 2 { self.learned.get(addr / GROUP).copied().flatten() } else { None };
        let Some(t) = learned.or_else(|| route.get(addr / GROUP).copied().flatten()) else {
            return Some(addr);
        };
        let mut a = t * GROUP + addr % GROUP;
        if layer == 0 {
            if let Some(g) = self.sprite_alt.get(a / crate::rom::GFX_REGION).copied().flatten() {
                a = g * GROUP + a % GROUP;
            }
        }
        if layer == 0 || layer == 2 || self.allowed[layer as usize].get(a / crate::rom::GFX_REGION).copied().unwrap_or(false) {
            Some(a)
        } else {
            None
        }
    }

    /// Learn scroll2's bank routes from the visible tilemap. Background
    /// art is continuous: where two different neighbouring tiles meet,
    /// their edge pixels mostly agree — but only when both are fetched
    /// from the bank the art really lives in. For every addressed
    /// group, each candidate bank is scored by how many edge pixels
    /// match (opaque and equal) over all compared pixels; once there's
    /// enough evidence and a clear winner, it overrides the static
    /// guess. The static rule can't tell SF2 (codes address a bank of
    /// sprite art, backgrounds live in bank 2) from Slam Masters (its
    /// title art reads as sprite-like and lives where it's addressed).
    pub fn vote_routes(&mut self, vram: &[u16], gfx: &[u8]) {
        const GROUP: usize = 0x200000;
        if self.regions.is_empty() || gfx.is_empty() || !self.b.scroll_enabled(2) {
            return;
        }
        let groups = (self.regions.len() * crate::rom::GFX_REGION).div_ceil(GROUP).min(16);
        let base = self.base(a::SCROLL2_BASE, 0x4000) / 2;
        let (sx, sy) = (self.a[a::SCROLL2_X] as i32, self.a[a::SCROLL2_Y] as i32);
        const CW: usize = WIDTH / 16 + 2;
        const CH: usize = HEIGHT / 16 + 2;
        let mut cell = [[(0usize, 0u16); CW]; CH];
        for (cy, line) in cell.iter_mut().enumerate() {
            for (cx, c) in line.iter_mut().enumerate() {
                let my = (cy as i32 * 16 + Y0 + sy).rem_euclid(1024);
                let mx = (cx as i32 * 16 + X0 + sx).rem_euclid(1024);
                let (row, col) = ((my / 16) as usize, (mx / 16) as usize);
                let index = (row & 0x0F) | (col & 0x3F) << 4 | (row & 0x30) << 6;
                let e = (base + index * 2) % vram.len();
                *c = (vram[e] as usize, vram[(e + 1) % vram.len()]);
            }
        }
        // Pen at (x, y) of the tile with `code`/`attr` fetched from bank `t`.
        let pen = |code: usize, attr: u16, t: usize, x: usize, y: usize| -> u8 {
            let a = t * GROUP + (code * 128) % GROUP;
            let x = if attr & 0x20 != 0 { 15 - x } else { x };
            let y = if attr & 0x40 != 0 { 15 - y } else { y };
            tile_pen(gfx, a + y * 8, x)
        };
        for cy in 0..CH {
            for cx in 0..CW {
                let (ca, aa) = cell[cy][cx];
                let g = ca * 128 / GROUP;
                if g >= 16 {
                    continue;
                }
                for (dx, dy) in [(1usize, 0usize), (0, 1)] {
                    let (nx, ny) = (cx + dx, cy + dy);
                    if nx >= CW || ny >= CH {
                        continue;
                    }
                    let (cb, ab) = cell[ny][nx];
                    // Repeated filler tiles carry no information.
                    if cb == ca || cb * 128 / GROUP != g {
                        continue;
                    }
                    // Blank along the shared edge where the layer reads it
                    // now (learned or static route): nothing is on screen
                    // there, so the pair says nothing about where the art
                    // lives. Mega Man's
                    // attract mode fills scroll2 with distinct blank
                    // codes; bank 0's junk matched a fifth of their
                    // edges and locked group 2 onto it.
                    let cur = self.learned[g].or_else(|| self.routes[2].get(g).copied().flatten()).unwrap_or(g);
                    if cur < groups {
                        let edge = |code: usize, attr: u16, x0: usize, y0: usize| {
                            (0..16).all(|k| if dx == 1 { pen(code, attr, cur, x0, k) } else { pen(code, attr, cur, k, y0) } == TRANSPARENT)
                        };
                        if edge(ca, aa, 15, 15) || edge(cb, ab, 0, 0) {
                            continue;
                        }
                    }
                    for t in 0..groups {
                        let (mut m, mut n) = (0u32, 0u32);
                        for k in 0..16 {
                            let (p, q) = if dx == 1 { (pen(ca, aa, t, 15, k), pen(cb, ab, t, 0, k)) } else { (pen(ca, aa, t, k, 15), pen(cb, ab, t, k, 0)) };
                            n += 1;
                            m += (p == q && p != TRANSPARENT) as u32;
                        }
                        let v = &mut self.votes[g][t];
                        v.0 += m;
                        v.1 += n;
                    }
                }
            }
        }
        for g in 0..16 {
            let row = &mut self.votes[g];
            if row.iter().any(|v| v.1 > 1 << 24) {
                for v in row.iter_mut() {
                    *v = (v.0 / 2, v.1 / 2);
                }
            }
            let score = |v: (u32, u32)| if v.1 == 0 { 0.0 } else { v.0 as f32 / v.1 as f32 };
            let mut ranked: Vec<(f32, usize)> = (0..groups).map(|t| (score(row[t]), t)).collect();
            ranked.sort_by(|p, q| q.0.total_cmp(&p.0));
            // Enough evidence (≥ 64 tile edges) and a clear winner.
            if row[ranked[0].1].1 >= 64 * 16 && ranked[0].0 > 0.2 && ranked[0].0 > 1.5 * ranked.get(1).map_or(0.0, |r| r.0) {
                self.learned[g] = Some(ranked[0].1);
            }
        }
    }

    /// Debug: forget the learned scroll2 routes (static routing again).
    #[doc(hidden)]
    pub fn forget_routes(&mut self) {
        self.learned = vec![None; 16];
        self.votes = vec![[(0, 0); 16]; 16];
    }

    /// Debug: learned scroll2 routes and their vote scores.
    pub fn route_votes_report(&self) -> String {
        let mut r = String::new();
        for (g, row) in self.votes.iter().enumerate() {
            if row.iter().all(|v| v.1 == 0) {
                continue;
            }
            let scores: Vec<String> = row.iter().enumerate().filter(|(_, v)| v.1 > 0).map(|(t, v)| format!("{t}:{:.2}", v.0 as f32 / v.1 as f32)).collect();
            r += &format!("scroll2 group {g} -> {:?} ({})
", self.learned[g], scores.join(" "));
        }
        r
    }

    /// Debug: the whole tilemap of scroll `layer` (square image).
    /// Text-line orientation votes from the visible scroll1 (8×8 text)
    /// layer: `(horizontal, vertical)` counts of ink cells that sit in
    /// a one-cell-thick strip — filled neighbours along the strip,
    /// blank ones across it. Text in a game drawn for a rotated
    /// (vertical) monitor runs down the screen instead of across it.
    pub fn text_votes(&self, vram: &[u16], gfx: &[u8]) -> (u32, u32) {
        if self.hide & 2 != 0 {
            return (0, 0);
        }
        let base = self.base(a::SCROLL1_BASE, 0x4000) / 2;
        let sx = self.a[a::SCROLL1_X] as i32;
        let sy = self.a[a::SCROLL1_Y] as i32;
        const CW: usize = WIDTH / 8 + 1;
        const CH: usize = HEIGHT / 8 + 1;
        let mut ink = [[false; CW]; CH];
        for (cy, line) in ink.iter_mut().enumerate() {
            for (cx, cell) in line.iter_mut().enumerate() {
                let my = (cy as i32 * 8 + Y0 + sy).rem_euclid(512);
                let mx = (cx as i32 * 8 + X0 + sx).rem_euclid(512);
                let (row, col) = ((my / 8) as usize, (mx / 8) as usize);
                let index = (row & 0x1F) | (col & 0x3F) << 5 | (row & 0x20) << 6;
                let e = (base + index * 2) % vram.len();
                let Some(addr) = self.tile_addr(vram[e] as usize * 64, 1) else {
                    continue;
                };
                *cell = (0..8).any(|py| (0..8).any(|px| tile_pen(gfx, addr + py * 8, px + (col & 1) * 8) != TRANSPARENT));
            }
        }
        let at = |y: isize, x: isize| -> bool {
            y >= 0 && x >= 0 && (y as usize) < CH && (x as usize) < CW && ink[y as usize][x as usize]
        };
        let (mut h, mut v) = (0, 0);
        for y in 0..CH as isize {
            for x in 0..CW as isize {
                if !at(y, x) {
                    continue;
                }
                let (l, r, u, d) = (at(y, x - 1), at(y, x + 1), at(y - 1, x), at(y + 1, x));
                if (l || r) && !u && !d {
                    h += 1;
                }
                if (u || d) && !l && !r {
                    v += 1;
                }
            }
        }
        (h, v)
    }

    pub fn render_tilemap(&self, vram: &[u16], gfx: &[u8], layer: u8) -> Vec<u32> {
        let (base_reg, tile, size) = match layer {
            1 => (a::SCROLL1_BASE, 8, 512),
            2 => (a::SCROLL2_BASE, 16, 1024),
            _ => (a::SCROLL3_BASE, 32, 2048),
        };
        let base = self.base(base_reg, 0x4000) / 2;
        let mut out = vec![0u32; size * size];
        for my in 0..size {
            for mx in 0..size {
                let (row, col) = (my / tile, mx / tile);
                let index = match layer {
                    1 => (row & 0x1F) | (col & 0x3F) << 5 | (row & 0x20) << 6,
                    2 => (row & 0x0F) | (col & 0x3F) << 4 | (row & 0x30) << 6,
                    _ => (row & 0x07) | (col & 0x3F) << 3 | (row & 0x38) << 6,
                };
                let e = (base + index * 2) % vram.len();
                let (code, attr) = (vram[e] as usize, vram[(e + 1) % vram.len()]);
                let (px, py) = (mx % tile, my % tile);
                let pen = match layer {
                    1 => tile_pen(gfx, code * 64 + py * 8, px + (col & 1) * 8),
                    2 => tile_pen(gfx, code * 128 + py * 8, px),
                    _ => tile_pen(gfx, code * 512 + py * 16 + (px / 16) * 8, px % 16),
                };
                if pen != TRANSPARENT {
                    out[my * size + mx] = self.palette[layer as usize * 512 + (attr as usize & 0x1F) * 16 + pen as usize];
                }
            }
        }
        out
    }

    /// CPS-2 objects: x in word 0 bits 0-9, y in word 1 bits 0-9, a
    /// 17-bit code (word 1 bit 13 above word 2), CPS-1 style attributes
    /// (palette, flips, block counts). Positions are relative to the
    /// object origin. Unlike CPS-1, later entries are on top (SFA's
    /// "INSERT COIN" closes the list and shows over the fighters). The
    /// graphics address wraps at the size of the graphics ROM.
    /// CPS-2 compositing. The scroll layers draw in layer-control order,
    /// each pixel remembering its layer's priority (0x400004 nibble by
    /// layer id; the backdrop is 0). Objects then draw by their own
    /// priority (word 0 bits 13-15): a pixel shows over whatever is
    /// there only if its priority is higher. Capcom Sports Club's
    /// basketball puts the sprite slot at the bottom of the layer order
    /// (0x1B0E) with priorities scroll3 1 / scroll2 3 / scroll1 5 and
    /// players at 6-7 — drawn in the sprite slot, the court hid them.
    fn render_cps2(&self, vram: &[u16], gfx: &[u8], out: &mut [u32], hide: u8) {
        let mut pri = vec![0u8; out.len()];
        let mut layer_px = vec![NO_PIXEL; out.len()];
        for layer in self.b.layer_order() {
            if layer == 0 || hide >> layer & 1 != 0 || !self.b.scroll_enabled(layer) {
                continue;
            }
            layer_px.fill(NO_PIXEL);
            self.draw_scroll(vram, gfx, &mut layer_px, layer, None);
            let p = (self.cps2_pri >> (4 * layer) & 0xF) as u8;
            for ((o, q), &c) in out.iter_mut().zip(pri.iter_mut()).zip(&layer_px) {
                if c != NO_PIXEL {
                    *o = c;
                    *q = p;
                }
            }
        }
        if hide & 1 != 0 {
            return;
        }
        let mut spr = vec![NO_PIXEL; out.len()];
        let mut spri = vec![0u8; out.len()];
        self.draw_cps2_sprites(gfx, &mut spr, &mut spri);
        for i in 0..out.len() {
            if spr[i] != NO_PIXEL && spri[i] > pri[i] {
                out[i] = spr[i];
            }
        }
    }

    fn draw_cps2_sprites(&self, gfx: &[u8], out: &mut [u32], opri: &mut [u8]) {
        let Some(list) = self.cps2_objs.as_ref() else { return };
        let (ox, oy) = self.cps2_origin;
        for e in list.iter() {
            let x = (e[0] as i32 - ox) & 0x3FF;
            let y = (e[1] as i32 - oy) & 0x3FF;
            let code = e[2] as usize | (e[1] as usize >> 13 & 3) << 16;
            let prio = (e[0] >> 13) as u8;
            let attr = e[3];
            let nx = ((attr >> 8) & 0xF) as usize + 1;
            let ny = ((attr >> 12) & 0xF) as usize + 1;
            let (fx, fy) = (attr & 0x20 != 0, attr & 0x40 != 0);
            let pal = (attr as usize & 0x1F) * 16;
            for j in 0..ny {
                for i in 0..nx {
                    let (ci, cj) = (if fx { nx - 1 - i } else { i }, if fy { ny - 1 - j } else { j });
                    let tile = (code & !0xF) + ((code + ci) & 0xF) + 0x10 * cj;
                    let base = (tile * 128) % gfx.len().max(1);
                    let tx = x + i as i32 * 16;
                    let ty = y + j as i32 * 16;
                    for py in 0..16 {
                        let sy = (ty + py) & 0x3FF;
                        if sy >= HEIGHT as i32 {
                            continue;
                        }
                        let ry = if fy { 15 - py } else { py } as usize;
                        for pxx in 0..16 {
                            let sx = (tx + pxx) & 0x3FF;
                            if sx >= WIDTH as i32 {
                                continue;
                            }
                            let rx = if fx { 15 - pxx } else { pxx } as usize;
                            let pen = tile_pen(gfx, base + ry * 8, rx);
                            if pen != TRANSPARENT {
                                let i = sy as usize * WIDTH + sx as usize;
                                out[i] = self.palette[pal + pen as usize];
                                opri[i] = prio;
                            }
                        }
                    }
                }
            }
        }
    }

    fn draw_sprites(&self, gfx: &[u8], out: &mut [u32]) {
        let list = &self.obj_latch;
        let mut count = 0;
        while count < 256 && list[count * 4 + 3] & 0xFF00 != 0xFF00 {
            count += 1;
        }
        // Entry 0 is on top: draw from the end of the list.
        for i in (0..count).rev() {
            let e = &list[i * 4..i * 4 + 4];
            let (x, y, code, attr) = (e[0] as i32 & 0x1FF, e[1] as i32 & 0x1FF, e[2] as usize, e[3]);
            let nx = ((attr >> 8) & 0xF) as usize + 1;
            let ny = ((attr >> 12) & 0xF) as usize + 1;
            let (fx, fy) = (attr & 0x20 != 0, attr & 0x40 != 0);
            let pal = (attr as usize & 0x1F) * 16;
            for j in 0..ny {
                for i in 0..nx {
                    let (ci, cj) = (if fx { nx - 1 - i } else { i }, if fy { ny - 1 - j } else { j });
                    let tile = (code & !0xF) + ((code + ci) & 0xF) + 0x10 * cj;
                    let Some(base) = self.tile_addr(tile * 128, 0) else {
                        continue;
                    };
                    let tx = x + i as i32 * 16;
                    let ty = y + j as i32 * 16;
                    for py in 0..16 {
                        // Rows past line 511 wrap to the top only for a
                        // sprite based just above the screen (entering
                        // from the top: bases 488-511 seen in 1941, Mega
                        // Man, Mercs, Dino…). Forgotten Worlds parks its
                        // whole table at y 384 — the line farthest from
                        // the visible ones — with 6×14-block entries
                        // (attr from leftover palette data); wrapped,
                        // their lower blocks littered the top-left of
                        // the warning screen.
                        if ty + py >= 0x200 && y < WRAP_FROM {
                            continue;
                        }
                        let sy = (ty + py) & 0x1FF;
                        let oy = sy - Y0;
                        if !(0..HEIGHT as i32).contains(&oy) {
                            continue;
                        }
                        let ry = if fy { 15 - py } else { py } as usize;
                        for pxx in 0..16 {
                            let sx = (tx + pxx) & 0x1FF;
                            let ox = sx - X0;
                            if !(0..WIDTH as i32).contains(&ox) {
                                continue;
                            }
                            let rx = if fx { 15 - pxx } else { pxx } as usize;
                            let pen = tile_pen(gfx, base + ry * 8, rx);
                            if pen != TRANSPARENT {
                                out[oy as usize * WIDTH + ox as usize] = self.palette[pal + pen as usize];
                            }
                        }
                    }
                }
            }
        }
    }
}

impl Default for Video {
    fn default() -> Self {
        Self::new()
    }
}

/// Lowest sprite base y whose blocks wrap past line 511 to the top
/// (64 lines above the first visible line).
const WRAP_FROM: i32 = 0x1C0;

/// Pen of pixel `x` (0..16) in the 8-byte row at `row`.
#[inline]
fn tile_pen(gfx: &[u8], row: usize, x: usize) -> u8 {
    let o = (row + if x < 8 { 0 } else { 4 }) % gfx.len().max(1);
    if o + 4 > gfx.len() {
        return TRANSPARENT;
    }
    let bit = 7 - (x & 7);
    let h = &gfx[o..o + 4];
    ((h[0] >> bit) & 1) | ((h[1] >> bit) & 1) << 1 | ((h[2] >> bit) & 1) << 2 | ((h[3] >> bit) & 1) << 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_order_signature() {
        // sprites, scroll1, scroll2, scroll3 bottom→top
        assert!(is_layer_order(0b11_10_01_00 << 6));
        assert!(is_layer_order((0b00_11_10_01 << 6) | 0x0E));
        assert!(!is_layer_order(0x1234 & !(0xFF << 6)));
    }

    /// Big-endian program image from words.
    fn prog(words: &[u16]) -> Vec<u8> {
        let mut p: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
        p.resize(p.len() + 64, 0);
        p
    }

    /// Knights: `MOVE.W D0,$800146 / MOVE.W #4,$800144 / MOVE.W
    /// $800142,D0`; KOD: factors 15/14, `MOVE.L $800158,D0`.
    #[test]
    fn multiplier_found_from_its_use() {
        let knights = prog(&[0x33C0, 0x0080, 0x0146, 0x33FC, 0x0004, 0x0080, 0x0144, 0x3039, 0x0080, 0x0142]);
        assert_eq!(find_multiplier(&knights), Some((3, 2, 0, 1)));
        let kod = prog(&[0x33C0, 0x0080, 0x015E, 0x33C1, 0x0080, 0x015C, 0x2039, 0x0080, 0x0158]);
        assert_eq!(find_multiplier(&kod), Some((15, 14, 12, 13)));
        // SF2 CE: factors 0/1, `MOVE.W $800144,D0` = product low word
        // at register 2 (high word at 3) — above the factors. Missing
        // it, the product read garbage, the game jumped through a bad
        // table pointer and rebooted entering a fight.
        let sf2ce = prog(&[0x33C0, 0x0080, 0x0140, 0x33FC, 0x0008, 0x0080, 0x0142, 0x3039, 0x0080, 0x0144]);
        assert_eq!(find_multiplier(&sf2ce), Some((1, 0, 3, 2)));
        // Two writes without a product read are not the unit.
        assert_eq!(find_multiplier(&prog(&[0x33C0, 0x0080, 0x0146, 0x33C1, 0x0080, 0x0144, 0x4E75])), None);
    }

    /// A compare on a multiplier product register is its self-test;
    /// the ID check is the next one.
    #[test]
    fn id_check_skips_multiplier_self_test() {
        let p = prog(&[
            0x3039, 0x0080, 0x014A, 0x0C40, 0x004B, 0x4E71, // self-test on reg 5
            0x3439, 0x0080, 0x0172, 0x0242, 0xFC3F, 0x0C42, 0x0800, // ID on reg 0x19
        ]);
        assert_eq!(find_id_check(&p, &[]), Some((5, 0x4B)));
        assert_eq!(find_id_check(&p, &[4, 5]), Some((0x19, 0x0800)));
    }

    /// The product reads back high word first; registers the game
    /// never wrote read as an idle bus (all ones) — player 3/4 input
    /// ports must not read as "every button held".
    #[test]
    fn multiplier_product_and_idle_registers() {
        let mut b = CpsB::default();
        b.map.mul = Some((15, 14, 12, 13));
        b.observe_write(15, 0x1234);
        b.observe_write(14, 0x0100);
        assert_eq!((b.read(12), b.read(13)), (0x0012, 0x3400));
        assert_eq!(b.read(0x1B), 0xFFFF);
    }

    /// Final Fight copies its masks from 4 consecutive RAM words into
    /// registers 13/18/14/19 (source order = group order); Strider
    /// keeps the layer control word first in the same block, so its
    /// run is layer + groups 1..3.
    #[test]
    fn priority_masks_found_from_the_copy_run() {
        let ffight = prog(&[0x33ED, 0x0072, 0x0080, 0x0166, 0x33ED, 0x0074, 0x0080, 0x0170, 0x33ED, 0x0076, 0x0080, 0x0168, 0x33ED, 0x0078, 0x0080, 0x0172]);
        assert_eq!(find_priority_masks(&ffight), Some([Some(0x13), Some(0x18), Some(0x14), Some(0x19)]));
        let strider = prog(&[
            0x33ED, 0x8C76, 0x0080, 0x016A, 0x33ED, 0x8C78, 0x0080, 0x016C, 0x33ED, 0x8C7A, 0x0080, 0x016E, 0x33ED, 0x8C74, 0x0080, 0x0166,
            0x4E75, 0x33FC, 0x138E, 0x0080, 0x0166,
        ]);
        assert_eq!(find_priority_masks(&strider), Some([None, Some(0x15), Some(0x16), Some(0x17)]));
        // (An)+ sources count in sequence order (KOD, U.N. Squadron).
        let kod = prog(&[0x33DC, 0x0080, 0x016E, 0x33DC, 0x0080, 0x016C, 0x33DC, 0x0080, 0x016A, 0x33DC, 0x0080, 0x0168]);
        assert_eq!(find_priority_masks(&kod), Some([Some(0x17), Some(0x16), Some(0x15), Some(0x14)]));
    }

    /// Warriors of Fate copies layer control + 3 masks in one run, and
    /// its only immediate layer write (0x121C) isn't a valid layer
    /// order, so the scan takes the layer register for group 0's mask.
    /// Once the layer register is learned it must not act as a mask —
    /// its value (0x12DC) put most background pens of group-0 tiles
    /// over every sprite (streaked soldiers, chests, a fake light
    /// band).
    #[test]
    fn layer_control_is_never_a_priority_mask() {
        let mut b = CpsB::default();
        b.map.prio = Some([Some(0x11), Some(0x13), Some(0x14), Some(0x15)]);
        for _ in 0..4 {
            b.observe_write(0x11, 0x12DC);
        }
        b.observe_write(0x13, 0x001F);
        assert_eq!(b.map.layer_ctrl, Some(0x11));
        assert_eq!(b.priority_mask(0), 0);
        assert_eq!(b.priority_mask(1), 0x001F);
        // Never written (idle 0xFFFF) = no mask.
        assert_eq!(b.priority_mask(2), 0);
    }

    /// Games clear every enable bit for screen transitions; a lone bit
    /// (text-only boot screen) is the text layer's.
    #[test]
    fn layer_enables_gate_scroll_layers() {
        let mut b = CpsB::default();
        assert!(b.scroll_enabled(2), "on until the game uses the bits");
        b.observe_write(0x11, 0x12E0); // text only: bit 5
        b.observe_write(0x11, 0x12E6);
        assert!((1..=3).all(|l| b.scroll_enabled(l)));
        b.observe_write(0x11, 0x12C0);
        assert!((1..=3).all(|l| !b.scroll_enabled(l)), "all bits clear hides the scroll layers");
        b.observe_write(0x11, 0x12E0);
        assert!(b.scroll_enabled(1) && !b.scroll_enabled(2) && !b.scroll_enabled(3));
    }

    /// Layer-control writes as the boards make them. Dynasty Wars:
    /// its lone 0x08 is the text bit; 0x0A (text + 0x02) keeps the
    /// horsemen on scroll3 and hides the half-copied arm on scroll2.
    /// Three Wonders: the boot value 0x3E says nothing about which bits
    /// exist (text 0x20; 0x24 is scroll3 alone). Ghouls: 0x1284 is no
    /// permutation — scroll3 is in no slot — and still counts.
    #[test]
    fn layer_control_values_as_written() {
        let mut b = CpsB::default();
        for v in [0x1C8E, 0x12C0, 0x12C6, 0x12CA, 0x12C8, 0x12CA] {
            b.observe_write(0x16, v);
        }
        assert_eq!(b.scroll_bits(), Some((0x04, 0x02)));
        assert!(b.scroll_enabled(1) && !b.scroll_enabled(2) && b.scroll_enabled(3));
        b.observe_write(0x16, 0x12CE);
        assert!(b.scroll_enabled(1) && b.scroll_enabled(2) && b.scroll_enabled(3));
        // Before the lone 0x08 has been seen (the user's dump at frame
        // 601): the middle of 0x0E is scroll2 already.
        let mut b = CpsB::default();
        for v in [0x1C8E, 0x12C0, 0x12C6, 0x12CA] {
            b.observe_write(0x16, v);
        }
        assert_eq!(b.text_bit, 0);
        assert!(b.scroll_enabled(1) && !b.scroll_enabled(2) && b.scroll_enabled(3));
        b.observe_write(0x16, 0x12C6);
        assert!(b.scroll_enabled(2));
        b.observe_write(0x16, 0x12CE);
        assert!(b.scroll_enabled(1) && b.scroll_enabled(2) && b.scroll_enabled(3));

        let mut b = CpsB::default();
        for v in [0x12FE, 0x12EC, 0x12C0, 0x12E0, 0x12E4] {
            b.observe_write(0x14, v);
        }
        assert_eq!(b.scroll_bits(), Some((0x08, 0x04)));
        assert!(b.scroll_enabled(1) && !b.scroll_enabled(2) && b.scroll_enabled(3));

        let mut b = CpsB::default();
        for v in [0x12CE, 0x12C0, 0x12C2, 0x12C0, 0x1284] {
            b.observe_write(0x13, v);
        }
        assert_eq!(b.map.layer_ctrl, Some(0x13));
        assert!(!b.scroll_enabled(1) && b.scroll_enabled(2));
        assert_eq!(b.layer_order(), vec![2, 0, 1]);
        // Before any write: every layer, default order.
        assert_eq!(CpsB::default().layer_order(), vec![0, 1, 2, 3]);
    }

    /// Sprite codes go to a bank of cut-out art: Strider's address a
    /// bank of 32×32 backgrounds, Dynasty Wars' one of opaque 16×16
    /// backgrounds — both belong to the next bank.
    #[test]
    fn sprites_route_to_their_art_bank() {
        use crate::rom::GfxKind as K;
        let mut v = Video::new();
        let strider: Vec<K> = [vec![K::Tile32; 28], vec![K::Tile8; 4], vec![K::Sprite16; 32]].concat();
        v.set_regions(strider);
        assert_eq!(v.tile_addr(0x0800 * 128, 0), Some(0x200000 + 0x0800 * 128));
        let dynwar: Vec<K> = [vec![K::Tile32; 16], vec![K::Tile16; 16], vec![K::Sprite16; 32]].concat();
        v.set_regions(dynwar);
        assert_eq!(v.tile_addr(0x1000 * 128, 0), Some(0x200000 + 0x1000 * 128));
        // Sprites already in a sprite bank stay put.
        let ffight: Vec<K> = [vec![K::Sprite16; 17], vec![K::Tile8; 2], vec![K::Tile16; 13]].concat();
        v.set_regions(ffight);
        assert_eq!(v.tile_addr(0x0400 * 128, 0), Some(0x0400 * 128));
    }

    /// CPS-2: a sprite shows over a scroll pixel only when its own
    /// priority (word 0 bits 13-15) beats the layer's (0x400004 nibble by
    /// layer id), whatever slot the layer order gives sprites. Capcom
    /// Sports Club's basketball (order 0x1B0E: sprites at the bottom,
    /// court scroll3 priority 1, players 6) hid every player.
    #[test]
    fn cps2_sprites_obey_priorities_not_the_slot() {
        let mut v = Video::new();
        let vram = vec![0u16; 0x18000];
        let gfx = vec![0u8; 0x1000000]; // every pen 0: opaque
        v.palette[3 * 512] = 0x0000FF; // scroll3 colour (page 3)
        v.palette[0] = 0xFF0000; // sprite colour (page 0)
        v.b.observe_write(0x13, 0x1B0E); // sprites, scroll3, scroll2, scroll1
        v.cps2_scroll_base = Some(0x800000);
        v.cps2_origin = (0x40, 0x10);
        v.cps2_pri = 0x1350; // scroll1 5, scroll2 3, scroll3 1
        let mut out = vec![0u32; WIDTH * HEIGHT];
        let at = |out: &[u32]| out[20 * WIDTH + 20];
        // Priority 6 beats the court (1).
        v.cps2_objs = Some(vec![[0xC000 | 0x48, 0x18, 0, 0]]);
        v.render_with(&vram, &gfx, &mut out, 0b0110);
        assert_eq!(at(&out), 0xFF0000);
        // Priority 0 stays under it.
        v.cps2_objs = Some(vec![[0x48, 0x18, 0, 0]]);
        v.render_with(&vram, &gfx, &mut out, 0b0110);
        assert_eq!(at(&out), 0x0000FF);
    }

    /// Sprite blocks wrap past line 511 only for a sprite entering from
    /// just above the screen; Forgotten Worlds' parked 6×14-block
    /// entries at y 384 must not reach the top-left corner.
    #[test]
    fn parked_sprites_do_not_wrap_into_view() {
        let mut v = Video::new();
        v.set_regions(vec![crate::rom::GfxKind::Sprite16; 32]);
        v.palette[0] = 0x00FF_0000;
        let gfx = vec![0u8; 0x200000]; // every pen 0: opaque
        let draw = |v: &mut Video, y: u16, attr: u16| {
            v.obj_latch.fill(0);
            v.obj_latch[..4].copy_from_slice(&[64, y, 0, attr]);
            v.obj_latch[7] = 0xFF00;
            let mut out = vec![0u32; WIDTH * HEIGHT];
            v.draw_sprites(&gfx, &mut out);
            out.iter().filter(|&&c| c != 0).count()
        };
        // Forgotten Worlds' park entry: 6×14 blocks from y 384.
        assert_eq!(draw(&mut v, 0x180, 0xD500), 0);
        // Entering from the top: base 496, 3 blocks — rows 528..543
        // wrap to lines 16..31 (the first 16 visible lines).
        assert_eq!(draw(&mut v, 496, 0x2000), 16 * 16);
    }

    /// Bank routing is finer than a group: Three Wonders keeps sprite
    /// art at the offset of a 32×32 run in the other group, and its
    /// stage projectiles / select-screen chariot address that run in
    /// group 0 (drawn from it: blocky fragments). A sprite fetch landing
    /// in a solid run of text or 32×32 art takes the sprite region at
    /// the same offset; sprite regions and lone misreads stay put.
    #[test]
    fn sprites_leave_foreign_runs_per_region() {
        use crate::rom::GfxKind as K;
        let mut v = Video::new();
        let mut regions = vec![K::Sprite16; 64];
        regions[26..32].fill(K::Tile32);
        regions[32..42].fill(K::Tile32);
        regions[20] = K::Tile8; // lone: a misread of sprite art
        v.set_regions(regions);
        let at = |r: usize| r * crate::rom::GFX_REGION + 0x1234;
        assert_eq!(v.tile_addr(at(28), 0), Some(at(28 + 32)));
        assert_eq!(v.tile_addr(at(35), 0), Some(at(35 - 32)));
        assert_eq!(v.tile_addr(at(20), 0), Some(at(20)));
        assert_eq!(v.tile_addr(at(5), 0), Some(at(5)));
        // Scroll layers are not redirected by it.
        assert_eq!(v.tile_addr(at(28), 3), Some(at(28)));
    }

    /// The scroll2 row-scroll table is indexed by raster line, not by
    /// tilemap row: with scroll2 Y at 0x300 (E. Honda's bath stage)
    /// row indexing read other lines' offsets and left stepped holes.
    /// One table entry (raster line 50 = screen line 34) shifts one
    /// line, whatever the vertical scroll.
    #[test]
    fn row_scroll_indexes_raster_lines() {
        let mut v = Video::new();
        let mut vram = vec![0u16; 0x18000];
        // Tile code 1 opaque (pen 0), everything else transparent.
        let mut gfx = vec![0xFFu8; 0x1000];
        gfx[128..256].fill(0);
        v.palette[2 * 512] = 0x00FF00;
        v.a[a::SCROLL2_BASE] = 0x9000; // tilemap at VRAM 0
        v.a[a::OTHER_BASE] = 0x9100; // row-scroll table at word 0x8000
        v.a[a::SCROLL2_Y] = 0x300;
        v.a[a::VIDEO_CTRL] = 1;
        // One opaque tile column at map x 64..80 (screen x 0..16).
        for row in 0..64usize {
            let index = (row & 0x0F) | 4 << 4 | (row & 0x30) << 6;
            vram[index * 2] = 1;
        }
        vram[0x8000 + 50] = 0xFFF0u16; // raster line 50: scroll -16
        let mut out = vec![0u32; WIDTH * HEIGHT];
        v.render(&vram, &gfx, &mut out);
        let first_ink = |y: usize| (0..WIDTH).find(|&x| out[y * WIDTH + x] == 0x00FF00);
        assert_eq!(first_ink(33), Some(0));
        assert_eq!(first_ink(34), Some(16), "line 34 takes raster line 50's offset");
        assert_eq!(first_ink(35), Some(0));
    }

    #[test]
    fn colour_brightness() {
        assert_eq!(rgb(0xFFFF), 0xFFFFFF);
        assert_eq!(rgb(0x0000), 0);
        assert_eq!(rgb(0x0F00) >> 16, 0xFF * 15 / 45);
    }
}
