//! Precomputed flag tables.

use crate::{PF, SF, XF, YF, ZF};

const fn build(parity: bool) -> [u8; 256] {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let v = i as u8;
        let mut f = v & (SF | YF | XF);
        if v == 0 {
            f |= ZF;
        }
        if parity && v.count_ones() & 1 == 0 {
            f |= PF;
        }
        t[i] = f;
        i += 1;
    }
    t
}

/// S, Z, Y, X of a byte.
pub(crate) static SZ53: [u8; 256] = build(false);
/// S, Z, Y, X and even parity of a byte.
pub(crate) static SZ53P: [u8; 256] = build(true);

#[inline]
pub(crate) fn parity(v: u8) -> bool {
    v.count_ones() & 1 == 0
}
