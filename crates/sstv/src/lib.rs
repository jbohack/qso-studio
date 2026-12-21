//! Slow-scan television for QSO Studio: VIS detection, decoding of the common analog modes with
//! slant and tuning correction, and the encoder that sends pictures.

mod decode;
mod encode;
mod mode;
mod transmit;

pub use decode::{Decoder, Event, Picture, MIRROR_HZ, RATE};
pub use encode::{encode, encode_mapped, test_card};
pub use mode::Mode;
pub use transmit::{highest_tone, read_png, seconds, transmission};
