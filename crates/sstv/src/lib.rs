//! Slow-scan television receive for QSO Studio: VIS detection, decoding of the common analog
//! modes with slant and tuning correction, and a test encoder.

mod decode;
mod encode;
mod mode;

pub use decode::{Decoder, Event, Picture, MIRROR_HZ, RATE};
pub use encode::{encode, encode_mapped, test_card};
pub use mode::Mode;
