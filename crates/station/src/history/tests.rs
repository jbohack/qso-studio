use super::*;
use qso_data::PskSnapshot;
use std::{fs, path::Path, sync::OnceLock};

const DIAL: u64 = 14_074_000;
const TODAY: i64 = 20_000;
const NOW: f64 = TODAY as f64 * 86_400.0 + 3600.0 + 285.0;

fn country_file() -> Arc<CountryFile> {
    static COUNTRY: OnceLock<Arc<CountryFile>> = OnceLock::new();
    COUNTRY
        .get_or_init(|| {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Resources/cty.dat");
            Arc::new(CountryFile::open(&[path]))
        })
        .clone()
}

fn scope() -> Scope {
    Scope {
        call: "K1ABC".into(),
        grid: "FN42".into(),
    }
}

fn period(at: f64, mode: FtxMode, result: Result<&[&str], &'static str>) -> Period {
    let slot = mode.slot(at);
    Period::from_packet(
        Packet {
            scope: scope(),
            mode,
            dial: DIAL,
            slot,
            source: ReceiveSource::Operator,
            epoch: 4,
            result: result.map(|messages| {
                messages
                    .iter()
                    .enumerate()
                    .map(|(i, text)| {
                        Decode::new(slot, mode, -16, 0.0, 1000 + i as i32 * 60, *text, DIAL)
                    })
                    .collect()
            }),
            fallback: false,
            truncated: false,
            generation: 0,
            record: false,
        },
        &country_file(),
    )
}

fn request(
    now: f64,
    mode: FtxMode,
    periods: Vec<Period>,
    disk: Option<&store::Disk>,
) -> analysis::Request {
    let snapshot = Snapshot {
        recent: Arc::new(periods.into_iter().map(Arc::new).collect()),
        days: disk.map_or_else(Arc::default, store::Disk::days),
        ..Snapshot::default()
    };
    analysis::Request {
        now,
        scope: scope(),
        band: "20m".into(),
        mode,
        current_band: "20m".into(),
        current_dial: DIAL,
        current_mode: mode,
        current_epoch: 4,
        history: Value::Null,
        snapshot,
        destination: None,
        psk: PskSnapshot::default(),
        cty: country_file(),
        goal: None,
        log: None,
        entities: Arc::default(),
        dropped: 0,
        retention_days: 90,
    }
}

#[test]
fn selected_destination_separates_scoped_contacts_from_receive_coverage() {
    use qso_data::goal_log::{Fact, GoalLog};
    let mut log = GoalLog::default();
    log.has_confirmations = true;
    for (band, mode) in [
        ("20m", FtxMode::Ft8),
        ("40m", FtxMode::Ft8),
        ("20m", FtxMode::Ft4),
    ] {
        let mut contact = Fact::default();
        contact.entity = "Japan".into();
        contact.band = band.into();
        contact.mode = mode;
        contact.confirmed = true;
        log.entries.push(contact);
    }
    let log = Arc::new(log);
    let query = |destination: Option<&str>| {
        let mut r = request(NOW, FtxMode::Ft8, vec![], None);
        r.log = Some(log.clone());
        r.entities = Arc::new(["Canada".to_string()].into_iter().collect());
        r.destination = destination.map(str::to_owned);
        r.json()
    };
    let default = query(None);
    assert_eq!(default["choices"], json!(["Canada", "Japan"]));
    assert_eq!(default["destinations"], json!([]));
    let selected = query(Some("Japan"));
    assert_eq!(selected["status"], "noCoverage");
    assert_eq!(japan(&selected)["log"]["worked"], 1);
    assert_eq!(japan(&selected)["log"]["confirmed"], 1);
    assert_eq!(japan(&selected)["active"], false);
    assert_eq!(japan(&selected)["uniqueCalls"], 0);
    let unworked = query(Some("Canada"));
    assert_eq!(unworked["destinations"][0]["log"]["status"], "unworked");
    assert_eq!(query(Some("Unknown"))["destinations"], json!([]));
}

fn japan(response: &Value) -> &Value {
    response["destinations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "Japan")
        .unwrap()
}

fn dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "qso-history-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

#[test]
fn requires_coverage_for_quiet_and_counts_ft4_half_periods() {
    for mode in FtxMode::ALL {
        let periods = |n: usize, result| {
            (1..=n)
                .map(|i| period(NOW - i as f64 * mode.period(), mode, result))
                .collect()
        };
        let gaps = request(NOW, mode, periods(4, Err("missingAudio")), None).json();
        assert_eq!(gaps["status"], "noCoverage");
        assert_eq!(gaps["monitoredPeriods"], 0);
        assert_eq!(gaps["excludedPeriods"], 4);
        assert_eq!(gaps["exclusions"][0]["reason"], "missingAudio");

        let one_minute = (60.0 / mode.period()) as usize;
        let quiet = request(NOW, mode, periods(one_minute, Ok(&[])), None).json();
        assert_eq!(quiet["status"], "current");
        assert_eq!(quiet["uniqueCalls"], 0);
        assert_eq!(quiet["equivalentSeconds"], 60.0);

        let mut mixed = periods(1, Err("transmitting"));
        mixed.extend(
            (2..=one_minute).map(|i| period(NOW - i as f64 * mode.period(), mode, Ok(&[]))),
        );
        let mixed = request(NOW, mode, mixed, None).json();
        assert_eq!(mixed["monitoredPeriods"], one_minute - 1);
        assert_eq!(mixed["equivalentSeconds"], 60.0 - mode.period());
        assert_eq!(mixed["excludedPeriods"], 1);
    }
}

#[test]
fn independent_transmitters_support_an_opening_and_expire_after_retune() {
    let mode = FtxMode::Ft8;
    let periods = || {
        vec![
            period(
                NOW - 60.0,
                mode,
                Ok(&["JA7ABC DL1XYZ -04", "K1XYZ JA1ABC -04", "CQ JA1ABC PM95"]),
            ),
            period(
                NOW - 45.0,
                mode,
                Ok(&["K1XYZ JA1ABD -08", "CQ JA1ABD PM95"]),
            ),
            period(NOW - 30.0, mode, Ok(&[])),
            period(NOW - 15.0, mode, Ok(&["CQ JA1ABE PM95"])),
        ]
    };
    let result = request(NOW, mode, periods(), None).json();
    let hit = japan(&result);
    assert_eq!(hit["uniqueCalls"], 3);
    assert_eq!(hit["currentCqs"], 1);
    assert_eq!(hit["qualifyingPeriods"], 3);
    assert_eq!(hit["active"], true);
    assert_eq!(hit["uncommon"], false);
    assert_eq!(result["openings"], json!([{"name":"Japan", "calls":3, "currentCqs":1}]));
    let mut selected = request(NOW, mode, periods(), None);
    selected.destination = Some("Canada".to_owned());
    let selected = selected.json();
    assert_eq!(selected["openings"], result["openings"]);
    assert_eq!(selected["destinations"], json!([]));

    let mut stale = request(NOW, mode, periods(), None);
    stale.current_epoch += 1;
    let stale = stale.json();
    assert_eq!(stale["status"], "lastSampled");
    assert_eq!(japan(&stale)["active"], false);
    assert_eq!(japan(&stale)["currentCqs"], 0);

    let old = request(NOW + 31.0, mode, periods(), None).json();
    assert_eq!(old["status"], "lastSampled");
    assert_eq!(old["openings"], json!([]));
    assert!(old["freshUntil"].as_f64().unwrap() < NOW + 31.0);
}

#[test]
fn duplicate_and_ap_messages_do_not_inflate_sender_count() {
    let mode = FtxMode::Ft8;
    let slot = mode.slot(NOW - 15.0);
    let messages = [
        "JA7ABC DL1XYZ -04",
        "JA7ABC DL1XYZ -05",
        "CQ K1ABC FN42",
        "CQ <...> PM95",
        "K1XYZ JA1ABD -08",
    ];
    let mut decodes: Vec<_> = messages
        .iter()
        .map(|text| Decode::new(slot, mode, -14, 0.0, 1200, *text, DIAL))
        .collect();
    decodes[4].ap = 1;
    let p = Period::from_packet(
        Packet {
            scope: scope(),
            mode,
            dial: DIAL,
            slot,
            source: ReceiveSource::Operator,
            epoch: 4,
            result: Ok(decodes),
            fallback: true,
            truncated: false,
            generation: 0,
            record: false,
        },
        &country_file(),
    );
    let actual = p.result.unwrap();
    assert_eq!(actual.len(), 1);
    assert_eq!(actual[0].call, "DL1XYZ");
    assert_eq!(actual[0].country, "Fed. Rep. of Germany");
}

#[test]
fn a_call_signed_from_several_states_is_several_stations() {
    let mode = FtxMode::Ft8;
    let heard: &[&str] = &[
        "CQ W1AW/7OR",
        "CQ W1AW/KH6",
        "CQ W1AW/4SC",
        "CQ W1AW/9WI",
        "CQ DL1XYZ JO62",
        "JA7ABC DL1XYZ/P -04",
    ];
    let periods: Vec<_> = (1..=4)
        .map(|i| period(NOW - f64::from(i) * 15.0, mode, Ok(heard)))
        .collect();
    assert_eq!(periods[0].result.as_ref().unwrap().len(), 5);
    let result = request(NOW, mode, periods, None).json();
    // Hawaii and Germany have one station each: too few for an opening.
    assert_eq!(result["openings"], json!([{"name":"United States", "calls":3, "currentCqs":3}]));
}

#[test]
fn shards_deduplicate_across_restarts_and_clear_atomically() {
    let path = dir("restart");
    let mode = FtxMode::Ft4;
    let at = (TODAY - 1) as f64 * 86_400.0 + 3600.0;
    let heard = period(at, mode, Ok(&["CQ JA1ABC PM95"]));
    let mut writer = store::Disk::new(path.clone());
    writer.record(&heard, TODAY).unwrap();
    writer.record(&heard, TODAY).unwrap();
    writer.flush(90, TODAY).unwrap();
    let stored =
        fs::read_to_string(path.join("history-v1").join(format!("{}.json", TODAY - 1))).unwrap();
    assert!(!stored.contains("JA1ABC"));

    let mut other = store::Disk::new(path.clone());
    assert!(other.flush(90, TODAY).is_err());
    drop(writer);
    let staging = path
        .join("history-v1")
        .join(format!("{}.42.0.tmp", TODAY - 1));
    fs::write(&staging, b"partial write").unwrap();
    other.record(&heard, TODAY).unwrap();
    assert!(!staging.exists());
    other
        .record(&period(at + 7.5, mode, Err("audioGap")), TODAY)
        .unwrap();
    other.flush(90, TODAY).unwrap();
    let days = other.days();
    let bins = &days[&(TODAY - 1)].bins;
    assert_eq!(bins.len(), 1);
    let bin = bins.values().next().unwrap();
    assert_eq!(bin.equivalent_seconds(mode), 7.5);
    assert_eq!(bin.destinations["Japan"].periods, 1);

    other.clear().unwrap();
    assert_eq!(other.usage().bytes, 0);
    assert!(other.days().is_empty());
    drop(other);
    let mut restarted = store::Disk::new(path.clone());
    restarted.flush(90, TODAY).unwrap();
    assert!(restarted.days().is_empty());
    drop(restarted);
    fs::remove_file(path.join("history-v1.lock")).unwrap();
    fs::remove_dir(path).unwrap();
}

#[test]
fn ft2_history_reloads_all_eighty_periods_of_a_five_minute_bin() {
    let mode = FtxMode::Ft2;
    let path = dir("ft2");
    let at = (TODAY - 1) as f64 * 86_400.0 + 3600.0;
    let mut disk = store::Disk::new(path.clone());
    for slot in 0..80 {
        disk.record(&period(at + f64::from(slot) * mode.period(), mode, Ok(&[])), TODAY).unwrap();
    }
    disk.record(&period(at, FtxMode::Ft8, Ok(&[])), TODAY).unwrap();
    disk.flush(90, TODAY).unwrap();
    drop(disk);

    let mut restarted = store::Disk::new(path.clone());
    restarted.flush(90, TODAY).unwrap();
    let days = restarted.days();
    let bins = &days[&(TODAY - 1)].bins;
    let ft2 = bins.iter().find(|(key, _)| key.mode == mode.proto()).unwrap().1;
    assert_eq!(ft2.equivalent_seconds(mode), 300.0);
    assert_eq!(ft2.latest_period(), Some(79));
    assert!(bins.keys().any(|key| key.mode == FtxMode::Ft8.proto()));
    restarted.clear().unwrap();
    drop(restarted);
    fs::remove_file(path.join("history-v1.lock")).unwrap();
    fs::remove_dir(path).unwrap();
}

#[test]
fn baselines_exclude_today_other_locations_scouts_and_unmonitored_days() {
    let path = dir("baseline");
    let mode = FtxMode::Ft8;
    let mut disk = store::Disk::new(path.clone());
    for day in TODAY - 13..=TODAY {
        let at = day as f64 * 86_400.0 + 3600.0;
        for i in 0..20 {
            let heard = i <= 1 && [TODAY - 1, TODAY - 13, TODAY].contains(&day);
            let mut p = period(
                at + f64::from(i) * 15.0,
                mode,
                Ok(if heard { &["CQ JA1ABC PM95"][..] } else { &[] }),
            );
            if day == TODAY - 11 {
                p.scope.grid = "FJ42".into();
            }
            if day == TODAY - 12 {
                p.source = ReceiveSource::Scout;
            }
            if day == TODAY - 13 && i >= 19 {
                p.result = Err("missingAudio");
            }
            disk.record(&p, TODAY).unwrap();
        }
    }
    disk.flush(90, TODAY).unwrap();
    let live = (1..=4)
        .map(|i| {
            period(
                NOW - f64::from(i) * 15.0,
                mode,
                Ok(&["CQ JA1ABC PM95", "CQ JA1ABD PM95", "CQ JA1ABE PM95"]),
            )
        })
        .collect();
    let result = request(NOW, mode, live, Some(&disk)).json();
    let hit = japan(&result);
    assert_eq!(hit["baseline"]["daysMonitored"], 10);
    assert_eq!(hit["baseline"]["daysHeard"], 1);
    assert_eq!(hit["baseline"]["equivalentSeconds"], 3000.0);
    assert_eq!(hit["active"], true);
    assert_eq!(hit["uncommon"], true);

    disk.flush(2, TODAY).unwrap();
    assert_eq!(disk.days().len(), 2);
    assert_eq!(disk.days().keys().next().copied(), Some(TODAY - 1));
    disk.clear().unwrap();
    drop(disk);
    fs::remove_file(path.join("history-v1.lock")).unwrap();
    fs::remove_dir(path).unwrap();
}

#[test]
fn file_manager_files_leave_history_working() {
    let path = dir("system-files");
    let history = path.join("history-v1");
    fs::create_dir_all(&history).unwrap();
    fs::write(history.join(".DS_Store"), b"Finder").unwrap();
    fs::write(history.join("Thumbs.db"), b"Explorer").unwrap();
    let at = (TODAY - 1) as f64 * 86_400.0 + 3600.0;
    let mut disk = store::Disk::new(path.clone());
    disk.record(&period(at, FtxMode::Ft8, Ok(&["CQ JA1ABC PM95"])), TODAY).unwrap();
    disk.flush(90, TODAY).unwrap();
    assert_eq!(disk.days().len(), 1);
    // Clearing still removes everything, the file manager's files included.
    disk.clear().unwrap();
    assert!(disk.days().is_empty());
    assert!(!history.exists() && !path.join("history-v1-retired").exists());
    drop(disk);
    fs::remove_file(path.join("history-v1.lock")).unwrap();
    fs::remove_dir(path).unwrap();
}

#[test]
fn clearing_keeps_unknown_hidden_files() {
    let path = dir("hidden-backup");
    let history = path.join("history-v1");
    fs::create_dir_all(&history).unwrap();
    let backup = history.join(".backup");
    fs::write(&backup, b"backup").unwrap();
    let mut disk = store::Disk::new(path.clone());
    assert!(disk.clear().is_err());
    assert_eq!(fs::read(&backup).unwrap(), b"backup");
    drop(disk);
    fs::remove_file(backup).unwrap();
    fs::remove_dir(history).unwrap();
    fs::remove_file(path.join("history-v1.lock")).unwrap();
    fs::remove_dir(path).unwrap();
}

#[test]
fn unreadable_shards_are_preserved() {
    let path = dir("unreadable");
    let history = path.join("history-v1");
    fs::create_dir_all(&history).unwrap();
    let invalid = history.join(format!("{TODAY}.json"));
    fs::write(&invalid, b"broken").unwrap();
    let mut disk = store::Disk::new(path.clone());
    assert!(disk.flush(1, TODAY).is_err());
    assert!(disk.clear().is_err());
    assert_eq!(fs::read(&invalid).unwrap(), b"broken");
    drop(disk);
    fs::remove_file(invalid).unwrap();
    fs::remove_dir(history).unwrap();
    fs::remove_file(path.join("history-v1.lock")).unwrap();
    fs::remove_dir(path).unwrap();
}

#[test]
fn strict_configuration_does_not_default_to_recording() {
    let s: Settings = serde_json::from_str(r#"{"mode":"FT4"}"#).unwrap();
    assert!(!s.record_listening_history);
    assert_eq!(s.history_retention_days, 90);
    assert!(serde_json::from_str::<SetHistory>(
        r#"{"enabled":true,"retentionDays":30,"revision":0,"path":"bogus"}"#
    )
    .is_err());
    assert!(serde_json::from_str::<ClearHistory>(r#"{"confirm":true}"#).is_err());
}

#[test]
fn trend_compares_repeated_calls_and_resists_an_outlier() {
    let mode = FtxMode::Ft8;
    let calls = ["CQ JA1ABC PM95", "CQ JA1ABD PM95", "CQ JA1ABE PM95"];
    let mut periods = Vec::new();
    for (window, snrs) in [[-16, -16, -16], [-12, -12, 20]].into_iter().enumerate() {
        let offset = if window == 0 { 300.0 } else { 0.0 };
        for i in 1..=4 {
            let mut p = period(NOW - offset - f64::from(i) * 15.0, mode, Ok(&calls));
            for (fact, snr) in p.result.as_mut().unwrap().iter_mut().zip(snrs) {
                fact.snr = snr;
            }
            periods.push(p);
        }
    }
    let r = request(NOW, mode, periods, None).json();
    assert_eq!(japan(&r)["trendDb"], 4.0);
}

#[test]
fn delayed_reports_require_the_same_band_mode_and_reporting_call() {
    use qso_data::psk::Spot;

    let mode = FtxMode::Ft8;
    let mut r = request(
        NOW,
        mode,
        vec![period(NOW - 15.0, mode, Ok(&["CQ JA1ABC PM95"]))],
        None,
    );
    let spot = |receiver: &str, band: &str, mode: &str, age: f64| Spot {
        id: String::new(),
        receiver: receiver.into(),
        grid: String::new(),
        band: band.into(),
        mode: mode.into(),
        snr: None,
        time: NOW - age,
        country: String::new(),
        region: String::new(),
        continent: String::new(),
        coordinate: None,
        km: None,
        bearing: None,
    };
    r.psk.spots = Arc::new(vec![
        spot("JA1ABC", "20m", "FT8", 500.0),
        spot("JA1ABC", "20m", "FT8", 650.0),
        spot("JA1ABC", "15m", "FT8", 10.0),
        spot("JA1ABC", "20m", "", 20.0),
        spot("JA1ABC", "20m", "FT4", 30.0),
        spot("JA1ABD", "20m", "FT8", 600.0),
        spot("JA1ABE", "20m", "FT8", 901.0),
    ]);
    let r = r.json();
    assert_eq!(japan(&r)["heardYou"]["receivers"], 2);
    assert_eq!(japan(&r)["heardYou"]["latestAt"], NOW - 500.0);
    assert_eq!(japan(&r)["stations"][0]["heardYouAt"], NOW - 500.0);
}

#[test]
fn clear_retires_queued_observations_and_keeps_live_only_mode_off_disk() {
    let path = dir("worker-clear");
    let settings = Settings::default();
    let history = History::start(path.clone(), &settings, country_file());
    let mode = FtxMode::Ft8;
    let slot = mode.slot(qso_common::now()) - 2;
    {
        let mut config = history.config.lock().unwrap();
        config.generation = 1;
        config.clear = 1;
    }
    let push = |slot, generation| {
        history
            .input
            .send(Work::Observation(Packet {
                scope: scope(),
                mode,
                dial: DIAL,
                slot,
                source: ReceiveSource::Operator,
                epoch: 4,
                result: Ok(Vec::new()),
                fallback: false,
                truncated: false,
                generation,
                record: false,
            }))
            .unwrap()
    };
    push(slot, 0);
    push(slot + 1, 1);
    history.flush();
    let result = history.shared.lock().unwrap();
    assert_eq!(result.cleared, 1);
    assert_eq!(result.recent.len(), 1);
    assert_eq!(result.recent[0].slot, slot + 1);
    assert!(result.days.is_empty());
    assert!(!path.exists());
}
