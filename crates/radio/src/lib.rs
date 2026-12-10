//! CAT control of Yaesu radios (FT-991A and friends): PTT, dial, split, meters, antenna tuner,
//! serial port discovery. Ported from Sources/App/Radio.swift (and the port list the Settings
//! page shows, RosterMap.swift's `SettingsDevices`).
//!
//! ```no_run
//! use std::sync::Arc;
//! let radio = Arc::new(qso_radio::Radio::new());
//! radio.connect("/dev/cu.usbserial-01D137C10", 38_400);
//! // ... later, from the PTT timing thread:
//! radio.key_line(true, 14.0, 0);
//! radio.key_line(false, qso_radio::DEFAULT_MAX_SECONDS, 0);
//! ```

pub mod cat;
pub mod link;
pub mod mock;
pub mod ports;
mod radio;
pub mod safety;
mod wsjtx_watch;

pub use link::{Link, SerialLink};
pub use ports::{PortInfo, PortRole, UsbInfo};
pub use radio::{
    ChangeCallback, PttMethod, Radio, RadioOptions, RadioStatus, State, TextCallback, TxPeaks, DEFAULT_MAX_SECONDS,
};
pub use wsjtx_watch::{is_wsjtx, wsjtx_running};

#[cfg(test)]
mod tests;
