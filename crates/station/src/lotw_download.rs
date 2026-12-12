//! A one-shot, station-local LoTW receipt query. The web worker calls this without
//! holding the station mutex. Do not log requests, transport errors or response bodies:
//! the LoTW protocol puts credentials in the query string.
use chrono::{NaiveDate, Utc};
use qso_data::confirmations::{Report, MAX_IMPORT_BYTES};
use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const ENDPOINT: &str = "https://lotw.arrl.org/lotwuser/lotwreport.adi";
const COOLDOWN: Duration = Duration::from_secs(60);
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

fn read_report(status: u16, reader: impl Read) -> Result<Report, &'static str> {
    match status {
        200 => {}
        401 | 403 => return Err("LoTW rejected this login. Check your account details."),
        429 => return Err("LoTW requested a pause. Try again later."),
        _ => return Err("LoTW did not supply a report. Try again later."),
    }
    let mut body = Vec::new();
    reader.take(MAX_IMPORT_BYTES as u64 + 1).read_to_end(&mut body).map_err(|_| "LoTW download interrupted. Prior evidence was kept.")?;
    if body.len() > MAX_IMPORT_BYTES {
        return Err("LoTW download exceeds 32 MiB. Choose a more recent starting date.");
    }
    // HTML login errors sometimes arrive with a 200 status.
    if body.is_empty() || body.windows(5).any(|s| s.eq_ignore_ascii_case(b"<html")) {
        return Err("LoTW returned no ADIF report. Check your login and try again later.");
    }
    Report::parse(&body, true)
}

pub(crate) fn fetch(login: &str, password: &str, since: &str) -> Result<Report, &'static str> {
    if crate::files::simulate() {
        return Err("LoTW download is disabled in a dry run.");
    }
    validate(login, password, since, Utc::now().date_naive())?;
    // Serialize manual requests, including from several local windows. No automatic retries.
    let mut next = NEXT.try_lock().map_err(|_| "A LoTW download is already in progress.")?;
    if next.is_some_and(|at| at > Instant::now()) {
        return Err("Wait a minute between LoTW downloads.");
    }
    *next = Some(Instant::now() + COOLDOWN);
    let agent = ureq::AgentBuilder::new()
        .https_only(true)
        .redirects(0)
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(20))
        .user_agent(qso_data::util::USER_AGENT)
        .build();
    let result = agent
        .get(ENDPOINT)
        .set("Cache-Control", "no-store")
        .query("login", login.trim())
        .query("password", password)
        .query("qso_query", "1")
        .query("qso_qsl", "yes")
        .query("qso_withown", "yes")
        .query("qso_qsldetail", "yes")
        .query("qso_mydetail", "yes")
        .query("qso_qslsince", since)
        .call();
    let response = match result {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(_) => return Err("Could not reach LoTW securely. Check your connection or import a local report."),
    };
    read_report(response.status(), response.into_reader())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn response_errors_never_echo_credentials_or_replace_evidence() {
        let valid = b"<PROGRAMID:4>LoTW <APP_LoTW_NUMREC:1>0 <EOH>";
        assert!(read_report(200, &valid[..]).unwrap().facts.is_empty());
        for status in [301, 302, 401, 403, 429, 500] {
            assert!(read_report(status, &valid[..]).is_err());
        }
        for bad in ["<html>password=secret", "<programid:4>LoTW <eoh> <call:6>secret", "secret", ""] {
            let error = read_report(200, bad.as_bytes()).unwrap_err();
            assert!(!error.contains("secret"));
        }
    }
}
