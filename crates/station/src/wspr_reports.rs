//! Public WSPR reports. Network requests run outside the station lock.

use crate::wspr_history::{self as history, Observation, DAY};
use chrono::DateTime;
use qso_common::{Bands, Geo};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashSet, VecDeque},
    io::Read,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};

const WSPR_LIVE: &str = "https://db1.wspr.live/";
const WSPR_NET: &str = "https://wsprnet.org/post/";
const FETCH_LIMIT: usize = 500;
const DISPLAY_LIMIT: usize = 250;
const FETCH_BYTES: u64 = 256 * 1024;
const ACK_BYTES: u64 = 8 * 1024;
const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const UPLOAD_INTERVAL: Duration = Duration::from_millis(200);
const FAILED_UPLOAD_INTERVAL: Duration = Duration::from_secs(2);
const UPLOAD_AGE: i64 = 600;
const UPLOAD_QUEUE: usize = 128;
const DEDUP_LIMIT: usize = 2_048;
const VERSION_HEADER: &str = concat!("QSO-Studio/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Deserialize)]
struct RawReport {
    utc: i64,
    call: String,
    grid: String,
    dbm: i32,
    snr: i32,
    hz: u64,
    code: i32,
}

#[derive(Debug, Serialize)]
struct Report {
    utc: i64,
    call: String,
    grid: String,
    dbm: i32,
    snr: i32,
    hz: u64,
    band: String,
    lat: Option<f64>,
    lon: Option<f64>,
}

struct Fetch {
    generation: u64,
    call: String,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct UploadKey {
    utc: i64,
    dial_hz: u64,
    receiver: String,
    transmitter: String,
}

struct Upload {
    generation: u64,
    key: UploadKey,
    grid: String,
    obs: Observation,
}

#[derive(Default)]
struct State {
    closed: bool,
    request: Option<Fetch>,
    fetch_generation: u64,
    last_request: Option<Instant>,
    busy: bool,
    error: Option<&'static str>,
    rows: Arc<Vec<Report>>,
    uploads: VecDeque<Upload>,
    upload_generation: u64,
    seen: HashSet<UploadKey>,
    uploaded: u64,
    failed: u64,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    version: AtomicU64,
}

impl Shared {
    fn changed(&self) {
        self.version.fetch_add(1, Ordering::Release);
    }
}

pub(crate) struct Reports {
    shared: Arc<Shared>,
    fetch_running: bool,
    upload_running: bool,
}

impl Reports {
    pub(crate) fn new() -> Self {
        Self::start(fetch, upload_spot)
    }

    fn start(
        fetch: impl Fn(&str) -> Result<Vec<Report>, &'static str> + Send + 'static,
        upload: impl Fn(&Upload) -> bool + Send + 'static,
    ) -> Self {
        let shared = Arc::new(Shared::default());
        let fetch_shared = shared.clone();
        let fetch_running = std::thread::Builder::new()
            .name("wspr-reports".into())
            .spawn(move || fetch_loop(&fetch_shared, fetch))
            .is_ok();
        let upload_shared = shared.clone();
        let upload_running = std::thread::Builder::new()
            .name("wspr-upload".into())
            .spawn(move || upload_loop(&upload_shared, upload))
            .is_ok();
        Self {
            shared,
            fetch_running,
            upload_running,
        }
    }

    /// Query only after an explicit operator request, with the transmitted call as the filter.
    pub(crate) fn request(&self, call: &str) -> Result<(), String> {
        if qso_common::paths::simulate() {
            return Err("WSPR report requests are disabled in a dry run".into());
        }
        self.queue_fetch(call)
    }

    fn queue_fetch(&self, call: &str) -> Result<(), String> {
        let call = history::call(call).ok_or("Set a valid station call first")?;
        if !self.fetch_running {
            return Err("Couldn't start the WSPR report worker".into());
        }
        let mut state = self.shared.state.lock().unwrap();
        if state.busy {
            return Err("A WSPR report request is in progress".into());
        }
        let now = Instant::now();
        if state
            .last_request
            .is_some_and(|last| now.duration_since(last) < REFRESH_INTERVAL)
        {
            return Err("Wait one minute between WSPR report requests".into());
        }
        state.last_request = Some(now);
        state.error = None;
        state.busy = true;
        state.request = Some(Fetch {
            generation: state.fetch_generation,
            call,
        });
        self.shared.changed();
        self.shared.wake.notify_all();
        Ok(())
    }

    /// Caller must check the user's current opt-in, privacy mode, and decode provenance.
    pub(crate) fn upload(&self, call: &str, grid: &str, obs: Observation) -> Result<(), String> {
        if qso_common::paths::simulate() {
            return Err("WSPR spot uploads are disabled in a dry run".into());
        }
        self.queue_upload(call, grid, obs, qso_common::now() as i64)
    }

    fn queue_upload(
        &self,
        call: &str,
        grid: &str,
        obs: Observation,
        now: i64,
    ) -> Result<(), String> {
        let receiver =
            history::call(call).ok_or("Set a valid station call before uploading WSPR spots")?;
        let grid =
            history::grid(grid).ok_or("Set a valid station grid before uploading WSPR spots")?;
        let obs = history::observation(obs)
            .filter(|obs| {
                (now - UPLOAD_AGE..=now - 100).contains(&obs.utc)
                    && (1_399.0..=1_601.0).contains(&(obs.hz - obs.dial_hz as f64))
                    && (-4..=4).contains(&obs.drift)
                    && (!obs.grid.is_empty() || obs.call.contains('/'))
                    && !qso_common::Calls::same(&obs.call, &receiver)
            })
            .ok_or("Invalid WSPR reception spot")?;
        if !self.upload_running {
            return Err("Couldn't start the WSPR spot uploader".into());
        }
        let key = UploadKey {
            utc: obs.utc,
            dial_hz: obs.dial_hz,
            receiver,
            transmitter: obs.call.clone(),
        };
        let mut state = self.shared.state.lock().unwrap();
        if state.seen.contains(&key) {
            return Ok(());
        }
        // Opportunistic expiry keeps the hot path constant time within a receive batch.
        if state.seen.len() >= DEDUP_LIMIT {
            state.seen.retain(|item| item.utc >= now - UPLOAD_AGE);
        }
        if state.uploads.len() >= UPLOAD_QUEUE || state.seen.len() >= DEDUP_LIMIT {
            state.failed += 1;
            self.shared.changed();
            return Err("WSPR upload queue is full".into());
        }
        let generation = state.upload_generation;
        state.seen.insert(key.clone());
        state.uploads.push_back(Upload {
            generation,
            key,
            grid,
            obs,
        });
        self.shared.wake.notify_all();
        Ok(())
    }

    pub(crate) fn clear(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.fetch_generation += 1;
        state.request = None;
        state.busy = false;
        state.error = None;
        state.rows = Arc::default();
        Self::invalidate_uploads(&mut state);
        state.uploaded = 0;
        state.failed = 0;
        self.shared.changed();
    }

    pub(crate) fn cancel_uploads(&self) {
        let mut state = self.shared.state.lock().unwrap();
        Self::invalidate_uploads(&mut state);
    }

    fn invalidate_uploads(state: &mut State) {
        state.upload_generation += 1;
        for item in state.uploads.drain(..) {
            state.seen.remove(&item.key);
        }
    }

    pub(crate) fn snapshot(&self) -> Value {
        let (rows, busy, error, uploaded, failed) = {
            let state = self.shared.state.lock().unwrap();
            (
                state.rows.clone(),
                state.busy,
                state.error,
                state.uploaded,
                state.failed,
            )
        };
        let now = qso_common::now() as i64;
        let rows: Vec<_> = rows
            .iter()
            .filter(|row| row.utc > now - DAY && row.utc <= now)
            .collect();
        json!({ "busy": busy, "error": error, "rows": rows, "uploaded": uploaded, "failed": failed })
    }

    pub(crate) fn version(&self) -> u64 {
        self.shared.version.load(Ordering::Acquire)
    }
}

impl Drop for Reports {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().closed = true;
        self.shared.wake.notify_all();
    }
}

fn fetch_loop(shared: &Shared, fetch: impl Fn(&str) -> Result<Vec<Report>, &'static str>) {
    loop {
        let item = {
            let state = shared.state.lock().unwrap();
            let mut state = shared
                .wake
                .wait_while(state, |state| !state.closed && state.request.is_none())
                .unwrap();
            if state.closed {
                return;
            }
            state.request.take().unwrap()
        };
        let result = fetch(&item.call);
        let mut state = shared.state.lock().unwrap();
        if state.fetch_generation == item.generation {
            state.busy = false;
            match result {
                Ok(rows) => state.rows = Arc::new(rows),
                Err(error) => state.error = Some(error),
            }
            shared.changed();
        }
    }
}

fn upload_loop(shared: &Shared, send: impl Fn(&Upload) -> bool) {
    let mut next_upload = Instant::now();
    loop {
        let item = {
            let state = shared.state.lock().unwrap();
            let mut state = shared
                .wake
                .wait_while(state, |state| !state.closed && state.uploads.is_empty())
                .unwrap();
            while !state.closed && !state.uploads.is_empty() {
                let wait = next_upload.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    break;
                }
                (state, _) = shared.wake.wait_timeout(state, wait).unwrap();
            }
            if state.closed {
                return;
            }
            state.uploads.pop_front()
        };
        let Some(item) = item else { continue };
        let fresh = item.obs.utc >= qso_common::now() as i64 - UPLOAD_AGE;
        let accepted = fresh && send(&item);
        next_upload = Instant::now()
            + if accepted {
                UPLOAD_INTERVAL
            } else {
                FAILED_UPLOAD_INTERVAL
            };
        let mut state = shared.state.lock().unwrap();
        if state.upload_generation == item.generation {
            if accepted {
                state.uploaded += 1;
            } else {
                state.failed += 1;
            }
            shared.changed();
        }
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(8))
        .redirects(0)
        .user_agent(VERSION_HEADER)
        .build()
}

fn body(response: ureq::Response, limit: u64) -> Result<Vec<u8>, ()> {
    if !(200..300).contains(&response.status()) {
        return Err(());
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() as u64 > limit {
        return Err(());
    }
    Ok(bytes)
}

fn query(call: &str) -> Option<String> {
    let call = history::call(call)?;
    // Calls are limited to ASCII letters, digits and slash before entering the SQL literal.
    // ClickHouse quotes 64-bit integers in JSON, so project both integer fields as UInt32.
    Some(format!(
        "SELECT toUnixTimestamp(time) AS utc, rx_sign AS call, rx_loc AS grid, power AS dbm, \
         snr, toUInt32(frequency) AS hz, code FROM wspr.rx WHERE time > now() - INTERVAL 24 HOUR \
         AND time <= now() AND tx_sign = '{call}' AND code = 1 AND frequency <= 1300000000 \
         ORDER BY time DESC, id DESC LIMIT {FETCH_LIMIT} FORMAT JSON"
    ))
}

fn fetch(call: &str) -> Result<Vec<Report>, &'static str> {
    let query = query(call).ok_or("Invalid WSPR station call")?;
    let response = agent()
        .get(WSPR_LIVE)
        .query("query", &query)
        .set("Accept", "application/json")
        .call()
        .map_err(|_| "Could not contact WSPR.live")?;
    let bytes = body(response, FETCH_BYTES).map_err(|_| "Could not read the WSPR.live response")?;
    parse(&bytes, qso_common::now() as i64)
}

fn parse(bytes: &[u8], now: i64) -> Result<Vec<Report>, &'static str> {
    #[derive(Deserialize)]
    struct Reply {
        data: Vec<Value>,
    }
    let reply: Reply = serde_json::from_slice(bytes).map_err(|_| "Invalid WSPR.live response")?;
    if reply.data.len() > FETCH_LIMIT {
        return Err("Too many reports in the WSPR.live response");
    }
    let mut rows: Vec<_> = reply
        .data
        .into_iter()
        .filter_map(|value| serde_json::from_value::<RawReport>(value).ok())
        .filter_map(|row| {
            if row.utc <= now - DAY
                || row.utc > now
                || row.code != 1
                || !history::valid_frequency(row.hz as f64)
                || !history::valid_power(row.dbm)
                || !(-60..=60).contains(&row.snr)
            {
                return None;
            }
            let call = history::call(&row.call)?;
            let grid = history::grid(&row.grid)?;
            let point = Geo::coordinate(&grid);
            Some(Report {
                utc: row.utc,
                call,
                grid,
                dbm: row.dbm,
                snr: row.snr,
                hz: row.hz,
                band: Bands::name(row.hz),
                lat: point.map(|c| c.lat),
                lon: point.map(|c| c.lon),
            })
        })
        .collect();
    rows.sort_by_key(|row| (std::cmp::Reverse(row.utc), std::cmp::Reverse(row.snr)));
    let mut seen = HashSet::new();
    rows.retain(|row| seen.insert((row.utc, row.call.clone(), row.band.clone())));
    rows.truncate(DISPLAY_LIMIT);
    Ok(rows)
}

fn upload_fields(item: &Upload) -> Option<Vec<(&'static str, String)>> {
    let obs = &item.obs;
    let utc = DateTime::from_timestamp(obs.utc, 0)?;
    Some(vec![
        ("function", "wspr".into()),
        ("mode", "2".into()),
        ("date", utc.format("%y%m%d").to_string()),
        ("time", utc.format("%H%M").to_string()),
        ("rcall", item.key.receiver.clone()),
        ("rgrid", item.grid.clone()),
        // WSPRnet wants the center of the receive passband, not the USB dial.
        ("rqrg", format!("{:.6}", (obs.dial_hz + 1_500) as f64 / 1e6)),
        ("tcall", obs.call.clone()),
        ("tgrid", obs.grid.clone()),
        ("tqrg", format!("{:.6}", obs.hz / 1e6)),
        ("sig", obs.snr.to_string()),
        ("drift", obs.drift.to_string()),
        ("dt", format!("{:.1}", obs.dt)),
        ("dbm", obs.dbm.to_string()),
        ("version", VERSION_HEADER.into()),
    ])
}

fn acknowledged(bytes: &[u8]) -> bool {
    let Ok(reply) = std::str::from_utf8(bytes) else {
        return false;
    };
    reply.lines().any(|line| {
        let line = line.trim();
        line.starts_with("1 spot(s) added") || line.starts_with("1 out of 1 spot(s) added")
    })
}

fn upload_spot(item: &Upload) -> bool {
    let Some(fields) = upload_fields(item) else {
        return false;
    };
    let form: Vec<_> = fields
        .iter()
        .map(|(key, value)| (*key, value.as_str()))
        .collect();
    agent()
        .post(WSPR_NET)
        .send_form(&form)
        .ok()
        .and_then(|response| body(response, ACK_BYTES).ok())
        .is_some_and(|bytes| acknowledged(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const NOW: i64 = 1_750_000_080;

    fn spot(utc: i64, call: &str) -> Observation {
        Observation {
            utc,
            call: call.into(),
            grid: "FN42".into(),
            dbm: 37,
            snr: -20,
            dt: 0.3,
            hz: 14_097_105.0,
            drift: 1,
            band: String::new(),
            dial_hz: 14_095_600,
        }
    }

    #[test]
    fn query_validates_call_and_requests_only_recent_wspr() {
        assert!(query("K1ABC' OR 1=1").is_none());
        assert!(query("K1ABC//P").is_none());
        let sql = query(" k1abc/p ").unwrap();
        assert!(sql.contains("tx_sign = 'K1ABC/P'"));
        assert!(sql.contains("INTERVAL 24 HOUR"));
        assert!(sql.contains("code = 1"));
        assert!(sql.contains("LIMIT 500"));
    }

    #[test]
    fn public_report_parser_deduplicates_and_rejects_malformed_rows() {
        let raw = |utc, call, grid, snr, code| {
            json!({
                "utc": utc, "call": call, "grid": grid, "dbm": 37, "snr": snr, "hz": 14097105, "code": code
            })
        };
        let valid = NOW - 120;
        let body = serde_json::to_vec(&json!({ "data": [
            raw(valid, "w1abc", "fn42cc", -30, 1),
            raw(valid, "w1abc", "fn42cc", -20, 1),
            raw(NOW - DAY, "W1ABD", "FN43", -15, 1),
            raw(NOW + 1, "W1ABE", "FN43", -15, 1),
            raw(valid, "W1ABF", "FN43", -15, 3),
            raw(valid, "W1ABG", "<unsafe>", -15, 1),
            raw(valid, "<script>", "FN43", -15, 1),
            json!({"unexpected": true}),
        ]}))
        .unwrap();
        let rows = parse(&body, NOW).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].call, "W1ABC");
        assert_eq!(rows[0].grid, "FN42CC");
        assert_eq!(rows[0].band, "20m");
        assert_eq!(rows[0].snr, -20);
        assert!(rows[0].lat.is_some());
        assert!(parse(b"<html>Unavailable</html>", NOW).is_err());
    }

    #[test]
    fn upload_serializes_wsprnet_spot_and_requires_success_ack() {
        let obs = spot(1_735_689_600, "W1ABC");
        let key = UploadKey {
            dial_hz: obs.dial_hz,
            utc: obs.utc,
            receiver: "K1ABC/P".into(),
            transmitter: obs.call.clone(),
        };
        let fields: std::collections::HashMap<_, _> = upload_fields(&Upload {
            generation: 0,
            key,
            grid: "EM00AA".into(),
            obs,
        })
        .unwrap()
        .into_iter()
        .collect();
        assert_eq!(fields["function"], "wspr");
        assert_eq!(fields["mode"], "2");
        assert_eq!(fields["date"], "250101");
        assert_eq!(fields["time"], "0000");
        assert_eq!(fields["rcall"], "K1ABC/P");
        assert_eq!(fields["rgrid"], "EM00AA");
        assert_eq!(fields["rqrg"], "14.097100");
        assert_eq!(fields["tqrg"], "14.097105");
        assert_eq!(fields["dbm"], "37");
        assert!(acknowledged(
            b"1 out of 1 spot(s) added<br>\nProcessing took 50 milliseconds."
        ));
        assert!(acknowledged(b"1 spot(s) added"));
        assert!(!acknowledged(b"0 out of 1 spot(s) added"));
        assert!(!acknowledged(b"HTTP error page"));
    }

    #[test]
    fn privacy_clear_discards_fetched_results_and_queued_uploads() {
        let (in_fetch, fetch_started) = mpsc::channel();
        let (finish_fetch, exit_fetch) = mpsc::channel();
        let (in_upload, upload_started) = mpsc::channel();
        let (finish_upload, exit_upload) = mpsc::channel();
        let wait = Duration::from_secs(2);
        let now = qso_common::now() as i64;
        let utc = ((now - 120) / 120) * 120;
        let reports = Reports::start(
            move |_| {
                in_fetch.send(()).unwrap();
                exit_fetch.recv_timeout(wait).unwrap();
                Ok(vec![Report {
                    utc,
                    call: "W1ABC".into(),
                    grid: "FN42".into(),
                    dbm: 37,
                    snr: -20,
                    hz: 14_097_105,
                    band: "20m".into(),
                    lat: None,
                    lon: None,
                }])
            },
            move |item| {
                in_upload.send(item.obs.call.clone()).unwrap();
                exit_upload.recv_timeout(wait).unwrap();
                true
            },
        );
        reports.queue_fetch("K1ABC").unwrap();
        fetch_started.recv_timeout(wait).unwrap();
        assert_eq!(reports.snapshot()["busy"], true);
        assert!(reports.queue_fetch("K1ABC").is_err());
        assert!(reports
            .queue_upload("K1ABC", "invalid", spot(utc, "W1ABC"), now)
            .is_err());
        assert!(reports
            .queue_upload("K1ABC", "FN43", spot(utc, "K1ABC/P"), now)
            .is_err());
        reports
            .queue_upload("K1ABC", "FN43", spot(utc, "W1ABC"), now)
            .unwrap();
        assert_eq!(upload_started.recv_timeout(wait).unwrap(), "W1ABC");
        reports
            .queue_upload("K1ABC", "FN43", spot(utc, "W1ABC"), now)
            .unwrap();
        reports
            .queue_upload("K1ABC", "FN43", spot(utc, "W1ABD"), now)
            .unwrap();
        {
            let state = reports.shared.state.lock().unwrap();
            assert_eq!(state.uploads.len(), 1);
        }
        reports.cancel_uploads();
        {
            let state = reports.shared.state.lock().unwrap();
            assert!(state.uploads.is_empty());
            assert!(state.busy);
        }
        reports
            .queue_upload("K1ABC", "FN43", spot(utc, "W1ABD"), now)
            .unwrap();
        let version = reports.version();
        reports.clear();
        assert!(reports.version() > version);
        let version = reports.version();
        finish_fetch.send(()).unwrap();
        finish_upload.send(()).unwrap();
        assert!(matches!(
            upload_started.recv_timeout(Duration::from_millis(300)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(reports.queue_fetch("K1ABC").is_err());
        let state = reports.shared.state.lock().unwrap();
        assert!(state.uploads.is_empty());
        assert!(state.rows.is_empty());
        assert_eq!(state.uploaded, 0);
        assert!(!state.busy);
        assert_eq!(reports.version(), version);
    }
}
