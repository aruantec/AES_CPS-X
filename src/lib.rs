//! Capcom CPS-1 / CPS-2 / CPS-3 arcade emulator core.

#[cfg(feature = "machine")]
pub use aruan_m68k as m68k;
#[cfg(feature = "machine")]
pub use aruan_sound as sound;
#[cfg(feature = "machine")]
pub use aruan_z80 as z80;
#[cfg(feature = "machine")]
pub use aruan_sh2 as sh2;

pub mod cps2crypt;
pub mod cps3crypt;
pub mod cps3rom;
pub mod cps2rom;
pub mod kabuki;
pub mod lowcipher;
pub mod rom;

#[cfg(feature = "machine")]
pub mod cps1;
#[cfg(feature = "machine")]
pub mod cps2;
#[cfg(feature = "machine")]
pub mod cps3;
#[cfg(feature = "machine")]
pub mod machine;
