//! Messages put together from the frames heard on one frequency.

use crate::call::{self, ELSEWHERE};
use crate::decode::Decode;
use crate::frame::{checksum, Command, Content};
use crate::speed::Speed;

/// Periods without a frame after which a message is given up on.
const MISSED: i64 = 3;
/// In place of a frame that wasn't copied.
const GAP: &str = " … ";
/// The longest text kept of one message.
const LONGEST: usize = 8_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// More frames are expected.
    Receiving,
    /// Its last frame arrived.
    Complete,
    /// It stopped, or another started, before its last frame.
    Cut,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub id: u64,
    pub speed: Speed,
    pub hz: f32,
    /// The last frame's strength.
    pub snr: i32,
    pub dt: f32,
    /// The period of its first and of its last frame, UTC seconds.
    pub start: i64,
    pub last: i64,
    /// Empty until a frame says who.
    pub from: String,
    pub to: String,
    pub command: Option<Command>,
    pub number: Option<i32>,
    pub grid: Option<String>,
    /// "" or the kind of CQ.
    pub cq: &'static str,
    pub heartbeat: bool,
    /// What follows the address and command.
    pub text: String,
    pub frames: usize,
    /// Frames known to be missing.
    pub lost: usize,
    pub state: State,
    /// Whether the message matches the checksum sent with it, when one was.
    pub checked: Option<bool>,
    /// A frame in it may be a false decode.
    pub suspect: bool,
}

impl Message {
    /// Copied whole and believable: fit to act on.
    pub fn sound(&self) -> bool {
        self.state == State::Complete && self.lost == 0 && !self.suspect && self.checked != Some(false)
    }

    fn new(id: u64, speed: Speed, start: i64) -> Self {
        Message {
            id, speed, hz: 0.0, snr: 0, dt: 0.0, start, last: start, from: String::new(), to: String::new(), command: None, number: None,
            grid: None, cq: "", heartbeat: false, text: String::new(), frames: 0, lost: 0, state: State::Receiving, checked: None, suspect: false,
        }
    }

    fn add(&mut self, decode: &Decode, start: i64) {
        let missing = if self.frames == 0 {
            // Joined partway: something came before.
            usize::from(!decode.frame.is_first())
        } else {
            ((start - self.last) / self.speed.period() as i64 - 1).max(0) as usize
        };
        self.lost += missing;
        if missing > 0 && self.frames > 0 && self.text.len() < LONGEST {
            self.text.push_str(GAP);
        }
        self.hz = decode.hz;
        self.snr = decode.snr;
        self.dt = decode.dt;
        self.last = start;
        self.frames += 1;
        self.suspect |= decode.suspect();
        match decode.frame.content() {
            Content::Beacon { from, cq, grid } => {
                self.from = from;
                self.to = if cq.is_empty() { "@HB" } else { "@ALLCALL" }.into();
                self.heartbeat = cq.is_empty();
                self.cq = cq;
                self.grid = grid;
            }
            Content::Sender { from, grid } => {
                self.from = from;
                self.grid = grid;
            }
            Content::Directed { from, to, command, number } => {
                if from != ELSEWHERE {
                    self.from = from;
                }
                self.to = if to == ELSEWHERE { String::new() } else { to };
                self.command = Some(command);
                self.number = number;
            }
            Content::Text(text) if self.text.len() < LONGEST => self.text.push_str(&text),
            Content::Text(_) => {}
            Content::Unknown => self.suspect = true,
        }
        // Text to nobody in particular starts with the sender's call sign.
        if self.from.is_empty() {
            if let Some((from, rest)) = self.text.split_once(':').filter(|(from, _)| call::form(from).is_some()) {
                (self.from, self.text) = (from.to_string(), rest.trim_start().to_string());
            }
        }
        if decode.frame.is_last() {
            self.finish(State::Complete);
        }
    }

    fn finish(&mut self, state: State) {
        self.state = state;
        let text = self.text.trim();
        if state == State::Complete && self.command.is_some_and(Command::has_checksum) {
            if let Some((body, sum)) = text.rsplit_once(' ') {
                self.checked = Some(checksum(body) == sum);
                if self.checked == Some(true) {
                    self.text = body.to_string();
                    return;
                }
            }
        }
        self.text = text.to_string();
        if self.command == Some(Command::GRID) && self.grid.is_none() && call::starts_with_grid(&self.text) {
            self.grid = Some(self.text[..4].to_string());
        }
    }
}

/// Sorts decoded frames into messages.
#[derive(Default)]
pub struct Assembler {
    open: Vec<Message>,
    next: u64,
}

impl Assembler {
    /// Adds a frame of the period that began at `start` (UTC seconds) and returns the messages
    /// it changed: its own, and one it cut short. Frames must come in order for each speed.
    pub fn add(&mut self, speed: Speed, start: i64, decode: &Decode) -> Vec<Message> {
        let mut changed = Vec::new();
        let near = self
            .open
            .iter()
            .enumerate()
            .filter(|(_, m)| m.speed == speed && m.last < start && f64::from((m.hz - decode.hz).abs()) <= speed.same_signal())
            .min_by(|a, b| (a.1.hz - decode.hz).abs().total_cmp(&(b.1.hz - decode.hz).abs()))
            .map(|(i, _)| i);
        let mut message = match near {
            Some(i) if !decode.frame.is_first() => self.open.swap_remove(i),
            near => {
                if let Some(i) = near {
                    let mut old = self.open.swap_remove(i);
                    old.finish(State::Cut);
                    changed.push(old);
                }
                self.next += 1;
                Message::new(self.next, speed, start)
            }
        };
        message.add(decode, start);
        if message.state == State::Receiving {
            self.open.push(message.clone());
        }
        changed.push(message);
        changed
    }

    /// Gives up on messages whose next frames never came, by the time the period that began at
    /// `start` has been decoded.
    pub fn expire(&mut self, speed: Speed, start: i64) -> Vec<Message> {
        let limit = MISSED * speed.period() as i64;
        let (ended, open) = std::mem::take(&mut self.open).into_iter().partition(|m| m.speed == speed && start - m.last >= limit);
        self.open = open;
        let mut ended: Vec<Message> = ended;
        for m in &mut ended {
            m.finish(State::Cut);
        }
        ended
    }

    /// Ends every message still arriving at `speed`: the clock or the audio jumped.
    pub fn end(&mut self, speed: Speed) -> Vec<Message> {
        let (mut ended, open): (Vec<Message>, _) = std::mem::take(&mut self.open).into_iter().partition(|m| m.speed == speed);
        self.open = open;
        for m in &mut ended {
            m.finish(State::Cut);
        }
        ended
    }

    /// Messages still arriving.
    pub fn open(&self) -> &[Message] {
        &self.open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{frames, Frame, Sender};

    fn heard(frame: Frame, hz: f32) -> Decode {
        Decode { frame, hz, snr: -10, dt: 0.1, quality: 0.9 }
    }

    fn send(text: &str) -> Vec<Frame> {
        frames(Sender { call: "K1ABC", grid: "FN42" }, "", text, Speed::Fast)
    }

    #[test]
    fn frames_on_one_frequency_make_a_message() {
        let mut a = Assembler::default();
        let sent = send("W9XYZ MSG THE NET MEETS ON WEDNESDAY AT 0100 UTC ON 80M");
        assert!(sent.len() > 3);
        let other = send("CQ CQ CQ FN42");
        let mut last = None;
        for (i, frame) in sent.iter().enumerate() {
            let start = 1000 + 10 * i as i64;
            let got = a.add(Speed::Fast, start, &heard(*frame, 1200.0 + i as f32));
            assert_eq!(got.len(), 1);
            last = got.into_iter().next();
            // Another station elsewhere, and the same frequency at another speed.
            let cq = a.add(Speed::Fast, start, &heard(other[0], 1500.0)).remove(0);
            assert_eq!((cq.from.as_str(), cq.cq, cq.grid.as_deref(), cq.state), ("K1ABC", "CQ CQ CQ", Some("FN42"), State::Complete));
            a.add(Speed::Turbo, start, &heard(other[0], 1200.0));
        }
        let m = last.unwrap();
        assert_eq!((m.from.as_str(), m.to.as_str(), m.command, m.checked), ("K1ABC", "W9XYZ", Some(Command::MSG), Some(true)));
        assert_eq!(m.text, "THE NET MEETS ON WEDNESDAY AT 0100 UTC ON 80M");
        assert!(m.sound() && a.open().is_empty());
        assert_eq!((m.start, m.last, m.frames), (1000, 1000 + 10 * (sent.len() as i64 - 1), sent.len()));
    }

    #[test]
    fn missing_frames_are_marked_and_fail_the_checksum() {
        let mut a = Assembler::default();
        let sent = send("W9XYZ MSG THE NET MEETS ON WEDNESDAY AT 0100 UTC ON 80M");
        let mut got = None;
        for (i, frame) in sent.iter().enumerate().filter(|(i, _)| *i != 2) {
            got = a.add(Speed::Fast, 10 * i as i64, &heard(*frame, 900.0)).pop();
        }
        let m = got.unwrap();
        assert!(m.text.contains('…') && m.lost == 1 && m.checked == Some(false) && !m.sound(), "{m:?}");
    }

    #[test]
    fn a_message_ends_when_another_starts_or_nothing_comes() {
        let mut a = Assembler::default();
        let sent = send("HELLO TO EVERYONE LISTENING ON THIS FREQUENCY TONIGHT");
        a.add(Speed::Fast, 0, &heard(sent[0], 900.0));
        let got = a.add(Speed::Fast, 10, &heard(sent[0], 905.0));
        assert_eq!((got.len(), got[0].state, got[1].state), (2, State::Cut, State::Receiving));
        assert_eq!((got[1].from.as_str(), got[1].to.as_str()), ("K1ABC", ""));
        assert!(a.expire(Speed::Fast, 30).is_empty() && a.expire(Speed::Turbo, 900).is_empty());
        assert_eq!(a.expire(Speed::Fast, 40)[0].state, State::Cut);
        // Joined after the start: never sound.
        let m = a.add(Speed::Fast, 100, &heard(*sent.last().unwrap(), 900.0)).remove(0);
        assert!(m.state == State::Complete && m.lost == 1 && !m.sound());
    }
}
