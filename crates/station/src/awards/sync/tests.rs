use super::*;
use std::cell::{Cell, RefCell};

#[test]
fn checkpoints_are_inclusive_and_never_skip_a_future_day() {
    let mut report = Report::parse(b"<programid:4>LoTW <app_lotw_numrec:1>0 <eoh>", true).unwrap();
    let at = |report: &Report| checkpoint(report, "2026-02-02", "2026-03-10");
    assert_eq!(at(&report), "2026-03-10");
    report.last_qsl = Some("2026-03-08 23:59:59".into());
    assert_eq!(at(&report), "2026-03-08");
    report.last_qsl = Some("2026-01-01 00:00:00".into());
    assert_eq!(at(&report), "2026-02-02");
    report.last_qsl = Some("2099-01-01 00:00:00".into());
    assert_eq!(at(&report), "2026-03-10");
}

#[test]
fn reject_ambiguous_actions_and_stale_revisions() {
    for (action, value) in [
        ("awardAuto", r#"{"expectedRevision":"r","enabled":1}"#),
        ("awardForget", r#"{"expectedRevision":"stale"}"#),
        ("awardSync", r#"{"expectedRevision":"r","password":"unexpected"}"#),
        ("awardSync", r#"{"expectedRevision":"r","remember":true}"#),
        ("awardSync", r#"{"expectedRevision":"r","login":"missing password","since":"2026-01-01"}"#),
    ] {
        assert!(Request::parse(action, Some(value), "r").is_err());
    }
    assert!(matches!(Request::parse("awardSync", Some(r#"{"expectedRevision":"r"}"#), "r"), Ok(Request::Saved)));
}

#[test]
fn corrupt_settings_do_not_enable_any_account_or_replace_history() {
    let _alone = crate::TEST_CHILDREN.write().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("qso-sync-{}-{}", std::process::id(), crate::core::next_id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join(SETTINGS);
    let profiles = Profiles::read(&path).unwrap();
    let profile = Profile { key: Some("a".repeat(32)), automatic: true, last_utc: 123, since: FIRST_DATE.into() };
    let updated = profiles.update(&path, "K1ABC:FN42", Some(profile)).unwrap();
    assert!(matches!(profiles.lock(&path), Err(CHANGED)));
    assert!(updated.lock(&path).is_ok());
    let state = SyncState::open(&dir);
    assert_eq!(state.next("K1ABC:FN42"), Some(123 + INTERVAL));
    assert_eq!(state.next("K1ABC:FN42AA"), None);
    assert_eq!(state.next("K2ABC:FN42"), None);
    fs::write(&path, b"broken").unwrap();
    let state = SyncState::open(&dir);
    assert!(state.profiles.is_err());
    assert!(state.next("K1ABC:FN42").is_none());
    assert_eq!(fs::read(&path).unwrap(), b"broken");
    fs::remove_dir_all(dir).unwrap();
}

struct Fixture<'a> {
    inner: &'a Mutex<Inner>,
    report: &'a str,
    dates: RefCell<Vec<String>>,
    stored: RefCell<Option<String>>,
    invalidate: Cell<bool>,
    error: Cell<bool>,
}

impl Provider for Fixture<'_> {
    fn save(&self, key: &str, login: &str, password: &str) -> Outcome<()> {
        assert!(self.inner.try_lock().is_ok());
        assert!(login == "synthetic-login" && password == "fixture-secret");
        self.stored.replace(Some(key.into()));
        Ok(())
    }

    fn load(&self, key: &str) -> Outcome<(String, String)> {
        assert!(self.inner.try_lock().is_ok());
        assert_eq!(self.stored.borrow().as_deref(), Some(key));
        Ok(("synthetic-login".into(), "fixture-secret".into()))
    }

    fn forget(&self, key: &str) -> Outcome<()> {
        assert_eq!(self.stored.take().as_deref(), Some(key));
        Ok(())
    }

    fn fetch(&self, login: &str, password: &str, since: &str) -> Outcome<Report> {
        assert!(login == "synthetic-login" && password == "fixture-secret");
        self.dates.borrow_mut().push(since.into());
        if self.error.get() { return Err("Test connection failed."); }
        if self.invalidate.get() { self.inner.try_lock().unwrap().awards.invalidate(); }
        let report = self.report.replace("<eoh>", "<app_lotw_lastqsl:19>2024-05-06 23:59:10 <eoh>");
        Report::parse(report.as_bytes(), true)
    }
}

// Run inside the existing isolated station integration test. Never open the OS vault,
// send a request, or use a station's actual files, even on a test failure.
pub(crate) fn exercise(inner: &Mutex<Inner>, report: &str, jobs: &std::sync::mpsc::Receiver<crate::core::Job>) {
    assert!(files::simulate());
    let provider = Fixture {
        inner, report, stored: RefCell::default(), dates: RefCell::default(),
        invalidate: Cell::new(false), error: Cell::new(false),
    };
    let execute = |request| run(inner, inner.lock().unwrap(), request, &provider);
    let wait = || {
        let deadline = Instant::now() + Duration::from_secs(8);
        while inner.lock().unwrap().awards.stamp.is_none() {
            let job = jobs.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            job(&mut inner.lock().unwrap());
        }
    };
    let data = inner.lock().unwrap().awards.data.clone();
    let path = data.join(SETTINGS);
    let scope = scope_key(&inner.lock().unwrap());
    let state = || inner.lock().unwrap().awards.sync.snapshot(&scope);
    let typed = || Request::Typed(Credentials {
        expected_revision: String::new(), login: "synthetic-login".into(), password: "fixture-secret".into(),
        since: FIRST_DATE.into(), remember: true,
    });
    assert_eq!(execute(Request::Saved), Err(NO_LOGIN));
    provider.invalidate.set(true);
    assert_eq!(execute(typed()), Err(STALE));
    assert!(!path.exists() && provider.stored.borrow().is_none());
    provider.invalidate.set(false);
    execute(typed()).unwrap();
    wait();
    assert_eq!(state()["saved"], true);
    assert_eq!(state()["automatic"], false);
    assert_eq!(state()["since"], "2024-05-06");
    let encoded = fs::read_to_string(&path).unwrap();
    for secret in ["synthetic-login", "fixture-secret"] {
        assert!(!encoded.contains(secret) && !state().to_string().contains(secret));
    }

    execute(Request::Schedule(true)).unwrap();
    let next = state()["nextUtc"].as_i64().unwrap();
    {
        let mut me = inner.lock().unwrap();
        me.awards = Awards::open(&data);
        assert!(!due(&me, next));
        me.reload_log();
    }
    wait();
    {
        let mut me = inner.lock().unwrap();
        assert!(!due(&me, next - 1));
        assert!(due(&me, next));
        me.s.privacy_mode = true;
        assert!(!due(&me, next));
        me.s.privacy_mode = false;
        me.s.field_battery_saver = true;
        assert!(!due(&me, next));
        me.s.field_battery_saver = false;
    }
    let checkpoint = fs::read(&path).unwrap();
    let ledger = fs::read(data.join("confirmations-v1.json")).unwrap();
    provider.error.set(true);
    assert_eq!(execute(Request::Automatic), Err("Test connection failed."));
    assert_eq!(fs::read(&path).unwrap(), checkpoint);
    assert_eq!(fs::read(data.join("confirmations-v1.json")).unwrap(), ledger);
    provider.error.set(false);
    execute(Request::Automatic).unwrap();
    wait();
    assert_eq!(provider.dates.borrow().last().unwrap(), "2024-05-06");
    assert_eq!(state()["gains"]["confirmations"], 0);
    assert!(notice(&inner.lock().unwrap(), true).is_none());
    execute(Request::Schedule(false)).unwrap();
    assert!(state()["nextUtc"].is_null());
    execute(Request::Forget).unwrap();
    assert!(provider.stored.borrow().is_none());
    assert_eq!(state()["saved"], false);
    assert_eq!(execute(Request::Saved), Err(NO_LOGIN));
}
