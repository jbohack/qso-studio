//! The standalone WSJT-X SuperFox decoder. It accepts 15 seconds of 12 kHz
//! PCM in a file named YYMMDD_HHMMSS.wav. Never pass it a station log path.
//! https://github.com/WSJTX/wsjtx/blob/master/lib/superfox/sfrx.f90
use crate::{jt9, JT9Decoder, Raw};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Sfrx {
    executable: PathBuf,
    parent: PathBuf,
}

struct Scratch {
    dir: PathBuf,
    wave: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // The Fortran driver also writes its command-line arguments to unit 72.
        let _ = fs::remove_file(&self.wave);
        let _ = fs::remove_file(self.wave.with_extension("wav.tmp"));
        let _ = fs::remove_file(self.dir.join("fort.72"));
        let _ = fs::remove_dir(&self.dir);
    }
}

impl Sfrx {
    /// Only a trusted local executable explicitly selected at startup is eligible.
    pub fn new(path: &Path, parent: PathBuf) -> Option<Self> {
        if !path.is_absolute() || !jt9::is_executable(path) {
            return None;
        }
        #[cfg(windows)]
        if !path.extension()?.eq_ignore_ascii_case("exe") {
            return None;
        }
        Some(Self {
            executable: path.to_owned(),
            parent,
        })
    }

    pub fn decode(&self, stamp: &str, samples: &[f32]) -> Option<Vec<Raw>> {
        if stamp.len() != 13
            || !stamp.bytes().enumerate().all(|(i, b)| {
                if i == 6 {
                    b == b'_'
                } else {
                    b.is_ascii_digit()
                }
            })
            || !(stamp.ends_with("00") || stamp.ends_with("30"))
            || !(166_800..=180_000).contains(&samples.len())
        {
            return None;
        }
        let dir = self
            .parent
            .join(format!("sfrx-{}-{stamp}", std::process::id()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
        }
        #[cfg(not(unix))]
        fs::create_dir(&dir).ok()?;
        let filename = format!("{stamp}.wav");
        let scratch = Scratch {
            wave: dir.join(&filename),
            dir,
        };
        if !JT9Decoder::write_wav(samples, 180_000, &scratch.wave) {
            return None;
        }
        let output = jt9::run_decoder(
            Command::new(&self.executable).args(["750", "50", &filename]),
            &scratch.dir,
            4.0,
        )?;
        Some(
            output
                .lines()
                .filter_map(|l| parse(l, &stamp[7..]))
                .take(12)
                .collect(),
        )
    }
}

// Accept only the expected decoder record shape. In particular the separate
// verification line and all diagnostics must stay out of Band Activity.
fn parse(line: &str, utc: &str) -> Option<Raw> {
    if line.len() > 256 || !line.is_ascii() || line.chars().any(char::is_control) {
        return None;
    }
    // Fortran format i6.6,i4,f5.1,i5,1x,"~",2x,a. Adjacent negative values
    // can occupy their entire field without leaving a space separator.
    if line.get(..6)? != utc || line.get(20..24)? != " ~  " {
        return None;
    }
    let snr = line[6..10].trim().parse().ok()?;
    let dt = line[10..15].trim().parse().ok()?;
    let freq = line[15..20].trim().parse().ok()?;
    if !(-99..=99).contains(&snr) || !(-10.0..=10.0).contains(&dt) || !(0..=6000).contains(&freq) {
        return None;
    }
    let text = line[24..].trim().to_owned();
    if text.is_empty() || text.contains("$VERIFY$") || text.ends_with(" verified") {
        return None;
    }
    Some(Raw {
        text,
        snr,
        dt,
        freq,
        ap: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_ordinary_records_secrets_wrong_slots_and_diagnostics() {
        let row = parse("123000 -12  0.1  750 ~  CQ K8R AP09", "123000").unwrap();
        assert_eq!(
            (row.snr, row.freq, row.text.as_str()),
            (-12, 750, "CQ K8R AP09")
        );
        for bad in [
            "123000 -12  0.1  750 ~  $VERIFY$ K8R 000000",
            "123000 -12  0.1  750 +  CQ K8R",
            "123015 -12  0.1  750 ~  CQ K8R",
            "123000 -12  NaN  750 ~  CQ K8R",
            "Cannot open file 123000.wav",
        ] {
            assert!(parse(bad, "123000").is_none());
        }
    }
}
