//! One front for the three boards, for hosts that run "a Capcom set"
//! without caring which board it is.

use std::path::Path;

use crate::cps1::Cps1;
use crate::cps2::{Cps2, Inputs};
use crate::cps3::Cps3;

pub enum Machine {
    Cps1(Box<Cps1>),
    Cps2(Box<Cps2>),
    Cps3(Box<Cps3>),
}

impl Machine {
    pub fn run_frame(&mut self) {
        match self {
            Machine::Cps1(m) => m.run_frame(),
            Machine::Cps2(m) => m.run_frame(),
            Machine::Cps3(m) => m.run_frame(),
        }
    }

    pub fn framebuffer(&self) -> &[u32] {
        match self {
            Machine::Cps1(m) => m.framebuffer(),
            Machine::Cps2(m) => m.framebuffer(),
            Machine::Cps3(m) => m.framebuffer(),
        }
    }

    pub fn render_layers(&self, show: u8) -> Vec<u32> {
        match self {
            Machine::Cps1(m) => m.render_layers(show),
            Machine::Cps2(m) => m.render_layers(show),
            // One composited picture: the layers are not split out yet.
            Machine::Cps3(m) => m.framebuffer().to_vec(),
        }
    }

    pub fn enable_sound(&mut self) {
        match self {
            Machine::Cps1(m) => m.enable_sound(),
            Machine::Cps2(m) => m.enable_sound(),
            Machine::Cps3(m) => m.enable_sound(),
        }
    }

    pub fn take_audio(&mut self) -> Vec<i16> {
        match self {
            Machine::Cps1(m) => m.take_audio(),
            Machine::Cps2(m) => m.take_audio(),
            Machine::Cps3(m) => m.take_audio(),
        }
    }

    pub fn refresh_rate(&self) -> f64 {
        match self {
            Machine::Cps1(m) => m.refresh_rate(),
            Machine::Cps2(m) => m.refresh_rate(),
            Machine::Cps3(m) => m.refresh_rate(),
        }
    }

    pub fn frame_count(&self) -> u64 {
        match self {
            Machine::Cps1(m) => m.frame_count(),
            Machine::Cps2(m) => m.frame_count(),
            Machine::Cps3(m) => m.frame_count(),
        }
    }

    /// Panel inputs; CPS-1 boards take buttons 1-3.
    pub fn set_inputs(&mut self, i: Inputs) {
        match self {
            Machine::Cps1(m) => m.set_inputs(crate::cps1::Inputs { p1: (i.p1 & 0x7F) as u8, p2: (i.p2 & 0x7F) as u8, system: i.system }),
            Machine::Cps2(m) => m.set_inputs(i),
            Machine::Cps3(m) => m.set_inputs(i),
        }
    }

    pub fn save_state(&self) -> Vec<u8> {
        match self {
            Machine::Cps1(m) => m.save_state(),
            Machine::Cps2(m) => m.save_state(),
            Machine::Cps3(m) => m.save_state(),
        }
    }

    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            Machine::Cps1(m) => m.load_state(data),
            Machine::Cps2(m) => m.load_state(data),
            Machine::Cps3(m) => m.load_state(data),
        }
    }

    /// Battery/EEPROM contents, for boards that have any.
    pub fn nvram(&self) -> Option<Vec<u8>> {
        match self {
            Machine::Cps1(m) => m.nvram(),
            Machine::Cps2(m) => Some(m.nvram()),
            Machine::Cps3(m) => Some(m.nvram()),
        }
    }

    pub fn set_nvram(&mut self, data: &[u8]) {
        match self {
            Machine::Cps1(m) => m.set_nvram(data),
            Machine::Cps2(m) => m.set_nvram(data),
            Machine::Cps3(m) => m.set_nvram(data),
        }
    }

    pub fn vertical(&self) -> Option<bool> {
        match self {
            Machine::Cps1(m) => m.vertical(),
            Machine::Cps2(m) => m.vertical(),
            Machine::Cps3(_) => Some(false),
        }
    }

    /// Board start-up still running before the game (CPS-3's BIOS
    /// checks): progress 0..1. Hosts fast-forward it.
    pub fn booting(&self) -> Option<f32> {
        match self {
            Machine::Cps3(m) => m.booting(),
            _ => None,
        }
    }

    pub fn debug_report(&self) -> String {
        match self {
            Machine::Cps1(m) => m.debug_report(),
            Machine::Cps2(m) => m.debug_report(),
            Machine::Cps3(m) => m.debug_report(),
        }
    }
}

/// Whether a romset is a CPS-2 set (it carries the board's `.key`).
pub fn is_cps2(path: &Path) -> bool {
    let Ok(f) = std::fs::File::open(path) else { return false };
    let Ok(mut z) = zip::ZipArchive::new(f) else { return false };
    (0..z.len()).any(|i| z.by_index(i).ok().and_then(|e| e.name().ok().map(|n| n.to_ascii_lowercase().ends_with(".key"))).unwrap_or(false))
}

/// Whether a romset is a CPS-3 set (the board BIOS `*.29f400.u2` and
/// cartridge `-simm` flash dumps).
pub fn is_cps3(path: &Path) -> bool {
    let Ok(f) = std::fs::File::open(path) else { return false };
    let Ok(mut z) = zip::ZipArchive::new(f) else { return false };
    let names: Vec<String> = (0..z.len()).filter_map(|i| z.by_index(i).ok().and_then(|e| e.name().ok().map(|n| n.to_ascii_lowercase()))).collect();
    names.iter().any(|n| n.ends_with(".u2")) && names.iter().any(|n| n.contains("-simm"))
}
