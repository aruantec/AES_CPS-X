//! ROM set loading. Chips come out of the zip as loose dumps with no
//! headers; their role and placement are inferred from what they
//! contain (68000 code density, a vector table, a Z80 entry point, an
//! ADPCM phrase table, graphics pixel coherence) and from the board
//! position in the file name (`ff_36.11f` = column 11, row f) — not
//! from a per-game table, so any dump/version of a supported board
//! loads the same way.

use std::io::Read;
use std::path::Path;

/// One ROM chip dump.
#[derive(Clone)]
pub struct Chip {
    pub name: String,
    pub data: Vec<u8>,
    /// Chip number from the label (`ff-32m` → 32, `sf2e_28g` → 28).
    pub num: Option<u32>,
    /// Board column/row from the location suffix (`.11f` → 11, 'f').
    pub col: Option<u32>,
    pub row: Option<char>,
}

impl Chip {
    pub fn new(name: &str, data: Vec<u8>) -> Self {
        let (stem, loc) = match name.rsplit_once('.') {
            Some((s, l)) => (s, Some(l)),
            None => (name, None),
        };
        let (col, row) = loc.and_then(parse_loc).map_or((None, None), |(c, r)| (Some(c), Some(r)));
        let digits: String = stem
            .chars()
            .rev()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let num = digits.chars().rev().collect::<String>().parse().ok();
        Self { name: name.to_string(), data, num, col, row }
    }
}

/// `11f` → (11, 'f'); anything else (e.g. `13m` in CPS2 names is a
/// location too, but `key`/`bin` are not) → None.
fn parse_loc(s: &str) -> Option<(u32, char)> {
    let s = s.to_ascii_lowercase();
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    let (d, r) = s.split_at(split);
    let mut rc = r.chars();
    let row = rc.next()?;
    if d.is_empty() || rc.next().is_some() || !row.is_ascii_alphabetic() {
        return None;
    }
    Some((d.parse().ok()?, row))
}

/// Read every chip from a romset zip. PAL/PLD fuse dumps (a few
/// hundred bytes) are dropped — they are logic, not ROM data.
pub fn read_zip(path: &Path) -> Result<Vec<Chip>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| e.to_string())?;
        if e.is_dir() || e.size() <= 1024 {
            continue;
        }
        let name = e.name().map_err(|e| e.to_string())?.rsplit('/').next().unwrap_or("").to_string();
        let mut data = Vec::with_capacity(e.size() as usize);
        e.read_to_end(&mut data).map_err(|e| format!("{name}: {e}"))?;
        out.push(Chip::new(&name, data));
    }
    Ok(out)
}

// ------------------------------------------------------------------
// Content probes
// ------------------------------------------------------------------

/// 68000 code density: common opcode words (RTS, NOP, JSR abs.l,
/// JMP abs.l, RTE, LEA abs.l→A0..) per KiB of big-endian words.
pub fn m68k_code_score(be: &[u8]) -> f32 {
    let mut hits = 0u32;
    for w in be.chunks_exact(2) {
        let v = u16::from_be_bytes([w[0], w[1]]);
        if matches!(v, 0x4E75 | 0x4E71 | 0x4EB9 | 0x4EF9 | 0x4E73 | 0x41F9 | 0x43F9 | 0x4A79) {
            hits += 1;
        }
    }
    hits as f32 * 1024.0 / be.len().max(1) as f32
}

/// How often big-endian words `step` apart in value sit 1, 2 or 4
/// words apart in `be` — runs of consecutive table values.
fn step_count(be: &[u8], step: u16) -> u32 {
    let w: Vec<u16> = be.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
    let mut n = 0;
    for k in [1usize, 2, 4] {
        n += w.windows(k + 1).filter(|x| x[k].wrapping_sub(x[0]) == step).count() as u32;
    }
    n
}

/// Vector-table plausibility of a program image starting at `be`:
/// even, in-range exception vectors. The reset PC weighs most.
pub fn vector_score(be: &[u8], prog_len: usize) -> u32 {
    if be.len() < 0x100 {
        return 0;
    }
    let long = |o: usize| u32::from_be_bytes([be[o], be[o + 1], be[o + 2], be[o + 3]]);
    let ok = |v: u32| v != 0 && v & 1 == 0 && (v as usize) < prog_len;
    let mut s = 0;
    if ok(long(4)) && long(4) >= 0x100 {
        s += 32;
    }
    for k in 2..64 {
        if ok(long(k * 4)) {
            s += 1;
        }
    }
    s
}

/// Z80 entry plausibility: DI / JP nn / LD SP,nn at address 0.
fn z80_entry_score(d: &[u8]) -> u32 {
    match d.first() {
        Some(0xF3) => 3 + matches!(d.get(1), Some(0x31) | Some(0xC3) | Some(0xED)) as u32,
        Some(0xC3) | Some(0x31) => 2,
        _ => 0,
    }
}

/// OKI MSM6295 phrase table plausibility: 3-byte start/end pairs,
/// start <= end, inside the 256 KiB space. Counts valid, non-empty
/// entries.
fn oki_table_score(d: &[u8]) -> u32 {
    if d.len() < 0x400 {
        return 0;
    }
    let addr = |o: usize| ((d[o] as u32) << 16 | (d[o + 1] as u32) << 8 | d[o + 2] as u32) & 0x3FFFF;
    let mut n = 0;
    for k in 1..128 {
        let (s, e) = (addr(k * 8), addr(k * 8 + 3));
        if s >= 0x400 && s < e && e < 0x40000 {
            n += 1;
        } else if !(s == 0 && e == 0) && e + 1 != s && !(d[k * 8..k * 8 + 6].iter().all(|&b| b == 0xFF)) {
            // (end = start - 1 is an empty phrase — Pang! 3's entry 8.)
            return 0;
        }
    }
    n
}

/// How many `JSR abs.l` targets in a program image land on a function
/// entry — just after an RTS/RTE/JMP, or on a MOVEM/LINK prologue.
/// Maximal for the right chip arrangement.
fn call_target_score(be: &[u8]) -> u32 {
    let word = |o: usize| u16::from_be_bytes([be[o], be[o + 1]]);
    let mut n = 0;
    let mut p = 0;
    while p + 6 <= be.len() {
        if word(p) == 0x4EB9 {
            let t = u32::from_be_bytes([be[p + 2], be[p + 3], be[p + 4], be[p + 5]]) as usize;
            if t & 1 == 0 && t >= 0x400 && t + 2 <= be.len() {
                let prev = word(t - 2);
                let here = word(t);
                if matches!(prev, 0x4E75 | 0x4E73) || (prev & 0xFFC0) == 0x4EC0 || here == 0x48E7 || (here & 0xFFF8) == 0x4E50 {
                    n += 1;
                }
            }
        }
        p += 2;
    }
    n
}

/// All orderings of `items` (≤ 6 program units → ≤ 720).
fn permutations(items: &[usize]) -> Vec<Vec<usize>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut out = Vec::new();
    for i in 0..items.len() {
        let mut rest = items.to_vec();
        let x = rest.remove(i);
        for mut p in permutations(&rest) {
            p.insert(0, x);
            out.push(p);
        }
    }
    out
}

fn interleave_bytes(even: &[u8], odd: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(even.len() * 2);
    for (e, o) in even.iter().zip(odd) {
        out.push(*e);
        out.push(*o);
    }
    out
}

fn swap16(d: &[u8]) -> Vec<u8> {
    d.chunks_exact(2).flat_map(|w| [w[1], w[0]]).collect()
}

// ------------------------------------------------------------------
// Graphics: 4 chips × 16 bits → 64-bit rows. Each row is 16 pixels:
// bytes 0..3 = bitplanes 0..3 of pixels 0..7 (bit 7 = leftmost),
// bytes 4..7 = the same for pixels 8..15.
// ------------------------------------------------------------------

fn pen(h: &[u8], bit: u32) -> u8 {
    ((h[0] >> bit) & 1) | ((h[1] >> bit) & 1) << 1 | ((h[2] >> bit) & 1) << 2 | ((h[3] >> bit) & 1) << 3
}

/// Seam continuity of a 4-chip word interleave: how often pixel 7
/// (end of the first half) matches pixel 8 (start of the second),
/// relative to pixel 6 vs 7 inside a half. ~1.0 when the chips are in
/// the right lanes; well below when halves or groups are mixed up.
fn seam_score(chips: [&[u8]; 4]) -> f32 {
    let rows = chips[0].len() / 2;
    let step = (rows / 65536).max(1);
    let (mut s67, mut s78) = (0u32, 0u32);
    let mut i = 0;
    while i < rows {
        let l = [chips[0][2 * i], chips[0][2 * i + 1], chips[1][2 * i], chips[1][2 * i + 1]];
        let r = [chips[2][2 * i], chips[2][2 * i + 1], chips[3][2 * i], chips[3][2 * i + 1]];
        let (p6, p7, p8) = (pen(&l, 1), pen(&l, 0), pen(&r, 7));
        s67 += (p6 == p7) as u32;
        s78 += (p7 == p8) as u32;
        i += step;
    }
    s78 as f32 / s67.max(1) as f32
}

const PERMS4: [[usize; 4]; 24] = {
    let mut out = [[0; 4]; 24];
    let mut n = 0;
    let mut a = 0;
    while a < 4 {
        let mut b = 0;
        while b < 4 {
            let mut c = 0;
            while c < 4 {
                let d = 6usize.wrapping_sub(a + b + c);
                if a != b && a != c && b != c && d < 4 && d != a && d != b && d != c {
                    out[n] = [a, b, c, d];
                    n += 1;
                }
                c += 1;
            }
            b += 1;
        }
        a += 1;
    }
    out
};

/// Best lane order for one group of 4 word chips (indices into
/// `chips`), and its seam score. Plane-pair swaps inside a half score
/// identically; the lower board column takes the lower lane then.
fn order_group(chips: &[Chip], group: &[usize]) -> ([usize; 4], f32) {
    let mut best = ([group[0], group[1], group[2], group[3]], -1.0f32);
    for p in PERMS4 {
        let g = [group[p[0]], group[p[1]], group[p[2]], group[p[3]]];
        let s = seam_score([&chips[g[0]].data, &chips[g[1]].data, &chips[g[2]].data, &chips[g[3]].data]);
        // Plane pairs inside a half score identically; the chip in the
        // lower board column takes the lower lane (Willow numbers its
        // mask ROMs 1/3 at columns 5/3 — by number its text and
        // palettes came out in the wrong planes), chip number when
        // there's no location.
        let key = |i: usize| (chips[i].col.unwrap_or(u32::MAX), chips[i].num.unwrap_or(u32::MAX));
        let tidy = key(g[0]) < key(g[1]) && key(g[2]) < key(g[3]);
        if s > best.1 + 1e-4 || ((s - best.1).abs() <= 1e-4 && tidy) {
            best = (g, s);
        }
    }
    best
}

/// Group 4×N same-size word chips and order their lanes. Boards
/// number their mask ROMs either in interleaved groups (1,3,5,7 /
/// 2,4,6,8) or consecutive ones (1-4 / 5-8); the grouping whose
/// weakest group has the best seam wins.
fn assemble_word_gfx(chips: &[Chip], idx: &[usize]) -> Result<(Vec<u8>, f32), String> {
    if idx.is_empty() || idx.len() % 4 != 0 {
        return Err(format!("{} graphics mask ROMs (need a multiple of 4)", idx.len()));
    }
    let mut sorted = idx.to_vec();
    sorted.sort_by_key(|&i| (chips[i].num.unwrap_or(u32::MAX), chips[i].name.clone()));
    let n = sorted.len();
    let mut schemes: Vec<Vec<Vec<usize>>> = vec![sorted.chunks(4).map(|c| c.to_vec()).collect()];
    if n >= 8 && n % 8 == 0 {
        // Interleaved pairs of groups: within each block of 8, odd
        // and even positions form one group each.
        let mut g = Vec::new();
        for block in sorted.chunks(8) {
            g.push(block.iter().step_by(2).copied().collect());
            g.push(block.iter().skip(1).step_by(2).copied().collect());
        }
        schemes.push(g);
    }
    if n >= 8 {
        // Groups by board row (sf2: rows a / c / d).
        let mut rows: Vec<char> = sorted.iter().filter_map(|&i| chips[i].row).collect();
        rows.sort();
        rows.dedup();
        let by_row: Vec<Vec<usize>> =
            rows.iter().map(|r| sorted.iter().copied().filter(|&i| chips[i].row == Some(*r)).collect()).collect();
        if by_row.iter().all(|g: &Vec<usize>| g.len() == 4) {
            schemes.push(by_row);
        }
    }
    // A group's chips hold planes of the same images, so every pair of
    // them correlates; chips of different groups don't. Mega Man's
    // interleaved scheme (1,3,5,7 / 2,4,6,8) seamed slightly better
    // than its real consecutive groups (1-4 / 5-8) though 1 and 5
    // correlate at 0.00 — its text and art came out of mixed groups.
    // Schemes whose groups all cohere win; seams decide among them.
    let coherent = |scheme: &Vec<Vec<usize>>| {
        scheme.iter().all(|g| g.iter().enumerate().all(|(k, &x)| g[k + 1..].iter().all(|&y| plane_correlation(&chips[x].data, &chips[y].data) > 0.1)))
    };
    if schemes.iter().any(&coherent) {
        schemes.retain(&coherent);
    }
    let mut best: Option<(Vec<[usize; 4]>, f32)> = None;
    for scheme in schemes {
        let ordered: Vec<([usize; 4], f32)> = scheme.iter().map(|g| order_group(chips, g)).collect();
        let worst = ordered.iter().map(|o| o.1).fold(f32::MAX, f32::min);
        if best.as_ref().is_none_or(|b| worst > b.1) {
            best = Some((ordered.into_iter().map(|o| o.0).collect(), worst));
        }
    }
    let (mut groups, score) = best.unwrap();
    groups.sort_by_key(|g| g.iter().map(|&i| chips[i].num.unwrap_or(u32::MAX)).min());
    let lane = chips[groups[0][0]].data.len();
    let mut out = Vec::with_capacity(lane * n);
    for g in &groups {
        for w in 0..lane / 2 {
            for &c in g {
                out.extend_from_slice(&chips[c].data[w * 2..w * 2 + 2]);
            }
        }
    }
    Ok((out, score))
}

/// Bit correlation of two chips (sampled): high when they hold the
/// same bit-plane of neighbouring pixels of the same images.
pub(crate) fn plane_correlation(a: &[u8], b: &[u8]) -> f64 {
    let n = a.len().min(b.len());
    let step = (n / 65536).max(1);
    let (mut sa, mut sb, mut sab, mut cnt) = (0f64, 0f64, 0f64, 0f64);
    for i in (0..n).step_by(step) {
        for bit in 0..8 {
            let (x, y) = (f64::from(a[i] >> bit & 1), f64::from(b[i] >> bit & 1));
            sa += x;
            sb += y;
            sab += x * y;
            cnt += 1.0;
        }
    }
    let (ma, mb) = (sa / cnt, sb / cnt);
    let cov = sab / cnt - ma * mb;
    let var = (ma * (1.0 - ma) * mb * (1.0 - mb)).sqrt();
    if var > 0.0 { cov / var } else { 0.0 }
}

/// Split byte-wide graphics chips into 64-bit groups of 8: chips of
/// one group hold planes of the same images and correlate; chips of
/// different groups don't. Connected components of the correlation
/// graph give the groups (Ghouls: rows a/c/e/g of columns 4 and 7 are
/// one group, rows b/d/f/h the other — not one column each). Falls
/// back to chip-number order when the components aren't groups of 8.
fn byte_groups(chips: &[Chip], sorted: &[usize]) -> Vec<Vec<usize>> {
    let n = sorted.len();
    let mut comp: Vec<usize> = (0..n).collect();
    fn find(c: &mut [usize], x: usize) -> usize {
        let mut r = x;
        while c[r] != r {
            r = c[r];
        }
        c[x] = r;
        r
    }
    for x in 0..n {
        for y in x + 1..n {
            if plane_correlation(&chips[sorted[x]].data, &chips[sorted[y]].data) > 0.1 {
                let (a, b) = (find(&mut comp, x), find(&mut comp, y));
                comp[a] = b;
            }
        }
    }
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for x in 0..n {
        let r = find(&mut comp, x);
        match groups.iter_mut().find(|g| find(&mut comp.clone(), sorted.iter().position(|&i| i == g[0]).unwrap()) == r) {
            Some(g) => g.push(sorted[x]),
            None => groups.push(vec![sorted[x]]),
        }
    }
    if groups.iter().all(|g| g.len() == 8) {
        groups.sort_by_key(|g| g.iter().filter_map(|&i| chips[i].num).min());
        groups
    } else {
        sorted.chunks(8).map(|c| c.to_vec()).collect()
    }
}

/// One 64-bit row group of 8 byte-wide chips: each chip is one byte
/// lane (one bit-plane of one 8-pixel half). Chips holding the same
/// plane of the left and right halves correlate strongly (neighbouring
/// pixels), so the group splits into 4 such pairs; which member of
/// each pair is the left half is decided by seam continuity (pixel 7
/// → 8), and planes follow board position (see the plane-order note
/// in the body). Returns the assembled rows and the seam score.
/// One 64-bit graphics group built from 8 lanes of mixed origin.
struct MixedGroup {
    /// The 8 lanes as pseudo-chips (a byte chip, or one byte lane of a
    /// 16-bit mask over one byte-chip-deep slice; board position kept).
    lanes: Vec<Chip>,
    /// Chips consumed.
    parents: Vec<usize>,
    /// Sort key among graphics blocks: (lowest byte-chip number) * 16
    /// + depth slice.
    order: u32,
}

/// Forgotten Worlds-style boards put 16-bit mask ROMs and byte chips
/// in the same 64-bit rows: a mask feeds two byte lanes, and being
/// twice as deep as the byte chips, it feeds two groups (first half,
/// second half). Split every mask into (lane, slice) streams of a byte
/// chip's depth, find correlation families among all streams, and
/// accept when every mask stream lands in a family of exactly 8 (the
/// byte families of 6 or 4 complete with a mask's lanes). `None` when
/// the board isn't like that.
fn mixed_lane_groups(chips: &[Chip], masks: &[usize], small: &[usize]) -> Option<Vec<MixedGroup>> {
    let depth = chips[small[0]].data.len();
    if small.iter().any(|&i| chips[i].data.len() != depth) {
        return None;
    }
    // (pseudo-chip, parent, slice)
    let mut lanes: Vec<(Chip, usize, usize)> = Vec::new();
    for &m in masks {
        let d = &chips[m].data;
        let lane_len = d.len() / 2;
        if lane_len % depth != 0 {
            return None;
        }
        for lane in 0..2 {
            let stream: Vec<u8> = d.iter().skip(lane).step_by(2).copied().collect();
            for (slice, part) in stream.chunks(depth).enumerate() {
                let mut c = chips[m].clone();
                c.name = format!("{}[{}{}]", chips[m].name, ["hi", "lo"][lane], slice);
                c.data = part.to_vec();
                lanes.push((c, m, slice));
            }
        }
    }
    for &i in small {
        lanes.push((chips[i].clone(), i, usize::MAX));
    }
    let n = lanes.len();
    let mut comp: Vec<usize> = (0..n).collect();
    fn root(c: &mut [usize], x: usize) -> usize {
        let mut r = x;
        while c[r] != r {
            r = c[r];
        }
        c[x] = r;
        r
    }
    for x in 0..n {
        for y in x + 1..n {
            // Two lanes of the same mask correlate trivially; families
            // are about images, so only cross-chip links count.
            // 0.15: a 0.10 brush with a program byte chip (lw43.13h) must
            // not chain into a family.
            if lanes[x].1 != lanes[y].1 && plane_correlation(&lanes[x].0.data, &lanes[y].0.data) > 0.15 {
                let (a, b) = (root(&mut comp, x), root(&mut comp, y));
                comp[a] = b;
            }
        }
    }
    let mut fams: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
    for x in 0..n {
        let r = root(&mut comp, x);
        fams.entry(r).or_default().push(x);
    }
    let mut out = Vec::new();
    for members in fams.values() {
        let has_mask = members.iter().any(|&x| lanes[x].2 != usize::MAX);
        if !has_mask {
            continue;
        }
        if members.len() != 8 {
            return None;
        }
        let byte_min = members.iter().filter(|&&x| lanes[x].2 == usize::MAX).filter_map(|&x| lanes[x].0.num).min().unwrap_or(0);
        let slice = members.iter().map(|&x| lanes[x].2).filter(|&s| s != usize::MAX).min().unwrap_or(0) as u32;
        let mut parents: Vec<usize> = members.iter().map(|&x| lanes[x].1).collect();
        parents.sort();
        parents.dedup();
        out.push(MixedGroup { lanes: members.iter().map(|&x| lanes[x].0.clone()).collect(), parents, order: byte_min * 16 + slice });
    }
    // Every mask stream must be placed.
    let placed: usize = out.iter().map(|g| g.lanes.iter().filter(|c| c.name.contains('[')).count()).sum();
    let total_mask_lanes = lanes.iter().filter(|l| l.2 != usize::MAX).count();
    (placed == total_mask_lanes && !out.is_empty()).then_some(out)
}

fn assemble_byte_gfx(chips: &[Chip], group: &[usize]) -> (Vec<u8>, f32) {
    // Every pairing of the 8 chips into 4 (left, right) plane pairs,
    // every left/right choice: the best pixel 7→8 seam wins (greedy
    // strongest-correlation pairing went wrong where several partners
    // correlate alike — Ghouls' second group), correlation breaking
    // near-ties.
    let data = |k: usize| &chips[group[k]].data;
    let rows = data(0).len();
    let step = (rows / 16384).max(1);
    let corr: Vec<Vec<f64>> = (0..8).map(|x| (0..8).map(|y| if x == y { 0.0 } else { plane_correlation(data(x), data(y)) }).collect()).collect();
    let mut pairings: Vec<[(usize, usize); 4]> = Vec::new();
    fn pair_up(left: &mut Vec<usize>, cur: &mut Vec<(usize, usize)>, out: &mut Vec<[(usize, usize); 4]>) {
        if left.is_empty() {
            out.push([cur[0], cur[1], cur[2], cur[3]]);
            return;
        }
        let a = left.remove(0);
        for k in 0..left.len() {
            let b = left.remove(k);
            cur.push((a, b));
            pair_up(left, cur, out);
            cur.pop();
            left.insert(k, b);
        }
        left.insert(0, a);
    }
    pair_up(&mut (0..8).collect(), &mut Vec::new(), &mut pairings);
    let mut best: Option<(f32, [usize; 4], [usize; 4])> = None;
    for pairs in &pairings {
        let c: f64 = pairs.iter().map(|&(x, y)| corr[x][y]).sum();
        for flips in 0..16u32 {
            let pick = |p: usize| if flips >> p & 1 == 0 { pairs[p] } else { (pairs[p].1, pairs[p].0) };
            let left: [usize; 4] = std::array::from_fn(|p| pick(p).0);
            let right: [usize; 4] = std::array::from_fn(|p| pick(p).1);
            let (mut s67, mut s78) = (0u32, 0u32);
            for i in (0..rows).step_by(step) {
                let l: [u8; 4] = std::array::from_fn(|k| data(left[k])[i]);
                let r: [u8; 4] = std::array::from_fn(|k| data(right[k])[i]);
                let (p6, p7, p8) = (pen(&l, 1), pen(&l, 0), pen(&r, 7));
                s67 += (p6 == p7) as u32;
                s78 += (p7 == p8) as u32;
            }
            let seam = s78 as f32 / s67.max(1) as f32 + (c as f32) * 1e-3;
            if best.is_none_or(|b| seam > b.0) {
                best = Some((seam, left, right));
            }
        }
    }
    let (seam, mut left, mut right) = best.expect("pairings");
    // Planes by ascending chip number of the left half; the right half
    // follows its partners.
    let mut order: Vec<usize> = (0..4).collect();
    // Plane order by board position: each column's two chips (rows
    // c/d) act as one 16-bit lane like a word ROM — column 3 carries
    // planes 0-1, column 5 planes 2-3 — with row d the low plane.
    // Measured on Willow and Mercs (the only byte-wide boards): of
    // the 24 orders this one gives by far the smoothest picture, and
    // chip-number order (3c, 5c, 3d, 5d) painted Willow's mountain
    // edges as teal blocks.
    order.sort_by_key(|&k| {
        let c = &chips[group[left[k]]];
        (c.col.unwrap_or(u32::MAX), std::cmp::Reverse(c.row), c.num.unwrap_or(u32::MAX))
    });
    left = std::array::from_fn(|k| left[order[k]]);
    right = std::array::from_fn(|k| right[order[k]]);
    let mut out = Vec::with_capacity(rows * 8);
    for i in 0..rows {
        for &k in left.iter().chain(right.iter()) {
            out.push(data(k)[i]);
        }
    }
    (out, seam)
}

/// Tile-size structure of a graphics region (see `classify_gfx`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GfxKind {
    /// Mostly transparent / too little data to tell — any layer may use it.
    Unknown,
    Tile8,
    /// 16×16 tiles that are mostly opaque — background (scroll2) art.
    Tile16,
    /// 16×16 tiles with lots of transparency — sprite (object) art.
    Sprite16,
    Tile32,
}

/// Granularity of `classify_gfx`: 64 KiB = 1024 8×8 tile units.
pub const GFX_REGION: usize = 0x10000;

/// Which tile size each 64 KiB region of graphics holds, read from
/// the pixels: 16-wide tiles are continuous across the middle of each
/// 8-byte row (pixel 7 → 8) and from row 7 to row 8 of a 128-byte
/// tile; 8×8 tiles break at both (each half-row and each 8-row block
/// is its own tile); 32-wide tiles are also continuous from one
/// row-unit to the next (pixel 15 → 16). The board's tile-bank decoder
/// gives each layer its own regions; a code outside them draws
/// nothing.
pub fn classify_gfx(gfx: &[u8]) -> Vec<GfxKind> {
    smooth_kinds(classify_raw(gfx))
}

/// Clean up per-region misreads (see `classify_gfx`).
fn smooth_kinds(mut k: Vec<GfxKind>) -> Vec<GfxKind> {
    // Banks are long runs of one tile size: a lone region that
    // disagrees with both neighbours is a misread (a mostly-flat or
    // repetitive stretch), so it takes their kind.
    for i in 1..k.len().saturating_sub(1) {
        if k[i - 1] == k[i + 1] && k[i - 1] != GfxKind::Unknown && k[i] != k[i - 1] {
            k[i] = k[i - 1];
        }
    }
    // The same at the ends of the ROM, where a region has one
    // neighbour: a lone first/last region inside a long run (U.N.
    // Squadron's region 0 reads as 8×8 but sits in front of its sprite
    // bank; its text layer's blank filler code points there).
    let n = k.len();
    if n >= 3 {
        for (i, a, b) in [(0, 1, 2), (n - 1, n - 2, n - 3)] {
            if k[a] == k[b] && k[a] != GfxKind::Unknown && k[i] != GfxKind::Unknown && k[i] != k[a] {
                k[i] = k[a];
            }
        }
    }
    k
}

fn classify_raw(gfx: &[u8]) -> Vec<GfxKind> {
    let pen4 = |h: &[u8], bit: u32| pen(&[h[3], h[2], h[1], h[0]], bit);
    gfx.chunks(GFX_REGION)
        .map(|c| {
            // Vertical: row 6→7 vs row 7→8 inside each 128-byte block.
            let (mut v67, mut v78) = (0u32, 0u32);
            for t in (0..c.len()).step_by(128) {
                if t + 72 > c.len() {
                    break;
                }
                for x in 0..16usize {
                    let at = |row: usize| {
                        let h = &c[t + row * 8 + if x < 8 { 0 } else { 4 }..][..4];
                        pen4(h, 7 - (x & 7) as u32)
                    };
                    let (a6, a7, a8) = (at(6), at(7), at(8));
                    if a7 == 15 && a8 == 15 {
                        continue;
                    }
                    v67 += (a6 == a7) as u32;
                    v78 += (a7 == a8) as u32;
                }
            }
            let vert = v78 as f32 / v67.max(1) as f32;
            let (mut e67, mut e78, mut e1415, mut e1516, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for o in (0..c.len().saturating_sub(16)).step_by(16) {
                let (l, r, l2) = (&c[o..o + 4], &c[o + 4..o + 8], &c[o + 8..o + 12]);
                let (p6, p7, p8) = (pen4(l, 1), pen4(l, 0), pen4(r, 7));
                let (p14, p15, p16) = (pen4(r, 1), pen4(r, 0), pen4(l2, 7));
                if p7 == 15 && p8 == 15 {
                    continue;
                }
                n += 1;
                e67 += (p6 == p7) as u32;
                e78 += (p7 == p8) as u32;
                e1415 += (p14 == p15) as u32;
                e1516 += (p15 == p16) as u32;
            }
            if n < 256 {
                return GfxKind::Unknown;
            }
            let seam = e78 as f32 / e67.max(1) as f32;
            let next = e1516 as f32 / e1415.max(1) as f32;
            if seam < 0.6 || vert < 0.6 {
                GfxKind::Tile8
            } else if seam > 0.75 && next >= 0.8 {
                GfxKind::Tile32
            } else if seam > 0.75 {
                // Cut-out character art is ~40-60% transparent; scroll
                // backgrounds ~0-15%.
                let mut clear = 0u32;
                for h in c.chunks_exact(4) {
                    clear += (h[0] & h[1] & h[2] & h[3]).count_ones();
                }
                if clear * 100 / (c.len() as u32 * 2) > 30 { GfxKind::Sprite16 } else { GfxKind::Tile16 }
            } else {
                GfxKind::Unknown
            }
        })
        .collect()
}

// ------------------------------------------------------------------
// CPS-1
// ------------------------------------------------------------------

/// A CPS-1 board's ROM regions, assembled.
#[derive(Clone)]
pub struct Cps1Roms {
    /// 68000 program, big-endian.
    pub program: Vec<u8>,
    /// Graphics in the 64-bit row format above.
    pub gfx: Vec<u8>,
    /// Sound CPU program (64 KiB; QSound boards: 128 KiB).
    pub z80: Vec<u8>,
    /// OKI MSM6295 samples (empty on QSound boards).
    pub oki: Vec<u8>,
    /// QSound sample ROM (QSound boards only).
    pub qsound: Vec<u8>,
    /// Kabuki key of the QSound sound CPU, if already known (callers
    /// may cache the result of `kabuki::recover`); recovered at machine
    /// construction otherwise.
    pub kabuki: Option<crate::kabuki::Key>,
    /// Low-byte encrypted program blocks (Pang! 3). Still ciphertext
    /// after loading: `recover_cipher` (or `set_cipher_keys` with a
    /// cached key) decrypts them; `Cps1::new` recovers any left.
    pub encrypted: Vec<crate::lowcipher::EncryptedBlock>,
    /// Human-readable decisions, for diagnostics.
    pub log: Vec<String>,
}

impl Cps1Roms {
    pub fn is_qsound(&self) -> bool {
        !self.qsound.is_empty()
    }
}

pub fn load_cps1(path: &Path) -> Result<Cps1Roms, String> {
    let chips = read_zip(path)?;
    assemble_cps1(&chips)
}

pub fn assemble_cps1(chips: &[Chip]) -> Result<Cps1Roms, String> {
    let mut log = Vec::new();
    let mut used = vec![false; chips.len()];
    let is_q = |c: &Chip| {
        let s = c.name.to_ascii_lowercase();
        s.contains("-q") && s.split("-q").nth(1).is_some_and(|t| t.starts_with(|ch: char| ch.is_ascii_digit()))
    };
    let row_in = |c: &Chip, rows: &str| c.row.is_some_and(|r| rows.contains(r));

    // QSound boards: "-qN" sample chips + a 128 KiB "_q" sound program.
    let mut qsound = Vec::new();
    let mut qs: Vec<usize> = (0..chips.len()).filter(|&i| is_q(&chips[i])).collect();
    qs.sort_by_key(|&i| chips[i].num);
    for &i in &qs {
        qsound.extend_from_slice(&chips[i].data);
        used[i] = true;
    }

    // Sound program: the chip whose first bytes are a Z80 entry, among
    // the 64/128 KiB chips outside the program/graphics rows.
    // QSound boards encrypt it (no recognizable entry) — their label
    // marks it instead (`_q` / `_qa`).
    let q_label = |c: &Chip| {
        let s = c.name.to_ascii_lowercase();
        s.contains("_q.") || s.contains("_qa.")
    };
    let zi = (0..chips.len())
        .filter(|&i| !used[i] && matches!(chips[i].data.len(), 0x10000 | 0x20000))
        .filter(|&i| qs.is_empty() || chips[i].data.len() == 0x20000)
        .max_by_key(|&i| (!qs.is_empty() && q_label(&chips[i]), z80_entry_score(&chips[i].data), chips[i].data.len() == 0x10000))
        .filter(|&i| z80_entry_score(&chips[i].data) > 0 || (!qs.is_empty() && q_label(&chips[i])))
        .ok_or("no Z80 sound program found")?;
    let z80 = chips[zi].data.clone();
    used[zi] = true;
    log.push(format!("z80: {}", chips[zi].name));

    // OKI samples: 128 KiB chips in row c at columns 11/12 (or the
    // chip carrying a phrase table plus its next-column neighbour).
    let mut oki = Vec::new();
    if qs.is_empty() {
        let mut cand: Vec<usize> = (0..chips.len())
            // Row c from column 11 on (Pnickj's sit at 12c/13c) — unless
            // that chip is graphics: it then correlates with a family of
            // other small chips (Forgotten Worlds' lw_27.11c; its
            // samples are lw-03u/04u at 12e/13e).
            .filter(|&i| !used[i] && chips[i].data.len() == 0x20000 && chips[i].row == Some('c') && chips[i].col.is_some_and(|c| c >= 11))
            .collect();
        cand.sort_by_key(|&i| chips[i].col);
        if let Some(&first) = cand.first() {
            let graphics = (0..chips.len()).any(|j| {
                j != first && !used[j] && chips[j].data.len() == 0x20000 && !cand.contains(&j) && plane_correlation(&chips[first].data, &chips[j].data) > 0.3
            });
            if graphics {
                cand.clear();
            }
        }
        if cand.is_empty() {
            if let Some(t) = (0..chips.len())
                .filter(|&i| !used[i] && chips[i].data.len() == 0x20000)
                .max_by_key(|&i| oki_table_score(&chips[i].data))
                .filter(|&i| oki_table_score(&chips[i].data) >= 4)
            {
                cand.push(t);
                if let Some(n) = (0..chips.len()).find(|&i| {
                    !used[i] && i != t && chips[i].data.len() == 0x20000 && chips[i].row == chips[t].row
                        && chips[i].col.zip(chips[t].col).is_some_and(|(a, b)| a == b + 1)
                }) {
                    cand.push(n);
                }
            }
        }
        cand.sort_by_key(|&i| chips[i].col);
        for &i in &cand {
            oki.extend_from_slice(&chips[i].data);
            used[i] = true;
        }
        log.push(format!("oki: {}", cand.iter().map(|&i| chips[i].name.as_str()).collect::<Vec<_>>().join(" + ")));
    }

    // Mixed groups: 16-bit masks and byte chips sharing 64-bit rows.
    let mut mixed_blocks: Vec<(u32, Vec<u8>)> = Vec::new();
    {
        let masks_ad: Vec<usize> = (0..chips.len()).filter(|&i| !used[i] && chips[i].data.len() >= 0x80000 && row_in(&chips[i], "abcd")).collect();
        let small: Vec<usize> = (0..chips.len()).filter(|&i| !used[i] && (0x10000..=0x20000).contains(&chips[i].data.len())).collect();
        if !masks_ad.is_empty() && masks_ad.len() % 4 != 0 && !small.is_empty() {
            if let Some(groups) = mixed_lane_groups(chips, &masks_ad, &small) {
                for g in &groups {
                    for &i in &g.parents {
                        used[i] = true;
                    }
                    let (data, seam) = assemble_byte_gfx(&g.lanes, &(0..8).collect::<Vec<_>>());
                    log.push(format!("gfx mixed group ({}), seam {seam:.3}", g.lanes.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ")));
                    mixed_blocks.push((g.order, data));
                }
            }
        }
    }

    // Graphics masks outside rows a-d: when the masks in rows a-d
    // don't make whole 4-chip groups, same-size chips whose label
    // continues their numbered run are masks too (Ghouls: dm-05.3a,
    // dm-06.3c, dm-07.3f, dm-08.3g — the last two sit in program rows
    // and were taken for program ROMs; dm-17.7j stays program).
    let prefix = |c: &Chip| -> String { c.name.chars().take_while(|ch| !ch.is_ascii_digit()).collect::<String>().to_ascii_lowercase() };
    let mut extra_masks: Vec<usize> = Vec::new();
    {
        let base: Vec<usize> = (0..chips.len()).filter(|&i| !used[i] && chips[i].data.len() >= 0x80000 && row_in(&chips[i], "abcd")).collect();
        if !base.is_empty() && base.len() % 4 != 0 {
            let (size, fam) = (chips[base[0]].data.len(), prefix(&chips[base[0]]));
            let nums: Vec<u32> = base.iter().filter_map(|&i| chips[i].num).collect();
            let (lo, hi) = (nums.iter().copied().min().unwrap_or(0), nums.iter().copied().max().unwrap_or(0));
            let mut need = 4 - base.len() % 4;
            // Same family and size; numbers inside the run first
            // (Forgotten Worlds: lw-02/06/08 + lw-07.10g), then the
            // closest above it (Ghouls: dm-05/06 + dm-07.3f, dm-08.3g).
            let mut cand: Vec<usize> = (0..chips.len())
                .filter(|&i| !used[i] && !base.contains(&i) && chips[i].data.len() == size && prefix(&chips[i]) == fam && chips[i].num.is_some_and(|n| n + 4 >= lo))
                .collect();
            cand.sort_by_key(|&i| {
                let n = chips[i].num.unwrap_or(u32::MAX);
                (if n <= hi { 0 } else { n - hi }, n)
            });
            let reach = hi + need as u32;
            for &i in &cand {
                if need == 0 || chips[i].num.is_some_and(|n| n > reach) {
                    break;
                }
                extra_masks.push(i);
                need -= 1;
            }
            if need == 0 {
                for &i in &extra_masks {
                    used[i] = true;
                }
                log.push(format!("gfx masks from the label run: {}", extra_masks.iter().map(|&i| chips[i].name.as_str()).collect::<Vec<_>>().join(", ")));
            } else {
                extra_masks.clear();
            }
        }
    }

    // Byte-wide graphics found by content: small chips holding planes
    // of the same images correlate, so a correlation family of 8 (or
    // 16, …) is graphics wherever the board puts it — Ghouls' rows
    // a/c/e/g and b/d/f/h of two columns, Pnickj's families spread
    // over rows a-h including program rows e/f/h. A family where two
    // chips interleave into 68000 code is program (byte-pair code ROMs
    // correlate too).
    let mut column_groups: Vec<Vec<usize>> = Vec::new();
    {
        let small: Vec<usize> = (0..chips.len()).filter(|&i| !used[i] && chips[i].data.len() <= 0x20000 && chips[i].data.len() >= 0x10000).collect();
        let n = small.len();
        let mut comp: Vec<usize> = (0..n).collect();
        fn root(c: &mut [usize], x: usize) -> usize {
            let mut r = x;
            while c[r] != r {
                r = c[r];
            }
            c[x] = r;
            r
        }
        for x in 0..n {
            for y in x + 1..n {
                if chips[small[x]].data.len() == chips[small[y]].data.len() && plane_correlation(&chips[small[x]].data, &chips[small[y]].data) > 0.1 {
                    let (a, b) = (root(&mut comp, x), root(&mut comp, y));
                    comp[a] = b;
                }
            }
        }
        let mut families: Vec<Vec<usize>> = Vec::new();
        for x in 0..n {
            let r = root(&mut comp, x);
            if let Some(f) = families.iter_mut().find(|f| f[0] == r) {
                f.push(small[x]);
            } else {
                families.push(vec![r, small[x]]);
            }
        }
        let interleave = |a: &[u8], b: &[u8]| -> Vec<u8> { a.iter().zip(b).flat_map(|(&x, &y)| [x, y]).collect() };
        for f in families {
            let members = &f[1..];
            if members.len() < 8 || members.len() % 8 != 0 {
                continue;
            }
            let code = members.iter().any(|&x| {
                members.iter().any(|&y| x != y && m68k_code_score(&interleave(&chips[x].data, &chips[y].data)) > 0.5)
            });
            if code {
                continue;
            }
            for &i in members {
                used[i] = true;
            }
            log.push(format!("gfx family: {}", members.iter().map(|&i| chips[i].name.as_str()).collect::<Vec<_>>().join(", ")));
            column_groups.push(members.to_vec());
        }
    }

    // Program: word-wide chips in rows f/h/j, and byte pairs (same
    // column, two rows among e/f/h/j). Graphics masks live in rows
    // a/c/d, so position separates the two.
    struct Unit {
        data: Vec<u8>,
        col: u32,
        word: bool,
        names: String,
    }
    let words: Vec<usize> = (0..chips.len())
        // Program word ROMs are at most 512 KiB; bigger chips are
        // graphics (Pang! 3's pa3-07m.2f, 2 MiB, sits in row f).
        .filter(|&i| !used[i] && (0x80000..=0x80000).contains(&chips[i].data.len()) && row_in(&chips[i], "fghjl"))
        .collect();
    // One byte order for all of a set's word chips: the one giving a
    // word chip a valid vector table, else the stored order only when
    // it clearly reads as more 68000 code — CPS mask ROMs are dumped
    // byte-swapped, and a data-only chip (ffight's palettes/maps in
    // 32m.8h) gives no code evidence either way.
    let est_total: usize = chips.iter().filter(|c| row_in(c, "efghjl")).map(|c| c.data.len()).sum::<usize>() * 2;
    let by_vectors = words
        .iter()
        .flat_map(|&i| [(&chips[i].data, false), (&swap16(&chips[i].data), true)].map(|(d, sw)| (vector_score(d, est_total), sw, m68k_code_score(d))))
        // A vector table only counts in an orientation that also reads
        // as code: Little Nemo's data-only 32m.8h happens to look like
        // one in stored order, which un-swapped it — its tilemap tables
        // (title logo, every stage background) came out byte-swapped.
        .filter(|v| v.0 >= 32 && v.2 > 0.5)
        .map(|v| (v.0, v.1))
        .max_by_key(|v| v.0);
    let swap_words = match by_vectors {
        Some((_, sw)) => sw,
        None => {
            let (mut plain, mut swapped) = (0.0f32, 0.0f32);
            for &i in &words {
                plain += m68k_code_score(&chips[i].data);
                swapped += m68k_code_score(&swap16(&chips[i].data));
            }
            if plain < 0.5 && swapped < 0.5 {
                // Data only: tables step by +1 (tile codes, counters) in
                // the right byte order and by +0x100 in the wrong one.
                // Stored order needs a clear 2x margin (Ghouls' dm-17.7j
                // 2406:519 — swapped, its tilemap codes read 0xC000,
                // 0xC100 … and the stages were black); everything else
                // keeps the board's usual swap.
                let (mut inc, mut inc256) = (0u32, 0u32);
                for &i in &words {
                    inc += step_count(&chips[i].data, 1);
                    inc256 += step_count(&chips[i].data, 0x100);
                }
                !(inc > 2 * inc256)
            } else {
                !(plain > 2.0 * swapped + 0.1)
            }
        }
    };
    let units: Vec<Unit> = words
        .iter()
        .map(|&i| {
            used[i] = true;
            let d = &chips[i].data;
            Unit { data: if swap_words { swap16(d) } else { d.clone() }, col: chips[i].col.unwrap_or(0), word: true, names: chips[i].name.clone() }
        })
        .collect();
    let bytes: Vec<usize> =
        (0..chips.len()).filter(|&i| !used[i] && chips[i].data.len() <= 0x20000 && row_in(&chips[i], "efhj")).collect();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for (k, &i) in bytes.iter().enumerate() {
        for &j in &bytes[k + 1..] {
            let (ci, cj) = (&chips[i], &chips[j]);
            if ci.col == cj.col && ci.row != cj.row && ci.data.len() == cj.data.len() && !pairs.iter().any(|&(a, b)| [a, b].contains(&i) || [a, b].contains(&j)) {
                pairs.push(if ci.row < cj.row { (i, j) } else { (j, i) });
            }
        }
    }
    // Which row carries the even (high) byte is the same for every pair
    // on a board; both wirings are tried and judged with the layout.
    for &(a, b) in &pairs {
        used[a] = true;
        used[b] = true;
    }
    let pair_units = |lo_first: bool| -> Vec<Unit> {
        pairs
            .iter()
            .map(|&(a, b)| {
                let (e, o) = if lo_first { (a, b) } else { (b, a) };
                Unit {
                    data: interleave_bytes(&chips[e].data, &chips[o].data),
                    col: chips[e].col.unwrap_or(0),
                    word: false,
                    names: format!("{}+{}", chips[e].name, chips[o].name),
                }
            })
            .collect()
    };
    if units.is_empty() && pairs.is_empty() {
        return Err("no 68000 program found".into());
    }
    // Order: a unit with a valid vector table goes first; the rest are
    // arranged so the most absolute JSR targets land on function
    // entries (boards differ — sf2 wraps columns 11,12,9,10; dino's
    // word chips descend 8f,7f,6f; slammast slots pairs between word
    // chips). Ties keep column order.
    let mut best: Option<(bool, u32, Vec<u8>, Vec<String>)> = None;
    for lo_first in if pairs.is_empty() { vec![true] } else { vec![true, false] } {
        let mut cand: Vec<Unit> = units.iter().map(|u| Unit { data: u.data.clone(), col: u.col, word: u.word, names: u.names.clone() }).collect();
        cand.extend(pair_units(lo_first));
        cand.sort_by_key(|u| (u.word, u.col));
        let total: usize = cand.iter().map(|u| u.data.len()).sum();
        for first in (0..cand.len()).filter(|&k| vector_score(&cand[k].data, total) >= 32) {
            let rest: Vec<usize> = (0..cand.len()).filter(|&k| k != first).collect();
            for perm in permutations(&rest) {
                let order: Vec<usize> = std::iter::once(first).chain(perm).collect();
                let image: Vec<u8> = order.iter().flat_map(|&k| cand[k].data.iter().copied()).collect();
                let key = (vector_score(&image, total) >= 32, call_target_score(&image));
                if best.as_ref().is_none_or(|b| key > (b.0, b.1)) {
                    let names = order.iter().map(|&k| cand[k].names.clone()).collect();
                    best = Some((key.0, key.1, image, names));
                }
            }
        }
    }
    let Some((_, calls, program, names)) = best else {
        return Err(format!("program has no valid reset vector ({})", log.join("; ")));
    };
    let mut at = 0;
    for (n, u) in names.iter().zip(0..) {
        let _ = u;
        log.push(format!("prog {at:06x}: {n}"));
        at += chips.iter().filter(|c| n.split('+').any(|p| p == c.name)).map(|c| c.data.len()).sum::<usize>();
    }
    log.push(format!("call targets {calls}"));
    // Pang! 3: one program block with every word's low byte through a
    // byte substitution. Only detected here — the key is recovered from
    // the block itself (`recover_cipher`, seconds) or a cached one set.
    let encrypted = crate::lowcipher::find_encrypted(&program);
    for b in &encrypted {
        log.push(format!("program block {:06x}: low-byte cipher", b.start));
    }
    let vs = vector_score(&program, program.len());
    log.push(format!("vectors {vs}"));
    if vs < 32 {
        return Err(format!("program has no valid reset vector ({})", log.join("; ")));
    }

    // Graphics: everything left.
    let rest: Vec<usize> = (0..chips.len()).filter(|&i| !used[i]).collect();
    let mut masks: Vec<usize> = rest.iter().copied().filter(|&i| chips[i].data.len() >= 0x80000).collect();
    masks.extend(extra_masks.iter().copied());
    let mut bytes: Vec<usize> = rest.iter().copied().filter(|&i| chips[i].data.len() < 0x80000).collect();
    for g in &column_groups {
        bytes.extend(g.iter().copied());
    }
    // Blocks of graphics in chip-number order: the word-wide mask ROMs
    // and the byte-wide groups (Willow, Mercs: 4 mask ROMs + 8 byte
    // chips numbered after them).
    let mut blocks: Vec<(u32, Vec<u8>)> = Vec::new();
    // Masks bigger than 1 MiB act as two 1 MiB word chips (lower and
    // upper half — Pang! 3's two 2 MiB ROMs form one 4-lane group:
    // [A lo, B lo | A hi, B hi], seam 0.97).
    let split: Vec<Chip>;
    let (gfx_chips, masks): (&[Chip], Vec<usize>) = if masks.len() % 4 != 0 && masks.iter().all(|&i| chips[i].data.len() >= 0x200000) {
        split = masks
            .iter()
            .flat_map(|&i| {
                let c = &chips[i];
                let h = c.data.len() / 2;
                [(0usize, "lo"), (1, "hi")].map(|(k, t)| Chip { name: format!("{}[{t}]", c.name), data: c.data[k * h..(k + 1) * h].to_vec(), num: c.num.map(|n| n * 2 + k as u32), col: c.col, row: c.row })
            })
            .collect();
        log.push(format!("gfx: {} masks split into halves", masks.len()));
        (&split, (0..split.len()).collect())
    } else {
        (chips, masks)
    };
    if !masks.is_empty() {
        let (g, seam) = assemble_word_gfx(gfx_chips, &masks)?;
        log.push(format!("gfx: {} chips, seam {:.3}", masks.len(), seam));
        blocks.push((masks.iter().filter_map(|&i| gfx_chips[i].num).min().unwrap_or(0), g));
    }
    if !bytes.is_empty() {
        let mut sorted = bytes.clone();
        sorted.sort_by_key(|&i| (chips[i].num.unwrap_or(u32::MAX), chips[i].name.clone()));
        let len = chips[sorted[0]].data.len();
        if sorted.len() % 8 != 0 || sorted.iter().any(|&i| chips[i].data.len() != len) {
            let names: Vec<&str> = sorted.iter().map(|&i| chips[i].name.as_str()).collect();
            return Err(format!("byte-wide graphics ROMs don't form groups of 8 ({})", names.join(", ")));
        }
        for group in byte_groups(chips, &sorted).iter().map(|g| g.as_slice()) {
            let (g, seam) = assemble_byte_gfx(chips, group);
            log.push(format!("gfx: 8 byte chips, seam {seam:.3}"));
            blocks.push((group.iter().filter_map(|&i| chips[i].num).min().unwrap_or(0), g));
        }
    }
    blocks.extend(mixed_blocks);
    blocks.sort_by_key(|b| b.0);
    let gfx: Vec<u8> = blocks.into_iter().flat_map(|b| b.1).collect();

    Ok(Cps1Roms { program, gfx, z80, oki, qsound, kabuki: None, encrypted, log })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Byte-wide group: chips pair up by plane (left/right halves of
    /// the same plane correlate), and planes go by board position —
    /// column first, row d before c (Willow/Mercs: 3d, 3c, 5d, 5c).
    /// Chip-number order (3c, 5c, 3d, 5d) painted Willow's mountain
    /// edges as teal blocks.
    #[test]
    fn byte_wide_planes_follow_board_position() {
        // Each pair (left, right) shares one stream; streams differ per
        // pair, so only the true pairing has a continuous seam.
        let mut seed = 0x1234_5678u32;
        let mut stream = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    // Solid plane rows: only the true left/right pairs
                    // are continuous across the half-row seam.
                    if seed & 0x100 != 0 { 0xFF } else { 0x00 }
                })
                .collect()
        };
        let pairs = [("wl_10.3c", "wl_14.7c"), ("wl_12.5c", "wl_16.9c"), ("wl_20.3d", "wl_24.7d"), ("wl_22.5d", "wl_26.9d")];
        let mut chips = Vec::new();
        let mut first_byte = std::collections::HashMap::new();
        for (l, r) in pairs {
            let d = stream(4096);
            first_byte.insert(l, d[0]);
            chips.push(Chip::new(l, d.clone()));
            chips.push(Chip::new(r, d));
        }
        let mut group: Vec<usize> = (0..8).collect();
        group.sort_by_key(|&i| chips[i].num);
        let (out, _) = assemble_byte_gfx(&chips, &group);
        let want = [first_byte["wl_20.3d"], first_byte["wl_10.3c"], first_byte["wl_22.5d"], first_byte["wl_12.5c"]];
        assert_eq!(&out[0..4], &want, "left-half planes");
        assert_eq!(&out[4..8], &want, "right half follows its partners");
    }

    /// A lone region at either end of the ROM takes its run's kind
    /// (U.N. Squadron's region 0 read as 8×8 in front of its sprite
    /// bank, and its text filler code drew a glyph over the stage).
    #[test]
    fn lone_edge_region_joins_its_run() {
        use GfxKind::*;
        let k = smooth_kinds(vec![Tile8, Sprite16, Sprite16, Sprite16, Tile32, Tile32, Tile8]);
        assert_eq!(k, vec![Sprite16, Sprite16, Sprite16, Sprite16, Tile32, Tile32, Tile32]);
        // A real two-region run at the edge stays.
        let k = smooth_kinds(vec![Tile8, Tile8, Sprite16, Sprite16]);
        assert_eq!(k, vec![Tile8, Tile8, Sprite16, Sprite16]);
    }

    #[test]
    fn chip_names_parse() {
        let c = Chip::new("ff-32m.8h", vec![]);
        assert_eq!((c.num, c.col, c.row), (Some(32), Some(8), Some('h')));
        let c = Chip::new("sf2e_28g.9e", vec![]);
        assert_eq!((c.num, c.col, c.row), (Some(28), Some(9), Some('e')));
        let c = Chip::new("rcm_01.3a", vec![]);
        assert_eq!(c.num, Some(1));
        let c = Chip::new("ssf2.key", vec![]);
        assert_eq!((c.col, c.row), (None, None));
    }

    #[test]
    fn perms_are_all_distinct() {
        let mut v = PERMS4.to_vec();
        v.sort();
        v.dedup();
        assert_eq!(v.len(), 24);
    }
}
