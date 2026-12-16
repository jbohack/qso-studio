//! A station-local LoTW receipt query. The manual and scheduled workers call this without
//! holding the station mutex. Do not log requests, transport errors or response bodies:
//! the LoTW protocol puts credentials in the query string.
use chrono::{NaiveDate, Utc};
use qso_data::confirmations::{Report, MAX_IMPORT_BYTES};
use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const ENDPOINT: &str = "https://lotw.arrl.org/lotwuser/lotwreport.adi";
const COOLDOWN: Duration = Duration::from_secs(60);
/// LoTW answers at once, then streams the report while it queries; a full history with QSL
/// details takes a minute or more. This bounds the whole request, the body included.
/// TIMED_OUT names this limit, and app.js waits a little longer for award actions.
const DOWNLOAD_LIMIT: Duration = Duration::from_secs(300);
const _: () = assert!(DOWNLOAD_LIMIT.as_secs() == 300, "update TIMED_OUT and app.js");
const TIMED_OUT: &str = "LoTW took more than 5 minutes to send the report. Choose a more recent starting date. Prior evidence was kept.";

fn timed_out(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock)
}
static NEXT: Mutex<Option<Instant>> = Mutex::new(None);

fn validate(login: &str, password: &str, since: &str, today: NaiveDate) -> Result<(), &'static str> {
    if login.trim().is_empty()
        || login.len() > 128
        || password.is_empty()
        || password.len() > 512
        || login.chars().chain(password.chars()).any(char::is_control)
    {
        return Err("Enter your LoTW login and password.");
    }
    if since.len() != 10 || !since.is_ascii() || !NaiveDate::parse_from_str(since, "%Y-%m-%d").is_ok_and(|d| d <= today) {
        return Err("Choose a valid starting date no later than today (UTC).");
    }
    Ok(())
}

fn read_body(status: u16, reader: impl Read) -> Result<Vec<u8>, &'static str> {
    match status {
        200 => {}
        401 | 403 => return Err("LoTW rejected this login. Check your account details."),
        300..=399 => return Err("LoTW redirected the request. Sign in on the LoTW website and try again later."),
        429 => return Err(PAUSED),
        500..=599 => return Err(UNAVAILABLE),
        _ => return Err(NO_REPORT),
    }
    let mut body = Vec::new();
    reader.take(MAX_IMPORT_BYTES as u64 + 1).read_to_end(&mut body)
        .map_err(|error| if timed_out(&error) { TIMED_OUT } else { INTERRUPTED })?;
    if body.len() > MAX_IMPORT_BYTES {
        return Err("LoTW download exceeds 32 MiB. Choose a more recent starting date.");
    }
    // HTML login errors sometimes arrive with a 200 status.
    if body.is_empty() {
        return Err(EMPTY);
    }
    // Only the start, and only without an ADIF header: a QSO field may say "<html".
    let has_header = body.windows(5).any(|s| s.eq_ignore_ascii_case(b"<eoh>"));
    if !has_header && body[..body.len().min(1024)].windows(5).any(|s| s.eq_ignore_ascii_case(b"<html")) {
        return Err("LoTW returned no ADIF report. Check your login and try again later.");
    }
    Ok(body)
}

fn read_report(status: u16, reader: impl Read) -> Result<Report, &'static str> {
    Report::parse(&read_body(status, reader)?, true)
}

/// How many records a LoTW report holds, for one call sign and any mode.
pub(crate) struct QsoReport {
    pub count: usize,
}

/// With `unconfirmed`, only QSOs LoTW hasn't confirmed. Received since a time and confirmed
/// means confirmed since then too, so that count has it already.
fn read_qsos(status: u16, reader: impl Read, unconfirmed: bool) -> Result<QsoReport, &'static str> {
    let body = read_body(status, reader)?;
    let mut count = 0;
    let header = qso_common::adif::strict_report(&body, qso_data::confirmations::MAX_REPORT_RECORDS, |_, record| {
        if !(unconfirmed && record.get("qsl_rcvd").is_some_and(|v| v.trim().eq_ignore_ascii_case("Y"))) {
            count += 1;
        }
    })?;
    if !header.get("programid").is_some_and(|p| p.trim().eq_ignore_ascii_case("LoTW")) {
        return Err("The response is missing the LoTW report identity.");
    }
    Ok(QsoReport { count })
}

/// All windows and the scheduler share one cooldown. Never retry within a request.
fn paced<T>(run: impl FnOnce() -> Result<T, &'static str>) -> Result<T, &'static str> {
    // A download that panicked leaves the lock poisoned, not busy: later ones must still run.
    let mut next = match NEXT.try_lock() {
        Ok(next) => next,
        Err(std::sync::TryLockError::Poisoned(next)) => next.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Err(BUSY),
    };
    if next.is_some_and(|at| at > Instant::now()) {
        return Err(COOLING);
    }
    *next = Some(Instant::now() + COOLDOWN);
    let result = run();
    // Downloads can last minutes: keep the cooldown between the end of one and the start of the next.
    *next = Some(Instant::now() + COOLDOWN);
    result
}

pub(crate) const BUSY: &str = "A LoTW download is already in progress.";
pub(crate) const COOLING: &str = "Wait a minute between LoTW downloads.";
const PAUSED: &str = "LoTW requested a pause. Try again later.";
const UNAVAILABLE: &str = "The LoTW service is unavailable. Try again later or import a saved report.";
const NO_REPORT: &str = "LoTW did not supply a report. Try again later.";
const INTERRUPTED: &str = "LoTW download interrupted. Prior evidence was kept.";
const EMPTY: &str = "LoTW returned an empty response. Retry or import a saved report.";
const NO_DNS: &str = "Cannot find the LoTW server. Check your Internet connection or DNS settings.";
const NO_CONNECTION: &str = "Could not connect to LoTW. Check your connection and try again later.";
const NO_TLS: &str = "Could not complete the secure LoTW connection. Retry or import a local report.";

/// An error that may clear by itself within minutes: LoTW or the network, not the login,
/// the call sign or the size of the report.
pub(crate) fn transient(error: &str) -> bool {
    [BUSY, COOLING, PAUSED, UNAVAILABLE, NO_REPORT, INTERRUPTED, EMPTY, NO_DNS, NO_CONNECTION, NO_TLS].contains(&error)
}

pub(crate) fn fetch(login: &str, password: &str, since: &str) -> Result<Report, &'static str> {
    if crate::files::simulate() {
        return Err("LoTW download is disabled in a dry run.");
    }
    validate(login, password, since, Utc::now().date_naive())?;
    paced(|| {
        let query = [("qso_qsl", "yes"), ("qso_withown", "yes"), ("qso_qsldetail", "yes"), ("qso_mydetail", "yes"), ("qso_qslsince", since)];
        request(login, password, &query, read_report)
    })
}

/// Which LoTW records to count: QSOs LoTW received, or confirmations it made, since a time.
#[derive(Clone, Copy)]
pub(crate) enum Since<'a> {
    Received(&'a str),
    Confirmed(&'a str),
}

/// How many records LoTW has for `own_call`, all modes. A time is "YYYY-MM-DD" or
/// "YYYY-MM-DD HH:MM:SS" (UTC).
pub(crate) fn fetch_qsos(login: &str, password: &str, own_call: &str, since: Since) -> Result<QsoReport, &'static str> {
    if crate::files::simulate() {
        return Err("LoTW download is disabled in a dry run.");
    }
    let (qsl, field, at, unconfirmed) = match since {
        Since::Received(at) => ("no", "qso_qsorxsince", at, true),
        Since::Confirmed(at) => ("yes", "qso_qslsince", at, false),
    };
    validate(login, password, at.get(..10).unwrap_or(""), Utc::now().date_naive())?;
    validate_count(at, own_call)?;
    paced(|| {
        let query = [("qso_qsl", qsl), ("qso_owncall", own_call), (field, at)];
        request(login, password, &query, |status, reader| read_qsos(status, reader, unconfirmed))
    })
}

/// The time format and call sign of a count query; `validate` checks the date and login.
fn validate_count(at: &str, own_call: &str) -> Result<(), &'static str> {
    if at.len() != 10 && chrono::NaiveDateTime::parse_from_str(at, "%Y-%m-%d %H:%M:%S").is_err() {
        return Err("Choose a valid starting date no later than today (UTC).");
    }
    if !qso_common::Calls::is_callsign(own_call) || own_call.split('/').any(str::is_empty) {
        return Err("Set the station call sign first.");
    }
    Ok(())
}

fn request<T>(login: &str, password: &str, query: &[(&str, &str)], read: impl FnOnce(u16, Box<dyn Read + Send + Sync>) -> Result<T, &'static str>) -> Result<T, &'static str> {
    let agent = ureq::AgentBuilder::new()
        .https_only(true)
        .redirects(0)
        .timeout_connect(Duration::from_secs(5))
        .timeout(DOWNLOAD_LIMIT)
        .user_agent(qso_data::util::USER_AGENT)
        .build();
    let mut call = agent
        .get(ENDPOINT)
        .set("Cache-Control", "no-store")
        .query("login", login.trim())
        .query("password", password)
        .query("qso_query", "1");
    for (name, value) in query {
        call = call.query(name, value);
    }
    let response = match call.call() {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(error)) => {
            // Never format the transport error. It may include the credential-bearing URL.
            use ureq::ErrorKind;
            return Err(match error.kind() {
                ErrorKind::Dns => NO_DNS,
                ErrorKind::ProxyConnect | ErrorKind::InvalidProxyUrl | ErrorKind::ProxyUnauthorized =>
                    "The network proxy could not connect to LoTW. Check your proxy settings.",
                ErrorKind::ConnectionFailed => NO_CONNECTION,
                ErrorKind::Io if std::error::Error::source(&error)
                    .and_then(|e| e.downcast_ref::<std::io::Error>()).is_some_and(timed_out) => TIMED_OUT,
                _ => NO_TLS,
            });
        }
    };
    read(response.status(), response.into_reader())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panicked_download_does_not_leave_downloads_busy() {
        // The only test that uses the shared pacing; nothing here reaches the network.
        let panicked = std::panic::catch_unwind(|| paced::<()>(|| panic!("download failure (expected by this test)")));
        assert!(panicked.is_err() && NEXT.is_poisoned());
        assert_eq!(paced(|| Ok(())), Err(COOLING));
    }

    #[test]
    fn validate_dates_and_credentials_without_network_access() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 10).unwrap();
        assert!(validate("K1ABC", "example & +", "2026-10-10", today).is_ok());
        for date in ["2026-02-29", "2026-10-11", "10/10/2020", ""] {
            assert!(validate("K1ABC", "example", date, today).is_err());
        }
        assert!(validate(" ", "example", "2026-10-10", today).is_err());
        assert!(validate("K1ABC", "bad\n", "2026-10-10", today).is_err());
    }

    #[test]
    fn qso_count_queries_and_reports() {
        let today = NaiveDate::from_ymd_opt(2026, 10, 10).unwrap();
        for at in ["2026-10-10", "2026-10-10 23:59:59"] {
            assert!(validate_count(at, "K1ABC").is_ok() && validate_count(at, "K1ABC/P").is_ok());
        }
        for (at, call) in [("2026-10-10 25:00:00", "K1ABC"), ("2026-10-10T00:00:00", "K1ABC"), ("2026-10-10", ""),
            ("2026-10-10", "K1ABC/"), ("2026-10-10", "not a call")] {
            assert!(validate_count(at, call).is_err(), "{at} {call}");
        }
        // A date cut inside a multibyte character is no date.
        assert!(validate("K1ABC", "example", "2026-10-1é".get(..10).unwrap_or(""), today).is_err());
        let empty = b"<PROGRAMID:4>LoTW <APP_LoTW_NUMREC:1>0 <EOH>";
        assert_eq!(read_qsos(200, &empty[..], true).unwrap().count, 0);
        let two = "<PROGRAMID:4>LoTW <APP_LoTW_NUMREC:1>2 <EOH>\n<call:5>K1ABC <eor>\n<call:5>N0CAL <eor>\n";
        assert_eq!(read_qsos(200, two.as_bytes(), false).unwrap().count, 2);
        assert!(read_qsos(200, two.replace("NUMREC:1>2", "NUMREC:1>3").as_bytes(), false).is_err());
        assert!(read_qsos(200, two.replace("<PROGRAMID:4>LoTW ", "").as_bytes(), false).is_err());
        // New QSOs leave out the ones LoTW already confirmed: the confirmation count has them.
        let received = "<PROGRAMID:4>LoTW <APP_LoTW_NUMREC:1>3 <EOH>\n<call:5>K1ABC <qsl_rcvd:1>N <eor>\n\
            <call:5>N0CAL <QSL_RCVD:1>y <eor>\n<call:6>KD0TST <eor>\n";
        assert_eq!(read_qsos(200, received.as_bytes(), true).unwrap().count, 2);
        assert_eq!(read_qsos(200, received.as_bytes(), false).unwrap().count, 3);
    }

    #[test]
    fn response_errors_never_echo_credentials_or_replace_evidence() {
        let valid = b"<PROGRAMID:4>LoTW <APP_LoTW_NUMREC:1>0 <EOH>";
        assert!(read_report(200, &valid[..]).unwrap().facts.is_empty());
        for (status, hint) in [(301, "redirected"), (401, "login"), (403, "login"), (429, "pause"), (503, "unavailable")] {
            assert!(read_report(status, &valid[..]).unwrap_err().contains(hint));
        }
        for bad in ["<html>password=secret", "<programid:4>LoTW <eoh> <call:6>secret", "secret", ""] {
            let error = read_report(200, bad.as_bytes()).unwrap_err();
            assert!(!error.contains("secret"));
        }
    }

    #[test]
    fn html_in_a_qso_field_is_not_a_login_page() {
        const LOGIN_PAGE: &str = "LoTW returned no ADIF report. Check your login and try again later.";
        let report = "<PROGRAMID:4>LoTW <APP_LoTW_NUMREC:1>1 <EOH>\n<call:5>K1ABC <comment:6><html> <eor>\n";
        assert_ne!(read_report(200, report.as_bytes()).err(), Some(LOGIN_PAGE));
        // Deep in a body without a header it is only a QSO field too.
        let late = format!("{}<HTML>", " ".repeat(2000));
        assert_ne!(read_report(200, late.as_bytes()).err(), Some(LOGIN_PAGE));
        let page = format!("  <!DOCTYPE html><HTML>{}", " ".repeat(2000));
        assert_eq!(read_report(200, page.as_bytes()).err(), Some(LOGIN_PAGE));
    }
}
