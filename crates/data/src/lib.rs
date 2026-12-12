//! QSO Studio's data services:
//!
//! - [`country`]: callsign → DXCC entity from cty.dat,
//! - [`region`]: the state / province a grid square is in,
//! - [`lotw`]: uploads to LoTW through TQSL,
//! - [`stats`]: the log, its statistics, and the web page's log and statistics JSON,
//! - [`goal_log`]: local log evidence for Goals,
//! - [`psk`]: who hears you, from PSK Reporter,
//! - [`propagation`]: space weather from N0NBH and NOAA SWPC.
//!
//! Times are `f64` seconds since 1970 (UTC). Services that fetch in the background are
//! `Send + Sync`, shared through `Arc`, run their own threads, and expose a snapshot and a
//! `version()` that changes whenever their data does.

pub mod country;
mod dxcc;
pub mod confirmations;
pub mod goal_log;
pub mod goals;
pub mod lotw;
pub mod propagation;
pub mod psk;
pub mod region;
pub mod stats;
pub mod util;

pub use country::{cq_is_for, CountryFile, Entity};
pub use lotw::{LoTW, Pending, StationLocation};
pub use propagation::{propagation_json, propagation_json_from, SpaceWeather, SpaceWeatherSnapshot, Status, SunMath};
pub use psk::{psk_json, psk_json_from, psk_summary, OwnDecode, PskContext, PskReporter, PskSnapshot, PskStation, PskSummary, Spot};
pub use region::{RegionLookup, Sample};
pub use stats::{log_entries, log_json, stats_json, Count, DayCount, LogEntry, LogScope, LogStats, SessionInfo};
