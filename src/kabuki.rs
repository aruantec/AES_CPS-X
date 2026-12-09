//! Kabuki: the encrypted Z80 used on Capcom's QSound boards.
//!
//! The chip decrypts the first 32 KiB of the address space on the fly.
//! Each byte passes four layers of conditional swaps of adjacent bit
//! pairs; every swap is enabled by one bit of a 16-bit "select" value
//! (the address plus a per-board offset — the low byte steers the
//! first two layers, the high byte the last two). Between layers the
//! byte rotates left by one, and an XOR mask is applied in the middle.
//! Opcode fetches (M1) and data reads use different select values, so
//! the same ROM byte decodes two ways.
//!
//! The per-board secrets (which select bit drives each swap, the XOR
//! mask, the address offset) are not tabulated here: `recover` reads
//! them off the ROM itself (see there).

/// Size of the encrypted window.
pub const WINDOW: usize = 0x8000;
/// Leading part of the window scored as code during key recovery.
const CODE_AREA: usize = 0x1000;

/// One board's Kabuki configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    /// Select-bit index (0..8) enabling each swap: layer `l`, pair `p`
    /// (bits 2p and 2p+1 of the byte as it enters that layer) is
    /// `swaps[l * 4 + p]`. Layers 0-1 read the select's low byte,
    /// layers 2-3 its high byte.
    pub swaps: [u8; 16],
    pub xor: u8,
    pub offset: u16,
}

#[inline]
fn layer(mut v: u8, idx: &[u8], sel: u8) -> u8 {
    for (p, &b) in idx.iter().enumerate() {
        if sel >> b & 1 != 0 {
            let s = 2 * p as u32;
            let pair = (v >> s) & 3;
            let swapped = (pair >> 1) | ((pair & 1) << 1);
            v = (v & !(3 << s)) | (swapped << s);
        }
    }
    v
}

/// The two low-byte layers (everything before the XOR).
#[inline]
fn front(e: u8, swaps: &[u8], lo: u8) -> u8 {
    layer(layer(e, &swaps[0..4], lo).rotate_left(1), &swaps[4..8], lo)
}

/// The two high-byte layers (everything after the XOR).
#[inline]
fn back(m: u8, swaps: &[u8], hi: u8) -> u8 {
    layer(layer(m.rotate_left(1), &swaps[0..4], hi).rotate_left(1), &swaps[4..8], hi)
}

impl Key {
    /// Text form for caching: 16 swap digits, XOR and offset in hex
    /// (`0123765413570642,43,4343`).
    pub fn encode(&self) -> String {
        let swaps: String = self.swaps.iter().map(|d| char::from(b'0' + d)).collect();
        format!("{swaps},{:02x},{:04x}", self.xor, self.offset)
    }

    /// Parse `encode`'s text form.
    pub fn parse(s: &str) -> Option<Key> {
        let mut it = s.trim().split(',');
        let digits = it.next()?.as_bytes();
        if digits.len() != 16 || !digits.iter().all(|d| (b'0'..b'8').contains(d)) {
            return None;
        }
        let mut swaps = [0u8; 16];
        for (s, d) in swaps.iter_mut().zip(digits) {
            *s = d - b'0';
        }
        let xor = u8::from_str_radix(it.next()?, 16).ok()?;
        let offset = u16::from_str_radix(it.next()?, 16).ok()?;
        it.next().is_none().then_some(Key { swaps, xor, offset })
    }

    #[inline]
    pub fn decode_byte(&self, e: u8, select: u16) -> u8 {
        let m = front(e, &self.swaps[0..8], select as u8) ^ self.xor;
        back(m, &self.swaps[8..16], (select >> 8) as u8)
    }

    #[inline]
    pub fn op_select(&self, addr: usize) -> u16 {
        (addr as u16).wrapping_add(self.offset)
    }

    #[inline]
    pub fn data_select(&self, addr: usize) -> u16 {
        ((addr as u16) ^ 0x1FC0).wrapping_add(self.offset).wrapping_add(1)
    }

    /// Decrypt the window: (opcode view, data view).
    pub fn decode(&self, rom: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let n = rom.len().min(WINDOW);
        let ops = (0..n).map(|a| self.decode_byte(rom[a], self.op_select(a))).collect();
        let data = (0..n).map(|a| self.decode_byte(rom[a], self.data_select(a))).collect();
        (ops, data)
    }
}

/// Log-frequency (×16) of each byte value in Z80 sound-driver code
/// (measured on the code areas of unencrypted CPS-1 sound programs).
/// Only used to rank candidate keys.
#[rustfmt::skip]
const Z80_CODE_LOGP: [i16; 256] = [
    -31, -55, -63, -68, -68, -68, -67, -67, -73, -81, -75, -88, -78, -85, -80, -64,
    -74, -72, -78, -86, -76, -93, -80, -93, -76, -86, -97, -86, -99, -103, -84, -64,
    -76, -67, -77, -83, -98, -101, -95, -101, -78, -104, -95, -129, -108, -111, -113, -106,
    -72, -85, -67, -98, -92, -98, -81, -99, -83, -106, -69, -105, -87, -97, -83, -101,
    -84, -108, -92, -124, -113, -110, -91, -83, -105, -137, -109, -110, -122, -117, -103, -101,
    -88, -110, -101, -105, -106, -114, -98, -91, -110, -111, -107, -111, -125, -105, -96, -88,
    -95, -116, -110, -118, -102, -110, -96, -103, -116, -113, -118, -142, -114, -129, -99, -105,
    -66, -90, -85, -88, -92, -93, -104, -82, -66, -111, -94, -113, -100, -118, -77, -84,
    -69, -106, -88, -95, -99, -97, -93, -97, -88, -109, -89, -105, -100, -98, -92, -93,
    -104, -120, -114, -128, -107, -95, -108, -124, -117, -119, -120, -134, -124, -148, -123, -77,
    -117, -130, -128, -127, -145, -126, -106, -129, -115, -138, -131, -134, -129, -145, -115, -100,
    -94, -114, -139, -127, -119, -126, -93, -93, -134, -139, -134, -124, -138, -153, -109, -132,
    -97, -109, -89, -95, -109, -109, -92, -146, -87, -77, -115, -80, -125, -67, -137, -108,
    -57, -113, -104, -114, -98, -111, -121, -134, -105, -114, -125, -135, -120, -65, -127, -96,
    -117, -95, -122, -133, -134, -97, -86, -120, -118, -134, -139, -103, -125, -94, -105, -142,
    -92, -117, -117, -103, -99, -96, -97, -114, -115, -134, -99, -117, -124, -73, -94, -89
];

/// Scores candidate keys by how much the opcode view of the window
/// looks like Z80 code. Decoding goes through two 64 KiB tables (low
/// layers by select low byte, high layers + XOR by select high byte)
/// so a candidate costs two lookups per byte.
struct Scorer<'a> {
    rom: &'a [u8],
    /// Bytes that take part (raw erased 0xFF runs carry no signal).
    live: Vec<u16>,
    lo: Vec<u8>,
    hi: Vec<u8>,
}

impl<'a> Scorer<'a> {
    fn new(rom: &'a [u8]) -> Self {
        let n = rom.len().min(WINDOW);
        let live = (0..n)
            .filter(|&a| {
                // Skip bytes inside 16-byte runs of raw 0xFF.
                let s = a & !15;
                !rom[s..(s + 16).min(n)].iter().all(|&b| b == 0xFF)
            })
            .map(|a| a as u16)
            .collect();
        Self { rom, live, lo: vec![0; 65536], hi: vec![0; 65536] }
    }

    fn build_lo(&mut self, k: &Key) {
        for s in 0..256usize {
            for e in 0..256usize {
                self.lo[s << 8 | e] = front(e as u8, &k.swaps[0..8], s as u8);
            }
        }
    }

    fn build_hi(&mut self, k: &Key) {
        for s in 0..256usize {
            for m in 0..256usize {
                self.hi[s << 8 | m] = back(m as u8 ^ k.xor, &k.swaps[8..16], s as u8);
            }
        }
    }

    /// Score with the current tables and `offset`.
    fn score(&self, offset: u16) -> i64 {
        let mut t = 0i64;
        // The driver code sits at the start of the window (reset and
        // interrupt entry points); the rest is mostly data tables.
        for &a in self.live.iter().take_while(|&&a| (a as usize) < CODE_AREA) {
            let s = a.wrapping_add(offset);
            let m = self.lo[((s & 0xFF) as usize) << 8 | self.rom[a as usize] as usize];
            let d = self.hi[((s >> 8) as usize) << 8 | m as usize];
            t += Z80_CODE_LOGP[d as usize] as i64;
        }
        t
    }

    /// Structure of the data view: how often a byte equals the byte
    /// 1, 2, 4, … 1024 addresses on. Data tables (pitch/volume words,
    /// pointer lists) repeat at short distances; a wrong key scrambles
    /// neighbours differently and the repeats vanish.
    fn data_score(&self, offset: u16) -> i64 {
        let n = self.rom.len().min(WINDOW);
        let mut view = vec![0u16; n];
        for (a, v) in view.iter_mut().enumerate() {
            let s = (a as u16 ^ 0x1FC0).wrapping_add(offset).wrapping_add(1);
            let m = self.lo[((s & 0xFF) as usize) << 8 | self.rom[a] as usize];
            *v = self.hi[((s >> 8) as usize) << 8 | m as usize] as u16;
            // Raw erased bytes take no part.
            if self.rom[a] == 0xFF && self.rom[a & !15..(a & !15) + 16].iter().all(|&b| b == 0xFF) {
                *v = 0x100 + a as u16;
            }
        }
        let mut t = 0i64;
        for d in [1usize, 2, 3, 4, 6, 8, 16, 32, 64, 128, 256, 512, 1024] {
            t += view.windows(d + 1).filter(|w| w[0] == w[d]).count() as i64;
        }
        // Repeats survive any permutation inside a run of equal select
        // high byte; numeric closeness doesn't. Tables step in small
        // increments (word tables at stride 2 and 4).
        for d in [2usize, 4] {
            t += view.windows(d + 1).filter(|w| w[0] != w[d] && w[0].abs_diff(w[d]) <= 16).count() as i64;
        }
        t
    }

    fn full_data(&mut self, k: &Key) -> i64 {
        self.build_lo(k);
        self.build_hi(k);
        self.data_score(k.offset)
    }

    fn full(&mut self, k: &Key) -> i64 {
        self.build_lo(k);
        self.build_hi(k);
        self.score(k.offset)
    }
}

/// Small deterministic PRNG for restarts.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Hill-climb from `k` to a local optimum: single swap indices, the
/// XOR mask, and the offset's low/high byte, one at a time.
fn climb(sc: &mut Scorer, mut k: Key) -> (i64, Key) {
    let mut best = sc.full_data(&k);
    loop {
        let mut improved = false;
        for j in 0..16 {
            let keep = k.swaps[j];
            for v in 0..8u8 {
                if v == keep {
                    continue;
                }
                let mut t = k;
                t.swaps[j] = v;
                let s = sc.full_data(&t);
                if s > best {
                    best = s;
                    k = t;
                    improved = true;
                }
            }
        }
        // Exchange two indices (layers tend to use each select bit
        // once, so single moves alone get stuck on transpositions).
        for i in 0..16 {
            for j in i + 1..16 {
                if k.swaps[i] == k.swaps[j] || (i < 8) != (j < 8) {
                    continue;
                }
                let mut t = k;
                t.swaps.swap(i, j);
                let s = sc.full_data(&t);
                if s > best {
                    best = s;
                    k = t;
                    improved = true;
                }
            }
        }
        sc.build_lo(&k);
        for x in 0..=255u8 {
            let mut t = k;
            t.xor = x;
            sc.build_hi(&t);
            let s = sc.data_score(t.offset);
            if s > best {
                best = s;
                k = t;
                improved = true;
            }
        }
        sc.build_hi(&k);
        for v in 0..=255u16 {
            for off in [(k.offset & 0xFF00) | v, (k.offset & 0x00FF) | v << 8] {
                let s = sc.data_score(off);
                if s > best {
                    best = s;
                    k.offset = off;
                    improved = true;
                }
            }
        }
        if !improved {
            return (best, k);
        }
    }
}

/// One fresh random start plus basin hopping around it.
fn search_from(rom: &[u8], mut rng: Rng) -> (i64, Key) {
    let mut sc = Scorer::new(rom);
    let mut swaps = [0u8; 16];
    for s in swaps.iter_mut() {
        *s = (rng.next() % 8) as u8;
    }
    let fresh = Key { swaps, xor: rng.next() as u8, offset: rng.next() as u16 };
    let mut local = climb(&mut sc, fresh);
    for _ in 0..12 {
        let mut t = local.1;
        for _ in 0..1 + rng.next() % 3 {
            match (rng.next() % 18) as usize {
                16 => t.xor ^= 1 << (rng.next() % 8),
                17 => t.offset ^= 1 << (rng.next() % 16),
                j => t.swaps[j] = (rng.next() % 8) as u8,
            }
        }
        let r = climb(&mut sc, t);
        if r.0 > local.0 {
            local = r;
        }
    }
    local
}

/// Recover a ROM's Kabuki key from its contents: random-restart hill
/// climbing on how Z80-like the opcode view is. Every part of the key
/// moves the decryption of a fixed share of bytes, so partially right
/// keys already score better than wrong ones and the climb converges;
/// restarts that agree on the best score confirm the optimum.
pub fn recover(rom: &[u8]) -> Option<Key> {
    recover_with_progress(rom, &|_| true)
}

/// `recover`, reporting progress (0.0..=1.0) as it goes; the callback
/// returns `false` to cancel (→ `None`). The search length isn't known
/// up front (it ends once three independent starts agree), so the
/// search phase approaches 90% asymptotically and the refinement
/// steps finish the bar.
pub fn recover_with_progress(rom: &[u8], progress: &dyn Fn(f32) -> bool) -> Option<Key> {
    if !progress(0.0) {
        return None;
    }
    if rom.len() < WINDOW {
        return None;
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 16);
    let mut best: Option<(i64, Key)> = None;
    // Fresh starts that ended (after hopping) on the current best.
    let mut confirmations = 0;
    'search: for batch in 0..(256 / threads).max(1) {
        let results: Vec<(i64, Key)> = std::thread::scope(|sc| {
            let handles: Vec<_> = (0..threads)
                .map(|t| {
                    let seed = 0x9E37_79B9_7F4A_7C15u64 ^ ((batch * threads + t) as u64 + 1).wrapping_mul(0xD1B5_4A32_D192_ED03);
                    sc.spawn(move || search_from(rom, Rng(seed | 1)))
                })
                .collect();
            handles.into_iter().map(|h| h.join().expect("kabuki search thread")).collect()
        });
        let searched = 1.0 - 0.7f32.powi(batch as i32 + 1);
        if !progress(0.9 * searched.max(confirmations as f32 / 3.0).min(1.0)) {
            return None;
        }
        for local in results {
            match &best {
                Some((b, _)) if local.0 < *b => {}
                Some((b, _)) if local.0 == *b => confirmations += 1,
                _ => {
                    best = Some(local);
                    confirmations = 1;
                }
            }
            if confirmations >= 3 {
                break 'search;
            }
        }
    }
    let mut sc = Scorer::new(rom);
    let (mut data_best, mut key) = best?;
    // Relabel refinement: exchanging the roles of two select bits in
    // one half (low or high layers) while re-fitting that half of the
    // offset is a single step here but three moves for the climb, and
    // Punisher's search otherwise settles one such step away.
    loop {
        let mut improved = false;
        for half in 0..2usize {
            for b1 in 0..8u8 {
                for b2 in b1 + 1..8 {
                    let mut t = key;
                    for v in &mut t.swaps[half * 8..half * 8 + 8] {
                        *v = if *v == b1 { b2 } else if *v == b2 { b1 } else { *v };
                    }
                    sc.build_lo(&t);
                    sc.build_hi(&t);
                    for byte in 0..=255u16 {
                        let off = if half == 0 { (key.offset & 0xFF00) | byte } else { (key.offset & 0x00FF) | byte << 8 };
                        let s = sc.data_score(off);
                        if s > data_best {
                            data_best = s;
                            key = Key { offset: off, ..t };
                            improved = true;
                        }
                    }
                }
            }
        }
        if !improved {
            break;
        }
        key = climb(&mut sc, key).1;
        data_best = sc.full_data(&key);
    }
    if !progress(0.95) {
        return None;
    }
    // Polish: select bits that move together over this address range
    // score alike on data structure; among neighbours whose data
    // score is within 0.5% of the best, take the most code-like
    // opcode view (the code model is only trustworthy this close).
    let floor = data_best - data_best / 200;
    let mut code = sc.full(&key);
    loop {
        let mut next = None;
        let mut try_key = |t: Key, sc: &mut Scorer| {
            if sc.full_data(&t) >= floor {
                let c = sc.full(&t);
                if c > code && next.is_none_or(|(nc, _)| c > nc) {
                    next = Some((c, t));
                }
            }
        };
        for j in 0..16 {
            for v in 0..8u8 {
                if v != key.swaps[j] {
                    let mut t = key;
                    t.swaps[j] = v;
                    try_key(t, &mut sc);
                }
            }
        }
        for b in 0..8 {
            let mut t = key;
            t.xor ^= 1 << b;
            try_key(t, &mut sc);
        }
        match next {
            Some((c, t)) => {
                code = c;
                key = t;
            }
            None => {
                let _ = progress(1.0);
                return Some(key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_text_round_trip() {
        let k = Key { swaps: [7, 6, 5, 4, 0, 1, 2, 3, 3, 0, 7, 2, 6, 1, 4, 5], xor: 0x9A, offset: 0x1234 };
        assert_eq!(Key::parse(&k.encode()), Some(k));
        assert_eq!(Key::parse("0123"), None);
        assert_eq!(Key::parse("0123456701234568,00,0000"), None, "swap index 8 is out of range");
    }

    /// Whatever the key and select, decryption is a bijection on
    /// byte values (every layer only permutes bits; the XOR is
    /// invertible).
    #[test]
    fn every_select_decodes_bijectively() {
        let k = Key { swaps: [1, 3, 0, 2, 4, 6, 5, 7, 2, 0, 3, 1, 7, 5, 6, 4], xor: 0x5D, offset: 0x2A71 };
        // Every select gives a bijection on bytes.
        for sel in [0u16, 0x1234, 0xFFFF, 0x8001] {
            let mut seen = [false; 256];
            for e in 0..=255u8 {
                seen[k.decode_byte(e, sel) as usize] = true;
            }
            assert!(seen.iter().all(|&s| s));
        }
    }
}
