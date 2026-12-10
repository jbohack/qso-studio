//! QSO Studio's FT8/FT4 layer: the C engine in Sources/FTX (decoding, encoding, synthesis), WSJT-X's
//! jt9 decoder, and the QSO sequencer. Ports Sources/App/FTX.swift and Sources/App/QSOEngine.swift.

pub mod engine;
mod ffi;
pub mod ftx;
pub mod jt9;

pub use engine::{
    Directed, EngineContext, EngineSettings, Event, OpMode, QSOEngine, QSORecord, Step, Target,
    TxKind, TxPlan,
};
pub use ftx::{Decode, FtxDecoder, FtxEncoder, Raw};
pub use jt9::{JT9Context, JT9Decoder};
pub use qso_common::FtxMode;
