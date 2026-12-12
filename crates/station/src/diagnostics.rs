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
    Export(SyncSender<Vec<u8>>),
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
                        Request::Export(reply) => {
                            // Build from typed events, never copy disk contents into the report.
                            let report = serde_json::json!({
                                "schema": 1,
                                "version": env!("CARGO_PKG_VERSION"),
                                "platform": std::env::consts::OS,
                                "history_persisted": saved,
                                "events": events,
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
