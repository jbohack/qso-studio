//! Contact and award progress for the current call and grid.

use super::units;
use qso_data::goal_log::GoalLog;
use serde_json::{json, Value};
use std::collections::HashSet;

pub(super) fn totals(log: &GoalLog) -> Value {
    let worked = log.entries.len();
    let confirmed = log.entries.iter().filter(|fact| fact.confirmed).count();
    let percent = if worked == 0 { 0.0 } else { (1000.0 * confirmed as f64 / worked as f64).round() / 10.0 };
    json!({"worked": worked, "confirmed": confirmed, "percent": percent})
}

/// Compare two versions of the same station evidence, before and after applying receipts.
pub(super) fn gains(before: &GoalLog, after: &GoalLog) -> Value {
    fn contact_key(fact: &qso_data::goal_log::Fact) -> (&str, &str, qso_common::FtxMode, i64, bool) {
        (fact.call.as_str(), fact.band.as_str(), fact.mode, fact.utc, fact.minute_precision)
    }
    let known: HashSet<_> = before.entries.iter().filter(|fact| fact.confirmed)
        .map(contact_key).collect();
    let confirmations = after.entries.iter().filter(|fact| fact.confirmed)
        .filter(|fact| !known.contains(&contact_key(fact))).count();

    let new_units = |program| {
        let previously_confirmed: HashSet<_> = before.entries.iter().filter(|fact| fact.confirmed)
            .flat_map(|fact| units(fact, program)).collect();
        after.entries.iter().filter(|fact| fact.confirmed)
            .flat_map(|fact| units(fact, program))
            .filter(|unit| !previously_confirmed.contains(unit))
            .collect::<HashSet<_>>().len()
    };

    json!({
        "confirmations": confirmations,
        "entities": new_units("entity"),
        "states": new_units("state"),
        "grids": new_units("grid"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use qso_data::goal_log::Fact;

    fn contact(call: &str, confirmed: bool) -> Fact {
        let mut fact = Fact::default();
        fact.call = call.into();
        fact.confirmed = confirmed;
        fact
    }

    #[test]
    fn progress_totals_include_all_contacts_and_round_to_one_decimal() {
        let mut log = GoalLog::default();
        assert_eq!(totals(&log), json!({"worked": 0, "confirmed": 0, "percent": 0.0}));
        log.entries = vec![contact("K1ABC", true), contact("K1DEF", false), contact("K1GHI", false)];
        assert_eq!(totals(&log), json!({"worked": 3, "confirmed": 1, "percent": 33.3}));
    }

    #[test]
    fn gains_count_unique_resolved_units_and_include_both_boundary_grids() {
        let mut existing = contact("K1ABC", true);
        existing.entity = "United States".into();
        existing.grid = "FN42".into();
        let mut confirmed = contact("K1DEF", false);
        confirmed.entity = existing.entity.clone();
        confirmed.state = "MA".into();
        confirmed.grid = existing.grid.clone();
        confirmed.boundary_grids = ["FN42", "FN43"].map(String::from).into_iter().collect();
        // Use unresolved fields as emitted by the log when evidence conflicts.
        let unresolved = contact("K1GHI", false);
        let mut before = GoalLog::default();
        before.entries = vec![existing, confirmed, unresolved];

        let mut after = before.clone();
        after.entries[1].confirmed = true;
        after.entries[2].confirmed = true;
        after.entries.swap(0, 2);
        assert_eq!(gains(&before, &after), json!({"confirmations": 2, "entities": 0, "states": 1, "grids": 1}));
        assert_eq!(gains(&after, &after), json!({"confirmations": 0, "entities": 0, "states": 0, "grids": 0}));
    }
}
