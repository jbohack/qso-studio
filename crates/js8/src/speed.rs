//! JS8's speeds (JS8Call's "submodes"): one modulation, sent slower or faster.

/// The audio rate the decoder works at.
pub const RATE: usize = 12_000;
/// Symbols in a frame: 3 × 7 for synchronization and 58 of data.
pub const SYMBOLS: usize = 79;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Speed {
    Slow,
    Normal,
    Fast,
    Turbo,
}

impl Speed {
    pub const ALL: [Speed; 4] = [Speed::Slow, Speed::Normal, Speed::Fast, Speed::Turbo];

    pub const fn name(self) -> &'static str {
        match self {
            Speed::Slow => "Slow",
            Speed::Normal => "Normal",
            Speed::Fast => "Fast",
            Speed::Turbo => "Turbo",
        }
    }

    pub fn from_name(name: &str) -> Option<Speed> {
        Self::ALL.into_iter().find(|s| s.name().eq_ignore_ascii_case(name))
    }

    /// Seconds between frames; each starts on a multiple of it in UTC.
    pub const fn period(self) -> usize {
        match self {
            Speed::Slow => 30,
            Speed::Normal => 15,
            Speed::Fast => 10,
            Speed::Turbo => 6,
        }
    }

    /// Samples per symbol at `RATE`.
    pub const fn symbol(self) -> usize {
        match self {
            Speed::Slow => 3840,
            Speed::Normal => 1920,
            Speed::Fast => 1200,
            Speed::Turbo => 600,
        }
    }

    /// Hz between tones.
    pub const fn spacing(self) -> f64 {
        RATE as f64 / self.symbol() as f64
    }

    /// Hz a signal occupies: eight tones.
    pub const fn bandwidth(self) -> f64 {
        8.0 * self.spacing()
    }

    /// Seconds from the start of the period to the first symbol.
    pub const fn start(self) -> f64 {
        match self {
            Speed::Slow | Speed::Normal => 0.5,
            Speed::Fast => 0.2,
            Speed::Turbo => 0.1,
        }
    }

    /// Seconds a frame lasts on the air.
    pub const fn duration(self) -> f64 {
        (SYMBOLS * self.symbol()) as f64 / RATE as f64
    }

    /// The weakest signal it's copied at, dB in 2500 Hz.
    pub const fn threshold(self) -> i32 {
        match self {
            Speed::Slow => -28,
            Speed::Normal => -24,
            Speed::Fast => -22,
            Speed::Turbo => -20,
        }
    }

    /// How far apart in Hz two frames may be and still belong to one message.
    pub const fn same_signal(self) -> f64 {
        match self {
            Speed::Slow | Speed::Normal => 10.0,
            Speed::Fast => 16.0,
            Speed::Turbo => 32.0,
        }
    }

    /// The tones of the three synchronization blocks.
    pub(crate) const fn costas(self) -> [[u8; 7]; 3] {
        match self {
            Speed::Normal => [[4, 2, 5, 6, 1, 3, 0]; 3],
            _ => [[0, 6, 2, 3, 5, 4, 1], [1, 5, 0, 2, 3, 6, 4], [2, 5, 0, 6, 4, 1, 3]],
        }
    }
}
