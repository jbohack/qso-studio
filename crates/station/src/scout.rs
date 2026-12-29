//! Finite receive surveys. Scout sets the dial over CAT when the radio takes it, and otherwise
//! asks the operator to; either way a fresh readback confirms each move, with the same timeouts.
//! The simulated dial uses the same checks.

use qso_common::{Bands, Calls, CqInfo, FtxMode};
use qso_ftx::{Decode, QSOEngine};
use qso_radio::ReceiveReading;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const PREFLIGHT: Duration = Duration::from_secs(5);
const SETTLE: Duration = Duration::from_secs(1);
const MANUAL_MOVE: Duration = Duration::from_secs(45);
const SIM_MOVE: Duration = Duration::from_secs(5);
/// How long a CAT move may take before the operator is asked to set the dial by hand.
const AUTO_MOVE: Duration = Duration::from_secs(10);
const DECODE_GRACE: f64 = 3.0;

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Phase {
    Preflight,
    Moving,
    Settling,
    Listening,
    Returning,
    CheckDial,
    Finished,
    Stopped,
}

impl Phase {
    pub(crate) fn active(self) -> bool {
        matches!(self, Self::Preflight | Self::Moving | Self::Settling | Self::Listening | Self::Returning)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Preset {
    Quick,
    Standard,
}

impl Preset {
    fn periods(self, mode: FtxMode) -> usize {
        let duration = match self {
            Self::Quick => 30.0,
            Self::Standard => 60.0,
        };
        (duration / mode.period()) as usize
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    mode: String,
    dial_hz: u64,
    bands: Vec<String>,
    preset: Preset,
}

#[derive(Debug)]
struct Leg {
    band: String,
    dial_hz: u64,
    started_at: Option<f64>,
    ended_at: Option<f64>,
    slots: HashSet<i64>,
    valid: [usize; 2],
    excluded: usize,
    calls: HashSet<String>,
    cqs: HashSet<String>,
    eligible_cqs: HashSet<String>,
    goal_matches: HashSet<String>,
    entities: HashSet<String>,
    new_entities: HashSet<String>,
    preview: Vec<Decode>,
    ended: bool,
}

impl Leg {
    fn new(band: String, dial_hz: u64) -> Self {
        Self {
            band,
            dial_hz,
            started_at: None,
            ended_at: None,
            slots: HashSet::new(),
            valid: [0; 2],
            excluded: 0,
            calls: HashSet::new(),
            cqs: HashSet::new(),
            eligible_cqs: HashSet::new(),
            goal_matches: HashSet::new(),
            entities: HashSet::new(),
            new_entities: HashSet::new(),
            preview: Vec::new(),
            ended: false,
        }
    }

    fn enough(&self, expected: usize) -> bool {
        self.valid.iter().all(|&v| v >= expected / 2)
    }

    fn snapshot(&self, expected: usize) -> Value {
        let status = if self.ended {
            if self.enough(expected) {
                "complete"
            } else {
                "incomplete"
            }
        } else if self.started_at.is_some() {
            "sampling"
        } else {
            "pending"
        };
        json!({
            "band": self.band, "dialHz": self.dial_hz, "status": status,
            "startedAt": self.started_at, "endedAt": self.ended_at,
            "validPeriods": self.valid.iter().sum::<usize>(), "excludedPeriods": self.excluded,
            "calls": self.calls.len(), "cqs": self.cqs.len(), "eligibleCqs": self.eligible_cqs.len(),
            "goalMatches": self.goal_matches.len(), "entities": self.entities.len(), "newEntities": self.new_entities.len(),
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Recovery {
    original_hz: u64,
    rig: String,
}

type FileJob = Receiver<Result<(), String>>;

pub(crate) struct Scout {
    survey: Option<Survey>,
    recovery: Option<Result<Recovery, String>>,
    path: PathBuf,
    store: Option<FileJob>,
    cleanup: Option<FileJob>,
    verify_after: Option<Instant>,
    pub(crate) version: u64,
}

impl Scout {
    pub(crate) fn new(path: PathBuf) -> Self {
        let recovery = match fs::read(&path) {
            Ok(data) => Some(
                serde_json::from_slice::<Recovery>(&data)
                    .ok()
                    .filter(|record| record.original_hz > 0 && !record.rig.is_empty())
                    .ok_or_else(|| "Scout recovery record is unreadable. Check the receiver and preserve scout-recovery-v1.json for review.".into()),
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => Some(Err("Scout recovery record could not be read. Check station data storage.".into())),
        };
        Self { survey: None, recovery, path, store: None, cleanup: None, verify_after: None, version: 0 }
    }

    pub(crate) fn preview(&self) -> &[Decode] {
        self.survey.as_ref().map_or(&[], |survey| survey.leg().preview.as_slice())
    }

    pub(crate) fn station_changed(&mut self) {
        if !self.locked() && self.survey.take().is_some() {
            self.version += 1;
        }
    }

    pub(crate) fn capture_context(&self) -> Option<(u64, usize, Phase)> {
        self.survey.as_ref().filter(|s| s.phase.active()).map(|s| (s.id, s.leg_index, s.phase))
    }

    pub(crate) fn active(&self) -> bool {
        self.survey.as_ref().is_some_and(|s| s.phase.active())
    }

    pub(crate) fn locked(&self) -> bool {
        self.active()
            || self.store.is_some()
            || self.cleanup.is_some()
            || self.recovery.is_some()
            || self.survey.as_ref().is_some_and(|s| s.phase == Phase::CheckDial)
    }

    fn reason(&self) -> Option<&str> {
        if let Some(Err(error)) = &self.recovery {
            return Some(error);
        }
        self.survey
            .as_ref()
            .and_then(|s| s.reason.as_deref())
            .or_else(|| self.recovery.as_ref().map(|_| "An earlier survey has an unverified return dial."))
    }

    pub(crate) fn snapshot(&self, goal: &Option<(String, u128)>) -> Value {
        let Some(s) = &self.survey else {
            return self.recovery.as_ref().map_or(Value::Null, |r| {
                json!({
                    "phase": Phase::CheckDial, "reason": self.reason(), "legs": [],
                    "originalHz": r.as_ref().ok().map(|r| r.original_hz),
                })
            });
        };
        let ranking_stale = s.goal != *goal || s.ranking_stale;
        let recommended = (!ranking_stale && s.phase == Phase::Finished).then(|| s.recommended()).flatten();
        json!({
            "id": s.id, "phase": s.phase, "reason": self.reason(), "originalHz": s.original_hz, "autoDial": s.auto_dial,
            "finalHz": s.final_hz, "legIndex": s.leg_index, "expectedPeriods": s.expected(),
            "preset": s.preset, "rankingStale": ranking_stale, "recommendedBand": recommended, "legs": s.legs.iter().map(|leg| leg.snapshot(s.expected())).collect::<Vec<_>>(),
        })
    }

    pub(crate) fn summary(&self, simulated: bool) -> Value {
        if let Some(s) = &self.survey {
            return json!({"phase": s.phase, "locked": self.locked(), "band": s.leg().band, "simulated": simulated, "autoDial": s.auto_dial, "legIndex": s.leg_index, "legCount": s.legs.len()});
        }
        if self.locked() {
            return json!({"phase": Phase::CheckDial, "locked": true, "band": "", "simulated": simulated});
        }
        Value::Null
    }

    pub(crate) fn begin(
        &mut self,
        input: &str,
        mode: FtxMode,
        read: ReceiveReading,
        options: Start,
        acquire: impl FnOnce() -> bool,
    ) -> Result<(), &'static str> {
        let Start { simulated, fx4cr, now, goal } = options;
        if self.locked() {
            return Err("Finish the current survey or verify the return dial first.");
        }
        let request: Request = serde_json::from_str(input).map_err(|_| "Invalid Scout setup.")?;
        if request.mode != mode.name() || request.dial_hz != read.hz {
            return Err("The station dial or mode changed. Review the setup again.");
        }
        let mut seen = HashSet::new();
        let legs = request
            .bands
            .into_iter()
            .map(|band| {
                let hz = Bands::dial(&band, mode).ok_or("A selected band has no dial for this mode.")?;
                if fx4cr && !qso_radio::rig::fx4cr::supports_tx(hz) {
                    return Err("Choose an FX-4CR band from 80 m through 6 m.");
                }
                if !seen.insert(hz) {
                    return Err("Each band can be selected only once.");
                }
                Ok(Leg::new(band, hz))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if !(1..=6).contains(&legs.len()) {
            return Err("Select between one and six bands.");
        }
        if !acquire() {
            return Err("The receiver is busy or a radio command is still pending.");
        }
        self.version += 1;
        self.survey = Some(Survey {
            id: crate::core::next_id(),
            mode,
            original_hz: read.hz,
            original_generation: read.generation,
            final_hz: Some(read.hz),
            simulated,
            legs,
            preset: request.preset,
            phase: Phase::Preflight,
            phase_at: now,
            leg_index: 0,
            first_slot: 0,
            reason: None,
            move_requested: false,
            auto_dial: false,
            goal,
            ranking_stale: false,
        });
        Ok(())
    }

    pub(crate) fn tick(&mut self, context: Tick<'_>, move_dial: impl FnOnce(u64, u64) -> bool) {
        let Tick { mono, utc, read, safe, rig } = context;
        if let Some(job) = &self.cleanup {
            if let Some(result) = file_result(job) {
                self.cleanup = None;
                self.version += 1;
                match result {
                    Ok(()) => {
                        self.recovery = None;
                        if let Some(s) = &mut self.survey {
                            let phase = if s.reason.is_some() { Phase::Stopped } else { Phase::Finished };
                            s.change(phase, mono);
                        }
                    }
                    Err(error) => {
                        self.recovery = Some(Err(error));
                        if let Some(s) = &mut self.survey {
                            s.override_stop(mono, "Return confirmed, but the recovery record could not be cleared.");
                        }
                    }
                }
            }
            return;
        }
        if let Some(job) = &self.store {
            if let Some(result) = file_result(job) {
                self.store = None;
                self.version += 1;
                match result {
                    Ok(()) => {}
                    Err(error) => {
                        // If a different process owns the record, or a write left a partial record,
                        // preserve it and keep the station stopped.
                        self.recovery = Some(Err(error));
                        if let Some(s) = &mut self.survey {
                            s.change(Phase::CheckDial, mono);
                        }
                    }
                }
            } else {
                if let Some(s) = &mut self.survey {
                    if s.phase.active() && mono.duration_since(s.phase_at) > PREFLIGHT {
                        self.version += 1;
                        s.override_stop(mono, "Timed out waiting to save Scout recovery.");
                    }
                }
                return;
            }
        }
        let valid_recovery = self.recovery.as_ref().and_then(|r| r.as_ref().ok());
        if let (Some(after), Some(record)) = (self.verify_after, valid_recovery) {
            if mono.duration_since(after) > PREFLIGHT {
                self.verify_after = None;
                if let Some(s) = &mut self.survey {
                    s.reason = Some("Could not verify the original dial. Check the receiver and try again.".into());
                }
                self.version += 1;
            } else if safe && self.store.is_none() && record.rig == rig && read.is_some_and(|r| r.hz == record.original_hz && r.at > after) {
                self.verify_after = None;
                self.clear_record();
                self.version += 1;
                return;
            }
        }

        let Some(s) = &mut self.survey else { return };
        if !s.phase.active() {
            return;
        }
        let phase = s.phase;
        let leg_index = s.leg_index;
        let prior_hz = s.final_hz;
        let read = read.filter(|r| r.generation == s.original_generation);
        if let Some(read) = read {
            s.final_hz = Some(read.hz);
        }
        if !safe || context.read.is_some_and(|r| r.generation != s.original_generation) {
            s.abort(mono, "Receiver unavailable, transmitting externally, or ownership changed.", self.recovery.is_some());
        } else {
            match s.phase {
                Phase::Preflight => {
                    if let Some(r) = read.filter(|r| r.at > s.phase_at) {
                        if r.hz != s.original_hz {
                            s.abort(mono, "The dial changed before Scout started.", self.recovery.is_some());
                        } else if s.simulated || self.recovery.is_some() {
                            s.change(Phase::Moving, mono);
                        } else if self.recovery.is_none() {
                            let record = Recovery { original_hz: s.original_hz, rig: rig.to_string() };
                            self.store = Some(write_record(self.path.clone(), record.clone()));
                            self.recovery = Some(Ok(record));
                        }
                    } else if mono.duration_since(s.phase_at) > PREFLIGHT {
                        s.abort(mono, "Could not confirm an idle starting dial.", self.recovery.is_some());
                    }
                }
                Phase::Moving | Phase::Returning => {
                    let returning = s.phase == Phase::Returning;
                    let target = if returning { s.original_hz } else { s.leg().dial_hz };
                    let budget = if s.simulated { SIM_MOVE } else { MANUAL_MOVE };
                    if s.auto_dial && !s.simulated && mono.duration_since(s.phase_at) > AUTO_MOVE {
                        // The radio took the command but hasn't reported the dial: ask the operator.
                        s.auto_dial = false;
                        self.version += 1;
                    }
                    if mono.duration_since(s.phase_at) > budget {
                        s.override_stop(
                            mono,
                            if returning { "Original dial could not be verified." } else { "The requested dial was not confirmed in time." },
                        );
                    } else if !s.move_requested {
                        s.move_requested = true;
                        // Dispatch only once. The readback has to arrive on a subsequent tick. A real
                        // radio that won't take it leaves the move to the operator.
                        s.auto_dial = move_dial(s.original_generation, target);
                        if s.simulated && !s.auto_dial {
                            s.override_stop(mono, "The simulated move was rejected.");
                        }
                        self.version += 1;
                    } else if read.is_some_and(|r| r.hz == target && r.at > s.phase_at) {
                        if returning {
                            if self.recovery.is_some() {
                                self.clear_record();
                                self.version += 1;
                                return;
                            }
                            s.finish(mono);
                        } else {
                            s.change(Phase::Settling, mono);
                        }
                    }
                }
                Phase::Settling | Phase::Listening => {
                    if !read.is_some_and(|r| r.hz == s.leg().dial_hz) {
                        s.override_stop(mono, "The confirmed receive dial changed or its readback was lost.");
                    } else if s.phase == Phase::Settling && mono.duration_since(s.phase_at) >= SETTLE && read.is_some_and(|r| r.at > s.phase_at) {
                        // Choose a period boundary strictly after settling, even at exact UTC alignment.
                        s.first_slot = s.mode.slot(utc) + 1;
                        s.change(Phase::Listening, mono);
                    } else if s.phase == Phase::Listening {
                        let deadline = s.mode.start_of_slot(s.first_slot + s.expected() as i64 + 2) + DECODE_GRACE;
                        let monotonic_budget = (s.expected() + 3) as f64 * s.mode.period() + DECODE_GRACE;
                        if (s.leg().enough(s.expected()) && utc >= s.leg().ended_at.unwrap_or(utc))
                            || utc >= deadline
                            || mono.duration_since(s.phase_at).as_secs_f64() >= monotonic_budget
                        {
                            if !s.leg().enough(s.expected()) {
                                let attempts = s.expected() + 2;
                                let missing = attempts.saturating_sub(s.leg().slots.len());
                                s.leg_mut().excluded += missing;
                            }
                            s.next_leg(mono);
                        }
                    }
                }
                _ => {}
            }
        }
        if phase != s.phase || leg_index != s.leg_index || prior_hz != s.final_hz {
            self.version += 1;
        }
    }

    pub(crate) fn stop(&mut self, mono: Instant, reason: &str, try_return: bool) {
        let Some(s) = &mut self.survey else { return };
        if !s.phase.active() || self.cleanup.is_some() {
            return;
        }
        if s.phase == Phase::Returning && try_return {
            return;
        }
        self.version += 1;
        if !try_return {
            s.abort(mono, reason, self.recovery.is_some());
            return;
        }
        s.reason = Some(reason.into());
        s.leg_mut().ended = true;
        if s.phase == Phase::Preflight && self.recovery.is_none() {
            s.finish(mono);
            return;
        }
        s.change(Phase::Returning, mono);
    }

    pub(crate) fn simulated_return_target(&self) -> Option<u64> {
        self.survey.as_ref().filter(|s| s.simulated && s.phase == Phase::CheckDial && self.recovery.is_none()).map(|s| s.original_hz)
    }

    pub(crate) fn verify(&mut self, now: Instant, rig: &str, read: ReceiveReading) -> Result<(), &'static str> {
        if self.active() || self.store.is_some() || self.cleanup.is_some() {
            return Err("Wait for the current Scout operation to finish.");
        }
        if let Some(Ok(record)) = &self.recovery {
            if record.rig != rig || record.original_hz != read.hz {
                return Err("Match the saved receiver and original dial before verifying.");
            }
            self.verify_after = Some(now);
            self.version += 1;
            return Ok(());
        }
        if let Some(Err(_)) = &self.recovery {
            // No dial reading can match a record that can't be read: say how to resolve it.
            return Err("The recovery record can't be checked. Put the radio back on its original dial, move scout-recovery-v1.json aside and restart QSO Studio.");
        }
        if self.recovery.is_none() {
            if let Some(s) = &mut self.survey {
                if s.phase == Phase::CheckDial && s.original_hz == read.hz {
                    s.final_hz = Some(read.hz);
                    s.finish(now);
                    self.version += 1;
                    return Ok(());
                }
            }
        }
        Err("The receiver must be on the original dial before Scout can clear its warning.")
    }

    fn clear_record(&mut self) {
        let path = self.path.clone();
        // Already gone (removed by hand after the return was checked) is cleared, not a failure
        // that would keep the station stopped until a restart.
        self.cleanup = Some(file_job(move || match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }));
    }

    pub(crate) fn token(&self, slot: i64, mode: FtxMode) -> Option<(u64, usize)> {
        let s = self.survey.as_ref()?;
        (s.phase == Phase::Listening
            && s.mode == mode
            && slot >= s.first_slot
            && slot < s.first_slot + s.expected() as i64 + 2
            && !s.leg().slots.contains(&slot))
        .then_some((s.id, s.leg_index))
    }

    pub(crate) fn receiving(&self, read: ReceiveReading) -> bool {
        self.survey.as_ref().is_some_and(|s| s.phase == Phase::Listening && read.generation == s.original_generation && read.hz == s.leg().dial_hz)
    }

    pub(crate) fn period(
        &mut self,
        token: (u64, usize),
        slot: i64,
        mode: FtxMode,
        decodes: Option<&[Decode]>,
        goal: &Option<(String, u128)>,
        mut classify: impl FnMut(&Decode, &str) -> Heard,
    ) -> bool {
        if self.token(slot, mode) != Some(token) {
            return false;
        }
        let s = self.survey.as_mut().expect("token belongs to a survey");
        let expected = s.expected();
        if &s.goal != goal {
            s.ranking_stale = true;
        }
        let goal_is_current = !s.ranking_stale;
        let leg = s.leg_mut();
        leg.slots.insert(slot);
        let start = mode.start_of_slot(slot);
        leg.started_at = Some(leg.started_at.map_or(start, |prior| prior.min(start)));
        let end = mode.start_of_slot(slot + 1);
        leg.ended_at = Some(leg.ended_at.map_or(end, |prior| prior.max(end)));
        let parity = (slot & 1) as usize;
        let complete = decodes.filter(|ds| ds.iter().all(|d| d.dial_hz == leg.dial_hz && d.slot == slot && d.mode == mode));
        if let Some(decodes) = complete {
            if leg.valid[parity] < expected / 2 {
                leg.valid[parity] += 1;
                leg.preview = decodes.iter().take(12).cloned().collect();
                leg.preview.sort_by_key(|d| d.freq);
                for d in decodes.iter().filter(|d| d.ap == 0) {
                    let cq = CqInfo::parse(&d.message);
                    let call = cq.as_ref().map(|cq| cq.call.clone()).or_else(|| QSOEngine::directed(&d.message).into_iter().next().map(|d| d.from));
                    if let Some(call) = call.map(|c| Calls::clean(&c)).filter(|c| Calls::is_callsign(c)) {
                        let details = classify(d, &call);
                        let key = Calls::station(&call);
                        if cq.is_some_and(|cq| cq.directed.is_none()) {
                            leg.cqs.insert(key.clone());
                        }
                        if details.eligible {
                            leg.eligible_cqs.insert(key.clone());
                            if details.goal_match && goal_is_current {
                                leg.goal_matches.insert(key.clone());
                            }
                        }
                        if let Some(entity) = details.entity {
                            if details.eligible && details.new_entity {
                                leg.new_entities.insert(entity.clone());
                            }
                            leg.entities.insert(entity);
                        }
                        leg.calls.insert(key);
                    }
                }
            }
        } else {
            leg.excluded += 1;
        }
        self.version += 1;
        complete.is_some()
    }
}

pub(crate) struct Start {
    pub(crate) simulated: bool,
    pub(crate) fx4cr: bool,
    pub(crate) now: Instant,
    pub(crate) goal: Option<(String, u128)>,
}

#[derive(Default)]
pub(crate) struct Heard {
    pub(crate) entity: Option<String>,
    pub(crate) new_entity: bool,
    pub(crate) eligible: bool,
    pub(crate) goal_match: bool,
}

pub(crate) struct Tick<'a> {
    pub(crate) mono: Instant,
    pub(crate) utc: f64,
    pub(crate) read: Option<ReceiveReading>,
    pub(crate) safe: bool,
    pub(crate) rig: &'a str,
}

struct Survey {
    id: u64,
    phase: Phase,
    phase_at: Instant,
    mode: FtxMode,
    legs: Vec<Leg>,
    leg_index: usize,
    preset: Preset,
    reason: Option<String>,
    first_slot: i64,
    original_hz: u64,
    original_generation: u64,
    final_hz: Option<u64>,
    simulated: bool,
    move_requested: bool,
    /// The radio accepted this phase's dial change.
    auto_dial: bool,
    goal: Option<(String, u128)>,
    ranking_stale: bool,
}

impl Survey {
    fn leg(&self) -> &Leg {
        &self.legs[self.leg_index]
    }
    fn leg_mut(&mut self) -> &mut Leg {
        &mut self.legs[self.leg_index]
    }
    fn expected(&self) -> usize {
        self.preset.periods(self.mode)
    }
    fn recommended(&self) -> Option<&str> {
        self.legs
            .iter()
            .enumerate()
            .filter(|(_, l)| l.ended && l.enough(self.expected()) && !l.eligible_cqs.is_empty())
            .max_by_key(|(i, l)| {
                (l.goal_matches.len(), l.new_entities.len(), l.eligible_cqs.len(), l.ended_at.unwrap_or(0.0) as i64, std::cmp::Reverse(*i))
            })
            .map(|(_, l)| l.band.as_str())
    }
    fn change(&mut self, phase: Phase, now: Instant) {
        self.phase = phase;
        self.phase_at = now;
        self.move_requested = false;
        self.auto_dial = false;
    }
    fn next_leg(&mut self, now: Instant) {
        self.leg_mut().ended = true;
        if self.leg_index + 1 < self.legs.len() {
            self.leg_index += 1;
            self.change(Phase::Moving, now);
        } else {
            self.change(Phase::Returning, now);
        }
    }
    fn finish(&mut self, now: Instant) {
        self.change(if self.reason.is_some() { Phase::Stopped } else { Phase::Finished }, now);
    }
    fn abort(&mut self, now: Instant, reason: &str, recovery_exists: bool) {
        let preflight = self.phase == Phase::Preflight && !recovery_exists;
        self.override_stop(now, reason);
        if preflight {
            self.finish(now);
        }
    }
    fn override_stop(&mut self, now: Instant, reason: &str) {
        self.leg_mut().ended = true;
        self.reason = Some(reason.into());
        self.change(Phase::CheckDial, now);
    }
}

fn file_job(f: impl FnOnce() -> io::Result<()> + Send + 'static) -> FileJob {
    let (sender, result) = mpsc::channel();
    let _ = std::thread::Builder::new().name("scout-recovery".into()).spawn(move || {
        let outcome = f().map_err(|_| "Scout recovery record could not be updated. Check station data storage.".into());
        let _ = sender.send(outcome);
    });
    result
}

fn file_result(job: &FileJob) -> Option<Result<(), String>> {
    match job.try_recv() {
        Ok(result) => Some(result),
        Err(mpsc::TryRecvError::Empty) => None,
        Err(mpsc::TryRecvError::Disconnected) => Some(Err("Scout recovery worker stopped unexpectedly.".into())),
    }
}

fn write_record(path: PathBuf, record: Recovery) -> FileJob {
    file_job(move || {
        // Exclusive creation prevents two station processes from overwriting each other's recovery.
        // If interrupted mid-write, the unreadable marker still keeps the next launch stopped.
        let bytes = serde_json::to_vec(&record)?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(&bytes)?;
        file.sync_all()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const START_HZ: u64 = 14_075_127;
    const TARGET_HZ: u64 = 7_074_000;
    const REQUEST: &str = r#"{"mode":"FT8","dialHz":14075127,"bands":["40m","20m"],"preset":"quick"}"#;

    struct Fixture {
        scout: Scout,
        start: Instant,
        mode: FtxMode,
    }

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("scout-{}-{}.json", std::process::id(), crate::core::next_id()));
            Self { scout: Scout::new(path), start: Instant::now(), mode: FtxMode::Ft8 }
        }

        fn read(&self, ms: u64, hz: u64, generation: u64) -> ReceiveReading {
            ReceiveReading { hz, generation, at: self.start + Duration::from_millis(ms) }
        }

        fn begin(&mut self) {
            let read = self.read(0, START_HZ, 1);
            let start = Start { simulated: true, fx4cr: false, now: self.start, goal: Some(("g1".into(), 1)) };
            self.scout.begin(REQUEST, self.mode, read, start, || true).unwrap();
        }

        fn tick(&mut self, ms: u64, utc: f64, reading: Option<ReceiveReading>, safe: bool) -> Option<(u64, u64)> {
            self.tick_with(ms, utc, reading, safe, true)
        }

        /// `accepts`: whether the radio takes the dial change.
        fn tick_with(&mut self, ms: u64, utc: f64, reading: Option<ReceiveReading>, safe: bool, accepts: bool) -> Option<(u64, u64)> {
            let mut moved = None;
            self.scout.tick(Tick { mono: self.start + Duration::from_millis(ms), utc, read: reading, safe, rig: "test radio" }, |generation, hz| {
                moved = Some((generation, hz));
                accepts
            });
            moved
        }

        fn phase(&self) -> Phase {
            self.scout.survey.as_ref().unwrap().phase
        }

        fn start_listening(&mut self) {
            self.begin();
            assert_eq!(self.tick(100, 0.1, Some(self.read(0, START_HZ, 1)), true), None);
            assert_eq!(self.phase(), Phase::Preflight);
            assert_eq!(self.tick(200, 0.2, Some(self.read(150, START_HZ, 1)), true), None);
            assert_eq!(self.phase(), Phase::Moving);
            assert_eq!(self.tick(300, 0.3, Some(self.read(250, START_HZ, 1)), true), Some((1, TARGET_HZ)));
            assert_eq!(self.tick(800, 0.8, Some(self.read(200, TARGET_HZ, 1)), true), None);
            assert_eq!(self.phase(), Phase::Moving, "a stale same-frequency read cannot confirm the move");
            assert_eq!(self.tick(1000, 1.0, Some(self.read(900, TARGET_HZ, 1)), true), None);
            assert_eq!(self.phase(), Phase::Settling);
            assert_eq!(self.tick(2200, 2.2, Some(self.read(2100, TARGET_HZ, 1)), true), None);
            assert_eq!(self.phase(), Phase::Listening);
            assert_eq!(self.scout.token(0, self.mode), None, "ignore the partial period immediately after the move");
        }
    }

    #[test]
    fn bad_move_or_missing_readback_preserves_recovery_hold() {
        for read_wrong_generation in [false, true] {
            let mut f = Fixture::new();
            f.begin();
            f.tick(200, 0.2, Some(f.read(150, START_HZ, 1)), true);
            assert_eq!(f.tick(400, 0.4, Some(f.read(350, START_HZ, 1)), true), Some((1, TARGET_HZ)));
            if read_wrong_generation {
                f.tick(600, 0.6, Some(f.read(550, TARGET_HZ, 2)), true);
            } else {
                f.tick(1000, 1.0, Some(f.read(950, TARGET_HZ - 1, 1)), true);
                assert_eq!(f.phase(), Phase::Moving);
                f.tick(5300, 5.3, None, true);
            }
            assert_eq!(f.phase(), Phase::CheckDial);
            assert!(f.scout.locked());
            assert!(f.scout.verify(f.start + Duration::from_secs(6), "test radio", f.read(5999, TARGET_HZ, 1)).is_err());
            assert!(f.scout.verify(f.start + Duration::from_secs(6), "test radio", f.read(5999, START_HZ, 1)).is_ok());
            assert!(!f.scout.locked());
        }
    }

    #[test]
    fn stop_retires_capture_and_checks_one_exact_return() {
        let mut f = Fixture::new();
        f.start_listening();
        let token = f.scout.token(1, f.mode).unwrap();
        f.scout.stop(f.start + Duration::from_secs(3), "Cancelled", true);
        f.scout.stop(f.start + Duration::from_secs(4), "Cancelled", true);
        assert_eq!(f.phase(), Phase::Returning);
        assert!(f.scout.locked());
        assert!(!f.scout.period(token, 1, f.mode, Some(&[]), &None, |_, _| Heard::default()));
        assert_eq!(f.tick(4500, 4.5, Some(f.read(4400, TARGET_HZ, 1)), true), Some((1, START_HZ)));
        assert_eq!(f.tick(4600, 4.6, Some(f.read(3000, START_HZ, 1)), true), None);
        assert_eq!(f.phase(), Phase::Returning);
        assert_eq!(f.tick(4700, 4.7, Some(f.read(4600, START_HZ, 1)), true), None);
        assert_eq!(f.phase(), Phase::Stopped);
        assert!(!f.scout.locked());
        assert_eq!(f.scout.snapshot(&None)["finalHz"], START_HZ);
    }

    #[test]
    fn invalid_and_retired_periods_cannot_be_ranked() {
        let mut f = Fixture::new();
        let goal = Some(("g1".into(), 1));
        f.start_listening();
        let token = f.scout.token(1, f.mode).unwrap();
        assert!(!f.scout.period(token, 1, f.mode, None, &goal, |_, _| unreachable!()));
        let old_dial = Decode::new(2, f.mode, -5, 0.0, 1250, "CQ K1ABC FN42", START_HZ);
        assert!(!f.scout.period(token, 2, f.mode, Some(&[old_dial]), &goal, |_, _| unreachable!()));
        for slot in [3, 4] {
            let make_cq = |call| Decode::new(slot, f.mode, -5, 0.0, 1250, call, TARGET_HZ);
            let d = [make_cq("CQ K1ABC FN42"), make_cq("CQ K1ABC/P FN42")];
            assert!(f.scout.period(token, slot, f.mode, Some(&d), &goal, |_, _| Heard {
                entity: Some("United States".into()),
                new_entity: true,
                eligible: true,
                goal_match: true,
            }));
        }
        f.tick(74000, 74.0, Some(f.read(73900, TARGET_HZ, 1)), true);
        assert_eq!(f.phase(), Phase::Listening, "hold through the complete last UTC period");
        f.tick(75000, 75.0, Some(f.read(74900, TARGET_HZ, 1)), true);
        assert_eq!(f.phase(), Phase::Moving);
        assert!(!f.scout.period(token, 4, f.mode, Some(&[]), &goal, |_, _| unreachable!()));
        let snapshot = f.scout.snapshot(&goal);
        let leg = &snapshot["legs"][0];
        assert_eq!(leg["validPeriods"], 2);
        assert_eq!(leg["excludedPeriods"], 2);
        assert_eq!(leg["calls"], 1);
        assert_eq!(leg["goalMatches"], 1);
        assert_eq!(leg["entities"], 1);
        assert_eq!(leg["status"], "complete");

        let survey = f.scout.survey.as_mut().unwrap();
        survey.finish(f.start + Duration::from_secs(76));
        assert_eq!(f.scout.snapshot(&goal)["recommendedBand"], "40m");
        assert_eq!(f.scout.snapshot(&None)["rankingStale"], true);
        assert!(f.scout.snapshot(&None)["recommendedBand"].is_null());
    }

    #[test]
    fn a_call_signed_from_two_states_is_two_stations() {
        let mut f = Fixture::new();
        f.start_listening();
        let token = f.scout.token(1, f.mode).unwrap();
        let cq = |text| Decode::new(3, f.mode, -5, 0.0, 1250, text, TARGET_HZ);
        let d = [cq("CQ W1AW/7OR"), cq("CQ W1AW/4SC"), cq("CQ K1ABC FN42"), cq("CQ K1ABC/P FN42")];
        assert!(f.scout.period(token, 3, f.mode, Some(&d), &None, |_, _| Heard::default()));
        assert_eq!(f.scout.snapshot(&None)["legs"][0]["calls"], 3);
    }

    #[test]
    fn a_real_radio_is_tuned_over_cat_or_by_hand_and_confirmed_by_readback() {
        for accepts in [true, false] {
            let mut f = Fixture::new();
            let start = Start { simulated: false, fx4cr: false, now: f.start, goal: None };
            f.scout.begin(REQUEST, f.mode, f.read(0, START_HZ, 1), start, || true).unwrap();
            // The recovery record is saved (off this thread) before anything moves.
            let mut ms = 100;
            while f.phase() != Phase::Moving {
                assert!(ms < 3000, "the recovery record was not saved");
                assert_eq!(f.tick_with(ms, ms as f64 / 1e3, Some(f.read(ms - 50, START_HZ, 1)), true, accepts), None);
                std::thread::sleep(Duration::from_millis(5));
                ms += 10;
            }
            let moved = f.tick_with(ms, ms as f64 / 1e3, Some(f.read(ms - 5, START_HZ, 1)), true, accepts);
            assert_eq!(moved, Some((1, TARGET_HZ)), "the move is requested from the radio once");
            assert_eq!(f.scout.snapshot(&None)["autoDial"], accepts);
            assert_eq!(f.tick_with(ms + 100, 0.0, Some(f.read(ms + 50, START_HZ, 1)), true, accepts), None, "not twice");
            if accepts {
                // The radio took the command but never reported the dial: the operator is asked.
                f.tick_with(ms + 10_500, 0.0, Some(f.read(ms + 10_400, START_HZ, 1)), true, accepts);
                assert_eq!(f.phase(), Phase::Moving);
                assert_eq!(f.scout.snapshot(&None)["autoDial"], false);
            }
            // Either way, a reading taken after the move confirms it.
            f.tick_with(ms + 11_000, 0.0, Some(f.read(ms + 10_900, TARGET_HZ, 1)), true, accepts);
            assert_eq!(f.phase(), Phase::Settling);
            let _ = fs::remove_file(&f.scout.path);
        }
    }

    #[test]
    fn operator_control_loss_revokes_simulated_return() {
        let mut f = Fixture::new();
        f.start_listening();
        let changed = f.read(2400, 21_074_000, 1);
        assert_eq!(f.tick(2500, 2.5, Some(changed), true), None);
        assert_eq!(f.phase(), Phase::CheckDial);
        f.scout.stop(f.start + Duration::from_secs(3), "Stop", true);
        assert_eq!(f.tick(3100, 3.1, Some(changed), true), None);
        assert!(f.scout.locked());
    }

    #[test]
    fn reboot_recovery_requires_matching_identity_exact_dial_and_new_read() {
        let mut f = Fixture::new();
        let record = Recovery { original_hz: START_HZ, rig: "test radio".into() };
        let path = f.scout.path.clone();
        write_record(path.clone(), record).recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        f.scout = Scout::new(path.clone());
        assert!(f.scout.locked());
        let now = f.start + Duration::from_secs(1);
        let read = f.read(990, START_HZ, 1);
        assert!(f.scout.verify(now, "different receiver", read).is_err());
        assert!(f.scout.verify(now, "test radio", f.read(990, START_HZ + 1, 1)).is_err());
        f.scout.verify(now, "test radio", read).unwrap();
        assert_eq!(f.tick(1100, 1.1, Some(read), true), None);
        assert!(path.is_file());
        assert_eq!(f.tick(1200, 1.2, Some(f.read(1190, START_HZ, 1)), true), None);
        let cleanup = f.scout.cleanup.take().unwrap();
        assert!(cleanup.recv_timeout(Duration::from_secs(2)).unwrap().is_ok());
        assert!(!path.exists());

        fs::write(&path, b"invalid").unwrap();
        f.scout = Scout::new(path.clone());
        assert!(f.scout.locked());
        assert!(f.scout.verify(now, "test radio", read).unwrap_err().contains("scout-recovery-v1.json aside"));
        assert_eq!(fs::read(&path).unwrap(), b"invalid");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_record_removed_by_hand_after_the_check_still_clears() {
        let mut f = Fixture::new();
        let path = f.scout.path.clone();
        let record = Recovery { original_hz: START_HZ, rig: "test radio".into() };
        write_record(path.clone(), record).recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        f.scout = Scout::new(path.clone());
        let now = f.start + Duration::from_secs(1);
        let read = f.read(990, START_HZ, 1);
        f.scout.verify(now, "test radio", read).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(f.tick(1200, 1.2, Some(f.read(1190, START_HZ, 1)), true), None);
        let deadline = Instant::now() + Duration::from_secs(2);
        while f.scout.locked() {
            assert!(Instant::now() < deadline, "the station stayed locked");
            f.tick(1300, 1.3, Some(f.read(1290, START_HZ, 1)), true);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(f.scout.recovery.is_none());
    }
}
