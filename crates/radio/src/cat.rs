//! Yaesu CAT protocol: commands, answers and model IDs (`fa_command`, `number`, `model`, and the
//! meter and tuner readings the poll decodes).

/// "FA<hz>;" with the 9-digit dial frequency the FT-991 family wants (more digits above 1 GHz).
pub fn fa_command(hz: u64) -> String {
    format!("FA{hz:09};")
}

/// The number in an answer such as "PC100;" or "RM5128;" after `prefix` (None if the answer is
/// for another command, isn't a number or isn't whole). The dial: `rig::dial`, which also checks
/// the digit count.
pub fn number(reply: &str, prefix: &str) -> Option<u64> {
    let digits = reply.strip_prefix(prefix)?.strip_suffix(';')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The model for an "ID" answer. IDs as in Hamlib's newcat.c.
pub fn model(id: &str) -> String {
    match id {
        "ID0570;" => "FT-991",
        "ID0670;" => "FT-991A",
        "ID0135;" | "ID0650;" => "FT-891",
        "ID0800;" => "FT-710",
        "ID0761;" => "FTdx10",
        "ID0681;" => "FTdx101D",
        "ID0682;" => "FTdx101MP",
        "ID0462;" => "FTdx3000",
        "ID0362;" => "FTdx5000",
        "ID0583;" => "FTdx1200",
        "ID0310;" => "FT-950",
        "ID0241;" => "FT-450",
        "ID0244;" => "FT-450D",
        "ID0251;" => "FT-2000",
        "ID0252;" => "FT-2000D",
        "ID0101;" | "ID0102;" | "ID0103;" => "FTdx9000",
        "ID0840;" => "FTX-1",
        _ => {
            let inner = id.get(2..id.len().saturating_sub(1).max(2)).unwrap_or("");
            return format!("Yaesu {inner}");
        }
    }
    .to_string()
}

pub use crate::rig::Tuner;

/// The antenna tuner from an "AC" answer: "AC00x;", x = 0 off, 1 on, 2 tuning.
pub fn tuner(reply: &str) -> Option<Tuner> {
    if !reply.starts_with("AC") || reply.len() < 6 {
        return None;
    }
    Some(match reply.as_bytes()[4] {
        b'0' => Tuner::Off,
        b'2' => Tuner::Tuning,
        _ => Tuner::On,
    })
}

/// A meter reading ("RM5128;" -> 128). Only the first three digits are the reading: the FT-710,
/// FTdx10 and FTdx101 add three more ("RM5128000;"), which would read 1000 times too high.
pub fn meter(reply: &str, prefix: &str) -> Option<u64> {
    let digits = reply.strip_prefix(prefix)?.strip_suffix(';')?;
    if digits.len() < 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits[..3].parse().ok()
}

/// RM6 meter 0-255: 0 = 1.0, ~ 128 = 3.0 (FT-991 scale, approximate).
pub fn swr_from_meter(rm: u64) -> f64 {
    1.0 + rm as f64 / 64.0
}

/// RM5 power out, RM4 ALC: 0-255 meter readings, as 0-100 % of the meter scale.
pub fn meter_percent(rm: u64) -> i32 {
    (rm * 100 / 255) as i32
}

/// "TX2;": the radio is transmitting with CAT Tx off (its tuner, MOX, the mic's PTT).
pub fn transmitting_by_itself(reply: &str) -> bool {
    reply == "TX2;"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meters() {
        assert_eq!(meter("RM5128;", "RM5"), Some(128)); // FT-991/991A, FT-891
        assert_eq!(meter("RM5128000;", "RM5"), Some(128)); // FT-710, FTdx10, FTdx101
        assert_eq!(meter("RM6000;", "RM6"), Some(0));
        assert_eq!(meter("RM5;", "RM5"), None);
        assert_eq!(meter("?;", "RM5"), None);
    }

    #[test]
    fn fa() {
        assert_eq!(fa_command(14_074_000), "FA014074000;");
        assert_eq!(fa_command(7_074_500), "FA007074500;");
        assert_eq!(fa_command(0), "FA000000000;");
        assert_eq!(fa_command(1_240_000_000), "FA1240000000;");
        assert_eq!(fa_command(14_074_000).len(), 12);
    }

    #[test]
    fn numbers() {
        assert_eq!(number("FA014074000;", "FA"), Some(14_074_000));
        assert_eq!(number("PC100;", "PC"), Some(100));
        assert_eq!(number("RM5128;", "RM5"), Some(128));
        assert_eq!(number("RM6000;", "RM6"), Some(0));
        assert_eq!(number("RM4255;", "RM5"), None);
        assert_eq!(number("FA;", "FA"), None);
        assert_eq!(number("?;", "FA"), None);
        assert_eq!(number("FA01407x000;", "FA"), None);
        assert_eq!(number("PC1000", "PC"), None); // not whole
        assert_eq!(number("ID0670;", "ID"), Some(670));
    }

    #[test]
    fn models() {
        assert_eq!(model("ID0670;"), "FT-991A");
        assert_eq!(model("ID0570;"), "FT-991");
        assert_eq!(model("ID0650;"), "FT-891");
        assert_eq!(model("ID0135;"), "FT-891");
        assert_eq!(model("ID0800;"), "FT-710");
        assert_eq!(model("ID0761;"), "FTdx10");
        assert_eq!(model("ID0681;"), "FTdx101D");
        assert_eq!(model("ID0682;"), "FTdx101MP");
        assert_eq!(model("ID0462;"), "FTdx3000");
        assert_eq!(model("ID0362;"), "FTdx5000");
        assert_eq!(model("ID0583;"), "FTdx1200");
        assert_eq!(model("ID0310;"), "FT-950");
        assert_eq!(model("ID0241;"), "FT-450");
        assert_eq!(model("ID0244;"), "FT-450D");
        assert_eq!(model("ID0251;"), "FT-2000");
        assert_eq!(model("ID0252;"), "FT-2000D");
        assert_eq!(model("ID0102;"), "FTdx9000");
        assert_eq!(model("ID0840;"), "FTX-1");
        assert_eq!(model("ID0999;"), "Yaesu 0999");
        assert_eq!(model(""), "Yaesu ");
        assert_eq!(model("I"), "Yaesu ");
    }

    #[test]
    fn tuner_and_meters() {
        assert_eq!(tuner("AC000;"), Some(Tuner::Off));
        assert_eq!(tuner("AC001;"), Some(Tuner::On));
        assert_eq!(tuner("AC002;"), Some(Tuner::Tuning));
        assert_eq!(tuner("AC0;"), None);
        assert_eq!(tuner("FA014074000;"), None);
        assert_eq!(swr_from_meter(0), 1.0);
        assert_eq!(swr_from_meter(128), 3.0);
        assert_eq!(meter_percent(255), 100);
        assert_eq!(meter_percent(128), 50);
        assert!(transmitting_by_itself("TX2;"));
        assert!(!transmitting_by_itself("TX1;"));
    }
}
