//! FT8 / FT4 timing (FTXMode in FTX.swift).

use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FtxMode {
    #[default]
    Ft8,
    Ft4,
}

impl FtxMode {
    pub const ALL: [FtxMode; 2] = [FtxMode::Ft8, FtxMode::Ft4];
    /// Transmissions start this far into the period (DT 0).
    pub const TX_START: f64 = 0.5;

    pub fn name(self) -> &'static str {
        match self {
            FtxMode::Ft8 => "FT8",
            FtxMode::Ft4 => "FT4",
        }
    }
    /// T/R period, seconds.
    pub fn period(self) -> f64 {
        match self {
            FtxMode::Ft8 => 15.0,
            FtxMode::Ft4 => 7.5,
        }
    }
    /// The engine's protocol number (QS_FT8 = 0, QS_FT4 = 1 in qs_engine.h).
    pub fn proto(self) -> i32 {
        match self {
            FtxMode::Ft8 => 0,
            FtxMode::Ft4 => 1,
        }
    }
    /// The transmission itself (79 symbols of 0.16 s, or 105 of 0.048 s).
    pub fn tx_duration(self) -> f64 {
        match self {
            FtxMode::Ft8 => 12.64,
            FtxMode::Ft4 => 5.04,
        }
    }
    /// When the period's audio is decoded, seconds into it.
    pub fn decode_at(self) -> f64 {
        match self {
            FtxMode::Ft8 => 13.9,
            FtxMode::Ft4 => 6.6,
        }
    }
    /// Occupied bandwidth of one signal, Hz.
    pub fn bandwidth(self) -> i32 {
        match self {
            FtxMode::Ft8 => 50,
            FtxMode::Ft4 => 90,
        }
    }
    /// Index of the period containing `t` (seconds since 1970). Its parity is WSJT-X's even/odd.
    pub fn slot(self, t: f64) -> i64 {
        (t / self.period()).floor() as i64
    }
    pub fn start_of_slot(self, s: i64) -> f64 {
        s as f64 * self.period()
    }
}

impl fmt::Display for FtxMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for FtxMode {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        match s.to_ascii_uppercase().as_str() {
            "FT8" => Ok(FtxMode::Ft8),
            "FT4" => Ok(FtxMode::Ft4),
            _ => Err(()),
        }
    }
}
