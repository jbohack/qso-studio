//! Shared helpers (ported from Sources/App/Helpers.swift, Geo.swift and parts of Stats.swift and
//! FTX.swift): bands, call signs, locators, reports, CQ parsing, ADIF, WSJT-X settings, geography.

pub mod adif;
pub mod bands;
pub mod calls;
pub mod geo;
pub mod mode;
pub mod paths;
pub mod wsjtx;

pub use bands::{Band, Bands};
pub use calls::{Calls, CqInfo, Locator, Report};
pub use geo::{Coord, Geo, Maidenhead};
pub use mode::FtxMode;
pub use wsjtx::WsjtxSettings;

/// Seconds since 1970, as a float (the Swift code's `Date().timeIntervalSince1970`).
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
