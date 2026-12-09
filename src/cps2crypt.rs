//! CPS-2 program encryption: instruction words (opcodes and their
//! extension words) are enciphered per address; data reads see the ROM
//! as stored. Each game's 64-bit key and encrypted range come from the
//! romset's 20-byte `.key` file (the contents of the board's
//! battery-backed key RAM).
//!
//! The cipher — D = FN2(E, K ^ EX(FN1(A, K))), two 4-round Feistel
//! networks over the 16-bit word and the low 16 bits of its word
//! address — is the published reverse-engineering of the hardware. The
//! substitution boxes and bit-selection tables below are hardware
//! constants from that work; the code is AruanCPSX's own.
//!
//! Hardware constants: Copyright (c) Paul Leaman, Andreas Naive, Nicola
//! Salmoria, Charles MacDonald. Licensed under the BSD-3-Clause license:
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions
//! are met:
//! 1. Redistributions of source code must retain the above copyright
//!    notice, this list of conditions and the following disclaimer.
//! 2. Redistributions in binary form must reproduce the above copyright
//!    notice, this list of conditions and the following disclaimer in
//!    the documentation and/or other materials provided with the
//!    distribution.
//! 3. Neither the name of the copyright holder nor the names of its
//!    contributors may be used to endorse or promote products derived
//!    from this software without specific prior written permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
//! "AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
//! LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS
//! FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE
//! COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT,
//! INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING,
//! BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
//! LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER
//! CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
//! LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN
//! ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
//! POSSIBILITY OF SUCH DAMAGE.

/// The per-game key and encrypted range, from the 20-byte key file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    /// The 64-bit master key (high word first).
    pub master: [u32; 2],
    /// Encrypted byte range, `lower..upper`.
    pub lower: u32,
    pub upper: u32,
}

impl Key {
    /// Decode a key file. Its 160 bits are stored in reverse order,
    /// rotated: decoded bit `b` (MSB first, ten 16-bit words) is file
    /// bit `(317 - b) % 160`, file bits counted MSB first per byte.
    /// Words 0-3 are the master key, word 9 the range limit (0xFFFF on
    /// a dead board: only FF0000-FFFFFF is "encrypted").
    pub fn parse(file: &[u8]) -> Option<Key> {
        if file.len() < 20 {
            return None;
        }
        let mut w = [0u16; 10];
        for b in 0..160usize {
            let bit = (317 - b) % 160;
            if file[bit / 8] >> (7 - bit % 8) & 1 != 0 {
                w[b / 16] |= 0x8000 >> (b % 16);
            }
        }
        let master = [u32::from(w[0]) << 16 | u32::from(w[1]), u32::from(w[2]) << 16 | u32::from(w[3])];
        let (lower, upper) = if w[9] == 0xFFFF {
            (0xFF_0000, 0x100_0000)
        } else {
            (0, ((u32::from(!w[9] & 0x3FF) << 14) | 0x3FFF) + 1)
        };
        Some(Key { master, lower, upper })
    }
}

/// One substitution box: six inputs (bit positions of the 8-bit half,
/// -1 = key bit only), two outputs.
struct SBox {
    table: [u8; 64],
    inputs: [i8; 6],
    outputs: [u8; 2],
}

/// A box precomputed for speed: input gather per byte, output scatter
/// per 6-bit index.
#[derive(Clone, Copy)]
struct FastBox {
    gather: [u8; 256],
    scatter: [u8; 64],
}

impl FastBox {
    fn new(b: &SBox) -> Self {
        let mut f = FastBox { gather: [0; 256], scatter: [0; 64] };
        for v in 0..256usize {
            for (i, &p) in b.inputs.iter().enumerate() {
                if p >= 0 && v >> p & 1 != 0 {
                    f.gather[v] |= 1 << i;
                }
            }
        }
        for i in 0..64 {
            let o = b.table[i];
            f.scatter[i] = (o & 1) << b.outputs[0] | (o >> 1 & 1) << b.outputs[1];
        }
        f
    }
}

/// One round: four boxes, each taking 6 bits of the 24-bit round key.
fn round(boxes: &[FastBox; 4], x: u8, key: u32) -> u8 {
    let mut out = 0;
    for (k, b) in boxes.iter().enumerate() {
        out |= b.scatter[(b.gather[x as usize] ^ (key >> (6 * k)) as u8) as usize & 0x3F];
    }
    out
}

/// A 4-round Feistel network on a 16-bit word: halves `l`/`r` gather the
/// word's bits listed in `b`/`a`; the result scatters `l` to `a`'s bit
/// positions and `r` to `b`'s.
fn feistel(v: u16, a: &[u8; 8], b: &[u8; 8], rounds: &[[FastBox; 4]; 4], keys: &[u32; 4]) -> u16 {
    let gather = |bits: &[u8; 8]| bits.iter().enumerate().fold(0u8, |acc, (k, &p)| acc | ((v >> p & 1) as u8) << k);
    let (mut l, mut r) = (gather(b), gather(a));
    l ^= round(&rounds[0], r, keys[0]);
    r ^= round(&rounds[1], l, keys[1]);
    l ^= round(&rounds[2], r, keys[2]);
    r ^= round(&rounds[3], l, keys[3]);
    let mut out = 0u16;
    for k in 0..8 {
        out |= u16::from(l >> k & 1) << a[k];
        out |= u16::from(r >> k & 1) << b[k];
    }
    out
}

/// Spread 96 selected bits of a 64-bit key into four 24-bit round keys.
fn expand(src: [u32; 2], bits: &[u8; 96]) -> [u32; 4] {
    let mut k = [0u32; 4];
    for (i, &b) in bits.iter().enumerate() {
        k[i / 24] |= (src[b as usize / 32] >> (b % 32) & 1) << (i % 24);
    }
    k
}

/// Boxes with fewer than six data inputs take their spare inputs from
/// further key bits: `(round, from bit, to bit)` copies XORed in.
const KEY1_FILL: [(usize, u32, u32); 7] = [(0, 1, 4), (0, 2, 5), (0, 8, 11), (1, 0, 5), (1, 8, 11), (2, 1, 5), (2, 8, 11)];
const KEY2_FILL: [(usize, u32, u32); 8] = [(0, 0, 5), (0, 6, 11), (1, 0, 5), (1, 1, 4), (2, 2, 5), (2, 3, 4), (2, 7, 11), (3, 1, 5)];

fn fill(k: &mut [u32; 4], fill: &[(usize, u32, u32)]) {
    for &(r, from, to) in fill {
        k[r] ^= (k[r] >> from & 1) << to;
    }
}

const FN1_A: [u8; 8] = [10, 4, 6, 7, 2, 13, 15, 14];
const FN1_B: [u8; 8] = [0, 1, 3, 5, 8, 9, 11, 12];
const FN2_A: [u8; 8] = [6, 0, 2, 13, 1, 4, 14, 7];
const FN2_B: [u8; 8] = [3, 5, 9, 10, 8, 15, 12, 11];

fn fast(rounds: [&[SBox; 4]; 4]) -> [[FastBox; 4]; 4] {
    rounds.map(|r| [FastBox::new(&r[0]), FastBox::new(&r[1]), FastBox::new(&r[2]), FastBox::new(&r[3])])
}

/// The program as the CPU fetches instructions: every big-endian word in
/// `key`'s range deciphered, the rest as stored. Data reads keep using
/// `program` itself.
pub fn decrypt(program: &[u8], key: &Key) -> Vec<u8> {
    let fn1 = fast([&FN1_R1, &FN1_R2, &FN1_R3, &FN1_R4]);
    let fn2 = fast([&FN2_R1, &FN2_R2, &FN2_R3, &FN2_R4]);
    let mut k1 = expand(key.master, &KEY1_BITS);
    fill(&mut k1, &KEY1_FILL);
    let mut out = program.to_vec();
    let words = program.len() / 2;
    let (lo, hi) = (key.lower as usize / 2, key.upper as usize / 2);
    for i in 0..0x10000usize.min(words) {
        // The address (low 16 bits of the word address) through FN1
        // seeds a 64-bit subkey; XORed with the master key it keys FN2.
        let seed = feistel(i as u16, &FN1_A, &FN1_B, &fn1, &k1);
        let mut sub = [0u32; 2];
        for (j, &b) in SUBKEY_BITS.iter().enumerate() {
            sub[j / 32] |= u32::from(seed >> b & 1) << (j % 32);
        }
        let mut k2 = expand([sub[0] ^ key.master[0], sub[1] ^ key.master[1]], &KEY2_BITS);
        fill(&mut k2, &KEY2_FILL);
        let mut a = i;
        while a < words {
            if (lo..hi).contains(&a) {
                let e = u16::from_be_bytes([program[a * 2], program[a * 2 + 1]]);
                out[a * 2..a * 2 + 2].copy_from_slice(&feistel(e, &FN2_A, &FN2_B, &fn2, &k2).to_be_bytes());
            }
            a += 0x10000;
        }
    }
    out
}

const FN1_R1: [SBox; 4] = [
    SBox {
        table: [
            0, 2, 2, 0, 1, 0, 1, 1, 3, 2, 0, 3, 0, 3, 1, 2, 1, 1, 1, 2, 1, 3, 2, 2, 2, 3, 3, 2, 1, 1, 1, 2,
            2, 2, 0, 0, 3, 1, 3, 1, 1, 1, 3, 0, 0, 1, 0, 0, 1, 2, 2, 1, 2, 3, 2, 2, 2, 3, 1, 3, 2, 0, 1, 3,
        ],
        inputs: [3, 4, 5, 6, -1, -1],
        outputs: [3, 6],
    },
    SBox {
        table: [
            3, 0, 2, 2, 2, 1, 1, 1, 1, 2, 1, 0, 0, 0, 2, 3, 2, 3, 1, 3, 0, 0, 0, 2, 1, 2, 2, 3, 0, 3, 3, 3,
            0, 1, 3, 2, 3, 3, 3, 1, 1, 1, 1, 2, 0, 1, 2, 1, 3, 2, 3, 1, 1, 3, 2, 2, 2, 3, 1, 3, 2, 3, 0, 0,
        ],
        inputs: [0, 1, 2, 4, 7, -1],
        outputs: [2, 7],
    },
    SBox {
        table: [
            3, 0, 3, 1, 1, 0, 2, 2, 3, 1, 2, 0, 3, 3, 2, 3, 0, 1, 0, 1, 2, 3, 0, 2, 0, 2, 0, 1, 0, 0, 1, 0,
            2, 3, 1, 2, 1, 0, 2, 0, 2, 1, 0, 1, 0, 2, 1, 0, 3, 1, 2, 3, 1, 3, 1, 1, 1, 2, 0, 2, 2, 0, 0, 0,
        ],
        inputs: [0, 1, 2, 3, 6, 7],
        outputs: [0, 1],
    },
    SBox {
        table: [
            3, 2, 0, 3, 0, 2, 2, 1, 1, 2, 3, 2, 1, 3, 2, 1, 2, 2, 1, 3, 3, 2, 1, 0, 1, 0, 1, 3, 0, 0, 0, 2,
            2, 1, 0, 1, 0, 1, 0, 1, 3, 1, 1, 2, 2, 3, 2, 0, 3, 3, 2, 0, 2, 1, 3, 3, 0, 0, 3, 0, 1, 1, 3, 3,
        ],
        inputs: [0, 1, 3, 5, 6, 7],
        outputs: [4, 5],
    },
];

const FN1_R2: [SBox; 4] = [
    SBox {
        table: [
            3, 3, 2, 0, 3, 0, 3, 1, 0, 3, 0, 1, 0, 2, 1, 3, 1, 3, 0, 3, 3, 1, 3, 3, 3, 2, 3, 2, 2, 3, 1, 2,
            0, 2, 2, 1, 0, 1, 2, 0, 3, 3, 0, 1, 3, 2, 1, 2, 3, 0, 1, 3, 0, 1, 2, 2, 1, 2, 1, 2, 0, 1, 3, 0,
        ],
        inputs: [0, 1, 2, 3, 6, -1],
        outputs: [1, 6],
    },
    SBox {
        table: [
            1, 2, 3, 2, 1, 3, 0, 1, 1, 0, 2, 0, 0, 2, 3, 2, 3, 3, 0, 1, 2, 2, 1, 0, 1, 0, 1, 2, 3, 2, 1, 3,
            2, 2, 2, 0, 1, 0, 2, 3, 2, 1, 2, 1, 2, 1, 0, 3, 0, 1, 2, 3, 1, 2, 1, 3, 2, 0, 3, 2, 3, 0, 2, 0,
        ],
        inputs: [2, 4, 5, 6, 7, -1],
        outputs: [5, 7],
    },
    SBox {
        table: [
            0, 1, 0, 2, 1, 1, 0, 1, 0, 2, 2, 2, 1, 3, 0, 0, 1, 1, 3, 1, 2, 2, 2, 3, 1, 0, 3, 3, 3, 2, 2, 2,
            1, 1, 3, 0, 3, 1, 3, 0, 1, 3, 3, 2, 1, 1, 0, 0, 1, 2, 2, 2, 1, 1, 1, 2, 2, 0, 0, 3, 2, 3, 1, 3,
        ],
        inputs: [1, 2, 3, 4, 5, 7],
        outputs: [0, 3],
    },
    SBox {
        table: [
            2, 1, 0, 3, 3, 3, 2, 0, 1, 2, 1, 1, 1, 0, 3, 1, 1, 3, 3, 0, 1, 2, 1, 0, 0, 0, 3, 0, 3, 0, 3, 0,
            1, 3, 3, 3, 0, 3, 2, 0, 2, 1, 2, 2, 2, 1, 1, 3, 0, 1, 0, 1, 0, 1, 1, 1, 1, 3, 1, 0, 1, 2, 3, 3,
        ],
        inputs: [0, 1, 3, 4, 6, 7],
        outputs: [2, 4],
    },
];

const FN1_R3: [SBox; 4] = [
    SBox {
        table: [
            0, 0, 0, 3, 3, 1, 1, 0, 2, 0, 2, 0, 0, 0, 3, 2, 0, 1, 2, 3, 2, 2, 1, 0, 3, 0, 0, 0, 0, 0, 2, 3,
            3, 0, 0, 1, 1, 2, 3, 3, 0, 1, 3, 2, 0, 1, 3, 3, 2, 0, 0, 1, 0, 2, 0, 0, 0, 3, 1, 3, 3, 3, 3, 3,
        ],
        inputs: [0, 1, 5, 6, 7, -1],
        outputs: [0, 5],
    },
    SBox {
        table: [
            2, 3, 2, 3, 0, 2, 3, 0, 2, 2, 3, 0, 3, 2, 0, 2, 1, 0, 2, 3, 1, 1, 1, 0, 0, 1, 0, 2, 1, 2, 2, 1,
            3, 0, 2, 1, 2, 3, 3, 0, 3, 2, 3, 1, 0, 2, 1, 0, 1, 2, 2, 3, 0, 2, 1, 3, 1, 3, 0, 2, 1, 1, 1, 3,
        ],
        inputs: [2, 3, 4, 6, 7, -1],
        outputs: [6, 7],
    },
    SBox {
        table: [
            3, 0, 2, 1, 1, 3, 1, 2, 2, 1, 2, 2, 2, 0, 0, 1, 2, 3, 1, 0, 2, 0, 0, 2, 3, 1, 2, 0, 0, 0, 3, 0,
            2, 1, 1, 2, 0, 0, 1, 2, 3, 1, 1, 2, 0, 1, 3, 0, 3, 1, 1, 0, 0, 2, 3, 0, 0, 0, 0, 3, 2, 0, 0, 0,
        ],
        inputs: [0, 2, 3, 4, 5, 6],
        outputs: [1, 4],
    },
    SBox {
        table: [
            0, 1, 0, 0, 2, 1, 3, 2, 3, 3, 2, 1, 0, 1, 1, 1, 1, 1, 0, 3, 3, 1, 1, 0, 0, 2, 2, 1, 0, 3, 3, 2,
            1, 3, 3, 0, 3, 0, 2, 1, 1, 2, 3, 2, 2, 2, 1, 0, 0, 3, 3, 3, 2, 2, 3, 1, 0, 2, 3, 0, 3, 1, 1, 0,
        ],
        inputs: [0, 1, 2, 3, 5, 7],
        outputs: [2, 3],
    },
];

const FN1_R4: [SBox; 4] = [
    SBox {
        table: [
            1, 1, 1, 1, 1, 0, 1, 3, 3, 2, 3, 0, 1, 2, 0, 2, 3, 3, 0, 1, 2, 1, 2, 3, 0, 3, 2, 3, 2, 0, 1, 2,
            0, 1, 0, 3, 2, 1, 3, 2, 3, 1, 2, 3, 2, 0, 1, 2, 2, 0, 0, 0, 2, 1, 3, 0, 3, 1, 3, 0, 1, 3, 3, 0,
        ],
        inputs: [1, 2, 3, 4, 5, 7],
        outputs: [0, 4],
    },
    SBox {
        table: [
            3, 0, 0, 0, 0, 1, 0, 2, 3, 3, 1, 3, 0, 3, 1, 2, 2, 2, 3, 1, 0, 0, 2, 0, 1, 0, 2, 2, 3, 3, 0, 0,
            1, 1, 3, 0, 2, 3, 0, 3, 0, 3, 0, 2, 0, 2, 0, 1, 0, 3, 0, 1, 3, 1, 1, 0, 0, 1, 3, 3, 2, 2, 1, 0,
        ],
        inputs: [0, 1, 2, 3, 5, 6],
        outputs: [1, 3],
    },
    SBox {
        table: [
            0, 1, 1, 2, 0, 1, 3, 1, 2, 0, 3, 2, 0, 0, 3, 0, 3, 0, 1, 2, 2, 3, 3, 2, 3, 2, 0, 1, 0, 0, 1, 0,
            3, 0, 2, 3, 0, 2, 2, 2, 1, 1, 0, 2, 2, 0, 0, 1, 2, 1, 1, 1, 2, 3, 0, 3, 1, 2, 3, 3, 1, 1, 3, 0,
        ],
        inputs: [0, 2, 4, 5, 6, 7],
        outputs: [2, 6],
    },
    SBox {
        table: [
            0, 1, 2, 2, 0, 1, 0, 3, 2, 2, 1, 1, 3, 2, 0, 2, 0, 1, 3, 3, 0, 2, 2, 3, 3, 2, 0, 0, 2, 1, 3, 3,
            1, 1, 1, 3, 1, 2, 1, 1, 0, 3, 3, 2, 3, 2, 3, 0, 3, 1, 0, 0, 3, 0, 0, 0, 2, 2, 2, 1, 2, 3, 0, 0,
        ],
        inputs: [0, 1, 3, 4, 6, 7],
        outputs: [5, 7],
    },
];

const FN2_R1: [SBox; 4] = [
    SBox {
        table: [
            2, 0, 2, 0, 3, 0, 0, 3, 1, 1, 0, 1, 3, 2, 0, 1, 2, 0, 1, 2, 0, 2, 0, 2, 2, 2, 3, 0, 2, 1, 3, 0,
            0, 1, 0, 1, 2, 2, 3, 3, 0, 3, 0, 2, 3, 0, 1, 2, 1, 1, 0, 2, 0, 3, 1, 1, 2, 2, 1, 3, 1, 1, 3, 1,
        ],
        inputs: [0, 3, 4, 5, 7, -1],
        outputs: [6, 7],
    },
    SBox {
        table: [
            1, 1, 0, 3, 0, 2, 0, 1, 3, 0, 2, 0, 1, 1, 0, 0, 1, 3, 2, 2, 0, 2, 2, 2, 2, 0, 1, 3, 3, 3, 1, 1,
            1, 3, 1, 3, 2, 2, 2, 2, 2, 2, 0, 1, 0, 1, 1, 2, 3, 1, 1, 2, 0, 3, 3, 3, 2, 2, 3, 1, 1, 1, 3, 0,
        ],
        inputs: [1, 2, 3, 4, 6, -1],
        outputs: [3, 5],
    },
    SBox {
        table: [
            1, 0, 2, 2, 3, 3, 3, 3, 1, 2, 2, 1, 0, 1, 2, 1, 1, 2, 3, 1, 2, 0, 0, 1, 2, 3, 1, 2, 0, 0, 0, 2,
            2, 0, 1, 1, 0, 0, 2, 0, 0, 0, 2, 3, 2, 3, 0, 1, 3, 0, 0, 0, 2, 3, 2, 0, 1, 3, 2, 1, 3, 1, 1, 3,
        ],
        inputs: [1, 2, 4, 5, 6, 7],
        outputs: [1, 4],
    },
    SBox {
        table: [
            1, 3, 3, 0, 3, 2, 3, 1, 3, 2, 1, 1, 3, 3, 2, 1, 2, 3, 0, 3, 1, 0, 0, 2, 3, 0, 0, 0, 3, 3, 0, 1,
            2, 3, 0, 0, 0, 1, 2, 1, 3, 0, 0, 1, 0, 2, 2, 2, 3, 3, 1, 2, 1, 3, 0, 0, 0, 3, 0, 1, 3, 2, 2, 0,
        ],
        inputs: [0, 2, 3, 5, 6, 7],
        outputs: [0, 2],
    },
];

const FN2_R2: [SBox; 4] = [
    SBox {
        table: [
            3, 1, 3, 0, 3, 0, 3, 1, 3, 0, 0, 1, 1, 3, 0, 3, 1, 1, 0, 1, 2, 3, 2, 3, 3, 1, 2, 2, 2, 0, 2, 3,
            2, 2, 2, 1, 1, 3, 3, 0, 3, 1, 2, 1, 1, 1, 0, 2, 0, 3, 3, 0, 0, 2, 0, 0, 1, 1, 2, 1, 2, 1, 1, 0,
        ],
        inputs: [0, 2, 4, 6, -1, -1],
        outputs: [4, 6],
    },
    SBox {
        table: [
            0, 3, 0, 3, 3, 2, 1, 2, 3, 1, 1, 1, 2, 0, 2, 3, 0, 3, 1, 2, 2, 1, 3, 3, 3, 2, 1, 2, 2, 0, 1, 0,
            2, 3, 0, 1, 2, 0, 1, 1, 2, 0, 2, 1, 2, 0, 2, 3, 3, 1, 0, 2, 3, 3, 0, 3, 1, 1, 3, 0, 0, 1, 2, 0,
        ],
        inputs: [1, 3, 4, 5, 6, 7],
        outputs: [0, 3],
    },
    SBox {
        table: [
            0, 0, 2, 1, 3, 2, 1, 0, 1, 2, 2, 2, 1, 1, 0, 3, 1, 2, 2, 3, 2, 1, 1, 0, 3, 0, 0, 1, 1, 2, 3, 1,
            3, 3, 2, 2, 1, 0, 1, 1, 1, 2, 0, 1, 2, 3, 0, 3, 3, 0, 3, 2, 2, 0, 2, 2, 1, 2, 3, 2, 1, 0, 2, 1,
        ],
        inputs: [0, 1, 3, 4, 5, 7],
        outputs: [1, 7],
    },
    SBox {
        table: [
            0, 2, 1, 2, 0, 2, 2, 0, 1, 3, 2, 0, 3, 2, 3, 0, 3, 3, 2, 3, 1, 2, 3, 1, 2, 2, 0, 0, 2, 2, 1, 2,
            2, 3, 3, 3, 1, 1, 0, 0, 0, 3, 2, 0, 3, 2, 3, 1, 1, 1, 1, 0, 1, 0, 1, 3, 0, 0, 1, 2, 2, 3, 2, 0,
        ],
        inputs: [1, 2, 3, 5, 6, 7],
        outputs: [2, 5],
    },
];

const FN2_R3: [SBox; 4] = [
    SBox {
        table: [
            2, 1, 2, 1, 2, 3, 1, 3, 2, 2, 1, 3, 3, 0, 0, 1, 0, 2, 0, 3, 3, 1, 0, 0, 1, 1, 0, 2, 3, 2, 1, 2,
            1, 1, 2, 1, 1, 3, 2, 2, 0, 2, 2, 3, 3, 3, 2, 0, 0, 0, 0, 0, 3, 3, 3, 0, 1, 2, 1, 0, 2, 3, 3, 1,
        ],
        inputs: [2, 3, 4, 6, -1, -1],
        outputs: [3, 5],
    },
    SBox {
        table: [
            3, 2, 3, 3, 1, 0, 3, 0, 2, 0, 1, 1, 1, 0, 3, 0, 3, 1, 3, 1, 0, 1, 2, 3, 2, 2, 3, 2, 0, 1, 1, 2,
            3, 0, 0, 2, 1, 0, 0, 2, 2, 0, 1, 0, 0, 2, 0, 0, 1, 3, 1, 3, 2, 0, 3, 3, 1, 0, 2, 2, 2, 3, 0, 0,
        ],
        inputs: [0, 1, 3, 5, 7, -1],
        outputs: [0, 2],
    },
    SBox {
        table: [
            2, 2, 1, 0, 2, 3, 3, 0, 0, 0, 1, 3, 1, 2, 3, 2, 2, 3, 1, 3, 0, 3, 0, 3, 3, 2, 2, 1, 0, 0, 0, 2,
            1, 2, 2, 2, 0, 0, 1, 2, 0, 1, 3, 0, 2, 3, 2, 1, 3, 2, 2, 2, 3, 1, 3, 0, 2, 0, 2, 1, 0, 3, 3, 1,
        ],
        inputs: [0, 1, 2, 3, 5, 7],
        outputs: [1, 6],
    },
    SBox {
        table: [
            1, 2, 3, 2, 0, 2, 1, 3, 3, 1, 0, 1, 1, 2, 2, 0, 0, 1, 1, 1, 2, 1, 1, 2, 0, 1, 3, 3, 1, 1, 1, 2,
            3, 3, 1, 0, 2, 1, 1, 1, 2, 1, 0, 0, 2, 2, 3, 2, 3, 2, 2, 0, 2, 2, 3, 3, 0, 2, 3, 0, 2, 2, 1, 1,
        ],
        inputs: [0, 2, 4, 5, 6, 7],
        outputs: [4, 7],
    },
];

const FN2_R4: [SBox; 4] = [
    SBox {
        table: [
            2, 0, 1, 1, 2, 1, 3, 3, 1, 1, 1, 2, 0, 1, 0, 2, 0, 1, 2, 0, 2, 3, 0, 2, 3, 3, 2, 2, 3, 2, 0, 1,
            3, 0, 2, 0, 2, 3, 1, 3, 2, 0, 0, 1, 1, 2, 3, 1, 1, 1, 0, 1, 2, 0, 3, 3, 1, 1, 1, 3, 3, 1, 1, 0,
        ],
        inputs: [0, 1, 3, 6, 7, -1],
        outputs: [0, 3],
    },
    SBox {
        table: [
            1, 2, 2, 1, 0, 3, 3, 1, 0, 2, 2, 2, 1, 0, 1, 0, 1, 1, 0, 1, 0, 2, 1, 0, 2, 1, 0, 2, 3, 2, 3, 3,
            2, 2, 1, 2, 2, 3, 1, 3, 3, 3, 0, 1, 0, 1, 3, 0, 0, 0, 1, 2, 0, 3, 3, 2, 3, 2, 1, 3, 2, 1, 0, 2,
        ],
        inputs: [0, 1, 2, 4, 5, 6],
        outputs: [4, 7],
    },
    SBox {
        table: [
            2, 3, 2, 1, 3, 2, 3, 0, 0, 2, 1, 1, 0, 0, 3, 2, 3, 1, 0, 1, 2, 2, 2, 1, 3, 2, 2, 1, 0, 2, 1, 2,
            0, 3, 1, 0, 0, 3, 1, 1, 3, 3, 2, 0, 1, 0, 1, 3, 0, 0, 1, 2, 1, 2, 3, 2, 1, 0, 0, 3, 2, 1, 1, 3,
        ],
        inputs: [0, 2, 3, 4, 5, 7],
        outputs: [1, 2],
    },
    SBox {
        table: [
            2, 0, 0, 3, 2, 2, 2, 1, 3, 3, 1, 1, 2, 0, 0, 3, 1, 0, 3, 2, 1, 0, 2, 0, 3, 2, 2, 3, 2, 0, 3, 0,
            1, 3, 0, 2, 2, 1, 3, 3, 0, 1, 0, 3, 1, 1, 3, 2, 0, 3, 0, 2, 3, 2, 1, 3, 2, 3, 0, 0, 1, 3, 2, 1,
        ],
        inputs: [2, 3, 4, 5, 6, 7],
        outputs: [5, 6],
    },
];

const KEY1_BITS: [u8; 96] = [
    33, 58, 49, 36, 0, 31, 22, 30, 3, 16, 5, 53, 10, 41, 23, 19,
    27, 39, 43, 6, 34, 12, 61, 21, 48, 13, 32, 35, 6, 42, 43, 14,
    21, 41, 52, 25, 18, 47, 46, 37, 57, 53, 20, 8, 55, 54, 59, 60,
    27, 33, 35, 18, 8, 15, 63, 1, 50, 44, 16, 46, 5, 4, 45, 51,
    38, 25, 13, 11, 62, 29, 48, 2, 59, 61, 62, 56, 51, 57, 54, 9,
    24, 63, 22, 7, 26, 42, 45, 40, 23, 14, 2, 31, 52, 28, 44, 17,
];

const KEY2_BITS: [u8; 96] = [
    34, 9, 32, 24, 44, 54, 38, 61, 47, 13, 28, 7, 29, 58, 18, 1,
    20, 60, 15, 6, 11, 43, 39, 19, 63, 23, 16, 62, 54, 40, 31, 3,
    56, 61, 17, 25, 47, 38, 55, 57, 5, 4, 15, 42, 22, 7, 2, 19,
    46, 37, 29, 39, 12, 30, 49, 57, 31, 41, 26, 27, 24, 36, 11, 63,
    33, 16, 56, 62, 48, 60, 59, 32, 12, 30, 53, 48, 10, 0, 50, 35,
    3, 59, 14, 49, 51, 45, 44, 2, 21, 33, 55, 52, 23, 28, 8, 26,
];

const SUBKEY_BITS: [u8; 64] = [
    5, 10, 14, 9, 4, 0, 15, 6, 1, 8, 3, 2, 12, 7, 13, 11,
    5, 12, 7, 2, 13, 11, 9, 14, 4, 1, 6, 10, 8, 0, 15, 3,
    4, 10, 2, 0, 6, 9, 12, 1, 11, 7, 15, 8, 13, 5, 14, 3,
    14, 11, 12, 7, 4, 5, 2, 10, 1, 15, 0, 9, 8, 6, 13, 3,
];

