//! Radio control (CAT): PTT, dial, split, meters, antenna tuner, serial port discovery (the port
//! list the Settings page shows). Yaesu, Kenwood (and Elecraft, Flex), FX-4CR, Icom CI-V and the FT-817
//! family are spoken directly; every other radio WSJT-X supports goes through Hamlib's rigctld
//! (see `rig`).
//!
//! ```no_run
//! use std::sync::Arc;
//! let radio = Arc::new(qso_radio::Radio::new());
//! radio.connect(&qso_radio::RigConfig { port: "/dev/cu.usbserial-01D137C10".into(), baud: 38_400, ..Default::default() });
//! // ... later, from the PTT timing thread:
//! radio.key_line(true, 14.0, 0);
//! radio.key_line(false, qso_radio::DEFAULT_MAX_SECONDS, 0);
//! ```

pub mod cat;
pub mod link;
pub mod mock;
pub mod ports;
mod radio;
pub mod rig;
pub mod safety;
mod wsjtx_watch;

pub use link::{Link, SerialLink, TcpLink};
pub use ports::{PortInfo, PortRole, UsbInfo};
pub use radio::{
    ChangeCallback, PttMethod, Radio, RadioOptions, RadioStatus, ReceiveReading, RigConfig, State, TextCallback, TxPeaks, DEFAULT_MAX_SECONDS, MAX_IMAGE_SECONDS,
};
pub use rig::RigKind;
pub use wsjtx_watch::{is_wsjtx, wsjtx_running};

#[cfg(test)]
mod tests;
