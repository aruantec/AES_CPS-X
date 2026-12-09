//! Low-byte program cipher (Pang! 3): one 512 KiB program block has
//! the low byte of every big-endian word passed through a fixed byte
//! substitution; the high byte is plain. The substitution is affine
//! over GF(2) — `S(x) = c ^ L·x`, each input bit toggling a fixed
//! mask — and is read off the block itself (no key table):
//!
//! * `c = S(0)`: the low byte of `Bcc.w`/`BSR.w` (high byte 0x60-0x6F,
//!   low byte 0 = word displacement follows) — the most common cipher
//!   byte after those high bytes.
//! * `S(0xFF)`: the fill (high byte 0xFF).
//! * the three most common cipher bytes after high byte 0x4E are
//!   among the most common 0x4E-family instructions (RTS, JSR/JMP
//!   absolute, NOP, JSR PC-relative); every assignment is tried.
//! * each assignment fixes part of `L`; the rest is hill-climbed on
//!   structure: branch displacements after `Bcc.w`/`DBcc` are even,
//!   `JSR`/`JMP` absolute-long targets are even and inside the
//!   program, 0x4E-family low bytes decode to valid opcodes, LEA beats
//!   CHK, no invalid addressing modes, small immediates — plus a code
//!   likelihood (`WORD_MODEL`). A quick pass over every assignment,
//!   then the ten most promising climbed thoroughly. The machine boots
//!   the finalists to confirm (`Cps1::new`).

/// −log P(low byte | high byte) ×16 for big-endian 68000 program
/// words, measured on plain CPS-1 program code (statistics only).
/// Separates candidate keys that structure alone leaves near-tied.
static WORD_MODEL: &[u8; 65536] = include_bytes!("m68k_word_model.bin");

/// Block size the cipher applies to.
pub const BLOCK: usize = 0x80000;

/// Does `block` (big-endian words) look like low-byte-encrypted 68000
/// code? Plenty of 0x4E-family words (RTS/JSR/JMP …), yet almost none
/// of them a plain RTS/JSR/JMP.
pub fn looks_encrypted(block: &[u8]) -> bool {
    let mut count = [0u32; 256];
    for w in block.chunks_exact(2) {
        if w[0] == 0x4E {
            count[w[1] as usize] += 1;
        }
    }
    let fam: u32 = count.iter().sum();
    let plain: u32 = [0x75usize, 0xB9, 0xF9, 0xB8, 0xF8, 0x71].iter().map(|&v| count[v]).sum();
    let mut sorted = count;
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    let top3: u32 = sorted[..3].iter().sum();
    // Code: the 0x4E family is dominated by a handful of instructions
    // (top three >= 60%); encrypted: those aren't the plain RTS/JSR/
    // JMP/NOP bytes. Data blocks with stray 0x4E bytes spread out.
    fam >= 200 && top3 * 10 >= fam * 6 && plain * 50 < fam
}

/// Low bytes valid after high byte 0x4E (TRAP, LINK/UNLK, MOVE USP,
/// RESET…RTR, JSR/JMP with control addressing modes).
fn valid_4e(lo: u8) -> bool {
    let (mode, reg) = ((lo >> 3) & 7, lo & 7);
    match lo {
        0x40..=0x6F => true,
        0x70..=0x77 => lo != 0x74,
        0x80..=0xBF | 0xC0..=0xFF => {
            // JSR (0x80-0xBF) / JMP (0xC0-0xFF): (An), d16(An), d8(An,Xn),
            // abs.w, abs.l, d16(PC), d8(PC,Xn).
            matches!(mode, 2 | 5 | 6) || (mode == 7 && reg <= 3)
        }
        _ => false,
    }
}

/// Histograms the score needs, so a candidate costs a few thousand
/// operations instead of a pass over the block.
struct Stats {
    /// Next word's cipher low byte after `Bcc.w`-family high bytes,
    /// by this word's cipher low byte.
    after_bcc: Vec<[u32; 256]>,
    /// Same after `DBcc`-family high bytes (0x5x).
    after_db: Vec<[u32; 256]>,
    /// Cipher low bytes after high byte 0x4E.
    fam4e: [u32; 256],
    /// (cipher lo, next hi, next cipher lo, next-next hi, next-next
    /// cipher lo) after high byte 0x4E — absolute-long operands.
    abs_long: Vec<(u8, u8, u8, u8, u8)>,
    /// Cipher low bytes of `Bcc.s`-family words (high 0x60-0x6F).
    bcc: [u32; 256],
    /// Cipher low bytes of `MOVEQ` (high byte 0111 rrr0).
    moveq: [u32; 256],
    /// Cipher low bytes of LEA/CHK words (high byte 0100 rrr1).
    lea: [u32; 256],
    /// Cipher low bytes of words whose low 6 bits are an effective
    /// address (immediate ops, MOVE, the 0x4x-0x5x and 0x8x-0xEx
    /// groups).
    ea: [u32; 256],
    /// Cipher low bytes of all non-fill words.
    all: [u32; 256],
    /// Code likelihood cost of mapping cipher byte c to plain x:
    /// `lik[c][x]` = Σ over high bytes h of count(h, c) · −log P(x | h).
    lik: Vec<[i64; 256]>,
}

impl Stats {
    fn new(block: &[u8]) -> Self {
        let hi: Vec<u8> = block.chunks_exact(2).map(|w| w[0]).collect();
        let lo: Vec<u8> = block.chunks_exact(2).map(|w| w[1]).collect();
        let mut after_bcc = vec![[0u32; 256]; 256];
        let mut after_db = vec![[0u32; 256]; 256];
        let mut fam4e = [0u32; 256];
        let mut abs_long = Vec::new();
        let mut bcc = [0u32; 256];
        let mut moveq = [0u32; 256];
        let mut lea = [0u32; 256];
        let mut ea = [0u32; 256];
        let mut all = [0u32; 256];
        for i in 0..hi.len().saturating_sub(2) {
            let h = hi[i];
            if h & 0xF1 == 0x70 {
                moveq[lo[i] as usize] += 1;
            }
            if h != 0xFF && h != 0x00 {
                all[lo[i] as usize] += 1;
            }
            if h & 0xF1 == 0x41 {
                lea[lo[i] as usize] += 1;
            }
            if matches!(h >> 4, 0x0..=0x3 | 0x4 | 0x5 | 0x8..=0xE) && h != 0x4E && h != 0x00 && h != 0xFF {
                ea[lo[i] as usize] += 1;
            }
            if (0x60..=0x6F).contains(&h) {
                bcc[lo[i] as usize] += 1;
                after_bcc[lo[i] as usize][lo[i + 1] as usize] += 1;
            } else if h & 0xF0 == 0x50 {
                after_db[lo[i] as usize][lo[i + 1] as usize] += 1;
            } else if h == 0x4E {
                fam4e[lo[i] as usize] += 1;
                abs_long.push((lo[i], hi[i + 1], lo[i + 1], hi[i + 2], lo[i + 2]));
            }
        }
        let mut hist = vec![0u32; 65536];
        for w in block.chunks_exact(2) {
            hist[(w[0] as usize) << 8 | w[1] as usize] += 1;
        }
        let mut lik = vec![[0i64; 256]; 256];
        for (c, row) in lik.iter_mut().enumerate() {
            for h in 0..256 {
                let k = i64::from(hist[h << 8 | c]);
                if k != 0 {
                    for (x, v) in row.iter_mut().enumerate() {
                        *v += k * i64::from(WORD_MODEL[h << 8 | x]);
                    }
                }
            }
        }
        Self { after_bcc, after_db, fam4e, abs_long, bcc, moveq, lea, ea, all, lik }
    }

    fn parts(&self, inv: &[u8; 256], c: u8) -> [i64; 8] {
        let mut p = [0i64; 8];
        let mut s = 0i64;
        // Bcc.w/BSR.w (low byte 0 = cipher c): displacement even.
        for (n, &k) in self.after_bcc[c as usize].iter().enumerate() {
            s += i64::from(k) * if inv[n] & 1 == 0 { 40 } else { -40 };
        }
        p[0] += s;
        s = 0;
        // DBcc (low byte 0xC8-0xCF): an odd displacement is impossible.
        // Penalty only — rewarding even ones would favour maps that
        // just call more words DBcc.
        for (cl, row) in self.after_db.iter().enumerate() {
            if inv[cl] & 0xF8 == 0xC8 {
                for (n, &k) in row.iter().enumerate() {
                    if inv[n] & 1 != 0 {
                        s -= i64::from(k) * 40;
                    }
                }
            }
        }
        p[1] += s;
        s = 0;
        for (cl, &k) in self.fam4e.iter().enumerate() {
            s += i64::from(k) * if valid_4e(inv[cl]) { 2 } else { -2 };
        }
        p[2] += s;
        s = 0;
        // Bcc.s: the displacement byte is even (0 = .w, 0xFF = .l).
        for (cl, &k) in self.bcc.iter().enumerate() {
            s += i64::from(k) * if inv[cl] & 1 == 0 || inv[cl] == 0xFF { 4 } else { -4 };
        }
        p[3] += s;
        s = 0;
        // LEA (low byte 11xxxxxx) is everyday code, CHK (10xxxxxx) rare.
        for (cl, &k) in self.lea.iter().enumerate() {
            s += i64::from(k) * match inv[cl] >> 6 { 3 => 3, 2 => -3, _ => 0 };
        }
        p[4] += s;
        s = 0;
        // Effective-address fields 0x3D-0x3F don't exist.
        for (cl, &k) in self.ea.iter().enumerate() {
            if inv[cl] & 0x3F >= 0x3D {
                s -= i64::from(k);
            }
        }
        p[5] += s;
        s = 0;
        // Low bytes in code are dominated by small numbers (counts,
        // offsets, immediates, register fields).
        for (cl, &k) in self.all.iter().enumerate() {
            if inv[cl] < 0x10 {
                s += i64::from(k);
            }
        }
        // MOVEQ immediates are mostly small (counters, flags, ±1).
        for (cl, &k) in self.moveq.iter().enumerate() {
            let v = inv[cl] as i8;
            s += i64::from(k) * if (-16..=31).contains(&v) { 3 } else { -1 };
        }
        p[6] += s;
        s = 0;
        for &(l, h1, l1, h2, l2) in &self.abs_long {
            let op = inv[l as usize];
            if op == 0xB9 || op == 0xF9 {
                let t = u32::from(h1) << 24 | u32::from(inv[l1 as usize]) << 16 | u32::from(h2) << 8 | u32::from(inv[l2 as usize]);
                s += if t < 0x40_0000 && t & 1 == 0 { 60 } else { -60 };
            }
        }
        p[7] += s;
        p
    }

    fn score(&self, inv: &[u8; 256], c: u8) -> i64 {
        // Structure weighs 800:1 against the likelihood (in its ×16
        // −log units) — 0.02 per nat.
        let cost: i64 = (0..256).map(|cl| self.lik[cl][inv[cl] as usize]).sum();
        self.parts(inv, c).iter().sum::<i64>() * 800 - cost
    }
}

/// GF(2) linear map over bytes from basis images.
fn apply(basis: &[u8; 8], c: u8, x: u8) -> u8 {
    let mut v = c;
    for (i, &b) in basis.iter().enumerate() {
        if x >> i & 1 != 0 {
            v ^= b;
        }
    }
    v
}

/// Inverse table of `S` if it's a bijection.
fn inverse(basis: &[u8; 8], c: u8) -> Option<[u8; 256]> {
    let mut inv = [0u8; 256];
    let mut seen = [false; 256];
    for x in 0..=255u8 {
        let s = apply(basis, c, x) as usize;
        if seen[s] {
            return None;
        }
        seen[s] = true;
        inv[s] = x;
    }
    Some(inv)
}

/// Solve `L` on the span of the given (x, L(x)) pairs: returns the
/// reduced pivots, or None when they conflict.
fn pivots(pairs: &[(u8, u8)]) -> Option<Vec<(u8, u8)>> {
    let mut piv: Vec<(u8, u8)> = Vec::new();
    for &(mut x, mut y) in pairs {
        for &(px, py) in &piv {
            let hb = 7 - px.leading_zeros() as u8;
            if x >> hb & 1 != 0 {
                x ^= px;
                y ^= py;
            }
        }
        if x == 0 {
            if y != 0 {
                return None;
            }
            continue;
        }
        piv.push((x, y));
        piv.sort_by(|a, b| b.0.cmp(&a.0));
    }
    Some(piv)
}

/// Basis images (L of each unit vector) from pivots.
fn basis_from(piv: &[(u8, u8)]) -> [u8; 8] {
    // Full reduction so each pivot's leading bit appears only in it.
    let mut p: Vec<(u8, u8)> = piv.to_vec();
    p.sort_by(|a, b| b.0.cmp(&a.0));
    for i in 0..p.len() {
        let hb = 7 - p[i].0.leading_zeros() as u8;
        for j in 0..p.len() {
            if j != i && p[j].0 >> hb & 1 != 0 {
                p[j].0 ^= p[i].0;
                p[j].1 ^= p[i].1;
            }
        }
    }
    std::array::from_fn(|e| {
        let (mut v, mut out) = (1u8 << e, 0u8);
        for &(px, py) in &p {
            let hb = 7 - px.leading_zeros() as u8;
            if v >> hb & 1 != 0 {
                v ^= px;
                out ^= py;
            }
        }
        out
    })
}

fn most_common(lo: &[u8], hi: &[u8], want: impl Fn(u8) -> bool, k: usize) -> Vec<u8> {
    let mut count = [0u32; 256];
    for (&h, &l) in hi.iter().zip(lo) {
        if want(h) {
            count[l as usize] += 1;
        }
    }
    let mut idx: Vec<u8> = (0..=255u8).collect();
    idx.sort_by_key(|&v| std::cmp::Reverse(count[v as usize]));
    idx.truncate(k);
    idx
}

/// Recover the inverse substitution for an encrypted `block` (the
/// best-scoring candidate).
pub fn recover(block: &[u8]) -> Option<[u8; 256]> {
    candidates(block, 1).into_iter().next()
}

/// The `n` best distinct inverse substitutions for `block`, best
/// first. Structure alone can leave near-ties between maps that differ
/// on rarely-constrained bits; the machine settles them by booting
/// each (see `Cps1::new`).
pub fn candidates(block: &[u8], n: usize) -> Vec<[u8; 256]> {
    candidates_with_progress(block, n, &|_| true).unwrap_or_default()
}

/// `candidates`, reporting progress in 0..=1; `progress` returning
/// false cancels the search (`None`).
pub fn candidates_with_progress(block: &[u8], n: usize, progress: &dyn Fn(f32) -> bool) -> Option<Vec<[u8; 256]>> {
    let hi: Vec<u8> = block.chunks_exact(2).map(|w| w[0]).collect();
    let lo: Vec<u8> = block.chunks_exact(2).map(|w| w[1]).collect();
    let st = Stats::new(block);
    let c = most_common(&lo, &hi, |h| (0x60..=0x6F).contains(&h), 1)[0];
    let ff = most_common(&lo, &hi, |h| h == 0xFF, 1)[0];
    let top4e = most_common(&lo, &hi, |h| h == 0x4E, 3);
    const COMMON: [u8; 8] = [0x75, 0xB9, 0xF9, 0xB8, 0xF8, 0x71, 0xBA, 0xBB];
    let mut found: Vec<(i64, [u8; 256])> = Vec::new();
    let mut rng = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    // Each anchor assignment pins part of L; the rest is climbed.
    type Setup = (Vec<(u8, u8)>, Vec<u8>);
    let mut setups: Vec<Setup> = Vec::new();
    for a in COMMON {
        for b in COMMON {
            for d in COMMON {
                if a == b || a == d || b == d {
                    continue;
                }
                let pairs = [(0xFFu8, ff ^ c), (a, top4e[0] ^ c), (b, top4e[1] ^ c), (d, top4e[2] ^ c)];
                let Some(piv) = pivots(&pairs) else { continue };
                // Free unit directions outside the pinned span.
                let mut span = piv.clone();
                let mut free = Vec::new();
                for e in 0..8 {
                    let trial = pivots(&[span.as_slice(), &[(1u8 << e, 0)]].concat());
                    if trial.as_ref().is_some_and(|t| t.len() > span.len()) {
                        free.push(1u8 << e);
                        span = trial.unwrap();
                    }
                }
                setups.push((piv, free));
            }
        }
    }
    let climb = |setup: &Setup, restarts: usize, next: &mut dyn FnMut() -> u64, found: &mut Vec<(i64, [u8; 256])>| -> i64 {
        let (piv, free) = setup;
        let build = |imgs: &[u8]| -> Option<[u8; 256]> {
            let mut all = piv.clone();
            all.extend(free.iter().zip(imgs).map(|(&f, &y)| (f, y)));
            let p = pivots(&all)?;
            inverse(&basis_from(&p), c)
        };
        let mut best = i64::MIN;
        for _ in 0..restarts {
            let mut imgs: Vec<u8> = free.iter().map(|_| next() as u8).collect();
            let mut cur = build(&imgs).map_or(i64::MIN, |inv| st.score(&inv, c));
            loop {
                let mut improved = false;
                for i in 0..imgs.len() {
                    for v in 0..=255u8 {
                        if v == imgs[i] {
                            continue;
                        }
                        let mut t = imgs.clone();
                        t[i] = v;
                        if let Some(inv) = build(&t) {
                            let s = st.score(&inv, c);
                            if s > cur {
                                cur = s;
                                imgs = t;
                                improved = true;
                            }
                        }
                    }
                }
                if !improved {
                    break;
                }
            }
            if let Some(inv) = build(&imgs) {
                best = best.max(cur);
                if !found.iter().any(|f| f.1 == inv) {
                    found.push((cur, inv));
                }
            }
        }
        best
    };
    // Phase 1: every assignment, briefly. Phase 2: the most promising
    // ones, thoroughly.
    const P1: usize = 2;
    const P2: usize = 24;
    const TOP: usize = 10;
    let total = (setups.len() * P1 + TOP.min(setups.len()) * P2).max(1) as f32;
    let mut done = 0usize;
    let mut ranked_setups: Vec<(i64, usize)> = Vec::new();
    for (k, setup) in setups.iter().enumerate() {
        if !progress(done as f32 / total) {
            return None;
        }
        let b = climb(setup, P1, &mut next, &mut found);
        done += P1;
        ranked_setups.push((b, k));
    }
    ranked_setups.sort_by(|a, b| b.0.cmp(&a.0));
    for &(_, k) in ranked_setups.iter().take(TOP) {
        if !progress(done as f32 / total) {
            return None;
        }
        climb(&setups[k], P2, &mut next, &mut found);
        done += P2;
    }
    progress(1.0);
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.truncate(n);
    Some(found.into_iter().map(|f| f.1).collect())
}

/// An encrypted program block: where it is, its ciphertext, the
/// candidate inverse substitutions (best first; empty until searched)
/// and the settled key (`None` while the block is still ciphertext).
#[derive(Clone, Debug)]
pub struct EncryptedBlock {
    pub start: usize,
    pub cipher: Vec<u8>,
    pub candidates: Vec<[u8; 256]>,
    pub key: Option<[u8; 256]>,
}

/// Text form of an inverse substitution (512 hex digits) — for callers
/// caching a recovered key.
pub fn encode_key(inv: &[u8; 256]) -> String {
    inv.iter().map(|b| format!("{b:02x}")).collect()
}

/// Inverse of `encode_key`; `None` unless it is a 256-byte permutation.
pub fn parse_key(s: &str) -> Option<[u8; 256]> {
    let s = s.trim();
    if s.len() != 512 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 256];
    let mut seen = [false; 256];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
        if std::mem::replace(&mut seen[*o as usize], true) {
            return None;
        }
    }
    Some(out)
}

impl EncryptedBlock {
    /// Decrypt the block in `program` with `inv` and record it as the key.
    pub fn settle(&mut self, program: &mut [u8], inv: [u8; 256]) {
        for (i, &c) in self.cipher.iter().enumerate() {
            program[self.start + i] = if i & 1 == 1 { inv[c as usize] } else { c };
        }
        self.key = Some(inv);
    }

    /// Write candidate `k`'s plaintext into `program`.
    pub fn apply(&self, program: &mut [u8], k: usize) {
        let inv = &self.candidates[k];
        for (i, &c) in self.cipher.iter().enumerate() {
            program[self.start + i] = if i & 1 == 1 { inv[c as usize] } else { c };
        }
    }
}

/// Find every encrypted 512 KiB block of a big-endian program, leaving
/// it untouched: the key search (seconds) is the caller's to schedule —
/// `Cps1Roms::recover_cipher`, or a cached key via `set_cipher_keys`.
pub fn find_encrypted(program: &[u8]) -> Vec<EncryptedBlock> {
    (0..program.len())
        .step_by(BLOCK)
        .filter_map(|start| {
            let end = (start + BLOCK).min(program.len());
            looks_encrypted(&program[start..end]).then(|| EncryptedBlock { start, cipher: program[start..end].to_vec(), candidates: Vec::new(), key: None })
        })
        .collect()
}

/// Find every encrypted 512 KiB block of a big-endian program and
/// decrypt it in place with its best candidate; the blocks (with all
/// candidates) are returned for the machine to verify.
pub fn decrypt_program(program: &mut [u8]) -> Vec<EncryptedBlock> {
    let mut out = Vec::new();
    for start in (0..program.len()).step_by(BLOCK) {
        let end = (start + BLOCK).min(program.len());
        if !looks_encrypted(&program[start..end]) {
            continue;
        }
        let cands = candidates(&program[start..end], 12);
        if cands.is_empty() {
            continue;
        }
        let block = EncryptedBlock { start, cipher: program[start..end].to_vec(), candidates: cands, key: None };
        block.apply(program, 0);
        out.push(block);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affine_inverse_round_trips() {
        let basis = [0x04, 0x21, 0x01, 0x40, 0x18, 0x06, 0x10, 0xC0];
        let inv = inverse(&basis, 0x88).expect("bijective");
        for x in 0..=255u8 {
            assert_eq!(inv[apply(&basis, 0x88, x) as usize], x);
        }
    }

    #[test]
    fn pivots_reconstruct_the_basis() {
        let basis = [0x04, 0x21, 0x01, 0x40, 0x18, 0x06, 0x10, 0xC0];
        let pairs: Vec<(u8, u8)> = [0x01u8, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80].iter().map(|&x| (x ^ 0x0F, apply(&basis, 0, x ^ 0x0F))).collect();
        let p = pivots(&pairs).expect("consistent");
        let got = basis_from(&p);
        // Same map on every input.
        for x in 0..=255u8 {
            assert_eq!(apply(&got, 0, x), apply(&basis, 0, x));
        }
    }
}

#[doc(hidden)]
pub fn score_inverse(block: &[u8], inv: &[u8; 256]) -> i64 {
    let hi: Vec<u8> = block.chunks_exact(2).map(|w| w[0]).collect();
    let lo: Vec<u8> = block.chunks_exact(2).map(|w| w[1]).collect();
    let mut count = [0u32; 256];
    for (&h, &l) in hi.iter().zip(&lo) {
        if (0x60..=0x6F).contains(&h) {
            count[l as usize] += 1;
        }
    }
    let c = (0..=255u8).max_by_key(|&v| count[v as usize]).unwrap();
    Stats::new(block).score(inv, c)
}
