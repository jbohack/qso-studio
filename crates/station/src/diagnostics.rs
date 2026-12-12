use qso_common::FtxMode;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender};
use std::time::Duration;

const HISTORY: usize = 128;
const MAX_FILE: u64 = 8 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DiagnosticEvent {
    StationStarted,
    AudioInterrupted,
    AudioRecovered,
    RadioInterrupted,
    RadioConnected,
    DecoderFallback,
    HighSwrStop,
}

enum Request {
    Record(DiagnosticEvent),
    Decode(FtxMode, u64, bool),
    Skipped(FtxMode),
    Export(SyncSender<Vec<u8>>),
}

// Session counters stay in memory. Never pass messages, calls or frequencies
// through this channel, and don't rewrite the event file for each period.
#[derive(Default, Serialize)]
struct DecodeStats {
    periods: u64,
    jt9_fallbacks: u64,
    skipped_periods: u64,
    last_ms: u64,
    max_ms: u64,
}

#[derive(Default, Serialize)]
struct DecoderSession {
    ft8: DecodeStats,
    ft4: DecodeStats,
    ft2: DecodeStats,
}

impl DecoderSession {
    fn stats(&mut self, mode: FtxMode) -> &mut DecodeStats {
        match mode {
            FtxMode::Ft8 => &mut self.ft8,
            FtxMode::Ft4 => &mut self.ft4,
            FtxMode::Ft2 => &mut self.ft2,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Diagnostics(SyncSender<Request>);

impl Diagnostics {
    pub(crate) fn start(dir: PathBuf) -> Self {
        let (tx, rx) = mpsc::sync_channel(32);
        // A failure to start diagnostics must not prevent the station from running.
        let _ = std::thread::Builder::new()
            .name("diagnostics".into())
            .spawn(move || {
                let path = dir.join("diagnostics-v1.json");
                let mut events = load(&path);
                let mut decoder = DecoderSession::default();
                let mut saved = true;
                while let Ok(request) = rx.recv() {
                    match request {
                        Request::Record(event) => {
                            if events.len() == HISTORY {
                                events.pop_front();
                            }
                            events.push_back(event);
                            saved = save(&path, &events);
                        }
                        Request::Decode(mode, ms, fallback) => {
                            let stats = decoder.stats(mode);
                            stats.periods += 1;
                            stats.jt9_fallbacks += u64::from(fallback);
                            stats.last_ms = ms;
                            stats.max_ms = stats.max_ms.max(ms);
                        }
                        Request::Skipped(mode) => decoder.stats(mode).skipped_periods += 1,
                        Request::Export(reply) => {
                            // Build from typed events, never copy disk contents into the report.
                            let report = serde_json::json!({
                                "schema": 1,
                                "version": env!("CARGO_PKG_VERSION"),
                                "platform": std::env::consts::OS,
                                "history_persisted": saved,
                                "events": events,
                                "decoder_session": decoder,
                            });
                            if let Ok(body) = serde_json::to_vec_pretty(&report) {
                                let _ = reply.try_send(body);
                            }
                        }
                    }
                }
            });
        Self(tx)
    }

    pub(crate) fn record(&self, event: DiagnosticEvent) {
        // Callers may hold the station lock. Drop events on saturation.
        let _ = self.0.try_send(Request::Record(event));
    }

    pub(crate) fn export(&self) -> Option<Vec<u8>> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.0.try_send(Request::Export(tx)).ok()?;
        rx.recv_timeout(Duration::from_secs(1)).ok()
    }

    pub(crate) fn decoded(&self, mode: FtxMode, ms: u64, fallback: bool) {
        let _ = self.0.try_send(Request::Decode(mode, ms, fallback));
    }

    pub(crate) fn skipped(&self, mode: FtxMode) {
        let _ = self.0.try_send(Request::Skipped(mode));
    }
}

fn load(path: &Path) -> VecDeque<DiagnosticEvent> {
    let Ok(file) = File::open(path) else {
        return VecDeque::new();
    };
    let mut data = Vec::new();
    if file.take(MAX_FILE + 1).read_to_end(&mut data).is_err() || data.len() as u64 > MAX_FILE {
        return VecDeque::new();
    }
    let mut events: VecDeque<DiagnosticEvent> = serde_json::from_slice(&data).unwrap_or_default();
    events.drain(..events.len().saturating_sub(HISTORY));
    events
}

fn save(path: &Path, events: &VecDeque<DiagnosticEvent>) -> bool {
    let tmp = path.with_extension("tmp");
    serde_json::to_vec(events)
        .is_ok_and(|data| fs::write(&tmp, data).is_ok() && fs::rename(&tmp, path).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_timings_count_consecutive_fallbacks_without_saving_station_data() {
        let dir = std::env::temp_dir().join(format!("qso-timing-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let diagnostics = Diagnostics::start(dir.clone());
        diagnostics.decoded(FtxMode::Ft8, 1103, true);
        diagnostics.decoded(FtxMode::Ft8, 1101, true);
        diagnostics.decoded(FtxMode::Ft4, 491, false);
        diagnostics.skipped(FtxMode::Ft4);
        let report: serde_json::Value = serde_json::from_slice(&diagnostics.export().unwrap()).unwrap();
        assert_eq!(report["decoder_session"]["ft8"], serde_json::json!({
            "periods": 2, "jt9_fallbacks": 2, "skipped_periods": 0, "last_ms": 1101, "max_ms": 1103
        }));
        assert_eq!(report["decoder_session"]["ft4"], serde_json::json!({
            "periods": 1, "jt9_fallbacks": 0, "skipped_periods": 1, "last_ms": 491, "max_ms": 491
        }));
        assert!(fs::read_dir(&dir).unwrap().next().is_none());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn persists_bounded_allowlisted_history_and_ignores_foreign_data() {
        let dir = std::env::temp_dir().join(format!("qso-diagnostics-test-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("diagnostics-v1.json");
        fs::write(
            &path,
            br#"["station_started", "private call, token, or path"]"#,
        )
        .unwrap();
        let diagnostics = Diagnostics::start(dir.clone());
        diagnostics.record(DiagnosticEvent::AudioInterrupted);
        let report = diagnostics.export().unwrap();
        let report: serde_json::Value = serde_json::from_slice(&report).unwrap();
        assert_eq!(report["events"], serde_json::json!(["audio_interrupted"]));
        assert_eq!(report["history_persisted"], true);
        assert_eq!(load(&path), [DiagnosticEvent::AudioInterrupted]);

        let events = VecDeque::from(vec![DiagnosticEvent::StationStarted; HISTORY + 10]);
        assert!(save(&path, &events));
        let restarted = Diagnostics::start(dir.clone());
        restarted.record(DiagnosticEvent::AudioRecovered);
        let report: serde_json::Value =
            serde_json::from_slice(&restarted.export().unwrap()).unwrap();
        let events = report["events"].as_array().unwrap();
        assert_eq!(events.len(), HISTORY);
        assert_eq!(events.last().unwrap(), "audio_recovered");
        assert_eq!(load(&path).len(), HISTORY);

        fs::write(&path, vec![b' '; MAX_FILE as usize + 1]).unwrap();
        assert!(load(&path).is_empty());
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
