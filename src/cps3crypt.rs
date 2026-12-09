//! CPS-3 program encryption: every 32-bit word is XORed with a mask
//! made from its address and the game's two 32-bit keys (the published
//! reverse-engineering of the CPS-3 cipher, algorithm by Andreas Naive;
//! code AruanCPSX's own).
//!
//! The romsets carry no keys. Ours were recovered from each set's BIOS
//! (`examples/cps3keys.py`, `examples/cps3keys_padding.py`): Street Fighter III 3rd Strike's from its
//! zero-padding runs (the mask of a padding word is the ciphertext
//! itself), the others from the BIOS program they share with it — where
//! another set's plaintext matches 3rd Strike's, ciphertext ^ plaintext
//! is that set's mask, and a mask repeats its 16 bits in both halves,
//! which a wrong guess hits once in 65536. Each fit is checked by the
//! vector table decrypting to the BIOS's reset PC 0x400 / SP 0x02080000.

/// A game's key pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub k1: u32,
    pub k2: u32,
}

/// Keys derived from the sets' own BIOS images (see the module notes),
/// matched by the BIOS file's CRC32.
pub const DERIVED: &[(u32, Key, &str)] = &[
    (0x30bb_f293, Key { k1: 0xa554_32b4, k2: 0x0c12_9981 }, "Street Fighter III 3rd Strike"),
    (0x2769_9ddc, Key { k1: 0xb5fe_053e, k2: 0xfc03_925a }, "Street Fighter III"),
    (0x75dd_72e0, Key { k1: 0x0000_0000, k2: 0x0000_0000 }, "Street Fighter III 2nd Impact"),
    (0x513e_40ec, Key { k1: 0x0220_3ee3, k2: 0x0130_1972 }, "JoJo's Venture"),
    (0x63cc_8800, Key { k1: 0x2332_3ee3, k2: 0x0302_1972 }, "JoJo's Bizarre Adventure"),
    (0x02e0_f336, Key { k1: 0x9e30_0ab1, k2: 0xa175_b82c }, "Red Earth"),
];

fn rotl(v: u16, n: u32) -> u16 {
    v.rotate_left(n)
}

fn rotxor(val: u16, x: u16) -> u16 {
    let res = val.wrapping_add(rotl(val, 2));
    rotl(res, 4) ^ (res & (val ^ x))
}

/// The mask for the word at CPU address `addr`.
pub fn mask(addr: u32, key: Key) -> u32 {
    let a = addr ^ key.k1;
    let lo = a as u16;
    let mut v = rotxor(lo ^ 0xFFFF, key.k2 as u16);
    v ^= (a >> 16) as u16 ^ 0xFFFF;
    v = rotxor(v, (key.k2 >> 16) as u16);
    v ^= lo ^ key.k2 as u16;
    u32::from(v) | u32::from(v) << 16
}

/// Decrypt big-endian words of `data` that the CPU sees at `base` (the
/// hardware deciphers every read, blank areas included).
pub fn decrypt(data: &[u8], base: u32, key: Key) -> Vec<u8> {
    let mut out = data.to_vec();
    for (i, w) in out.chunks_exact_mut(4).enumerate() {
        let v = u32::from_be_bytes([w[0], w[1], w[2], w[3]]);
        w.copy_from_slice(&(v ^ mask(base.wrapping_add(i as u32 * 4), key)).to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mask repeats one 16-bit value in both halves.
    #[test]
    fn mask_halves_match() {
        let k = Key { k1: 0xa554_32b4, k2: 0x0c12_9981 };
        for a in (0..0x1000).step_by(4) {
            let m = mask(a, k);
            assert_eq!(m >> 16, m & 0xFFFF);
        }
    }
}
