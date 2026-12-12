//! Amateur bands and their digital mode dial frequencies.

use crate::FtxMode;

#[derive(Debug, Clone, PartialEq)]
pub struct Band {
    pub name: &'static str,
    /// MHz, inclusive.
    pub lo: f64,
    pub hi: f64,
    /// Standard dial frequencies, Hz.
    pub ft8: u64,
    pub ft4: Option<u64>,
}

pub struct Bands;

const fn b(name: &'static str, lo: f64, hi: f64, ft8: u64, ft4: Option<u64>) -> Band {
    Band { name, lo, hi, ft8, ft4 }
}

pub static ALL: [Band; 12] = [
    b("160m", 1.8, 2.0, 1_840_000, None),
    b("80m", 3.5, 4.0, 3_573_000, Some(3_575_000)),
    b("60m", 5.06, 5.45, 5_357_000, None), // ADIF's 60m: every country's channels
    b("40m", 7.0, 7.3, 7_074_000, Some(7_047_500)),
    b("30m", 10.1, 10.15, 10_136_000, Some(10_140_000)),
    b("20m", 14.0, 14.35, 14_074_000, Some(14_080_000)),
    b("17m", 18.068, 18.168, 18_100_000, Some(18_104_000)),
    b("15m", 21.0, 21.45, 21_074_000, Some(21_140_000)),
    b("12m", 24.89, 24.99, 24_915_000, Some(24_919_000)),
    b("10m", 28.0, 29.7, 28_074_000, Some(28_180_000)),
    b("6m", 50.0, 54.0, 50_313_000, Some(50_318_000)),
    b("2m", 144.0, 148.0, 144_174_000, Some(144_170_000)),
];

/// ADIF's other bands (not operated from the app, but the radio can be on them): a QSO there is
/// logged with a valid ADIF band, not "70.154 MHz", which LoTW would refuse.
const OTHER: [(&str, f64, f64); 10] = [
    ("2190m", 0.1357, 0.1378),
    ("630m", 0.472, 0.479),
    ("560m", 0.501, 0.504),
    ("8m", 40.0, 45.0),
    ("5m", 54.000001, 69.9),
    ("4m", 70.0, 71.0),
    ("1.25m", 222.0, 225.0),
    ("70cm", 420.0, 450.0),
    ("33cm", 902.0, 928.0),
    ("23cm", 1240.0, 1300.0),
];

impl Bands {
    pub fn all() -> &'static [Band] {
        &ALL
    }

    pub fn band(hz: u64) -> Option<&'static Band> {
        let mhz = hz as f64 / 1e6;
        ALL.iter().find(|b| mhz >= b.lo && mhz <= b.hi)
    }

    pub fn name(hz: u64) -> String {
        if hz == 0 {
            return String::new();
        }
        let mhz = hz as f64 / 1e6;
        if let Some(b) = Self::band(hz) {
            return b.name.to_string();
        }
        if let Some((n, _, _)) = OTHER.iter().find(|(_, lo, hi)| mhz >= *lo && mhz <= *hi) {
            return n.to_string();
        }
        format!("{mhz:.3} MHz")
    }

    /// FT2 on these bands can also use an operator-selected dial.
    pub fn supports(band: &str, mode: FtxMode) -> bool {
        if mode == FtxMode::Ft2 {
            return band != "60m" && ALL.iter().any(|b| b.name == band);
        }
        Self::dial(band, mode).is_some()
    }

    pub fn dial(band: &str, mode: FtxMode) -> Option<u64> {
        let b = ALL.iter().find(|b| b.name == band)?;
        match mode {
            FtxMode::Ft4 => b.ft4,
            FtxMode::Ft8 => Some(b.ft8),
            // FT2 testing presets shared by MSHV and JTDX-VU. Operators can
            // use a custom dial for other local plans.
            FtxMode::Ft2 => match b.name {
                "40m" => Some(7_052_000),
                "20m" => Some(14_084_000),
                "15m" => Some(21_144_000),
                _ => None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names() {
        assert_eq!(Bands::name(14_074_000), "20m");
        assert_eq!(Bands::name(70_154_000), "4m");
        assert_eq!(Bands::name(0), "");
        assert_eq!(Bands::name(13_000_000), "13.000 MHz");
        assert_eq!(Bands::dial("40m", FtxMode::Ft4), Some(7_047_500));
        assert_eq!(Bands::dial("160m", FtxMode::Ft4), None);
    }
}
