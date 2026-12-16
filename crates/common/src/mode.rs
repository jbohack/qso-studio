//! FT8, FT4 and FT2 timing.

use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FtxMode {
    #[default]
    Ft8,
    Ft4,
    Ft2,
}

impl FtxMode {
    pub const ALL: [FtxMode; 3] = [FtxMode::Ft8, FtxMode::Ft4, FtxMode::Ft2];
    /// DT 0: the first Costas symbol starts this far into the period, as WSJT-X measures DT.
    pub const TX_START: f64 = 0.5;

    pub fn name(self) -> &'static str {
        match self {
            FtxMode::Ft8 => "FT8",
            FtxMode::Ft4 => "FT4",
            FtxMode::Ft2 => "FT2",
        }
    }
    /// T/R period, seconds.
    pub const fn period(self) -> f64 {
        match self {
            FtxMode::Ft8 => 15.0,
            FtxMode::Ft4 => 7.5,
            FtxMode::Ft2 => 3.75,
        }
    }
    /// Stable identifier for the mode in listening history.
    pub fn proto(self) -> i32 {
        match self {
            FtxMode::Ft8 => 0,
            FtxMode::Ft4 => 1,
            FtxMode::Ft2 => 2,
        }
    }
    /// Time from the slot boundary to the start of the waveform at DT 0. FT8 shapes the edges
    /// of its first symbol, so the waveform starts with the first Costas symbol. FT4 and FT2
    /// send a ramp symbol before it (WSJT-X's gen_ft4wave; its ft4sim puts the ramp one symbol
    /// before 0.5 s).
    pub const fn tx_start(self) -> f64 {
        match self {
            FtxMode::Ft8 => Self::TX_START,
            // One 48 ms ramp symbol before the first Costas symbol at 0.5 s.
            FtxMode::Ft4 => 0.452,
            // One 24 ms ramp symbol before the first Costas symbol at 0.5 s.
            FtxMode::Ft2 => 0.476,
        }
    }

    /// Duration of the complete waveform in seconds.
    pub fn tx_duration(self) -> f64 {
        match self {
            FtxMode::Ft8 => 12.64,
            FtxMode::Ft4 => 5.04,
            FtxMode::Ft2 => 2.52,
        }
    }
    /// When the period's audio is decoded, seconds into it.
    pub const fn decode_at(self) -> f64 {
        match self {
            FtxMode::Ft8 => 13.9,
            FtxMode::Ft4 => 6.6,
            FtxMode::Ft2 => 3.2,
        }
    }
    /// Occupied bandwidth of one signal, Hz.
    pub fn bandwidth(self) -> i32 {
        match self {
            FtxMode::Ft8 => 50,
            FtxMode::Ft4 => 90,
            FtxMode::Ft2 => 167,
        }
    }
    /// Parent mode and optional submode for ADIF records.
    pub fn adif_parts(self) -> (&'static str, Option<&'static str>) {
        match self {
            FtxMode::Ft8 => ("FT8", None),
            FtxMode::Ft4 | FtxMode::Ft2 => ("MFSK", Some(self.name())),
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
            "FT2" => Ok(FtxMode::Ft2),
            _ => Err(()),
        }
    }
}
