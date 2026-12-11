//! Hamlib's real rigctld, with its Dummy radio (model 1): no port, no radio, nothing on the air.
//! Skipped where Hamlib isn't installed (or while WSJT-X runs, which QSO Studio leaves the radio to).

use qso_radio::{Radio, RadioOptions, RigConfig, RigKind, State};
use std::time::{Duration, Instant};

fn wait_for(what: &str, secs: f64, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn drives_the_hamlib_dummy_through_rigctld() {
    let dir = std::env::temp_dir().join(format!("qso-hamlib-test-{}", std::process::id()));
    std::env::set_var("QSO_STUDIO_DATA", &dir); // rigctld.pid goes here, not in the real data folder
    if qso_radio::rig::hamlib::find_rigctld().is_none() || Radio::wsjtx_running() {
        eprintln!("skipped: no Hamlib here, or WSJT-X is running");
        return;
    }
    let models = qso_radio::rig::hamlib::models();
    assert!(models.len() > 100, "Hamlib lists its radios ({} found)", models.len());
    assert!(models.iter().any(|m| m.label() == "Icom IC-7300"));
    assert!(models.iter().any(|m| m.label() == "Yaesu FT-991"));
    assert_eq!(qso_radio::rig::hamlib::model_named("Yaesu FT-991").map(|m| m.id), Some(1035));
    assert_eq!(qso_radio::rig::hamlib::port_type(4), qso_radio::rig::hamlib::PortType::Network); // FLRig
    assert_eq!(qso_radio::rig::hamlib::port_type(1035), qso_radio::rig::hamlib::PortType::Serial);

    let radio = Radio::with_options(RadioOptions { restore_file: Some(dir.join("restore.txt")), safety_handlers: false });
    radio.connect(&RigConfig { kind: RigKind::Hamlib, hamlib_model: 1, ..RigConfig::default() });
    wait_for("connected", 15.0, || radio.is_connected() || matches!(radio.state(), State::Failed(_)));
    assert_eq!(radio.state(), State::Connected("Hamlib Dummy".into()));
    assert!(dir.join("rigctld.pid").exists());

    radio.set_dial(14_074_000);
    wait_for("dial", 5.0, || radio.dial_hz() == 14_074_000 && radio.split_ready());
    radio.key_line(true, 16.0, 1000);
    std::thread::sleep(Duration::from_millis(300));
    radio.key_line(false, 0.0, 0);
    wait_for("dial back", 5.0, || radio.dial_hz() == 14_074_000);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(radio.dial_hz(), 14_074_000);

    radio.disconnect();
    wait_for("rigctld stopped", 5.0, || !dir.join("rigctld.pid").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
