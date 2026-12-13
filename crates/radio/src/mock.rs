//! In-memory radios for tests: `MockRadio` answers CAT like an FT-991A; `ByteRadio` answers
//! each command with whatever its function says (any protocol). Never touch a real port.

use crate::cat;
use crate::link::Link;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The radio's state, which tests can read and change.
#[derive(Debug, Clone)]
pub struct MockState {
    pub id: String,
    pub dial: u64,
    pub mode: String,
    /// CAT Tx ("TX1;").
    pub cat_tx: bool,
    /// Transmitting by itself (mic PTT, MOX): "TX;" answers "TX2;".
    pub own_tx: bool,
    pub tuner_on: bool,
    pub tuner_tuning: bool,
    /// "AC002;" is answered "?;" (2 m / 70 cm: no tuner).
    pub reject_tune: bool,
    /// The radio ignores dial changes (FA<n>;) — a split move that doesn't take.
    pub ignore_fa: bool,
    /// Off or unplugged: nothing is answered.
    pub silent: bool,
    /// Commands it doesn't know (as some models) are answered "?;" (empty = all known).
    pub unknown: Vec<&'static str>,
    pub power: u32,
    pub rm4: u32,
    pub rm5: u32,
    pub rm6: u32,
    /// Delay before each answer.
    pub answer_delay: Duration,
    /// Writes of exactly these commands fail (a port that's gone for a moment); nothing is sent.
    pub fail_writes: Vec<&'static str>,
    pub rts: bool,
    pub dtr: bool,
    /// Every command written, with when.
    pub log: Vec<(Instant, String)>,
    pub cleared: usize,
}

impl Default for MockState {
    fn default() -> Self {
        MockState {
            id: "ID0670;".into(),
            dial: 14_074_000,
            mode: "C".into(),
            cat_tx: false,
            own_tx: false,
            tuner_on: false,
            tuner_tuning: false,
            reject_tune: false,
            ignore_fa: false,
            silent: false,
            unknown: Vec::new(),
            power: 50,
            rm4: 51,
            rm5: 204,
            rm6: 32,
            answer_delay: Duration::ZERO,
            fail_writes: Vec::new(),
            rts: false,
            dtr: false,
            log: Vec::new(),
            cleared: 0,
        }
    }
}

struct Shared {
    state: Mutex<MockState>,
    /// Answers waiting to be read, with when they become readable.
    rx: Mutex<VecDeque<(Instant, u8)>>,
    ready: Condvar,
    pending: Mutex<Vec<u8>>,
}

/// A handle to the mock radio: clone it to keep one in the test while the radio owns a link.
#[derive(Clone)]
pub struct MockRadio {
    shared: Arc<Shared>,
}

impl Default for MockRadio {
    fn default() -> Self {
        Self::new()
    }
}

impl MockRadio {
    pub fn new() -> MockRadio {
        MockRadio {
            shared: Arc::new(Shared {
                state: Mutex::new(MockState::default()),
                rx: Mutex::new(VecDeque::new()),
                ready: Condvar::new(),
                pending: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn state(&self) -> MutexGuard<'_, MockState> {
        self.shared.state.lock().unwrap()
    }

    /// A link to it (what the radio code opens).
    pub fn link(&self) -> Box<dyn Link> {
        Box::new(MockLink { shared: self.shared.clone() })
    }

    /// Commands written so far, in order.
    pub fn commands(&self) -> Vec<String> {
        self.state().log.iter().map(|(_, c)| c.clone()).collect()
    }

    /// Commands written so far, without the polling queries.
    pub fn sets(&self) -> Vec<String> {
        self.commands().into_iter().filter(|c| !is_query(c)).collect()
    }

    pub fn clear_log(&self) {
        self.state().log.clear();
    }

    fn answer(&self, cmd: &str) -> Option<String> {
        let mut s = self.state();
        s.log.push((Instant::now(), cmd.to_string()));
        if s.silent {
            return None;
        }
        let head: String = cmd.chars().take(2).collect();
        if s.unknown.iter().any(|u| *u == head) {
            return Some("?;".into());
        }
        let body = cmd.get(2..cmd.len().saturating_sub(1)).unwrap_or("");
        match head.as_str() {
            "ID" if body.is_empty() => Some(s.id.clone()),
            "FA" if body.is_empty() => Some(cat::fa_command(s.dial)),
            "FA" => {
                if !s.ignore_fa {
                    if let Ok(hz) = body.parse() {
                        s.dial = hz;
                    }
                }
                None
            }
            "MD" if body.len() == 2 => {
                s.mode = body[1..].to_string();
                None
            }
            "MD" => Some(format!("MD0{};", s.mode)),
            "TX" if body.is_empty() => Some(format!("TX{};", if s.cat_tx { 1 } else if s.own_tx { 2 } else { 0 })),
            "TX" => {
                s.cat_tx = body == "1";
                None
            }
            "AC" if body.is_empty() => Some(format!("AC00{};", if s.tuner_tuning { 2 } else if s.tuner_on { 1 } else { 0 })),
            "AC" => match body {
                "000" => {
                    s.tuner_on = false;
                    None
                }
                "001" => {
                    s.tuner_on = true;
                    None
                }
                "002" if s.reject_tune => Some("?;".into()),
                "002" => {
                    // The FT-991A ignores "start tuning" with its tuner switched off.
                    if s.tuner_on {
                        s.tuner_tuning = true;
                    }
                    None
                }
                _ => Some("?;".into()),
            },
            "PC" if body.is_empty() => Some(format!("PC{:03};", s.power)),
            "RM" => match body {
                "4" => Some(format!("RM4{:03};", s.rm4)),
                "5" => Some(format!("RM5{:03};", s.rm5)),
                "6" => Some(format!("RM6{:03};", s.rm6)),
                _ => Some("?;".into()),
            },
            _ => Some("?;".into()),
        }
    }

    fn written(&self, bytes: &[u8]) {
        let mut cmds = Vec::new();
        {
            let mut p = self.shared.pending.lock().unwrap();
            for &b in bytes {
                p.push(b);
                if b == b';' {
                    cmds.push(String::from_utf8_lossy(&p).into_owned());
                    p.clear();
                }
            }
        }
        for c in cmds {
            let delay = self.state().answer_delay;
            if let Some(a) = self.answer(&c) {
                let at = Instant::now() + delay;
                let mut rx = self.shared.rx.lock().unwrap();
                rx.extend(a.bytes().map(|b| (at, b)));
                self.shared.ready.notify_all();
            }
        }
    }
}

fn is_query(c: &str) -> bool {
    matches!(c, "FA;" | "ID;" | "TX;" | "AC;" | "PC;" | "RM4;" | "RM5;" | "RM6;" | "MD0;")
}

struct MockLink {
    shared: Arc<Shared>,
}

impl MockLink {
    fn radio(&self) -> MockRadio {
        MockRadio { shared: self.shared.clone() }
    }
}

impl Link for MockLink {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let text = String::from_utf8_lossy(bytes);
        if self.radio().state().fail_writes.iter().any(|f| *f == text) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "write failed (mock)"));
        }
        self.radio().written(bytes);
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let deadline = Instant::now() + Duration::from_millis(100);
        let mut rx = self.shared.rx.lock().unwrap();
        loop {
            let now = Instant::now();
            let mut n = 0;
            while n < buf.len() {
                match rx.front() {
                    Some(&(at, b)) if at <= now => {
                        buf[n] = b;
                        rx.pop_front();
                        n += 1;
                    }
                    _ => break,
                }
            }
            if n > 0 {
                return Ok(n);
            }
            if now >= deadline {
                return Ok(0);
            }
            let wake = rx.front().map(|&(at, _)| at.min(deadline)).unwrap_or(deadline);
            rx = self.shared.ready.wait_timeout(rx, wake.saturating_duration_since(now)).unwrap().0;
        }
    }

    fn clear_input(&mut self) -> io::Result<()> {
        let now = Instant::now();
        self.shared.rx.lock().unwrap().retain(|&(at, _)| at > now);
        self.radio().state().cleared += 1;
        Ok(())
    }

    fn set_rts(&mut self, on: bool) -> io::Result<()> {
        self.radio().state().rts = on;
        Ok(())
    }

    fn set_dtr(&mut self, on: bool) -> io::Result<()> {
        self.radio().state().dtr = on;
        Ok(())
    }

    fn try_clone(&self) -> io::Result<Box<dyn Link>> {
        Ok(Box::new(MockLink { shared: self.shared.clone() }))
    }
}

/// How a `ByteRadio` answers a command.
type Answerer = Box<dyn FnMut(&[u8]) -> Vec<u8> + Send>;

/// A radio of any protocol: every write (always one whole command) is answered by `answer`.
#[derive(Clone)]
pub struct ByteRadio {
    answer: Arc<Mutex<Answerer>>,
    /// Answers waiting to be read, with when they become readable.
    rx: Arc<Mutex<VecDeque<(Instant, u8)>>>,
    delay: Duration,
    /// Every command written, in order.
    pub log: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl ByteRadio {
    pub fn new(answer: impl FnMut(&[u8]) -> Vec<u8> + Send + 'static) -> ByteRadio {
        ByteRadio { answer: Arc::new(Mutex::new(Box::new(answer))), rx: Arc::default(), delay: Duration::ZERO, log: Arc::default() }
    }

    /// Answers `delay` after each command, as a real radio does (a slow one, at a low baud rate).
    pub fn answering_after(mut self, delay: Duration) -> ByteRadio {
        self.delay = delay;
        self
    }

    pub fn link(&self) -> Box<dyn Link> {
        Box::new(self.clone())
    }

    pub fn written(&self) -> Vec<Vec<u8>> {
        self.log.lock().unwrap().clone()
    }

    pub fn clear_log(&self) {
        self.log.lock().unwrap().clear();
    }
}

impl Link for ByteRadio {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.log.lock().unwrap().push(bytes.to_vec());
        let out = (self.answer.lock().unwrap())(bytes);
        let at = Instant::now() + self.delay;
        self.rx.lock().unwrap().extend(out.into_iter().map(|b| (at, b)));
        Ok(())
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let deadline = Instant::now() + Duration::from_millis(100);
        loop {
            {
                let now = Instant::now();
                let mut rx = self.rx.lock().unwrap();
                let mut n = 0;
                while n < buf.len() {
                    match rx.front() {
                        Some(&(at, b)) if at <= now => {
                            buf[n] = b;
                            rx.pop_front();
                            n += 1;
                        }
                        _ => break,
                    }
                }
                if n > 0 {
                    return Ok(n);
                }
            }
            if Instant::now() >= deadline {
                return Ok(0);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn clear_input(&mut self) -> io::Result<()> {
        let now = Instant::now();
        self.rx.lock().unwrap().retain(|&(at, _)| at > now);
        Ok(())
    }

    fn set_rts(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }

    fn set_dtr(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }

    fn try_clone(&self) -> io::Result<Box<dyn Link>> {
        Ok(Box::new(self.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(link: &mut Box<dyn Link>, q: &str) -> String {
        link.write_all(q.as_bytes()).unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 64];
        for _ in 0..5 {
            let n = link.read(&mut buf).unwrap();
            out.extend_from_slice(&buf[..n]);
            if out.last() == Some(&b';') {
                break;
            }
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn answers_like_an_ft991a() {
        let m = MockRadio::new();
        let mut l = m.link();
        assert_eq!(ask(&mut l, "ID;"), "ID0670;");
        assert_eq!(ask(&mut l, "FA;"), "FA014074000;");
        l.write_all(b"FA007074000;MD0C;").unwrap();
        assert_eq!(ask(&mut l, "FA;"), "FA007074000;");
        assert_eq!(m.state().mode, "C");
        assert_eq!(ask(&mut l, "TX;"), "TX0;");
        l.write_all(b"TX1;").unwrap();
        assert_eq!(ask(&mut l, "TX;"), "TX1;");
        assert_eq!(ask(&mut l, "RM5;"), "RM5204;");
        assert_eq!(ask(&mut l, "PC;"), "PC050;");
        assert_eq!(ask(&mut l, "AC;"), "AC000;");
        assert_eq!(ask(&mut l, "XX;"), "?;");
        m.state().silent = true;
        assert_eq!(ask(&mut l, "FA;"), "");
    }
}
