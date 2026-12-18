use qso_common::{Bands, Calls, CqInfo, FtxMode, Report};
use qso_ftx::{FtxEncoder, QSORecord, Raw, TxKind, TxPlan};
use std::collections::VecDeque;

use crate::receive::{Period, Receiver};

pub(crate) const WATCHDOG: f64 = 300.0;
const FRESH: f64 = 45.0;

pub(crate) struct Session {
    pub(crate) receiver: Receiver,
    pub(crate) epoch: u64,
    pub(crate) candidates: VecDeque<Candidate>,
    pub(crate) contact: Option<Contact>,
}

impl Session {
    pub(crate) fn new(receiver: Receiver, epoch: u64) -> Self {
        Self {
            receiver,
            epoch,
            candidates: VecDeque::new(),
            contact: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Candidate {
    pub(crate) id: u64,
    pub(crate) period: Period,
    pub(crate) call: String,
    pub(crate) grid: String,
    pub(crate) verification: Option<crate::fox_verify::Verification>,
}

impl Candidate {
    pub(crate) fn new(id: u64, period: Period, row: &Raw) -> Option<Self> {
        let (call, grid) = if let Some(cq) = CqInfo::parse(&row.text) {
            (Calls::clean(&cq.call), cq.grid.unwrap_or_default())
        } else {
            (Directed::parse(&row.text)?.from, String::new())
        };
        Calls::is_callsign(&call).then_some(Self {
            id,
            period,
            verification: None,
            call,
            grid,
        })
    }

    pub(crate) fn fresh(&self, now: f64) -> bool {
        fresh(self.period.slot, now)
    }
}

struct Directed {
    to: String,
    from: String,
    payload: String,
}

impl Directed {
    fn parse(text: &str) -> Option<Self> {
        let [to, from, payload]: [String; 3] = Calls::tokens(text).try_into().ok()?;
        let (to, from) = (Calls::clean(&to), Calls::clean(&from));
        if !Calls::is_callsign(&to)
            || !Calls::is_callsign(&from)
            || !(payload == "RR73" || Report::parse(&payload).is_some_and(|(_, roger)| !roger))
        {
            return None;
        }
        Some(Self { to, from, payload })
    }
}

fn fresh(slot: i64, now: f64) -> bool {
    (FtxMode::Ft8.decode_at()..=FRESH).contains(&(now - FtxMode::Ft8.start_of_slot(slot)))
}

pub(crate) enum Outcome {
    Transmit(TxPlan),
    Complete(QSORecord),
}

pub(crate) struct Contact {
    pub(crate) target: Candidate,
    pub(crate) call_sign: String,
    pub(crate) grid: String,
    pub(crate) freq: i32,
    pub(crate) start: f64,
    pub(crate) deadline: f64,
    last_heard: i64,
    last_period: i64,
    sent_call: Option<i64>,
    sent_ack: Option<i64>,
    reports: Option<(String, String)>,
}

impl Contact {
    pub(crate) fn new(
        target: Candidate,
        call_sign: String,
        grid: String,
        freq: i32,
        now: f64,
        timeout: f64,
    ) -> Self {
        let heard = target.period.slot;
        Self {
            target,
            call_sign,
            grid,
            freq,
            start: now,
            deadline: now + timeout.min(WATCHDOG),
            last_heard: heard,
            last_period: heard,
            sent_call: None,
            sent_ack: None,
            reports: None,
        }
    }

    pub(crate) fn plan(&self, slot: i64) -> TxPlan {
        let (kind, tail) = match &self.reports {
            Some((sent, _)) => (TxKind::RogerReport, format!("R{sent}")),
            None => (TxKind::Grid, self.grid.chars().take(4).collect()),
        };
        let fox = &self.target.call;
        TxPlan {
            slot,
            kind,
            message: format!("{} {} {tail}", self.fox_word(), self.call_sign),
            call: Some(fox.clone()),
        }
    }

    /// The Fox's call as our messages carry it: a compound or nonstandard call (`KH1/KH7Z`)
    /// can only be hashed in a message that also carries a report or grid, as WSJT-X sends it.
    pub(crate) fn fox_word(&self) -> String {
        let fox = &self.target.call;
        if FtxEncoder::is_standard_call(fox) { fox.clone() } else { format!("<{fox}>") }
    }

    pub(crate) fn completed_tx(&mut self, slot: i64, kind: TxKind) {
        match kind {
            TxKind::Grid => {
                self.sent_call.get_or_insert(slot);
            }
            TxKind::RogerReport => {
                self.sent_ack.get_or_insert(slot);
            }
            _ => {}
        }
    }

    pub(crate) fn alive(&self, now: f64) -> bool {
        now >= self.start
            && now < self.deadline
            && now - FtxMode::Ft8.start_of_slot(self.last_heard)
                <= FRESH + 2.0 * FtxMode::Ft8.period()
    }

    pub(crate) fn receive(&mut self, slot: i64, rows: &[Raw], now: f64) -> Option<Outcome> {
        if slot <= self.last_period || slot % 2 != 0 || !self.alive(now) {
            return None;
        }
        self.last_period = slot;
        for row in rows {
            if let Some(heard) =
                Candidate::new(0, self.target.period, row).filter(|r| r.call == self.target.call)
            {
                self.last_heard = slot;
                if self.target.grid.is_empty() {
                    self.target.grid = heard.grid;
                }
            }
            let Some(msg) = Directed::parse(&row.text)
                .filter(|m| m.from == self.target.call && m.to == self.call_sign)
            else {
                continue;
            };
            if msg.payload == "RR73" {
                if let Some((sent, rcvd)) = self
                    .reports
                    .as_ref()
                    .filter(|_| self.sent_ack.is_some_and(|s| s < slot))
                {
                    return Some(Outcome::Complete(QSORecord {
                        call: msg.from,
                        grid: self.target.grid.clone(),
                        sent: sent.clone(),
                        rcvd: rcvd.clone(),
                        start: self.sent_call.map_or(self.start, |s| {
                            FtxMode::Ft8.start_of_slot(s) + FtxMode::TX_START
                        }),
                        end: now,
                        band: Bands::name(self.target.period.receiver.dial),
                        mode: FtxMode::Ft8,
                        dial_hz: self.target.period.receiver.dial,
                        tx_freq: self.freq,
                        manual: true,
                        answered_cq: true,
                    }));
                }
            } else if self.reports.is_none() && self.sent_call.is_some_and(|s| s < slot) {
                if let Some((rcvd, _)) = Report::parse(&msg.payload) {
                    self.reports = Some((Report::format(row.snr), Report::received(rcvd)));
                }
            }
        }
        self.can_send(slot + 1, now)
            .then(|| Outcome::Transmit(self.plan(slot + 1)))
    }

    pub(crate) fn can_send(&self, slot: i64, now: f64) -> bool {
        slot % 2 == 1
            && self.alive(now)
            && FtxMode::Ft8.start_of_slot(slot) + FtxMode::TX_START + 13.0 <= self.deadline
            && self.last_heard == slot - 1
    }
}
