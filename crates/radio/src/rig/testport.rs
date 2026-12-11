//! A `Port` for protocol tests: each command is answered by a function of it.

use super::Port;
use std::time::Duration;

type Answerer = Box<dyn FnMut(&[u8]) -> Vec<u8>>;

pub struct Scripted {
    answer: Answerer,
    /// Every command, asked or sent, in order.
    pub sent: Vec<Vec<u8>>,
}

impl Scripted {
    pub fn new(answer: impl FnMut(&[u8]) -> Vec<u8> + 'static) -> Scripted {
        Scripted { answer: Box::new(answer), sent: Vec::new() }
    }

    /// The commands as text (ASCII protocols).
    pub fn text(&self) -> Vec<String> {
        self.sent.iter().map(|c| String::from_utf8_lossy(c).into_owned()).collect()
    }
}

impl Port for Scripted {
    fn ask(&mut self, cmd: &[u8], _wait: Duration, done: &dyn Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        self.sent.push(cmd.to_vec());
        let out = (self.answer)(cmd);
        // As a real port: the answer arrives a byte at a time and reading stops once it's complete.
        for n in 0..=out.len() {
            if done(&out[..n]) {
                return Some(out[..n].to_vec());
            }
        }
        Some(out)
    }

    fn send(&mut self, cmd: &[u8]) -> bool {
        self.sent.push(cmd.to_vec());
        let _ = (self.answer)(cmd);
        true
    }
}
