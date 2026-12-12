//! Pure goal rules. Progress is built from station-scoped facts off the operating thread.
use crate::goal_log::{Fact, GoalLog};
use qso_common::{Bands, Calls, FtxMode, Locator};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    Call,
    Entity,
    Grid,
    NewGrid,
    NewEntity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Completion {
    Watch,
    Worked,
    Confirmed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Spec {
    pub label: String,
    pub kind: Kind,
    pub targets: Vec<String>,
    pub bands: Vec<String>,
    pub modes: Vec<String>,
    pub completion: Completion,
    pub count: usize,
    pub notify: bool,
    pub expires_utc: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Goal {
    pub id: String,
    pub spec: Spec,
    pub created_utc: i64,
    pub baseline: BTreeSet<String>,
}

#[derive(Default, Debug)]
pub struct Progress {
    worked: BTreeSet<String>,
    confirmed: BTreeSet<String>,
    pub has_confirmations: bool,
}

pub struct Candidate<'a> {
    pub call: &'a str,
    pub grid: Option<&'a str>,
    pub entity: Option<&'a str>,
    pub band: &'a str,
    pub mode: FtxMode,
    pub reliable: bool,
}

#[derive(Debug, PartialEq)]
pub enum Evaluation<'a> {
    Match(&'a str),
    Miss,
    Unknown,
    Complete,
}

impl Spec {
    pub fn incremental(&self) -> bool {
        matches!(self.kind, Kind::NewGrid | Kind::NewEntity)
    }

    pub fn normalize(&mut self, entities: &BTreeSet<String>) -> Result<(), &'static str> {
        if self.label.chars().any(char::is_control) || self.label.chars().count() > 64 || self.label.trim().is_empty() {
            return Err("Use a goal name of 1–64 characters");
        }
        self.label = self.label.trim().into();
        if self.bands.is_empty() || self.modes.is_empty() || duplicates(&self.bands) || duplicates(&self.modes) {
            return Err("Choose at least one band and mode without duplicates");
        }
        for m in &self.modes {
            let mode = m.parse::<FtxMode>().map_err(|_| "Unknown mode")?;
            if m != mode.name() || self.bands.iter().any(|b| Bands::dial(b, mode).is_none()) {
                return Err("Choose bands available in every selected mode");
            }
        }
        if self.incremental() != self.targets.is_empty() || self.targets.len() > 64 {
            return Err("Choose 1–64 targets, or leave targets empty for new grids or entities");
        }
        if !(1..=100).contains(&self.count)
            || (self.kind != Kind::NewGrid && self.count != 1)
            || (self.incremental() && self.completion != Completion::Worked)
        {
            return Err("Invalid goal count or completion rule");
        }
        for target in &mut self.targets {
            if target.chars().any(char::is_control) {
                return Err("Invalid goal target");
            }
            *target = target.trim().to_string();
            match self.kind {
                Kind::Call => {
                    target.make_ascii_uppercase();
                    if !Calls::is_callsign(target) || target.split('/').any(str::is_empty) {
                        return Err("Enter complete call signs, including any portable suffix");
                    }
                }
                Kind::Entity => {
                    if !entities.contains(target) {
                        return Err("Choose a known country");
                    }
                }
                Kind::Grid => {
                    target.make_ascii_uppercase();
                    if !Locator::is_grid(target) || !Locator::is_grid(&target[..4]) {
                        return Err("Use a four or six character Maidenhead grid");
                    }
                    target.truncate(4);
                }
                _ => unreachable!(),
            }
        }
        if duplicates(&self.targets) {
            return Err("Each goal target must be different");
        }
        Ok(())
    }

    pub fn in_scope(&self, band: &str, mode: FtxMode) -> bool {
        self.bands.iter().any(|b| b == band) && self.modes.iter().any(|m| m == mode.name())
    }

    fn fact_keys<'a>(&'a self, fact: &'a Fact) -> impl Iterator<Item = &'a str> {
        let keys = match self.kind {
            Kind::Call => Some(fact.call.as_str()),
            Kind::Entity | Kind::NewEntity => Some(fact.entity.as_str()),
            Kind::Grid | Kind::NewGrid => None,
        };
        keys.into_iter().chain(fact.grids().filter(move |_| keys.is_none())).filter(move |key| {
            self.in_scope(&fact.band, fact.mode)
                && !key.is_empty()
                && (self.incremental() || self.targets.iter().any(|target| target == key))
        })
    }
    pub fn expired(&self, now: i64) -> bool {
        self.expires_utc.is_some_and(|at| at <= now)
    }
}

fn duplicates(values: &[String]) -> bool {
    values.iter().collect::<BTreeSet<_>>().len() != values.len()
}

impl Goal {
    /// Pausing or renaming a goal must not move its starting line.
    pub fn new(id: String, spec: Spec, now: i64, log: &GoalLog) -> Self {
        let baseline = if spec.incremental() {
            log.entries.iter().flat_map(|f| spec.fact_keys(f).map(str::to_owned)).collect()
        } else {
            BTreeSet::new()
        };
        Self { id, spec, created_utc: now, baseline }
    }

    pub fn progress(&self, log: &GoalLog) -> Progress {
        let mut p = Progress { has_confirmations: log.has_confirmations, ..Progress::default() };
        if self.spec.completion == Completion::Watch {
            return p;
        }
        for f in &log.entries {
            if self.spec.incremental() && f.utc < self.created_utc {
                continue;
            }
            for key in self.spec.fact_keys(f).filter(|key| !self.baseline.contains(*key)) {
                p.worked.insert(key.into());
                if f.confirmed {
                    p.confirmed.insert(key.into());
                }
            }
        }
        p
    }

    pub fn total(&self) -> usize {
        if self.spec.incremental() {
            self.spec.count
        } else {
            self.spec.targets.len()
        }
    }

    pub fn achieved<'a>(&self, p: &'a Progress) -> &'a BTreeSet<String> {
        if self.spec.completion == Completion::Confirmed {
            &p.confirmed
        } else {
            &p.worked
        }
    }

    pub fn complete(&self, p: &Progress) -> bool {
        self.spec.completion != Completion::Watch && self.achieved(p).len() >= self.total()
    }

    pub fn waiting_for_qsl(&self, p: &Progress) -> bool {
        self.spec.completion == Completion::Confirmed && p.worked.len() > p.confirmed.len()
    }

    pub fn evaluate<'a>(&self, c: Candidate<'a>, p: &Progress, now: i64) -> Evaluation<'a> {
        if self.spec.expired(now) || !self.spec.in_scope(c.band, c.mode) {
            return Evaluation::Miss;
        }
        if self.complete(p) {
            return Evaluation::Complete;
        }
        if !c.reliable || !Calls::is_callsign(c.call) || (self.spec.completion == Completion::Confirmed && !p.has_confirmations) {
            return Evaluation::Unknown;
        }
        let key = match self.spec.kind {
            Kind::Call => c.call,
            Kind::Entity | Kind::NewEntity => match c.entity {
                Some(name) if !name.is_empty() => name,
                _ => return Evaluation::Unknown,
            },
            Kind::Grid | Kind::NewGrid => match c.grid {
                Some(g) if Locator::is_grid(g) && Locator::is_grid(&g[..4]) => &g[..4],
                _ => return Evaluation::Unknown,
            },
        };
        if (!self.spec.incremental() && !self.spec.targets.iter().any(|x| x == key))
            || self.baseline.contains(key)
            || self.achieved(p).contains(key)
        {
            Evaluation::Miss
        } else {
            Evaluation::Match(key)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec {
            label: "Portable".into(),
            kind: Kind::Call,
            targets: vec!["JA1ABC/P".into()],
            bands: vec!["15m".into()],
            modes: vec!["FT8".into()],
            completion: Completion::Worked,
            count: 1,
            notify: false,
            expires_utc: None,
        }
    }

    fn candidate() -> Candidate<'static> {
        Candidate { call: "JA1ABC/P", grid: Some("PM95"), entity: Some("Japan"), band: "15m", mode: FtxMode::Ft8, reliable: true }
    }

    fn fact(grid: &str, utc: i64) -> Fact {
        Fact {
            call: "JA1ABC/P".into(),
            entity: "Japan".into(),
            grid: grid.into(),
            band: "15m".into(),
            mode: FtxMode::Ft8,
            utc,
            minute_precision: false,
            confirmed: false,
            ..Fact::default()
        }
    }

    #[test]
    fn new_squares_keep_the_baseline_across_reloads_and_utc_midnight() {
        let mut log = GoalLog { entries: vec![fact("PM95", 86300)], ..GoalLog::default() };
        let spec = Spec { kind: Kind::NewGrid, targets: vec![], count: 2, ..spec() };
        let goal = Goal::new("g1".into(), spec, 86399, &log);
        log.entries.extend([fact("PM95", 86400), fact("PM96", 86400), fact("PM96", 86500), fact("PM97", 86000)]);
        let p = goal.progress(&log);
        assert_eq!(goal.achieved(&p), &BTreeSet::from(["PM96".into()]));
        assert_eq!(goal.evaluate(candidate(), &p, 86550), Evaluation::Miss);
        assert_eq!(goal.evaluate(Candidate { grid: None, ..candidate() }, &p, 86550), Evaluation::Unknown);
        log.entries.push(fact("PM97", 86580));
        assert!(goal.complete(&goal.progress(&log)));
        let next = Goal::new("g1".into(), goal.spec, 86600, &log);
        assert!(next.achieved(&next.progress(&log)).is_empty());
    }

    #[test]
    fn receipt_can_confirm_a_different_call_in_the_same_entity_and_be_corrected() {
        let goal = Goal::new(
            "g1".into(),
            Spec { kind: Kind::Entity, targets: vec!["Japan".into()], completion: Completion::Confirmed, ..spec() },
            100,
            &GoalLog::default(),
        );
        let mut log = GoalLog { entries: vec![fact("PM95", 1)], ..GoalLog::default() };
        assert_eq!(goal.evaluate(candidate(), &goal.progress(&log), 101), Evaluation::Unknown);
        log.has_confirmations = true;
        assert!(goal.waiting_for_qsl(&goal.progress(&log)));
        log.entries.push(Fact { call: "JA2ABC".into(), confirmed: true, ..fact("PM96", 2) });
        assert_eq!(goal.evaluate(candidate(), &goal.progress(&log), 102), Evaluation::Complete);
        log.entries.pop();
        assert_eq!(goal.evaluate(candidate(), &goal.progress(&log), 103), Evaluation::Match("Japan"));
    }

    #[test]
    fn exact_call_and_fresh_evidence_only() {
        let log = GoalLog::default();
        let g = Goal::new("g1".into(), Spec { expires_utc: Some(200), ..spec() }, 1, &log);
        let p = g.progress(&log);
        assert_eq!(g.evaluate(candidate(), &p, 199), Evaluation::Match("JA1ABC/P"));
        assert_eq!(g.evaluate(candidate(), &p, 200), Evaluation::Miss);
        for c in [
            Candidate { call: "JA1ABC", ..candidate() },
            Candidate { mode: FtxMode::Ft4, ..candidate() },
            Candidate { band: "20m", ..candidate() },
        ] {
            assert_eq!(g.evaluate(c, &p, 1), Evaluation::Miss);
        }
        assert_eq!(g.evaluate(Candidate { reliable: false, ..candidate() }, &p, 1), Evaluation::Unknown);
    }

    #[test]
    fn validate_before_creating_a_goal() {
        let entities = BTreeSet::from(["Japan".into()]);
        for mut invalid in [
            Spec { targets: vec![], ..spec() },
            Spec { targets: vec!["ja1abc/p".into(), "JA1ABC/P".into()], ..spec() },
            Spec { targets: vec!["JA1ABC//P".into()], ..spec() },
            Spec { label: "x".repeat(65), ..spec() },
            Spec { kind: Kind::Entity, ..spec() },
            Spec { kind: Kind::NewGrid, ..spec() },
            Spec { bands: vec!["160m".into()], modes: vec!["FT4".into()], ..spec() },
            Spec { kind: Kind::Grid, targets: vec!["rr73".into()], ..spec() },
        ] {
            assert!(invalid.normalize(&entities).is_err());
        }
        let mut grid = Spec { kind: Kind::Grid, targets: vec!["pm95aa".into()], ..spec() };
        grid.normalize(&entities).unwrap();
        assert_eq!(grid.targets, ["PM95"]);
        let mut country = Spec { kind: Kind::Entity, targets: vec!["Japan".into()], ..spec() };
        country.normalize(&entities).unwrap();
        let g = Goal::new("1".into(), country, 0, &GoalLog::default());
        assert_eq!(g.evaluate(candidate(), &Progress::default(), 1), Evaluation::Match("Japan"));
    }
}
