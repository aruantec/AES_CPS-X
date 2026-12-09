//! CPS-2 romset loader. Chip roles come from the board numbers in the
//! labels and from content:
//! - `01`/`02` (128 KiB): the Z80 sound program, in that order;
//! - `03`-`10`: the 68000 program, 16-bit words stored byte-swapped,
//!   enciphered per the set's `.key` (`cps2crypt`);
//! - graphics: chips that correlate as 4-lane families (every pair holds
//!   planes of the same images — measured 0.22-0.58 against ~0 for
//!   anything else), lanes in board-number order (13/15/17/19,
//!   14/16/18/20, 21/23/25/27), families in number order;
//! - everything else large: QSound samples (`11m`/`12m`, `q01`-`q08`).
//!
//! Graphics words are stored in a recursive shuffle: within every
//! 2 MiB bank, each block's middle quarters are exchanged, level by
//! level down to word pairs. Undone, neighbouring tile rows differ by
//! 9.7 bits instead of 25.7 and tile edges match 49% instead of 14%
//! (SSF2, measured).

use std::io::Read;
use std::path::Path;

use crate::cps2crypt::Key;
use crate::rom::{read_zip, Chip, plane_correlation};

pub struct Cps2Roms {
    /// The program as data reads see it (big-endian words).
    pub program: Vec<u8>,
    /// The program as instruction fetches see it (deciphered).
    pub opcodes: Vec<u8>,
    pub gfx: Vec<u8>,
    pub z80: Vec<u8>,
    pub qsound: Vec<u8>,
    pub key: Key,
    pub log: Vec<String>,
}

/// Board number of a chip: the leading digits of the label's last
/// component (`sfze.03d` → 3, `nff.13m` → 13, `sfz.01` → 1,
/// `ssf-01a` → 1).
fn number(c: &Chip) -> Option<u32> {
    let l = c.name.to_ascii_lowercase();
    let last = match l.rsplit_once('.') {
        Some((_, t)) => t.to_string(),
        None => l.rsplit('-').next()?.to_string(),
    };
    let d: String = last.chars().take_while(|c| c.is_ascii_digit()).collect();
    d.parse().ok()
}

/// `ssf.q01`-style QSound sample chips.
fn q_index(c: &Chip) -> Option<u32> {
    let l = c.name.to_ascii_lowercase();
    let t = l.rsplit('.').next()?;
    t.strip_prefix('q')?.parse().ok()
}

pub fn load_cps2(path: &Path) -> Result<Cps2Roms, String> {
    let key = read_key(path)?.ok_or("no CPS-2 key file in the set")?;
    let chips = read_zip(path)?;
    assemble_cps2(&chips, key)
}

/// The set's `.key` entry (20 bytes; `read_zip` drops entries this small).
fn read_key(path: &Path) -> Result<Option<Key>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", path.display()))?;
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| e.to_string())?;
        let name = e.name().map_err(|e| e.to_string())?.to_ascii_lowercase();
        if name.ends_with(".key") {
            let mut d = Vec::new();
            e.read_to_end(&mut d).map_err(|e| e.to_string())?;
            return Ok(Key::parse(&d));
        }
    }
    Ok(None)
}

pub fn assemble_cps2(chips: &[Chip], key: Key) -> Result<Cps2Roms, String> {
    let mut log = Vec::new();
    let mut used = vec![false; chips.len()];
    let pick = |used: &mut Vec<bool>, f: &dyn Fn(&Chip) -> bool| -> Vec<usize> {
        let mut v: Vec<usize> = (0..chips.len()).filter(|&i| !used[i] && f(&chips[i])).collect();
        v.sort_by_key(|&i| (number(&chips[i]), chips[i].name.clone()));
        for &i in &v {
            used[i] = true;
        }
        v
    };
    let names = |v: &[usize]| v.iter().map(|&i| chips[i].name.as_str()).collect::<Vec<_>>().join(" ");

    let z = pick(&mut used, &|c| c.data.len() == 0x20000 && simm(c).is_none() && matches!(number(c), Some(1 | 2)));
    if z.is_empty() {
        return Err("no Z80 sound program (01/02)".into());
    }
    let z80: Vec<u8> = z.iter().flat_map(|&i| chips[i].data.clone()).collect();
    log.push(format!("z80: {}", names(&z)));

    let mut q = pick(&mut used, &|c| q_index(c).is_some());
    q.sort_by_key(|&i| q_index(&chips[i]));

    let p = pick(&mut used, &|c| c.data.len() >= 0x80000 && simm(c).is_none() && matches!(number(c), Some(3..=10)));
    if p.is_empty() {
        return Err("no 68000 program (03-10)".into());
    }
    let mut program: Vec<u8> = p.iter().flat_map(|&i| chips[i].data.clone()).collect();
    for w in program.chunks_exact_mut(2) {
        w.swap(0, 1);
    }
    log.push(format!("program: {} ({} KiB)", names(&p), program.len() / 1024));
    let opcodes = crate::cps2crypt::decrypt(&program, &key);
    log.push(format!("key {:08x}{:08x}, encrypted {:06x}..{:06x}", key.master[0], key.master[1], key.lower, key.upper));

    // SIMM boards (Mighty! Pang, Progear, Puzzle Loop 2): byte-wide
    // chips `simm.NNx`, four per module.
    if chips.iter().any(|c| simm(c).is_some()) {
        return assemble_simm(chips, &mut used, program, opcodes, z80, key, log);
    }

    // Graphics: correlation families of four among the remaining chips.
    let mut rest: Vec<usize> = (0..chips.len()).filter(|&i| !used[i] && chips[i].data.len() >= 0x80000).collect();
    // A socket grid (Club Mahjong: graphics 63-96, samples 51-58): a
    // 64-bit group is one grid column — the sockets sharing a last
    // digit, lanes in row order. Its x5 group correlates weakly across
    // some pairs (0.10-0.12) and splits under the threshold below.
    let mut families: Vec<Vec<usize>> = Vec::new();
    let grid: Vec<usize> = rest.iter().copied().filter(|&i| number(&chips[i]).is_some_and(|n| (60..100).contains(&n))).collect();
    for d in 0..10 {
        let f: Vec<usize> = grid.iter().copied().filter(|&i| number(&chips[i]).is_some_and(|n| n % 10 == d)).collect();
        if f.len() == 4 {
            families.push(f);
        }
    }
    rest.retain(|i| !grid.contains(i));
    let mut comp: Vec<usize> = (0..rest.len()).collect();
    fn root(c: &mut [usize], mut i: usize) -> usize {
        while c[i] != i {
            c[i] = c[c[i]];
            i = c[i];
        }
        i
    }
    for a in 0..rest.len() {
        for b in a + 1..rest.len() {
            if plane_correlation(&chips[rest[a]].data, &chips[rest[b]].data) > 0.15 {
                let (ra, rb) = (root(&mut comp, a), root(&mut comp, b));
                comp[ra] = rb;
            }
        }
    }
    for k in 0..rest.len() {
        let r = root(&mut comp, k);
        let members: Vec<usize> = (0..rest.len()).filter(|&j| root(&mut comp, j) == r).map(|j| rest[j]).collect();
        if members[0] != rest[k] || members.len() % 4 != 0 {
            continue;
        }
        if members.len() == 4 {
            families.push(members);
        } else {
            // Both groups of a board can correlate into one component
            // (Marvel's Matrix): the odd-numbered sockets form one 64-bit
            // group, the even ones the other.
            for parity in [1, 0] {
                let g: Vec<usize> = members.iter().copied().filter(|&i| number(&chips[i]).is_some_and(|n| n % 2 == parity)).collect();
                if g.len() == 4 {
                    families.push(g);
                }
            }
        }
    }
    for f in families.iter_mut() {
        f.sort_by_key(|&i| (number(&chips[i]), chips[i].name.clone()));
        *f = lane_order(chips, f);
    }
    families.sort_by_key(|f| number(&chips[f[0]]));
    if families.is_empty() {
        return Err("no graphics ROM family found".into());
    }
    let mut gfx = Vec::new();
    for (k, f) in families.iter().enumerate() {
        // The even-socket family (14/16/18/20) starts at 8 MiB — where
        // the scroll layers' tile codes begin — or right after a bigger
        // odd family (13/15/17/19: 4 MiB chips fill 16 MiB). A missing
        // or smaller odd family leaves the gap empty (19XX: 2 MiB).
        if k <= 1 && number(&chips[f[0]]).is_some_and(|n| n % 2 == 0) && n_even_first(&chips, f) {
            gfx.resize(gfx.len().max(0x800000), 0);
        }
        for &i in f {
            used[i] = true;
        }
        let len = f.iter().map(|&i| chips[i].data.len()).min().unwrap();
        let mut block = Vec::with_capacity(len * 4);
        for w in 0..len / 2 {
            for &i in f {
                block.extend_from_slice(&chips[i].data[w * 2..w * 2 + 2]);
            }
        }
        log.push(format!("gfx: {} at {:06x}", names(f), gfx.len()));
        gfx.extend_from_slice(&block);
    }
    unshuffle_gfx(&mut gfx);

    // QSound samples: the q-chips, else everything large that's left.
    if q.is_empty() {
        q = pick(&mut used, &|c| c.data.len() >= 0x80000);
    }
    let mut qsound: Vec<u8> = q.iter().flat_map(|&i| chips[i].data.clone()).collect();
    // 8-bit samples: the stored byte order is the smoother one.
    let rough = |d: &[u8]| d.windows(2).take(1 << 20).map(|w| (w[0] as i8 as i32 - w[1] as i8 as i32).unsigned_abs() as u64).sum::<u64>();
    let mut swapped = qsound.clone();
    for w in swapped.chunks_exact_mut(2) {
        w.swap(0, 1);
    }
    let swap = rough(&swapped) < rough(&qsound);
    if swap {
        qsound = swapped;
    }
    log.push(format!("qsound: {} ({} KiB{})", names(&q), qsound.len() / 1024, if swap { ", byte-swapped" } else { "" }));
    Ok(Cps2Roms { program, opcodes, gfx, z80, qsound, key, log })
}

/// `pga-simm.01c` → (module 1, chip 'c').
fn simm(c: &Chip) -> Option<(u32, char)> {
    let l = c.name.to_ascii_lowercase();
    let t = l.split("simm.").nth(1)?;
    let d: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    let ch = t.chars().nth(d.len())?;
    Some((d.parse().ok()?, ch))
}

/// SIMM boards: graphics modules are the ones whose chips correlate
/// (planes of the same images); a 64-bit word takes its left 8 pixels'
/// four planes from the lower module's chips a-d and the right ones'
/// from the higher module (Progear: seam 0.57 = within 0.58 that way,
/// 0.29 swapped), then the usual 2 MiB unshuffle (rows 23 → 7.5 bit
/// differences). The other modules are QSound samples, concatenated
/// (smoothness 10.4 against 30 interleaved).
#[allow(clippy::too_many_arguments)]
fn assemble_simm(chips: &[Chip], used: &mut [bool], program: Vec<u8>, opcodes: Vec<u8>, z80: Vec<u8>, key: Key, mut log: Vec<String>) -> Result<Cps2Roms, String> {
    let mut modules: std::collections::BTreeMap<u32, Vec<usize>> = Default::default();
    for (i, c) in chips.iter().enumerate() {
        if let Some((m, _)) = simm(c).filter(|_| !used[i]) {
            modules.entry(m).or_default().push(i);
        }
    }
    for v in modules.values_mut() {
        v.sort_by_key(|&i| simm(&chips[i]).map(|s| s.1));
    }
    // Graphics modules: four chips each, correlating with another module.
    let mods: Vec<u32> = modules.keys().copied().collect();
    let corr = |a: u32, b: u32| plane_correlation(&chips[modules[&a][0]].data, &chips[modules[&b][0]].data);
    let gfx_mods: Vec<u32> = mods
        .iter()
        .copied()
        .filter(|&m| modules[&m].len() == 4 && mods.iter().any(|&o| o != m && modules[&o].len() == 4 && corr(m, o) > 0.3))
        .collect();
    if gfx_mods.len() != 2 {
        return Err(format!("SIMM graphics modules not found ({gfx_mods:?})"));
    }
    let (left, right) = (&modules[&gfx_mods[0]], &modules[&gfx_mods[1]]);
    // Bitplanes 0-3 of each half come from chips c, d, a, b. The seam
    // can't see plane order (it only relabels pens), so it was read off
    // the picture: of all 24 orders only this one gives Progear's QSound
    // screen the black background and the blue-outlined yellow CAPCOM
    // logo every other CPS-2 game shows (a-d: light blue screen, dark
    // logo); Mighty! Pang's and Puzzle Loop 2's titles agree.
    let plane: [usize; 4] = [2, 3, 0, 1];
    let len = left.iter().chain(right).map(|&i| chips[i].data.len()).min().unwrap_or(0);
    let mut gfx = Vec::with_capacity(len * 8);
    for k in 0..len {
        for half in [left, right] {
            for &p in &plane {
                gfx.push(chips[half[p]].data[k]);
            }
        }
    }
    unshuffle_gfx(&mut gfx);
    for &m in &gfx_mods {
        for &i in &modules[&m] {
            used[i] = true;
        }
    }
    let names = |v: &[usize]| v.iter().map(|&i| chips[i].name.as_str()).collect::<Vec<_>>().join(" ");
    log.push(format!("gfx: SIMM {} | {} ({} KiB)", names(left), names(right), gfx.len() / 1024));
    let samples: Vec<usize> = mods.iter().filter(|m| !gfx_mods.contains(m)).flat_map(|m| modules[m].clone()).collect();
    let qsound: Vec<u8> = samples.iter().flat_map(|&i| chips[i].data.clone()).collect();
    log.push(format!("qsound: {} ({} KiB)", names(&samples), qsound.len() / 1024));
    Ok(Cps2Roms { program, opcodes, gfx, z80, qsound, key, log })
}

/// Lane order of a 64-bit family: lanes 0-1 hold the left 8 pixels'
/// bitplanes, 2-3 the right ones, and the planes must line up — so
/// pixel 7 and pixel 8 of a row match about as often as neighbours
/// inside a half. Number order is right on most boards (SSF2: seam 0.52
/// = within 0.50); Capcom Sports Club wires each grid column's first two
/// sockets the other way round (0.18 → 0.68 with 73/63/83/93). Ties
/// (plane relabelings score alike) keep the most lanes in place, then
/// prefer swapping the first lane pair: 63/73/93/83 scores the same as
/// 73/63/83/93 but relabels pens (speckled pitch and ocean) — chosen by
/// the picture, the seam can't see it.
fn lane_order(chips: &[Chip], f: &[usize]) -> Vec<usize> {
    let len = f.iter().map(|&i| chips[i].data.len()).min().unwrap_or(0);
    let words = (len / 2).min(0x40000).next_power_of_two().min(len / 2);
    if words < 64 || !words.is_power_of_two() {
        return f.to_vec();
    }
    let order = shuffle_order(words);
    let seam = |lanes: &[usize]| -> f32 {
        let (mut eq, mut n) = (0u32, 0u32);
        for &src in order.iter().step_by(3) {
            let w: Vec<u8> = lanes.iter().flat_map(|&i| [chips[i].data[src * 2], chips[i].data[src * 2 + 1]]).collect();
            let pen = |half: usize, x: u32| -> u8 { (0..4).fold(0, |a, p| a | ((w[half * 4 + p] >> (7 - x)) & 1) << p) };
            let (l, r) = (pen(0, 7), pen(1, 0));
            if l != 15 && r != 15 {
                n += 1;
                eq += (l == r) as u32;
            }
        }
        if n == 0 { 0.0 } else { eq as f32 / n as f32 }
    };
    let perms: [[usize; 4]; 24] = [
        [0, 1, 2, 3], [0, 1, 3, 2], [0, 2, 1, 3], [0, 2, 3, 1], [0, 3, 1, 2], [0, 3, 2, 1],
        [1, 0, 2, 3], [1, 0, 3, 2], [1, 2, 0, 3], [1, 2, 3, 0], [1, 3, 0, 2], [1, 3, 2, 0],
        [2, 0, 1, 3], [2, 0, 3, 1], [2, 1, 0, 3], [2, 1, 3, 0], [2, 3, 0, 1], [2, 3, 1, 0],
        [3, 0, 1, 2], [3, 0, 2, 1], [3, 1, 0, 2], [3, 1, 2, 0], [3, 2, 0, 1], [3, 2, 1, 0],
    ];
    let scored: Vec<(f32, usize, [usize; 4])> = perms
        .iter()
        .map(|p| {
            let lanes: Vec<usize> = p.iter().map(|&k| f[k]).collect();
            (seam(&lanes), p.iter().enumerate().filter(|(i, k)| i != *k).count(), *p)
        })
        .collect();
    let best = scored.iter().map(|s| s.0).fold(0.0f32, f32::max);
    let pick = scored.iter().filter(|s| s.0 >= best - 0.01).min_by_key(|s| (s.1, std::cmp::Reverse(s.2))).map(|s| s.2).unwrap_or([0, 1, 2, 3]);
    pick.iter().map(|&k| f[k]).collect()
}

/// The family is the even-socket one (14/16/18/20, not 21+).
fn n_even_first(chips: &[Chip], f: &[usize]) -> bool {
    number(&chips[f[0]]).is_some_and(|n| n < 21)
}

/// Undo the graphics word shuffle in every 2 MiB bank (smaller tails
/// as a bank of their own power-of-two size).
pub fn unshuffle_gfx(gfx: &mut [u8]) {
    const BANK: usize = 0x200000;
    for bank in gfx.chunks_mut(BANK) {
        let words = bank.len() / 8;
        if !words.is_power_of_two() {
            continue;
        }
        let src = bank.to_vec();
        for (to, from) in shuffle_order(words).into_iter().enumerate() {
            bank[to * 8..to * 8 + 8].copy_from_slice(&src[from * 8..from * 8 + 8]);
        }
    }
}

/// Source word for each destination word of an `n`-word bank: each
/// half is ordered recursively, then the half's upper quarter and the
/// next half's lower quarter trade places.
fn shuffle_order(n: usize) -> Vec<usize> {
    let mut p: Vec<usize> = (0..n).collect();
    fn rec(p: &mut [usize]) {
        let n = p.len();
        if n <= 2 {
            return;
        }
        let h = n / 2;
        rec(&mut p[..h]);
        rec(&mut p[h..]);
        let q = h / 2;
        for i in 0..q {
            p.swap(q + i, h + i);
        }
    }
    rec(&mut p);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffle_order_exchanges_middle_quarters() {
        assert_eq!(shuffle_order(4), vec![0, 2, 1, 3]);
        // halves [0,2,1,3] and [4,6,5,7], then quarters 2..4 <-> 4..6
        assert_eq!(shuffle_order(8), vec![0, 2, 4, 6, 1, 3, 5, 7]);
    }
}
