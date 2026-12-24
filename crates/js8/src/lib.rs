//! JS8 for QSO Studio: the modem, message coding and message assembly of JS8Call, written from
//! its source (GPL-3.0, © 2018 Jordan Sherer and contributors) and checked against it.
//!
//! `frames` turns text into frames and `audio` a frame into sound. A `Decoder` finds the frames
//! of one speed in a period of audio, and an `Assembler` puts them together into messages.

mod call;
mod code;
mod decode;
mod encode;
mod frame;
mod message;
mod speed;
mod tables;
mod words;

pub use call::{form, Form};
pub use decode::{Decode, Decoder};
pub use encode::{audio, tones};
pub use frame::{clean, frames, report, Command, Content, Frame, Sender};
pub use message::{Assembler, Message, State};
pub use speed::{Speed, RATE, SYMBOLS};
