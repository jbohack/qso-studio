//! JTDX Contest Edition file decoder. Only the operator's local environment
//! can specify the executable. Never accept a command or path over the web API.
use crate::jt9::{is_executable, run_decoder};
use crate::{FtxMode, JT9Decoder, Raw};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, OnceLock};

pub struct JtdxDecoder {
    dir: PathBuf,
    exe: PathBuf,
    busy: Mutex<()>,
}

impl JtdxDecoder {
    pub fn executable() -> Option<&'static PathBuf> {
        static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
        EXE.get_or_init(|| {
            let path = PathBuf::from(std::env::var_os("QSO_STUDIO_JTDX")?);
            (path.is_absolute() && is_executable(&path)).then_some(path)
        })
        .as_ref()
    }

    pub fn new() -> Option<Self> {
        Some(Self {
            exe: Self::executable()?.clone(),
            dir: JT9Decoder::work_dir("jtdx"),
            busy: Mutex::new(()),
        })
    }

    /// One cold file per period, without operator or contact hints. A busy
    /// decoder never queues audio. The station restricts FT2 to native replies.
    pub fn try_decode(
        &self,
        samples: &[f32],
        mode: FtxMode,
        depth: i32,
        timeout: f64,
    ) -> Option<Vec<Raw>> {
        let _guard = self.busy.try_lock().ok()?;
        let full = (mode.period() * 12_000.0) as usize;
        if samples.len() > full
            || !JT9Decoder::write_wav(samples, full, &self.dir.join("000000.wav"))
        {
            return None;
        }
        let mut cmd = Command::new(&self.exe);
        for (key, _) in std::env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("JTDX_")
            {
                cmd.env_remove(key);
            }
        }
        cmd.env("JTDX_STOPHINT", "1");
        let flag = match mode {
            FtxMode::Ft8 => "-8",
            FtxMode::Ft4 => "-4",
            FtxMode::Ft2 => "-2",
        };
        cmd.args([flag, "-d", &depth.clamp(1, 3).to_string(), "-j", "8"])
            .args([
                "-L",
                "100",
                "-H",
                "3100",
                "-a",
                ".",
                "-t",
                ".",
                "-r",
                ".",
                "000000.wav",
            ]);
        parse(&run_decoder(&mut cmd, &self.dir, timeout)?, mode)
    }
}

fn parse(output: &str, mode: FtxMode) -> Option<Vec<Raw>> {
    let marker = match mode {
        FtxMode::Ft8 => "~",
        FtxMode::Ft4 => ":",
        FtxMode::Ft2 => ";",
    };
    let mut rows = Vec::new();
    let mut finished = false;
    for line in output.lines().map(str::trim) {
        if line.starts_with("<DecodeFinished>") {
            if finished {
                return None;
            }
            finished = true;
            continue;
        }
        if line.starts_with("<BackgroundFinished>") {
            return None;
        }
        let mut fields = line.split_ascii_whitespace();
        let Some(utc) = fields.next() else { continue };
        if !utc.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if utc != "000000" || finished {
            return None;
        }
        let snr = fields.next()?.parse().ok()?;
        let dt: f64 = fields.next()?.parse().ok()?;
        let freq = fields.next()?.parse().ok()?;
        if fields.next()? != marker || !dt.is_finite() {
            return None;
        }
        // JTDX CE appends quality and AP flags to a 26-column message.
        // Exclude annotated rows from automatic operation, including flags
        // inside the field. Never turn a doubtful decode into an unaided one.
        let body = line.split_once(&format!(" {marker} "))?.1.trim();
        if !body.is_ascii() || body.is_empty() {
            return None;
        }
        let (message, flags) = body.split_at(body.len().min(26));
        if !flags.trim().is_empty()
            || !(100..=3100).contains(&freq)
            || message.split_ascii_whitespace().any(|s| {
                s.starts_with(['a', 'q']) || s.chars().all(|c| matches!(c, '?' | '!' | '*'))
            })
        {
            continue;
        }
        rows.push(Raw {
            text: message
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            freq,
            dt,
            snr,
            ap: 0,
        });
    }
    finished.then_some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_one_complete_period_and_expected_mode() {
        let done = "<DecodeFinished> 1 1 <rxs> 0.20";
        let line = "000000 -15  0.1 1234 ~ CQ KD0TST DM79";
        let ft8 = FtxMode::Ft8;
        let data = format!("{line}\n{done}");
        assert_eq!(parse(&data, ft8).unwrap()[0].text, "CQ KD0TST DM79");
        for bad in [
            line.into(),
            format!("{done}\n{data}"),
            format!("{data}\n{line}"),
            format!("{data}\n<BackgroundFinished>"),
            data.replace("000000", "000015"),
            data.replace("0.1", "NaN"),
            data.replace("1234", "x"),
        ] {
            assert_eq!(parse(&bad, ft8), None);
        }
        assert_eq!(parse(&data, FtxMode::Ft4), None);
        for (mode, mark) in [(FtxMode::Ft4, ":"), (FtxMode::Ft2, ";")] {
            assert_eq!(parse(&data.replace('~', mark), mode).unwrap().len(), 1);
        }
        assert_eq!(parse(done, ft8), Some(vec![]));
        for suffix in [" a2", " ?", "              q1", "              *"] {
            assert_eq!(parse(&format!("{line}{suffix}\n{done}"), ft8), Some(vec![]));
        }
    }
}
