//! The web page's data and controls. The page (Resources/web) asks for these as
//! JSON: /api/state every second (what the Dashboard shows), the rest when it opens a page or when
//! `versions` says something changed. Private mode is honoured.

use crate::core::{tuner_text, DecodeRow, Inner, Kind, TUNE_LIMIT};
use crate::web::{ActionResult, Handler};
use crate::{files, fmt, sound};
use qso_audio::{AudioDevices, DeviceInfo, RxState};
use qso_common::{Bands, Calls, CqInfo, FtxMode, Geo};
use qso_ftx::OpMode;
use qso_radio::rig::hamlib::{self, PortType};
use qso_radio::{PttMethod, RigKind, State as RadioState};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

pub struct Api {
    pub inner: Arc<Mutex<Inner>>,
    pub(crate) diagnostics: crate::diagnostics::Diagnostics,
}

fn outputs_for_settings() -> Vec<DeviceInfo> {
    if files::simulate() {
        let mut speakers = DeviceInfo::new("Simulated speakers");
        speakers.is_default = true;
        vec![speakers, DeviceInfo::new("Simulated headphones")]
    } else {
        AudioDevices::output_devices()
    }
}

/// What Settings lists from the system: serial ports, audio devices and Hamlib's radio models.
/// Looking these up can take a moment (and starts rigctld the first time), so it's done before
/// taking the station lock that keeps transmissions on time.
#[derive(Default)]
struct Devices {
    ports: Vec<Value>,
    /// The same ports with their other names, to show a saved port under the name it's listed by.
    port_infos: Vec<qso_radio::ports::PortInfo>,
    inputs: Vec<Value>,
    outputs: Vec<DeviceInfo>,
    hamlib_found: bool,
    hamlib_models: Vec<Value>,
    hamlib_port: Option<(u32, PortType)>,
    /// WSJT-X's radio when this computer's Hamlib doesn't have it, and what to do.
    hamlib_note: Option<String>,
}

impl Devices {
    fn find(inner: &Mutex<Inner>) -> Devices {
        if files::simulate() {
            return Devices { outputs: outputs_for_settings(), ..Devices::default() };
        }
        let (kind, model) = {
            let me = inner.lock().unwrap_or_else(|e| e.into_inner());
            (me.s.rig_type, me.s.hamlib_model)
        };
        let hamlib_found = kind.is_hamlib() && hamlib::find_rigctld().is_some();
        let hamlib_models = if hamlib_found && kind == RigKind::Hamlib {
            hamlib::models().into_iter().map(|m| json!({"id": m.id.to_string(), "label": m.display()})).collect()
        } else {
            Vec::new()
        };
        let hamlib_port = (hamlib_found && kind == RigKind::Hamlib && model > 0).then(|| (model, hamlib::port_type(model)));
        // WSJT-X's radio that this Hamlib doesn't have (so it isn't in the list to choose).
        let hamlib_note = (hamlib_found && kind == RigKind::Hamlib)
            .then(qso_common::WsjtxSettings::load)
            .flatten()
            .filter(|w| qso_radio::rig::for_wsjtx_rig(&w.rig).is_none())
            .and_then(|w| qso_radio::rig::wsjtx_rig_unavailable(&w.rig, Some(hamlib::version().as_deref())));
        let port_infos = qso_radio::ports::port_infos();
        Devices {
            ports: port_infos.iter().map(|p| json!({"id": p.name, "label": p.label})).collect(),
            port_infos,
            inputs: AudioDevices::inputs().into_iter().map(|n| json!({"id": n, "label": n})).collect(),
            outputs: outputs_for_settings(),
            hamlib_found,
            hamlib_models,
            hamlib_port,
            hamlib_note,
        }
    }
}

impl Handler for Api {
    fn support_report(&self) -> Option<Vec<u8>> {
        self.diagnostics.export()
    }

    fn sstv_picture(&self, q: &HashMap<String, String>, png: &[u8]) -> ActionResult {
        let mut me = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if me.shutting_down {
            return ActionResult::fail("QSO Studio is shutting down");
        }
        me.sstv_picture(q.get("mode").map(String::as_str), png)
    }

    fn sstv_image(&self, q: &HashMap<String, String>, local: bool) -> Option<(Vec<u8>, bool)> {
        let me = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !local && !me.s.web_enabled {
            return None;
        }
        let monitor = me.sstv_monitor.clone();
        let private = me.s.privacy_mode;
        drop(me);
        // Reading a saved picture from disk doesn't hold the station lock.
        (!private).then(|| crate::sstv::image(&monitor, q.get("name").map(String::as_str))).flatten()
    }

    fn api(&self, name: &str, q: &HashMap<String, String>, local: bool) -> Option<Vec<u8>> {
        let devices = if local && name == "settings" { Devices::find(&self.inner) } else { Devices::default() };
        let me = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !local && !me.s.web_enabled {
            return None;
        }
        // Recheck access after building a potentially large report off the station lock.
        let private = me.s.privacy_mode;
        if name == "catalog" {
            if !local || private {
                return None;
            }
            let catalog = me.catalog.as_ref()?.clone();
            drop(me);
            let bytes = serde_json::to_vec(&catalog.search(q)).ok()?;
            let me = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            return (!me.shutting_down && !me.s.privacy_mode).then_some(bytes);
        }
        let generation = me.log_generation;
        let report = |bytes: Vec<u8>| {
            let current = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            ((local || current.s.web_enabled) && private == current.s.privacy_mode && generation == current.log_generation)
                .then_some(bytes)
        };
        if matches!(name, "pota" | "pota-export") {
            if !local || private {
                return None;
            }
            let (pota, settings) = (me.pota.clone(), me.s.clone());
            drop(me);
            return report(if name == "pota-export" {
                pota.export(&settings, q)?
            } else {
                serde_json::to_vec(&pota.view(&settings, qso_common::now())).ok()?
            });
        }
        if name == "awards" {
            if q.contains_key("exclusions") && (!local || private) { return None; }
            let view = crate::awards::View::capture(&me, local);
            drop(me);
            return report(serde_json::to_vec(&view.json(q)).ok()?);
        }
        if name == "log" {
            let stats = me.stats.clone();
            let session = me.session_info();
            let (evidence, _) = me.goals.evidence();
            let evidence = if me.s.privacy_mode { None } else { evidence };
            drop(me);
            let value = qso_data::stats::log_json_with_evidence(
                &stats,
                q.get("scope").map(String::as_str).unwrap_or("today"),
                q.get("q").map(String::as_str).unwrap_or(""),
                q.get("sort").map(String::as_str).unwrap_or(""),
                &session,
                qso_common::now(),
                evidence.as_deref(),
            );
            return report(serde_json::to_vec(&value).ok()?);
        }
        if name == "activation-outlook" {
            if !local || private {
                return None;
            }
            let stamp = me.activation_outlook_stamp();
            let request = me.activation_outlook(q.get("grid").map_or("", String::as_str));
            drop(me);
            let value = match request {
                Ok(request) => request.json(),
                Err(status) => json!({"status": status}),
            };
            let body = serde_json::to_vec(&value).ok()?;
            let current = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            return if current.s.privacy_mode {
                None
            } else if current.activation_outlook_stamp() != stamp {
                Some(br#"{"status":"stale"}"#.to_vec())
            } else {
                Some(body)
            };
        }
        if matches!(name, "lotwLocationForm" | "lotwEntities") {
            if !local {
                return None;
            }
            let lotw = me.lotw.clone();
            drop(me);
            let value = if name == "lotwEntities" {
                lotw.entities()
            } else {
                // ?location={"name":…,"fields":{"CALL":…,"DXCC":…}}
                let loc: qso_data::lotw::LotwLocation = q.get("location").and_then(|l| serde_json::from_str(l).ok()).unwrap_or_default();
                lotw.location_form(&loc)
            };
            return serde_json::to_vec(&value).ok();
        }
        if name == "paths" {
            let stamp = me.path_stamp();
            let request = me.path_request(q);
            drop(me);
            let value = request.map_or_else(|| json!({"private": true}), |request| request.json());
            let body = serde_json::to_vec(&value).ok();
            let me = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !local && !me.s.web_enabled {
                return None;
            }
            return if me.s.privacy_mode {
                Some(br#"{"private":true}"#.to_vec())
            } else if me.path_stamp() != stamp {
                Some(br#"{"stale":true}"#.to_vec())
            } else {
                body
            };
        }
        let v = match name {
            "state" => me.web_state(local),
            "goals" => me.web_goals(local),
            "scout" => me.web_scout(local),
            "wspr" => me.web_wspr(local),
            "sstv" => me.web_sstv(local),
            "js8" => me.web_js8(local),
            "js8-preview" if local => me.js8_preview(q),
            "decodes" => me.web_decodes(),
            "externalDecodes" => me.web_external_decodes(),
            "roster" => me.web_roster(),
            "map" => me.web_map(q.get("all").map(String::as_str) == Some("1")),
            "waterfall" => me.rx.web_waterfall(q.get("since").and_then(|s| s.parse().ok()).unwrap_or(0)),
            "stats" => me.web_stats(),
            "propagation" => me.web_propagation(),
            "psk" => me.web_psk(q.get("window").and_then(|s| s.parse().ok()).unwrap_or(3600.0), q.get("all").map(String::as_str) == Some("1")),
            "settings" => me.web_settings(local, &devices),
            "events" => me.web_events(),
            _ => return None,
        };
        // serde_json writes NaN and infinity as null, so a bad number can't break the page.
        serde_json::to_vec(&v).ok()
    }

    fn perform(&self, action: &str, value: Option<&str>, local: bool) -> ActionResult {
        let selection = value.and_then(|v| v.strip_prefix("soundOutput=")).filter(|_| local && action == "set");
        let outputs = selection.map(|_| outputs_for_settings());
        let mut me = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // This gate precedes all feature handlers, including local actions
        // which drop the station lock for file I/O.
        if me.shutting_down {
            return ActionResult::fail("QSO Studio is shutting down");
        }
        if !local && (!me.s.web_enabled || !remote_control(action, value)) {
            return ActionResult::fail("Use QSO Studio on the station computer to change this");
        }
        if matches!(action, "catalogImport" | "catalogSave" | "catalogPin") {
            if !local || me.s.privacy_mode {
                return ActionResult::fail("The catalogue is available on the station computer with privacy mode off.");
            }
            let Some(catalog) = me.catalog.clone() else {
                return ActionResult::fail("The catalogue is unavailable.");
            };
            drop(me);
            return match value {
                Some(value) => match catalog.action(action, value) {
                    Ok(message) => ActionResult::ok_with(message),
                    Err(message) => ActionResult::fail(message),
                },
                None => ActionResult::fail("Catalogue action requires a value."),
            };
        }
        if me.beacon.is_some() && !beacon_action_allowed(action, value) {
            return ActionResult::fail("Stop the WSPR beacon before changing station controls.");
        }
        if me.wspr_blocks(action, value) {
            return ActionResult::fail("Stop WSPR before changing station controls.");
        }
        if me.sstv_blocks(action, value) {
            return ActionResult::fail(me.sstv_block_reason());
        }
        if me.js8_blocks(action, value) {
            return ActionResult::fail("Stop JS8 before changing station controls.");
        }
        match action {
            "beaconStart" if local => return me.beacon_start(value),
            "beaconStop" if value.is_none() => {
                me.beacon_stop();
                return ActionResult::ok();
            }
            "wsprDial" => return me.wspr_dial(value),
            "wsprReports" => return me.wspr_lookup(value),
            "wsprStart" => return me.wspr_start(value),
            "wsprStop" if value.is_none() => {
                me.wspr_stop();
                return ActionResult::ok();
            }
            "sstvStart" if local => return me.sstv_start(value),
            "sstvStop" if value.is_none() => {
                me.sstv_stop();
                return ActionResult::ok();
            }
            "sstvDelete" if local => return me.sstv_delete(value),
            "sstvReveal" if local => return me.sstv_reveal(value),
            "sstvSend" if local => return me.sstv_send(value),
            "js8Start" if local => return me.js8_start(value),
            "js8Stop" if value.is_none() => {
                me.js8_finish("JS8 stopped.");
                return ActionResult::ok();
            }
            "js8Cancel" if value.is_none() => {
                me.js8_halt();
                return ActionResult::ok();
            }
            "js8Send" if local => return me.js8_send(value),
            "js8Auto" if local => return me.js8_auto(value),
            "js8Log" if local => return me.js8_log(value),
            "js8Folder" if local => return me.js8_folder(),
            "verifyFox" => return match me.verify_fox(value.and_then(|v| v.parse().ok())) {
                Ok(()) => ActionResult::ok(),
                Err(reason) => ActionResult::fail(reason),
            },
            "superHoundEnable" => return match me.super_hound_enable(value.and_then(|v| v.parse().ok())) {
                Ok(()) => ActionResult::ok(),
                Err(reason) => ActionResult::fail(reason),
            },
            "superHoundCall" => return match me.super_hound_call(value.and_then(|v| v.parse().ok()), qso_common::now()) {
                Ok(()) => ActionResult::ok(),
                Err(reason) => ActionResult::fail(reason),
            },
            "superHoundDisable" if value.is_none() => {
                if me.super_hound.is_some() {
                    me.stop();
                }
                return ActionResult::ok();
            }
            "scoutStart" => return match me.scout_start(value.unwrap_or("")) {
                Ok(()) => ActionResult::ok(),
                Err(reason) => ActionResult::fail(reason),
            },
            "scoutStop" => {
                me.scout_stop("Survey stopped.", true);
                return ActionResult::ok();
            }
            "scoutVerify" => return match me.scout_verify() {
                Ok(()) => ActionResult::ok(),
                Err(reason) => ActionResult::fail(reason),
            },
            _ => {}
        }
        if action.starts_with("award") {
            if !local { return ActionResult::fail("Use the station computer to manage confirmations."); }
            return crate::awards::perform(&self.inner, me, action, value);
        }
        if action.starts_with("qrz") {
            if !local { return ActionResult::fail("Use the station computer to manage QRZ sync."); }
            return crate::qrz::perform(&self.inner, me, action, value);
        }
        if action.starts_with("lotw") && !matches!(action, "lotwRetry" | "lotwUploadLog") {
            // Certificates, keys and locations: the station computer only, and files are
            // read and written without the station lock.
            if !local {
                return ActionResult::fail("Use QSO Studio on the station computer to manage LoTW certificates.");
            }
            let lotw = me.lotw.clone();
            drop(me);
            return match lotw.perform(action, value) {
                Ok(message) => ActionResult::ok_with(message),
                Err(message) => ActionResult::fail(message),
            };
        }
        if action.starts_with("pota") {
            return me.pota_action(action, value);
        }
        if action.starts_with("goal") {
            return crate::goals::perform(&self.inner, me, action, value);
        }
        if matches!(action, "historySet" | "historyClear") {
            return me.history_action(action, value);
        }
        // During receive-only operation, let web_perform reject audio controls
        // under the same lock as the other station controls.
        if !me.scout.locked() {
            if let (Some(output), Some(devices)) = (selection, outputs) {
                return me.set_sound_output(output, &devices);
            }
            if action == "testSound" {
                if files::simulate() {
                    return ActionResult::ok_with("Audio is silent in a dry run");
                }
                let (name, output, radio) = (me.s.log_sound.clone(), me.s.sound_output.clone(), me.s.audio_out.clone());
                drop(me);
                return match sound::play(&name, &output, &radio) {
                    Ok(_) => ActionResult::ok(),
                    Err(reason) if local => ActionResult::fail(reason),
                    Err(_) => ActionResult::fail("Check the application sound output on the station computer"),
                };
            }
        }
        me.web_perform(action, value)
    }
}

/// The immediate stop controls and privacy activation remain available at all times.
fn beacon_action_allowed(action: &str, value: Option<&str>) -> bool {
    matches!(action, "beaconStop" | "halt" | "stop" | "disconnect" | "dismissNotice" | "dismissSwr")
        || (action == "set" && value == Some("privacyMode=1"))
}

/// The phone can operate a configured station. New actions and settings stay local
/// until explicitly reviewed for use from the network.
fn remote_control(action: &str, value: Option<&str>) -> bool {
    match action {
        "wsprStop" | "beaconStop" | "sstvStop" | "js8Stop" | "js8Cancel" if value.is_none() => true,
        "goalActivate" | "goalPause" | "scoutStop" => true,
        "set" => matches!(value.and_then(|s| s.split_once('=')).map(|(key, _)| key),
            Some("txFirst" | "cqWord" | "maxCalls" | "maxCallsFT4" | "maxCallsFT2" | "watchdogMinutes" | "rosterMinutes"
                | "txMaxHz" | "depth" | "attenuation" | "txDelay" | "skipWorked" | "dxOnly" | "autoClearFreq"
                | "splitFakeIt" | "alertNewCountry" | "soundOnLog" | "logSound")),
        "start" | "callCQ" | "stop" | "halt" | "skip" | "manual" | "strategy" | "mode" | "band"
        | "txFreq" | "rxFreq" | "clearSpot" | "call" | "callStation" | "tune" | "autotune"
        | "dismissNotice" | "dismissSwr" | "refreshPropagation" | "testSound" => true,
        "refreshPSK" => value.is_none(),
        _ => false,
    }
}

#[test]
fn remote_controls_preserve_operating_access_and_protect_setup() {
    for action in ["start", "stop", "halt", "call", "tune", "band", "goalActivate", "goalPause"] {
        assert!(remote_control(action, None), "{action}");
    }
    assert!(remote_control("set", Some("depth=2")));
    assert!(!remote_control("set", Some("decoderChoice=jtdx")));
    assert!(remote_control("refreshPSK", None));
    assert!(remote_control("sstvStop", None));
    assert!(remote_control("js8Stop", None) && remote_control("js8Cancel", None));
    for action in ["sstvStart", "sstvDelete", "sstvReveal", "sstvSend", "js8Start", "js8Send", "js8Auto", "js8Log", "js8Folder"] {
        assert!(!remote_control(action, Some("20m")), "{action}");
    }
    assert!(!remote_control("refreshPSK", Some("K1ABC")));
    for action in ["goalSave", "goalSaveList", "goalPin", "goalPreview", "goalDelete", "goalRestart", "goalPreference", "historySet", "historyClear"] {
        assert!(!remote_control(action, None), "{action}");
    }
    for key in ["myCall", "myGrid", "serialPort", "rigAddress", "audioOut", "soundOutput", "swrLimit", "lotwUpload", "privacyMode", "webEnabled", "fieldBatterySaver", "future"] {
        assert!(!remote_control("set", Some(&format!("{key}=1"))), "{key}");
    }
    for action in ["potaStart", "potaEnd", "potaConfirmPartner", "potaClearPartner", "potaRefreshSpots", "potaRefreshSummitSpots",
        "potaResume", "potaClearDraft", "potaShareProgress"] {
        assert!(!remote_control(action, None), "{action}");
    }
    for action in ["verifyFox", "superHoundEnable", "superHoundCall", "superHoundDisable",
        "connect", "importWSJTX", "openLogFolder", "reloadLog", "lotwUploadLog", "future"] {
        assert!(!remote_control(action, None), "{action}");
    }
}

fn opt<T: Into<Value>>(v: Option<T>) -> Value {
    v.map(Into::into).unwrap_or(Value::Null)
}

/// The computer, as the page names it ("plays on this computer").
fn host_name() -> &'static str {
    "this computer"
}

impl Inner {
    fn web_scout(&self, local: bool) -> Value {
        let mode = self.mode();
        let fx4cr = self.fx4cr_profile();
        let bands = Bands::all().iter().filter_map(|b| Bands::dial(b.name, mode)
            .filter(|&hz| !fx4cr || qso_radio::rig::fx4cr::supports_tx(hz))
            .map(|hz| json!({"band": b.name, "dialHz": hz}))).collect::<Vec<_>>();
        let mut survey = self.scout.snapshot(&self.scout_goal());
        if let Some(object) = survey.as_object_mut() {
            let rows = self.scout.preview().iter().filter(|_| !self.s.privacy_mode).map(|d| json!({
                "utc": d.utc(), "band": d.band(), "freq": d.freq, "snr": d.snr,
                "message": self.redact(&d.message),
            })).collect();
            object.insert("preview".into(), Value::Array(rows));
        }
        json!({
            "mode": mode.name(), "dialHz": self.radio.receive_reading().map(|r| r.hz),
            "readiness": self.scout_readiness(), "simulated": files::simulate(), "local": local,
            "bands": bands, "survey": survey,
        })
    }

    // MARK: State (the Dashboard, every second)

    pub(crate) fn fx4cr_profile(&self) -> bool {
        self.s.rig_type == RigKind::Fx4cr || self.radio.is_fx4cr()
    }

    fn web_state(&self, local: bool) -> Value {
        let now = qso_common::now();
        let m = self.mode();
        let slot = m.slot(now);
        let t = self.engine.target().cloned();
        let super_contact = self.super_hound.as_ref().and_then(|s| s.contact.as_ref());
        let working = t.is_some() || super_contact.is_some();
        let contact_call = super_contact.map(|c| c.target.call.clone())
            .or_else(|| t.as_ref().map(|t| t.call.clone()))
            .or_else(|| self.qsos.first().map(|q| q.call.clone())).unwrap_or_default();
        let band = self.band();
        let dial = self.dial_hz();
        let fx4cr = self.fx4cr_profile();
        let bands: Vec<_> = Bands::all().iter()
            .filter(|b| if m == FtxMode::Ft2 {
                self.s.dial(b.name, m).is_some_and(|hz| !fx4cr || qso_radio::rig::fx4cr::supports_tx(hz))
            } else {
                !fx4cr || qso_radio::rig::fx4cr::supports_tx(b.ft8)
            })
            .map(|b| b.name).collect();

        let (radio_state, radio_text) = match self.radio.state() {
            RadioState::Connected(rig) => ("connected", rig),
            RadioState::Failed(why) => ("failed", why),
            _ => (
                "disconnected",
                if self.wsjtx_running { "WSJT-X is running and owns the radio".into() } else { "Not connected".into() },
            ),
        };

        let mut audio = json!({"ok": false, "title": "", "detail": "", "name": "", "level": self.rx.level_db()});
        match self.rx.state() {
            // Only exact zeros since it opened: on macOS that's what an input gives an app that
            // isn't allowed the microphone (a real radio codec always has some noise).
            RxState::Running(name) if self.rx.status().all_zero => {
                audio["name"] = name.into();
                if cfg!(target_os = "macos") {
                    audio["title"] = "Microphone access is off".into();
                    audio["detail"] = permission_hint().into();
                } else {
                    audio["title"] = "No sound from the radio".into();
                    audio["detail"] = "The input is open but silent: check the radio's USB audio and the input level.".into();
                }
            }
            RxState::Running(name) => {
                audio["ok"] = true.into();
                audio["name"] = name.into();
            }
            RxState::Off if files::simulate() => {
                audio["title"] = "Audio disabled for dry run".into();
            }
            RxState::Off => {
                audio["title"] = "Audio is off".into();
                audio["detail"] = "Pick the radio's audio input in Settings › Audio.".into();
            }
            RxState::Asking => {
                audio["title"] = "Waiting for microphone permission…".into();
                audio["detail"] = "The system asks once, on this computer.".into();
            }
            RxState::Denied => {
                audio["title"] = "Microphone access is off".into();
                audio["detail"] = permission_hint().into();
            }
            RxState::NoDevice(n) => {
                audio["title"] = "Audio input not found".into();
                audio["detail"] = if n.is_empty() { "Pick an input in Settings › Audio.".to_string() } else { format!("“{n}” isn't connected.") }.into();
            }
            RxState::Failed(why) => {
                audio["title"] = why.into();
                audio["detail"] = "Pick another input in Settings › Audio.".into();
            }
        }

        let headline = if self.tuner_started.is_some() {
            if self.radio.tuner_tuning() { "Antenna tuner tuning…".to_string() } else { "Radio transmitting by itself".into() }
        } else if self.running || self.super_hound.is_some() {
            self.redact(&self.phase)
        } else if !self.radio_connected() {
            self.source_line()
        } else if self.s.manual_control {
            "Manual · pick a station to call".into()
        } else {
            "Ready".into()
        };
        let mut sub = vec![m.name().to_string(), band.clone(), format!("{:.3} MHz", dial as f64 / 1e6)];
        if let (Some(p), true) = (self.radio.power_w(), self.radio_connected()) {
            sub.push(format!("{} W", p as i64));
        }
        let meters = if self.radio.transmitting() || self.tuner_busy() {
            let mut bits = vec![];
            if let Some(po) = self.radio.po_meter() {
                bits.push(format!("PO {po}%"));
            }
            if let Some(alc) = self.radio.alc_meter() {
                bits.push(format!("ALC {alc}%"));
            }
            if let Some(s) = self.radio.swr() {
                bits.push(format!("SWR {s:.1}"));
            }
            bits.join(" · ")
        } else {
            self.last_tx_report.clone()
        };
        let mut split = vec![format!("{} CQ", self.run_qsos), format!("{} answered", self.hunt_qsos)];
        let manual = self.manual_qsos as usize + self.js8_qsos.len();
        if manual > 0 {
            split.push(format!("{manual} manual"));
        }

        let mut contact = json!({
            "title": if working { "Working" } else if contact_call.is_empty() { "Contact" } else { "Last contact" },
            "call": contact_call, "working": working,
        });
        if !contact_call.is_empty() {
            contact["country"] = self.cty.entity(&contact_call).map(|e| e.name.clone()).unwrap_or_default().into();
            contact["region"] = self.region(&contact_call, true).unwrap_or_default().into();
        }
        if let Some(t) = &t {
            contact["step"] = Self::step_text(t.step).into();
            contact["path"] = self.target_path_line().unwrap_or_default().into();
            contact["sent"] = t.sent.clone().into();
            contact["rcvd"] = t.rcvd.clone().into();
            contact["manual"] = t.manual.into();
            contact["tries"] = t.tries.into();
            contact["freq"] = t.freq.into();
        }
        if let Some(c) = super_contact {
            contact["step"] = self.phase.clone().into();
            contact["manual"] = true.into();
            contact["freq"] = c.freq.into();
        }
        let exchange: Vec<Value> = if contact_call.is_empty() {
            vec![]
        } else {
            self.exchange(&contact_call, 12)
                .iter()
                .map(|r| json!({"sent": r.kind == Kind::Mine, "utc": r.utc, "message": self.redact(&r.message), "snr": opt(r.snr)}))
                .collect()
        };
        let tune_left = (TUNE_LIMIT - (now - self.tune_started.unwrap_or(now))).max(0.0) as i64;
        let recent = self.recent_tuner_result();
        let tb = self.tuner_busy();
        let stats = &self.stats;
        let clock = self.clock_dt().map(|(dt, count)| json!({"dt": dt, "count": count})).unwrap_or(Value::Null);
        let psk_version = if self.s.field_battery_saver {
            self.psk.version() as f64
        } else {
            self.psk.last_fetch().unwrap_or(0.0)
        };
        json!({
            "now": now, "local": local, "privacy": self.s.privacy_mode, "appVersion": env!("CARGO_PKG_VERSION"),
            "fieldBatterySaver": self.s.field_battery_saver,
            "station": {"call": self.shown_call(), "grid": self.shown_grid()},
            "goal": self.web_goal(),
            "lotwNotice": crate::awards::sync::notice(self, local),
            "receiveDialHz": self.radio.dial_hz(),
            "superHound": {
                "enabled": self.super_hound.is_some(), "available": local && self.super_hound_available(),
                "candidates": if local { self.super_hound_candidates(now) } else { vec![] },
                "working": super_contact.is_some(),
            },
            "scout": self.scout.summary(files::simulate()),
            "wspr": self.wspr_state(now, local),
            "sstv": self.sstv_state(),
            "js8": self.js8_state(),
            "pota": self.pota.state(&self.s, now, local),
            "versions": {
                "goals": self.goal_version(), "awards": self.awards.revision(),
                "paths": self.history.version(now, self.receive_epoch()),
                "scout": self.scout.version,
                "js8": if !self.s.privacy_mode { self.js8_versions() } else { 0 },
                "sstv": if !self.s.privacy_mode { self.sstv_versions() } else { 0 },
                "wspr": if !self.s.privacy_mode { self.wspr_version.wrapping_add(self.wspr_history.version()).wrapping_add(self.wspr_reports.version()) } else { 0 },
                "rows": self.rows.back().map(|r| r.id.to_string()).unwrap_or_default(),
                "preview": self.preview_rows(now).iter().chain(self.early_rows(now)).map(|r| r.id).max().map(|id| id.to_string()).unwrap_or_default(),
                "externalDecodes": self.external_rx.as_ref().map_or(0, |rx| rx.version)
                    .wrapping_add(self.superfox_rx.as_ref().map_or(0, |rx| rx.version()))
                    .wrapping_add(self.sfrx.as_ref().map_or(0, |rx| rx.version)),
                "log": format!("{}|{}|{}|{}", stats.total, self.session_qsos().count(), stats.entries.first().map(|e| e.date).unwrap_or(0.0), self.goals.evidence_version()),
                "events": self.events.front().map(|e| e.id.to_string()).unwrap_or_default(),
                "settings": if local { self.settings_version.wrapping_add(self.lotw.version()) } else { self.settings_version },
                "psk": psk_version,
            },
            "radio": {"state": radio_state, "text": radio_text, "port": self.s.rig_config().place()},
            "decodeMs": self.last_decode_ms,
            "connected": self.radio_connected(),
            "followingWSJTX": self.wsjtx_dial_hz > 0 && !self.radio_connected(),
            "running": self.running, "manual": self.s.manual_control, "opMode": self.op_mode().id(),
            "opModes": OpMode::ALL.iter().map(|m| json!({"id": m.id(), "label": m.label(), "detail": m.detail()})).collect::<Vec<_>>(),
            "canStart": self.can_start(),
            "beacon": self.beacon_state(),
            "startWhy": if self.can_start() { "".into() } else if self.beacon.is_some() { "Stop the WSPR beacon before operating FT".into() } else if self.super_hound.is_some() { "Choose a recent SuperFox decode in Band Activity".into() } else if self.wspr_locked() { "Stop WSPR before operating".into() } else if self.sstv_sending() { "Stop sending the SSTV picture before operating".into() } else if self.sstv_active() { "Stop the SSTV monitor before operating".into() } else if self.js8.is_some() { "Stop JS8 before operating".into() } else if self.on_wspr_dial() { "Select a QSO frequency to leave the WSPR dial".into() }
                else if !self.radio_connected() { "Connect the radio to transmit".into() }
                else if m == FtxMode::Ft2 && !self.ft2_tx_dial_ready() { "Select an FT2 preset or set a custom FT2 dial".into() }
                else if m == FtxMode::Ft2 && !self.ft2_tx_delay_ready() { "Set Tx delay to 0.4 s or less for FT2".into() }
                else if let Some(why) = self.tx_hold() { why }
                else { String::from("Set your callsign and grid in Settings") },
            "headline": headline, "subline": sub.join(" · "),
            "txText": self.redact(&self.tx_text), "transmitting": self.transmitting, "tuning": self.tuning, "tuneLeft": tune_left,
            "tuner": {
                "supported": !fx4cr, "busy": tb, "atu": self.radio.tuner_tuning(), "starting": self.tuner_requested_at.is_some() && !tb,
                "seconds": self.tuner_started.map(|s| (now - s).max(0.0) as i64).unwrap_or(0),
                "swr": if tb || self.tuning { self.radio.swr().unwrap_or(-1.0) } else { -1.0 },
                "po": if tb || self.tuning { self.radio.po_meter().map(|p| p as i64).unwrap_or(-1) } else { -1 },
                "result": recent.map(|r| tuner_text(&r)).unwrap_or_default(),
                "resultSWR": recent.and_then(|r| r.swr).unwrap_or(-1.0),
                "resultWarn": recent.and_then(|r| r.swr).unwrap_or(0.0) > 2.0,
            },
            "mode": {"name": m.name(), "period": m.period(), "txStart": m.tx_start(), "txDuration": m.tx_duration(),
                     "decodeAt": m.decode_at(), "earlyAt": qso_ftx::EarlyDecoder::at(m), "bandwidth": m.bandwidth()},
            "ft2DialReady": m == FtxMode::Ft2 && self.ft2_tx_dial_ready(),
            "modes": FtxMode::ALL.iter().map(|m| m.name()).collect::<Vec<_>>(),
            "slot": slot, "txSlots": (-1..=2).map(|d| self.is_tx_slot(slot + d)).collect::<Vec<_>>(),
            "band": band, "bands": bands, "bandKnown": bands.contains(&band.as_str()),
            "txFreq": self.s.tx_freq, "rxFreq": self.s.rx_freq,
            "meters": meters,
            "clockDT": clock,
            "counts": {"today": stats.today, "session": self.session_qsos().count(), "lastHour": self.last_hour_qsos(),
                       "split": split.join(" · "), "total": stats.total, "countries": stats.entities},
            "notice": self.notice.clone().unwrap_or_default(),
            "swrAlert": self.swr_alert.as_ref().map(|a| json!({
                "id": a.id.to_string(), "at": a.at, "swr": a.swr, "limit": a.limit, "band": a.band,
                "dialHz": a.dial_hz, "soundedOn": local.then_some(&a.sounded_on),
            })),
            "audio": audio,
            "qsoCall": self.qso_call(),
            "contact": contact,
            "exchange": exchange,
            "events": self.events.iter().take(20).map(|e| json!({"t": fmt::local(e.time, "%H:%M"), "text": self.redact(&e.text)})).collect::<Vec<_>>(),
            "dxOnly": self.s.dx_only,
            "myCountry": self.cty.entity(&self.s.my_call).map(|e| e.name.clone()).unwrap_or_default(),
            "callers": self.calling_me().iter().map(|r| self.web_row(r)).collect::<Vec<_>>(),
            "cqs": self.new_cqs().iter().map(|r| self.web_row(r)).collect::<Vec<_>>(),
        })
    }

    /// A line in Calling You / CQs Now.
    fn web_row(&self, r: &DecodeRow) -> Value {
        let (reason, grid, lists) = self.goal_row(r.decode.as_ref(), &r.call, &r.country);
        json!({
            "goalReason": reason, "goalGrid": grid, "watchlists": lists,
            "id": r.id.to_string(), "call": r.call, "snr": opt(r.snr), "country": r.country, "dx": self.is_dx(&r.call),
            "region": self.region(&r.call, false).unwrap_or_default(), "workedBand": r.worked_band,
            "badge": if r.new_country { "NEW" } else if r.new_country_band { "BAND" } else if r.new_grid { "GRID" } else { "" },
            "directed": CqInfo::parse(&r.message).and_then(|c| c.directed).unwrap_or_default(),
            "message": self.redact(&r.message),
            "working": Calls::same(&r.call, &self.qso_call()), "heard": DecodeRow::clock(&r.utc), "dt": opt(r.dt),
        })
    }

    // MARK: Band Activity

    fn web_external_decodes(&self) -> Value {
        let rx = self.external_rx.as_ref();
        let mut rows = Vec::new();
        if !self.s.privacy_mode {
            rows.extend(rx.iter().flat_map(|rx| rx.rows.iter()).map(|row| json!(row)));
            rows.extend(self.superfox_rx.iter().flat_map(|rx| rx.rows()).map(|row| json!(row)));
            rows.extend(self.sfrx.iter().flat_map(|rx| rx.rows.iter().cloned()));
        }
        json!({"port": rx.map(|rx| rx.port), "superFoxRxEnabled": self.superfox_rx.is_some(),
            "sfrxEnabled": self.sfrx.is_some(), "sfrxFailed": self.sfrx.as_ref().is_some_and(|rx| rx.failed), "rows": rows})
    }

    fn web_decodes(&self) -> Value {
        let rx = self.s.rx_freq;
        let q = self.qso_call();
        let now = qso_common::now();
        let preview = self.preview_rows(now);
        // Early rows belong to the period being received, after any late rows of the last one.
        let early = self.early_rows(now);
        let n = self.rows.len() + preview.len() + early.len();
        let rows: Vec<Value> = self
            .rows
            .iter()
            .map(|r| (r, false, false))
            .chain(preview.iter().map(|r| (r, true, false)))
            .chain(early.iter().map(|r| (r, true, true)))
            .skip(n.saturating_sub(400))
            .map(|(r, pending, early)| {
                json!({
                    "id": r.id.to_string(), "slot": r.slot, "utc": r.utc, "band": r.band, "mode": r.mode.name(),
                    "snr": opt(r.snr), "dt": opt(r.dt), "freq": r.freq,
                    "message": self.redact(&r.message), "kind": r.kind.name(), "call": if r.kind == Kind::Mine { "" } else { r.call.as_str() },
                    "country": r.country, "newCountry": r.new_country, "newCountryBand": r.new_country_band, "workedBand": r.worked_band,
                    "dx": self.is_dx(&r.call),
                    "rx": (r.freq - rx).abs() <= 10 || r.kind == Kind::ToMe || r.kind == Kind::Mine || Calls::same(&r.call, &q),
                    "canCall": r.decode.is_some(), "preview": pending, "late": pending && !early && self.preview_is_late(), "early": early,
                })
            })
            .collect();
        json!({"rxFreq": rx, "rows": rows})
    }

    // MARK: Call Roster

    fn web_roster(&self) -> Value {
        // Distance and heading are measured from home: in privacy mode they'd place us.
        let private = self.s.privacy_mode;
        json!({
            "minutes": self.s.roster_minutes, "band": self.band(), "mode": self.mode().name(),
            "entries": self.roster.iter().map(|e| {
                let (reason, grid, lists) = self.goal_row(Some(&e.decode), &e.call, &e.country);
                json!({
                "goalReason": reason, "goalGrid": grid, "watchlists": lists,
                "call": e.call, "kind": e.kind.name(), "tag": e.tag().unwrap_or(""), "newCountry": e.new_country,
                "newCountryBand": e.new_country_band, "newGrid": e.new_grid, "country": e.country, "dx": self.is_dx(&e.call),
                "region": self.region(&e.call, false).unwrap_or_default(),
                "grid": e.grid,
                "dist": if private { Value::Null } else { e.km.map(fmt::distance).unwrap_or_default().into() },
                "heading": if private { Value::Null } else { e.bearing.map(|b| format!("{}° {}", b.round() as i64, Geo::compass(b))).unwrap_or_default().into() },
                "snr": e.snr, "freq": e.freq, "lotw": e.lotw, "message": self.redact(&e.message), "workedBand": e.worked_band,
                "workedAny": e.worked_any, "heardAt": e.last_heard, "heard": fmt::local(e.last_heard, "%H:%M:%S"),
            })}).collect::<Vec<_>>(),
        })
    }

    // MARK: Map

    fn web_map(&self, all_bands: bool) -> Value {
        let ll = |c: qso_common::Coord| json!([c.lat, c.lon]);
        let target = self.qso_call();
        let band = self.band();
        let heard: Vec<_> = self.roster.iter().filter(|e| !e.grid.is_empty()).collect();
        let heard_calls: HashSet<&str> = heard.iter().map(|e| e.call.as_str()).collect();
        let mut out = Map::new();
        out.insert("band".into(), band.clone().into());
        out.insert("grids".into(), self.worked_grids(if all_bands { None } else { Some(&band) }).into());
        // Privacy mode: no home position, and nothing measured from it.
        let private = self.s.privacy_mode;
        let home = self.home().filter(|_| !private);
        out.insert("home".into(), home.map_or(Value::Null, |h| json!({"call": self.shown_call(), "at": ll(h)})));
        if let (Some(t), Some(p)) = (self.engine.target(), self.target_coordinate()) {
            out.insert("target".into(), json!({"call": t.call, "at": ll(p)}));
        }
        let heard_v: Vec<Value> = heard
            .iter()
            .filter_map(|s| {
                let p = Geo::place(&s.call, &s.grid)?;
                let (reason, grid, lists) = self.goal_row(Some(&s.decode), &s.call, &s.country);
                let is_target = Calls::same(&s.call, &target);
                let mut info = format!("{}{} · {} dB", s.call, if s.country.is_empty() { String::new() } else { format!(" · {}", s.country) }, s.snr);
                if let Some(km) = s.km.filter(|_| !private) {
                    info += &format!(" · {}", fmt::distance(km));
                }
                if let Some(t) = s.tag() {
                    info += &format!(" · {t}");
                }
                if s.worked_band {
                    info += " · worked today";
                }
                Some(json!({
                    "call": s.call, "at": ll(p), "kind": s.kind.name(), "workedBand": s.worked_band,
                    "goalReason": reason, "goalGrid": grid, "watchlists": lists,
                    "ringed": s.tag().is_some(), "isTarget": is_target, "dx": self.is_dx(&s.call),
                    "labelled": is_target || s.kind == Kind::ToMe || s.new_country || s.new_country_band,
                    "info": info, "message": self.redact(&s.message),
                }))
            })
            .collect();
        out.insert("heard".into(), heard_v.into());
        let others: Vec<Value> = self
            .other_qsos()
            .iter()
            .map(|q| {
                json!({"a": q.a, "b": q.b, "aAt": ll(q.a_at), "bAt": ll(q.b_at), "bExact": q.b_exact,
                       "dx": self.is_dx(&q.a) || self.is_dx(&q.b),
                       "bHeard": heard_calls.contains(q.b.as_str()), "message": self.redact(&q.message)})
            })
            .collect();
        out.insert("others".into(), others.into());
        let pins: Vec<Value> = self
            .todays_contacts()
            .iter()
            .filter(|p| !heard_calls.contains(p.call.as_str()) && !Calls::same(&p.call, &target))
            .map(|p| {
                let mut bits = vec![format!("{} · worked {} UTC on {}", p.call, fmt::utc(p.time, "%H:%M"), p.band)];
                if !p.country.is_empty() {
                    bits.push(p.country.clone());
                }
                if let Some(km) = p.km.filter(|_| !private) {
                    bits.push(fmt::distance(km) + &p.bearing.map(|b| format!(" {}", Geo::compass(b))).unwrap_or_default());
                }
                bits.push(format!("sent {}, rcvd {}", p.sent, p.rcvd));
                json!({"call": p.call, "at": ll(p.at), "info": bits.join(" · ")})
            })
            .collect();
        out.insert("pins".into(), pins.into());
        Value::Object(out)
    }

    // MARK: Log, statistics, propagation, PSK Reporter

    fn web_stats(&self) -> Value {
        qso_data::stats_json(&self.stats, &self.session_info(), qso_common::now())
    }

    fn session_info(&self) -> qso_data::SessionInfo {
        qso_data::SessionInfo {
            session_start: self.session_start,
            qsos: self.session_qsos().map(|q| (q.call.clone(), q.start)).collect(),
            run_qsos: self.run_qsos as usize,
            hunt_qsos: self.hunt_qsos as usize,
            manual_qsos: self.manual_qsos as usize + self.js8_qsos.len(),
            last_hour_qsos: self.last_hour_qsos(),
            answers_sent: self.answers_sent as usize,
        }
    }

    fn web_propagation(&self) -> Value {
        if files::simulate() || self.s.field_battery_saver {
            qso_data::propagation_json_from(&self.space.snapshot(), self.home(), &self.band(), qso_common::now())
        } else {
            qso_data::propagation_json(&self.space, self.home(), &self.band())
        }
    }

    fn web_psk(&self, window: f64, all_bands: bool) -> Value {
        // Our own decodes and transmissions, for "both ways": who we hear, and how well.
        let rows: Vec<qso_data::OwnDecode> = self
            .rows
            .iter()
            .map(|r| qso_data::OwnDecode { call: r.call.clone(), band: r.band.clone(), snr: r.snr, slot: r.slot, mode: r.mode, mine: r.kind == Kind::Mine })
            .collect();
        let band = self.band();
        let st = qso_data::PskStation { my_call: &self.s.my_call, band: &band, rows: &rows, last_tx_at: self.last_tx_at };
        let home = self.home().filter(|_| !self.s.privacy_mode);
        if files::simulate() {
            qso_data::psk_json_from(&self.psk.snapshot(), &st, window, all_bands, home, &self.shown_call(), qso_common::now())
        } else if self.s.field_battery_saver {
            qso_data::psk_json_from(&self.psk.snapshot_for(&self.s.my_call), &st, window, all_bands, home, &self.shown_call(), qso_common::now())
        } else {
            qso_data::psk_json(&self.psk, &st, window, all_bands, home, &self.shown_call())
        }
    }

    // MARK: Activity

    fn web_events(&self) -> Value {
        json!({"events": self.events.iter().map(|e| json!({"t": fmt::local(e.time, "%H:%M:%S"), "text": self.redact(&e.text)})).collect::<Vec<_>>()})
    }

    // MARK: Settings

    /// Settings' radio section: what's chosen, and what there is to choose from.
    fn web_radio(&self, text: String, ports: Vec<Value>, found: &Devices) -> Value {
        let kind = self.s.rig_type;
        let port = found.hamlib_port.filter(|(model, _)| *model == self.s.hamlib_model).map_or(PortType::Serial, |(_, port)| port);
        // Only what this type needs is offered: the serial port, rigctld's address, or both.
        let (serial, address) = match kind {
            RigKind::Rigctld => (false, true),
            RigKind::Hamlib => match port {
                PortType::Serial => (true, false),
                PortType::Network => (false, true),
                PortType::Other => (false, false),
            },
            _ => (true, false),
        };
        json!({
            "connected": self.radio_connected(), "text": text,
            "kind": kind.name(), "fx4cr": self.fx4cr_profile(), "kinds": RIG_TYPES.iter().map(|(id, label)| json!({"id": id, "label": label})).collect::<Vec<_>>(),
            "serial": serial, "port": shown_port(&self.s.serial_port, &found.port_infos), "baud": self.s.baud, "bauds": BAUDS, "ports": ports, "portHint": port_hint(),
            "civ": self.s.civ_address,
            "hamlibFound": kind.is_hamlib() && found.hamlib_found, "hamlibModel": if self.s.hamlib_model == 0 { String::new() } else { self.s.hamlib_model.to_string() }, "hamlibModels": if kind == RigKind::Hamlib { found.hamlib_models.as_slice() } else { &[] },
            "hamlibNote": found.hamlib_note,
            "address": address, "rigAddress": self.s.rig_address,
            "addressHint": if kind == RigKind::Rigctld { "127.0.0.1:4532" } else { "127.0.0.1:12345" },
            "ptt": self.s.ptt_method.name(), "pttPort": shown_port(&self.s.ptt_port, &found.port_infos),
            "canConnect": self.radio_reachable() && !self.wsjtx_running, "connectAtLaunch": self.s.connect_at_launch,
            "swrLimit": self.s.swr_limit,
        })
    }

    /// Why Connect can't be pressed yet.
    fn radio_missing(&self) -> &'static str {
        match self.s.rig_type {
            RigKind::Hamlib if self.s.hamlib_model == 0 => "Choose your radio's model first",
            RigKind::Hamlib if self.s.serial_port.is_empty() && self.s.rig_address.is_empty() => "Choose the radio's port (or address) first",
            RigKind::Rigctld => "Enter rigctld's address first",
            _ if self.s.serial_port.is_empty() => "Choose the radio's serial port first",
            _ => "The radio's port isn't there: is it plugged in?",
        }
    }

    fn set_sound_output(&mut self, output: &str, devices: &[DeviceInfo]) -> ActionResult {
        // Allow returning to the system default even if it is currently unsafe or missing.
        if !output.is_empty() {
            if let Err(reason) = sound::resolve(devices, output, &self.s.audio_out) {
                return ActionResult::fail(reason);
            }
        }
        self.s.sound_output = output.into();
        if !sound::names(output).contains(&self.s.log_sound.as_str()) {
            self.s.log_sound = sound::default_name(output).into();
        }
        self.save("soundOutput");
        ActionResult::ok()
    }

    fn web_settings(&self, local: bool, found: &Devices) -> Value {
        let devices = found.outputs.as_slice();
        let radio_text = match self.radio.state() {
            RadioState::Connected(rig) => format!("{rig} connected · {:.3} MHz", self.radio.dial_hz() as f64 / 1e6),
            RadioState::Failed(why) => why,
            _ => {
                if self.wsjtx_running {
                    "WSJT-X is running and owns the radio. Quit it and QSO Studio connects.".into()
                } else {
                    "Not connected".into()
                }
            }
        };
        let simulated = files::simulate();
        let (ports, inputs, outputs): (Vec<Value>, Vec<Value>, Vec<Value>) = if simulated || !local {
            (Vec::new(), Vec::new(), Vec::new())
        } else {
            (found.ports.clone(), found.inputs.clone(), devices.iter().map(|d| json!({"id": d.name, "label": d.name})).collect())
        };
        // Remembered from the last look (no files are read under the station lock). Looks again
        // in the background when that was over 30 seconds ago, so TQSL changes show up.
        let locations = if simulated || !local { Vec::new() } else { self.lotw.tqsl_locations() };
        if local && !simulated {
            self.lotw.refresh_tqsl_soon();
        }
        use crate::settings::DecoderChoice;
        let decoder = if self.native_only {
            "Native (environment override)"
        } else if self.mode() == FtxMode::Ft2 {
            "Native (FT2)"
        } else if self.decoder_in_use.is_empty() {
            match self.decoder_choice(self.mode()) {
                DecoderChoice::Native => "Native",
                DecoderChoice::Jtdx if qso_ftx::JtdxDecoder::executable().is_some() => "JTDX CE",
                DecoderChoice::Jtdx => "Native (JTDX CE unavailable)",
                DecoderChoice::Wsjtx if qso_ftx::JT9Decoder::executable().is_some() => "WSJT-X (jt9)",
                DecoderChoice::Wsjtx => "Native (WSJT-X unavailable)",
                DecoderChoice::Hybrid if qso_ftx::JT9Decoder::executable().is_some() => "WSJT-X + Native",
                DecoderChoice::Hybrid => "Native",
            }
        } else {
            &self.decoder_in_use
        };
        json!({
            "hostName": host_name(), "local": local,
            "history": local.then(|| self.history.web_summary(self.s.privacy_mode)),
            "wsjtxFound": local && !simulated && qso_common::paths::wsjtx_ini().exists(),
            "station": {"call": if self.s.privacy_mode { self.shown_call() } else { self.s.my_call.clone() },
                        "grid": if self.s.privacy_mode { self.shown_grid() } else { self.s.my_grid.clone() }},
            "radio": if local { self.web_radio(radio_text, ports, found) } else { json!({"text": radio_text}) },
            "audio": {"in": local.then_some(&self.s.audio_in), "right": self.s.in_right, "out": local.then_some(&self.s.audio_out), "attenuation": self.s.attenuation,
                      "txDelay": self.s.tx_delay, "inputs": inputs, "outputs": outputs,
                      "sounds": local.then(|| sound_settings(devices, &self.s.sound_output, &self.s.audio_out))},
            "operating": {"txFirst": self.s.tx_first, "cqWord": self.s.cq_word, "maxCalls": self.s.max_calls, "maxCallsFT4": self.s.max_calls_ft4, "maxCallsFT2": self.s.max_calls_ft2,
                          "skipWorked": self.s.skip_worked, "dxOnly": self.s.dx_only, "autoClearFreq": self.s.auto_clear_freq, "splitFakeIt": self.s.split_fake_it,
                          "txMaxHz": self.s.tx_max_hz, "watchdogMinutes": self.s.watchdog_minutes, "rosterMinutes": self.s.roster_minutes,
                          "depth": self.s.depth, "decoder": decoder, "decoderChoice": self.s.decoder_choice},
            "log": {"path": if local { files::log_path().display().to_string() } else { String::new() }, "writeWSJTXLog": self.s.write_wsjtx_log, "soundOnLog": self.s.sound_on_log, "logSound": self.s.log_sound, "sounds": sound::names(&self.s.sound_output)},
            "lotw": local.then(|| {
                let own = self.lotw.native_locations();
                let route = match self.lotw.route(&self.s.lotw_location) {
                    Ok(qso_data::lotw::Route::Builtin) => "builtin",
                    Ok(qso_data::lotw::Route::Tqsl(_)) => "tqsl",
                    Err(_) => "none",
                };
                let mut choices: Vec<Value> = own
                    .iter()
                    .map(|l| json!({"id": l.name, "label": format!("{} · {}", l.name, l.call()), "source": "qsoStudio"}))
                    .collect();
                choices.extend(locations.into_iter().filter(|l| !own.iter().any(|o| o.name == l.name)).map(|l| {
                    json!({"id": l.name, "label": if l.call.is_empty() { l.name.clone() } else { format!("{} · {}", l.name, l.call) }, "source": "tqsl"})
                }));
                json!({"upload": self.s.lotw_upload, "location": self.s.lotw_location, "status": self.lotw.status(), "queued": self.lotw.queued(),
                     "busy": self.lotw.busy(), "storageFailed": self.lotw.storage_failed(),
                     "tqsl": !simulated && self.lotw.tqsl_installed(),
                     "tqslFolder": !simulated && self.lotw.tqsl_folder(),
                     "signer": self.lotw.signer(), "route": route,
                     "native": self.lotw.native_summary(&self.s.my_call, &self.s.lotw_location),
                     "locations": choices})
            }),
            "qrz": local.then(|| self.qrz.snapshot()),
            "alerts": {"alertNewCountry": self.s.alert_new_country, "privacyMode": self.s.privacy_mode},
            "web": {"urls": self.web_urls, "enabled": self.s.web_enabled},
            "fieldBatterySaver": self.s.field_battery_saver,
        })
    }

    // MARK: Controls

    pub fn web_perform(&mut self, action: &str, value: Option<&str>) -> ActionResult {
        if self.shutting_down {
            return ActionResult::fail("QSO Studio is shutting down");
        }
        if self.beacon.is_some() && !beacon_action_allowed(action, value) {
            return ActionResult::fail("Stop the WSPR beacon before changing station controls.");
        }
        if self.wspr_blocks(action, value) {
            return ActionResult::fail("Stop WSPR before changing station controls.");
        }
        if self.sstv_blocks(action, value) {
            return ActionResult::fail(self.sstv_block_reason());
        }
        if self.js8_blocks(action, value) {
            return ActionResult::fail("Stop JS8 before changing station controls.");
        }
        if self.super_hound.is_some() && matches!(action, "start" | "callCQ" | "call" | "callStation"
            | "tune" | "autotune" | "connect" | "mode" | "band" | "txFreq" | "clearSpot" | "strategy"
            | "manual" | "importWSJTX" | "set") && !(action == "set" && value == Some("privacyMode=1"))
        {
            return ActionResult::fail("Stop Super Hound before changing station controls.");
        }
        if self.super_hound.is_some() && action == "skip" {
            let call = self.qso_call();
            if !call.is_empty() && value.is_none_or(|target| Calls::clean(target) == call) {
                self.halt_tx();
            }
            return ActionResult::ok();
        }
        if (self.scout.locked() && matches!(action,
            "start" | "callCQ" | "call" | "callStation" | "tune" | "autotune" | "mode" | "band" | "ft2Dial" |
            "set" | "manual" | "strategy" | "importWSJTX" | "testSound" | "txFreq" | "rxFreq" | "clearSpot" |
            "lotwRetry" | "lotwUploadLog"))
            || (self.scout.active() && action == "connect")
        {
            return ActionResult::fail("Finish Band Scout or verify the return dial first.");
        }
        if files::simulate() {
            match action {
                "lotwRetry" | "lotwUploadLog" => return ActionResult::fail("LoTW uploads are disabled in a dry run"),
                "importWSJTX" => return ActionResult::fail("WSJT-X import is disabled in a dry run"),
                "refreshPropagation" => return ActionResult::fail("Space weather refresh is disabled in a dry run"),
                "refreshPSK" => return ActionResult::fail("PSK Reporter refresh is disabled in a dry run"),
                _ => {}
            }
        }
        let not_connected = "The radio isn't connected";
        let cant_start: String = if self.on_wspr_dial() {
            "Choose a QSO frequency before operating. The radio is on a WSPR dial.".into()
        } else if !self.radio_connected() {
            not_connected.into()
        } else if self.tuning {
            "Tuning: stop it first".into()
        } else if self.tuner_busy() {
            "The antenna tuner is tuning".into()
        } else if self.mode() == FtxMode::Ft2 && !self.ft2_tx_dial_ready() {
            "Select an FT2 preset or set a custom FT2 dial".into()
        } else if self.mode() == FtxMode::Ft2 && !self.ft2_tx_delay_ready() {
            "Set Tx delay to 0.4 s or less for FT2".into()
        } else if let Some(why) = self.tx_hold() {
            why
        } else {
            "Set your call and grid first".into()
        };
        let following = self.wsjtx_dial_hz > 0 && !self.radio_connected();
        match action {
            "start" => {
                // The phone's picture can be a second old: don't restart what's running, or start
                // the automation after another screen switched to Manual.
                if self.running {
                    return ActionResult::ok();
                }
                if self.s.manual_control {
                    return ActionResult::fail("Switched to Manual: pick a station, or Call CQ");
                }
                if !self.can_start() {
                    return ActionResult::fail(cant_start);
                }
                self.start();
            }
            "callCQ" => {
                if self.running {
                    return ActionResult::ok();
                }
                if !self.s.manual_control {
                    return ActionResult::fail("Switched to Automatic: press Start");
                }
                if !self.can_start() {
                    return ActionResult::fail(cant_start);
                }
                self.call_cq_once();
            }
            "stop" => self.stop(),
            "halt" => self.halt_tx(),
            "skip" => {
                // For the station the phone showed: if it's moved on since, don't skip the new one.
                let Some(t) = self.engine.target().cloned() else { return ActionResult::ok() };
                if let Some(v) = value.filter(|v| !v.is_empty()) {
                    if !Calls::same(v, &t.call) {
                        return ActionResult::fail(format!("Already moved on from {v}"));
                    }
                }
                self.skip();
            }
            "manual" => self.set_manual_control(value == Some("1")),
            "strategy" => {
                let Some(m) = value.and_then(OpMode::from_id) else { return ActionResult::fail("Unknown strategy") };
                self.set_op_mode(m);
            }
            "mode" | "band" | "ft2Dial" if following => return ActionResult::fail("Following WSJT-X: change it there"),
            "mode" => {
                let Some(m) = value.and_then(|v| v.parse::<FtxMode>().ok()) else { return ActionResult::fail("Unknown mode") };
                self.set_mode(m);
            }
            "band" => {
                let Some(v) = value else { return ActionResult::fail("Unknown band") };
                let Some(hz) = self.s.dial(v, self.mode()) else { return ActionResult::fail("Unknown band") };
                if self.fx4cr_profile() && !qso_radio::rig::fx4cr::supports_tx(hz) {
                    return ActionResult::fail("Choose an FX-4CR band from 80 m through 6 m");
                }
                self.set_band(v);
            }
            "ft2Dial" => {
                let Some(hz) = value.and_then(|v| v.parse::<u64>().ok()) else { return ActionResult::fail("Enter an FT2 dial in Hz") };
                if let Err(reason) = self.set_ft2_dial(hz) {
                    return ActionResult::fail(reason);
                }
            }
            "txFreq" | "rxFreq" => {
                let Some(f) = value.and_then(|v| v.parse::<i32>().ok()).filter(|f| (200..=2900).contains(f)) else {
                    return ActionResult::fail("Out of range (200–2900 Hz)");
                };
                if action == "txFreq" {
                    self.s.tx_freq = f;
                } else {
                    self.s.rx_freq = f;
                }
                self.save(action);
            }
            "clearSpot" => match self.clear_frequency(false, None, None) {
                Some(f) => {
                    self.s.tx_freq = f;
                    self.save("txFreq");
                }
                None => {
                    return if self.tx_freq_busy() { ActionResult::fail("No clear spot found") } else { ActionResult::ok_with("Tx is already on a clear spot") };
                }
            },
            "call" => {
                // A decode, by its id (Band Activity, CQs Now, Calling You).
                if !self.can_start() {
                    return ActionResult::fail(cant_start);
                }
                let id: Option<u64> = value.and_then(|v| v.parse().ok());
                let Some(d) = id.and_then(|id| self.rows.iter().rev().find(|r| r.id == id)).and_then(|r| r.decode.clone()) else {
                    return ActionResult::fail("That decode is gone: pick a newer one");
                };
                self.call(d);
            }
            "callStation" => {
                // A station in the roster or on the map, by call: its latest message.
                if !self.can_start() {
                    return ActionResult::fail(cant_start);
                }
                let Some(d) = value.and_then(|c| self.roster.iter().find(|e| e.call == c)).map(|e| e.decode.clone()) else {
                    return ActionResult::fail("Not heard recently");
                };
                self.call(d);
            }
            "tune" => {
                // "1" start, "0" stop: a stale or double tap on Stop must never start a tune.
                if !self.radio_connected() {
                    return ActionResult::fail(not_connected);
                }
                let want = value == Some("1");
                if want != self.tuning {
                    self.toggle_tune();
                }
            }
            "autotune" => {
                if !self.radio_connected() {
                    return ActionResult::fail(not_connected);
                }
                if self.fx4cr_profile() {
                    return ActionResult::fail("The FX-4CR has no CAT antenna tuner");
                }
                self.auto_tune();
            }
            "dismissNotice" => self.clear_notice(),
            "dismissSwr" => self.swr_alert = None,
            "connect" => {
                if self.radio_connected() {
                    return ActionResult::ok();
                }
                if !self.radio_reachable() {
                    return ActionResult::fail(self.radio_missing());
                }
                self.connect_radio();
            }
            "disconnect" => {
                if self.running || self.tuning || self.radio.transmitting() {
                    return ActionResult::fail("Stop operating first");
                }
                self.disconnect_radio();
            }
            "refreshPropagation" => self.space.refresh(),
            "refreshPSK" if value.is_none() => self.psk.refresh(),
            "importWSJTX" => {
                if self.running || self.tuning || self.radio.transmitting() {
                    return ActionResult::fail("Stop operating first");
                }
                return match self.import_wsjtx() {
                    Ok(text) => ActionResult::ok_with(text),
                    Err(why) => ActionResult::fail(why),
                };
            }
            "reloadLog" => {
                self.reload_log();
                return ActionResult::ok_with("Reloading the log");
            }
            "openLogFolder" => {
                let path = files::log_path();
                if !open_folder(&path) {
                    return ActionResult::fail("Couldn't open the folder");
                }
            }
            "lotwRetry" => {
                if self.lotw.busy() {
                    return ActionResult::fail("LoTW is already uploading");
                }
                self.lotw.pump(&self.s.lotw_location, true);
            }
            "lotwUploadLog" => {
                let through = match self.lotw.route(&self.s.lotw_location) {
                    Ok(qso_data::lotw::Route::Tqsl(_)) => "through TQSL",
                    Ok(qso_data::lotw::Route::Builtin) => "signed by QSO Studio",
                    Err(why) => return ActionResult::fail(format!("{why}.")),
                };
                if self.lotw.busy() {
                    return ActionResult::fail("LoTW is already uploading");
                }
                self.lotw.upload_log(&files::log_path(), &self.s.lotw_location);
                return ActionResult::ok_with(format!("Uploading the whole log {through}"));
            }
            "set" => return self.web_set(value.unwrap_or("")),
            _ => return ActionResult::fail("Unknown action"),
        }
        ActionResult::ok()
    }

    /// A setting, as "key=value".
    fn web_set(&mut self, kv: &str) -> ActionResult {
        let Some((k, v)) = kv.split_once('=') else { return ActionResult::fail("Bad setting") };
        let on = v == "1" || v == "true";
        let int = |lo: i32, hi: i32| v.parse::<i32>().ok().filter(|n| (lo..=hi).contains(n));
        let dbl = |lo: f64, hi: f64| v.parse::<f64>().ok().filter(|d| (lo..=hi).contains(d));
        let bad = || ActionResult::fail("Out of range");
        let busy = self.running || self.tuning || self.radio.transmitting();
        let mut sync = false;
        match k {
            "txFirst" => {
                self.s.tx_first = on;
                sync = true;
            }
            "cqWord" => {
                let w: String = v.to_uppercase().chars().filter(|c| !c.is_whitespace()).collect();
                if !qso_ftx::engine::cq_word_ok(&w) {
                    return ActionResult::fail("A directed CQ is 1 to 4 letters A–Z (DX, NA, POTA…) or 3 digits");
                }
                self.s.cq_word = w;
                sync = true;
            }
            "maxCalls" => {
                let Some(n) = int(1, 20) else { return bad() };
                self.s.max_calls = n;
                sync = true;
            }
            "maxCallsFT4" => {
                let Some(n) = int(1, 30) else { return bad() };
                self.s.max_calls_ft4 = n;
                sync = true;
            }
            "maxCallsFT2" => {
                let Some(n) = int(1, 30) else { return bad() };
                self.s.max_calls_ft2 = n;
                sync = true;
            }
            "watchdogMinutes" => {
                let Some(n) = int(0, 60) else { return bad() };
                self.s.watchdog_minutes = n;
                sync = true;
            }
            "rosterMinutes" => {
                let Some(n) = int(1, 15) else { return bad() };
                self.s.roster_minutes = n;
            }
            "txMaxHz" => {
                let Some(n) = int(1000, 3000) else { return bad() };
                self.s.tx_max_hz = n;
            }
            "depth" => {
                let Some(n) = int(1, 3) else { return bad() };
                self.s.depth = n;
            }
            "decoderChoice" => {
                use crate::settings::DecoderChoice;
                if busy || self.tx_queued() || self.tuner_busy() || self.scout.locked() || self.rx_locked() || self.super_hound.is_some() {
                    return ActionResult::fail("Stop operation before switching decoders");
                }
                self.set_decoder_choice(match v {
                    "native" => DecoderChoice::Native,
                    "wsjtx" => DecoderChoice::Wsjtx,
                    "jtdx" => DecoderChoice::Jtdx,
                    "auto" => DecoderChoice::Hybrid,
                    _ => return bad(),
                });
            }
            "swrLimit" => {
                let Some(d) = dbl(0.0, 10.0).filter(|d| *d == 0.0 || *d >= 1.5) else {
                    return ActionResult::fail("The SWR limit is 1.5 or more (0: off)");
                };
                self.s.swr_limit = (d * 10.0).round() / 10.0;
            }
            "attenuation" => {
                let Some(d) = dbl(0.0, 30.0) else { return bad() };
                self.s.attenuation = (d * 2.0).round() / 2.0;
            }
            "txDelay" => {
                let Some(d) = dbl(0.0, 0.5) else { return bad() };
                self.s.tx_delay = (d * 10.0).round() / 10.0;
            }
            "skipWorked" => {
                self.s.skip_worked = on;
                sync = true;
            }
            "dxOnly" => {
                self.s.dx_only = on;
                sync = true;
            }
            "autoClearFreq" => self.s.auto_clear_freq = on,
            "splitFakeIt" => self.s.split_fake_it = on,
            "writeWSJTXLog" => self.s.write_wsjtx_log = on,
            "soundOnLog" => self.s.sound_on_log = on,
            "logSound" => {
                if !sound::names(&self.s.sound_output).contains(&v) {
                    return bad();
                }
                self.s.log_sound = v.to_string();
            }
            "lotwUpload" => self.s.lotw_upload = on,
            "alertNewCountry" => self.s.alert_new_country = on,
            "privacyMode" => {
                if on {
                    self.clear_preview();
                    if self.super_hound.is_some() {
                        self.halt_tx();
                    }
                    self.beacon_stop();
                    self.wspr_clear();
                    if let Some(rx) = &mut self.sfrx { rx.clear(); }
                }
                self.s.privacy_mode = on;
                self.goals.privacy_changed();
                self.awards.privacy_changed();
                if let Some(rx) = self.external_rx.as_mut().filter(|_| on) {
                    rx.clear_rows();
                }
                if let Some(rx) = &self.superfox_rx {
                    rx.set_privacy(on);
                }
            }
            "fieldBatterySaver" => {
                if !matches!(v, "0" | "1" | "false" | "true") {
                    return ActionResult::fail("Choose on or off");
                }
                self.s.field_battery_saver = on;
                self.apply_field_battery_saver();
            }
            "connectAtLaunch" => self.s.connect_at_launch = on,
            "webEnabled" => {
                self.s.web_enabled = on;
                self.apply_web_enabled();
            }
            "myCall" => {
                // Privacy mode shows a mask in the field: an edit of it isn't the call.
                if self.s.privacy_mode || !v.is_ascii() {
                    return ActionResult::fail("Turn off Privacy mode to change your call");
                }
                let Some(c) = crate::settings::call_sign(v) else {
                    return ActionResult::fail("That isn't a call sign");
                };
                if busy {
                    return ActionResult::fail("Stop operating first");
                }
                self.s.my_call = c;
                sync = true;
            }
            "myGrid" => {
                if self.s.privacy_mode || !v.is_ascii() {
                    return ActionResult::fail("Turn off Privacy mode to change your grid");
                }
                let Some(g) = crate::settings::grid_square(v) else {
                    return ActionResult::fail("A grid is 4 or 6 characters, like FN42 or FN42ab");
                };
                if busy {
                    return ActionResult::fail("Stop operating first");
                }
                self.s.my_grid = g;
                sync = true;
            }
            "serialPort" | "baud" | "rigType" | "civAddress" | "hamlibModel" | "rigAddress" | "pttMethod" | "pttPort" => {
                if self.radio_connected() {
                    return ActionResult::fail("Disconnect the radio first");
                }
                match k {
                    "baud" => {
                        let Some(b) = v.parse::<u32>().ok().filter(|b| BAUDS.contains(b)) else { return bad() };
                        self.s.baud = b;
                    }
                    "rigType" => {
                        let Some(kind) = RigKind::from_name(v) else { return bad() };
                        self.s.select_rig(kind);
                    }
                    "civAddress" => {
                        if !v.trim().is_empty() && crate::settings::parse_civ(v).is_none() {
                            return ActionResult::fail("A CI-V address is two hex digits, like 94 (blank: found by asking)");
                        }
                        self.s.civ_address = crate::settings::parse_civ(v).map(|a| format!("{a:02X}")).unwrap_or_default();
                    }
                    "hamlibModel" => {
                        let Some(m) = v.parse::<u32>().ok().filter(|m| files::simulate() || qso_radio::rig::hamlib::model(*m).is_some()) else { return bad() };
                        self.s.hamlib_model = m;
                    }
                    "rigAddress" => {
                        let a = v.trim();
                        if !a.is_empty() && a.rsplit_once(':').is_none_or(|(h, p)| h.is_empty() || p.parse::<u16>().is_err()) {
                            return ActionResult::fail("An address is host:port, like 127.0.0.1:4532");
                        }
                        self.s.rig_address = a.to_string();
                    }
                    "pttMethod" => {
                        let Some(m) = PttMethod::from_name(v) else { return bad() };
                        if self.s.rig_type == RigKind::Fx4cr && !matches!(m, PttMethod::Cat | PttMethod::Rts) {
                            return ActionResult::fail("Choose CAT or RTS for the FX-4CR");
                        }
                        self.s.ptt_method = m;
                    }
                    "pttPort" => self.s.ptt_port = v.to_string(),
                    _ => self.s.serial_port = v.to_string(),
                }
            }
            "audioIn" | "inRight" => {
                if k == "audioIn" {
                    self.s.audio_in = v.to_string();
                } else {
                    self.s.in_right = on;
                }
                self.save(k);
                self.restart_audio();
                return ActionResult::ok();
            }
            "audioOut" => {
                if busy {
                    return ActionResult::fail("Stop operating first");
                }
                self.s.audio_out = v.to_string();
                self.save(k);
                if self.tx.is_open() {
                    self.tx.close();
                }
                return ActionResult::ok();
            }
            "lotwLocation" => self.s.lotw_location = v.to_string(),
            "lotwSigner" => {
                if !matches!(v, "auto" | "builtin" | "tqsl") {
                    return ActionResult::fail("Choose auto, builtin or tqsl");
                }
                self.s.lotw_signer = v.to_string();
                self.lotw.set_signer(v);
            }
            _ => return ActionResult::fail("Can't change that here"),
        }
        self.save(k);
        if sync {
            self.sync_engine();
        }
        ActionResult::ok()
    }
}

fn sound_settings(devices: &[DeviceInfo], selected: &str, radio: &str) -> Value {
    let default = devices.iter().find(|d| d.is_default).map(|d| &d.label);
    let options: Vec<_> = devices.iter()
        .filter(|d| sound::resolve(devices, &d.name, radio).is_ok())
        .map(|d| json!({"id": d.name, "label": d.label}))
        .collect();
    json!({
        "output": selected, "default": default, "options": options,
        "problem": sound::resolve(devices, selected, radio).err(),
    })
}

/// Shows `file` in the system's file manager, on this computer (selected, where the system can).
pub(crate) fn open_folder(file: &std::path::Path) -> bool {
    let dir = file.parent().unwrap_or(file);
    let mut c = if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("/usr/bin/open");
        if file.exists() { c.arg("-R").arg(file) } else { c.arg(dir) };
        c
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("explorer.exe");
        if file.exists() { c.arg(format!("/select,{}", file.display())) } else { c.arg(dir) };
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(dir);
        c
    };
    c.spawn().is_ok()
}

/// Where to allow microphone access, per system.
fn permission_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "Allow QSO Studio in System Settings › Privacy & Security › Microphone."
    } else if cfg!(windows) {
        "Allow desktop apps to use the microphone in Settings › Privacy & security › Microphone."
    } else {
        "Check that your user may use the sound device (the audio group) and that nothing else holds it."
    }
}

/// Which serial port is the radio's, per system.
fn port_hint() -> &'static str {
    if cfg!(windows) {
        "Yaesus with two ports: the Enhanced one (Device Manager › Ports)"
    } else if cfg!(target_os = "linux") {
        "Yaesus with two ports: the first. Your user needs the dialout group."
    } else {
        "Yaesus with two ports: the first (the Enhanced one)"
    }
}

/// A saved port as Settings lists it: WSJT-X's (and older QSO Studio's) /dev/ttyUSB0 is the same
/// port as the /dev/serial/by-id name Linux lists, and \\.\com5 the same as COM5. Shown under the
/// listed name so it isn't offered as "(not found)"; the saved setting is unchanged, and opens the
/// same device either way. A port that isn't there keeps its own name.
fn shown_port(saved: &str, ports: &[qso_radio::ports::PortInfo]) -> String {
    qso_radio::ports::match_port(saved, ports).unwrap_or_else(|| saved.to_string())
}

/// Serial speeds offered.
const BAUDS: [u32; 8] = [1200, 2400, 4800, 9600, 19200, 38400, 57600, 115200];

/// The radio types the Settings page offers, with what each covers.
const RIG_TYPES: [(&str, &str); 8] = [
    ("auto", "Find out (Yaesu, Kenwood, FX-4CR, Icom)"),
    ("yaesu", "Yaesu: FT-991, FT-891, FT-710, FTdx10, FTdx101, FT-450/950…"),
    ("kenwood", "Kenwood, Elecraft, FlexRadio"),
    ("icom", "Icom (CI-V): IC-7300, IC-705, IC-7610, IC-9700…"),
    ("ft817", "Yaesu FT-817, FT-818, FT-857, FT-897"),
    ("fx4cr", "FX-4CR (F5BUD)"),
    ("hamlib", "Another radio (Hamlib, as WSJT-X)"),
    ("rigctld", "Hamlib rigctld already running"),
];

#[cfg(test)]
mod shown_port_tests {
    use super::shown_port;
    use qso_radio::ports::PortInfo;

    #[test]
    fn a_saved_tty_name_is_shown_under_its_listed_by_id_name() {
        let by_id = "/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0";
        let ports = [PortInfo {
            name: by_id.into(),
            label: "ttyUSB0 · USB Serial".into(),
            usb: None,
            role: None,
            aliases: vec!["/dev/ttyUSB0".into()],
        }];
        assert_eq!(shown_port("/dev/ttyUSB0", &ports), by_id);
        assert_eq!(shown_port("ttyUSB0", &ports), by_id);
        assert_eq!(shown_port(by_id, &ports), by_id);
        // Not plugged in, or nothing saved: left as it is.
        assert_eq!(shown_port("/dev/ttyUSB9", &ports), "/dev/ttyUSB9");
        assert_eq!(shown_port("", &ports), "");
    }
}
