//! Versioned, UTC-day aggregate shards. Only this worker holds the writer lock.

use super::{Period, ReceiveSource, Scope};
use crate::files;
use qso_common::{Bands, FtxMode};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

const VERSION: u32 = 1;
const DAY_SECONDS: i64 = 86_400;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_DAY_BYTES: u64 = 16 * 1024 * 1024;
const MAX_BINS: usize = 8_640;
const MAX_DESTINATIONS: usize = 512;

pub(super) type Days = BTreeMap<i64, Arc<Day>>;

pub(super) fn day_at(at: f64) -> i64 {
    (at.floor() as i64).div_euclid(DAY_SECONDS)
}

pub(super) fn label(day: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(day.checked_mul(DAY_SECONDS)?, 0)
        .map(|date| date.format("%Y-%m-%d").to_string())
}

fn first_retained(today: i64, retention_days: u16) -> i64 {
    today - i64::from(retention_days) + 1
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub(super) struct BinKey {
    pub(super) scope: Scope,
    pub(super) mode: i32,
    pub(super) dial: u64,
    pub(super) minute: u16,
    pub(super) source: ReceiveSource,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Destination {
    pub(super) periods: u16,
    stations: u32,
    cq: u32,
    snr_total: i32,
    snr_min: i32,
    snr_max: i32,
}

impl Destination {
    fn add_station(&mut self, snr: i32, cq: bool) {
        self.snr_min = if self.stations == 0 {
            snr
        } else {
            self.snr_min.min(snr)
        };
        self.snr_max = if self.stations == 0 {
            snr
        } else {
            self.snr_max.max(snr)
        };
        self.stations = self.stations.saturating_add(1);
        self.cq = self.cq.saturating_add(u32::from(cq));
        self.snr_total = self.snr_total.saturating_add(snr);
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Bin {
    seen: u128,
    valid: u128,
    fallback: u128,
    exclusions: BTreeMap<String, u16>,
    pub(super) destinations: BTreeMap<String, Destination>,
}

impl Bin {
    pub(super) fn valid_mask(&self) -> u128 {
        self.valid
    }

    pub(super) fn latest_period(&self) -> Option<u32> {
        (self.valid != 0).then(|| u128::BITS - 1 - self.valid.leading_zeros())
    }

    pub(super) fn excluded_periods(&self) -> u32 {
        (self.seen & !self.valid).count_ones()
    }

    pub(super) fn equivalent_seconds(&self, mode: FtxMode) -> f64 {
        f64::from(self.valid.count_ones()) * mode.period()
    }

    fn add(&mut self, period: &Period, bit: u128) -> io::Result<()> {
        match &period.result {
            Ok(facts) => {
                let mut names = BTreeSet::new();
                names.extend(
                    facts
                        .iter()
                        .filter(|f| !f.country.is_empty())
                        .map(|f| f.country.as_str()),
                );
                let new = names
                    .iter()
                    .filter(|name| !self.destinations.contains_key(**name))
                    .count();
                if self.destinations.len() + new > MAX_DESTINATIONS {
                    return Err(io::Error::other("Too many destinations in a history bin"));
                }
                self.valid |= bit;
                if period.fallback {
                    self.fallback |= bit;
                }
                for f in facts.iter().filter(|f| !f.country.is_empty()) {
                    self.destinations
                        .entry(f.country.clone())
                        .or_default()
                        .add_station(f.snr, f.cq);
                }
                for name in names {
                    self.destinations.get_mut(name).unwrap().periods += 1;
                }
            }
            Err(reason) => *self.exclusions.entry((*reason).to_owned()).or_default() += 1,
        }
        self.seen |= bit;
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(super) struct Day {
    pub(super) bins: BTreeMap<BinKey, Bin>,
}

impl Day {
    pub(super) fn add(&mut self, period: &Period) -> io::Result<()> {
        let bin_start = (period.at().floor() as i64).div_euclid(300) * 300;
        let bit = 1 << (period.slot - period.mode.slot(bin_start as f64));
        let minute = bin_start.rem_euclid(DAY_SECONDS) / 60;
        let key = BinKey {
            scope: period.scope.clone(),
            mode: period.mode.proto(),
            dial: period.dial,
            minute: minute as u16,
            source: period.source,
        };
        let other = BinKey {
            source: if period.source == ReceiveSource::Operator {
                ReceiveSource::Scout
            } else {
                ReceiveSource::Operator
            },
            ..key.clone()
        };
        if [&key, &other]
            .iter()
            .any(|key| self.bins.get(*key).is_some_and(|bin| bin.seen & bit != 0))
        {
            return Ok(());
        }
        if self.bins.len() >= MAX_BINS && !self.bins.contains_key(&key) {
            return Err(io::Error::other("Too many bins in a history day"));
        }
        self.bins.entry(key).or_default().add(period, bit)
    }

    fn read(path: &Path, bytes: u64) -> io::Result<Day> {
        if bytes > MAX_DAY_BYTES {
            return Err(io::Error::other("History shard exceeds its storage limit"));
        }
        let mut raw = Vec::with_capacity(bytes as usize);
        File::open(path)?
            .take(MAX_DAY_BYTES + 1)
            .read_to_end(&mut raw)?;
        let shard: Shard = serde_json::from_slice(&raw)?;
        if shard.version != VERSION
            || shard.bins.len() + shard.ft2_bins.len() > MAX_BINS
            || raw.len() as u64 > MAX_DAY_BYTES
        {
            return Err(io::Error::other("Unsupported listening history shard"));
        }
        let mut bins = BTreeMap::new();
        for (key, bin) in shard.bins.into_iter().chain(shard.ft2_bins) {
            let slots = match key.mode {
                0 => 20,
                1 => 40,
                2 => 80,
                _ => return Err(io::Error::other("Invalid listening history mode")),
            };
            if key.minute >= 1440
                || key.minute % 5 != 0
                || !key.scope.ready()
                || key.dial == 0
                || bin.destinations.len() > MAX_DESTINATIONS
                || bin.valid & !bin.seen != 0
                || bin.fallback & !bin.valid != 0
                || bin.seen >> slots != 0
                || bin
                    .exclusions
                    .values()
                    .map(|&count| u32::from(count))
                    .sum::<u32>()
                    != bin.excluded_periods()
                || bin
                    .destinations
                    .values()
                    .any(|dst| u32::from(dst.periods) > bin.valid.count_ones())
                || bins.insert(key, bin).is_some()
            {
                return Err(io::Error::other("Invalid listening history bin"));
            }
        }
        Ok(Day { bins })
    }

    fn bytes(&self) -> io::Result<Vec<u8>> {
        #[derive(Serialize)]
        struct WriteShard<'a> {
            version: u32,
            bins: Vec<(&'a BinKey, &'a Bin)>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            ft2_bins: Vec<(&'a BinKey, &'a Bin)>,
        }
        // Older versions can still read the FT8/FT4 bins in the v1 shard.
        let (ft2_bins, bins) = self.bins.iter().partition(|(key, _)| key.mode == FtxMode::Ft2.proto());
        let mut out = CappedBytes(Vec::new());
        serde_json::to_writer(
            &mut out,
            &WriteShard {
                version: VERSION,
                bins,
                ft2_bins,
            },
        )?;
        Ok(out.0)
    }
}

struct CappedBytes(Vec<u8>);

impl io::Write for CappedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len() + bytes.len() > MAX_DAY_BYTES as usize {
            return Err(io::Error::other("History shard exceeds its storage limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Deserialize)]
struct Shard {
    version: u32,
    bins: Vec<(BinKey, Bin)>,
    #[serde(default)]
    ft2_bins: Vec<(BinKey, Bin)>,
}

#[derive(Clone, Default)]
pub(super) struct Usage {
    pub(super) bytes: u64,
    pub(super) first_day: Option<String>,
    pub(super) last_day: Option<String>,
}

pub(super) struct Disk {
    base: PathBuf,
    lock: Option<File>,
    loaded: bool,
    days: Arc<Days>,
    sizes: BTreeMap<i64, u64>,
    dirty: BTreeSet<i64>,
    retention_days: u16,
}

impl Disk {
    pub(super) fn new(base: PathBuf) -> Disk {
        Disk {
            base,
            lock: None,
            loaded: false,
            days: Arc::default(),
            sizes: BTreeMap::new(),
            dirty: BTreeSet::new(),
            retention_days: 90,
        }
    }

    fn dir(&self) -> PathBuf {
        self.base.join("history-v1")
    }

    fn retired(&self) -> PathBuf {
        self.base.join("history-v1-retired")
    }

    fn path(&self, day: i64) -> PathBuf {
        self.dir().join(format!("{day}.json"))
    }

    fn lock(&mut self) -> io::Result<()> {
        if self.lock.is_none() {
            fs::create_dir_all(&self.base)?;
            let path = self.base.join("history-v1.lock");
            if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
                return Err(io::Error::other("Invalid history lock file"));
            }
            let lock = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            lock.try_lock().map_err(io::Error::from)?;
            self.lock = Some(lock);
        }
        Ok(())
    }

    fn is_staging_file(name: &str) -> bool {
        let parts: Vec<_> = name.split('.').collect();
        let [day, process, sequence, "tmp"] = parts.as_slice() else {
            return false;
        };
        day.parse::<i64>().is_ok_and(|day| day > 0)
            && process.parse::<u32>().is_ok()
            && sequence.parse::<u64>().is_ok()
    }

    /// Files a file manager leaves in any folder it shows (.DS_Store, Thumbs.db). They aren't
    /// history, and refusing them would turn history off the first time someone looks.
    fn is_system_file(name: &str) -> bool {
        name.starts_with('.') || name.eq_ignore_ascii_case("Thumbs.db") || name.eq_ignore_ascii_case("desktop.ini")
    }

    fn shards(dir: &Path) -> io::Result<BTreeMap<i64, u64>> {
        let mut days = BTreeMap::new();
        match dir.symlink_metadata() {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(io::Error::other("Invalid history directory")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(days),
            Err(e) => return Err(e),
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_str().is_some_and(Self::is_system_file) {
                continue;
            }
            if !entry.file_type()?.is_file() {
                return Err(io::Error::other("Invalid history shard file"));
            }
            // A crash during replacement can leave an uncommitted staging file behind. The
            // authoritative day shard is intact, and that lost update stays a coverage gap.
            if name.to_str().is_some_and(Self::is_staging_file) {
                fs::remove_file(entry.path())?;
                continue;
            }
            let day = name
                .to_str()
                .and_then(|n| n.strip_suffix(".json"))
                .and_then(|n| n.parse::<i64>().ok())
                .filter(|day| {
                    *day > 0 && label(*day).is_some() && name == format!("{day}.json").as_str()
                })
                .ok_or_else(|| io::Error::other("Unexpected file in history directory"))?;
            if days.len() >= 90 {
                return Err(io::Error::other("Too many history shards"));
            }
            days.insert(day, entry.metadata()?.len());
        }
        Ok(days)
    }

    fn clean_retired(&self) -> io::Result<()> {
        let dir = self.retired();
        for day in Self::shards(&dir)?.keys() {
            fs::remove_file(dir.join(format!("{day}.json")))?;
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let system = entry.file_name().to_str().is_some_and(Self::is_system_file);
                if system && entry.file_type().is_ok_and(|t| t.is_file()) {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        match fs::remove_dir(dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn load(&mut self, create: bool) -> io::Result<()> {
        if self.loaded {
            return Ok(());
        }
        if !create
            && self
                .dir()
                .symlink_metadata()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            && self
                .retired()
                .symlink_metadata()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return Ok(());
        }
        self.lock()?;
        self.clean_retired()?;
        let sizes = Self::shards(&self.dir())?;
        let mut total = 0_u64;
        let mut days = BTreeMap::new();
        for (&day, &size) in &sizes {
            total = total.saturating_add(size);
            if total > MAX_BYTES {
                return Err(io::Error::other(
                    "Listening history exceeds its storage limit",
                ));
            }
            days.insert(day, Arc::new(Day::read(&self.path(day), size)?));
        }
        self.sizes = sizes;
        self.days = Arc::new(days);
        self.loaded = true;
        Ok(())
    }

    pub(super) fn record(&mut self, period: &Period, today: i64) -> io::Result<()> {
        self.load(true)?;
        let day = day_at(period.at());
        if day < first_retained(today, self.retention_days)
            || day > today
            || Bands::band(period.dial).is_none()
        {
            return Ok(());
        }
        let map = Arc::make_mut(&mut self.days);
        Arc::make_mut(map.entry(day).or_default()).add(period)?;
        self.dirty.insert(day);
        Ok(())
    }

    fn remove_day(&mut self, day: i64) -> io::Result<()> {
        if self.sizes.contains_key(&day) {
            fs::remove_file(self.path(day))?;
            self.sizes.remove(&day);
        }
        self.dirty.remove(&day);
        Arc::make_mut(&mut self.days).remove(&day);
        Ok(())
    }

    pub(super) fn flush(&mut self, retention_days: u16, today: i64) -> io::Result<()> {
        self.retention_days = retention_days;
        self.load(false)?;
        let cutoff = first_retained(today, retention_days);
        let expired = self
            .days
            .range(..cutoff)
            .map(|(day, _)| *day)
            .collect::<Vec<_>>();
        for day in expired {
            self.remove_day(day)?;
        }
        for day in self.dirty.iter().copied().collect::<Vec<_>>() {
            if !self.dirty.contains(&day) {
                continue;
            }
            let raw = self.days[&day].bytes()?;
            let size = raw.len() as u64;
            loop {
                // Leave room for both versions until the temporary file replaces the old shard.
                let total = self.sizes.values().sum::<u64>() + size;
                if total <= MAX_BYTES {
                    break;
                }
                let Some(&oldest) = self.sizes.keys().next().filter(|oldest| **oldest < day) else {
                    return Err(io::Error::other(
                        "Listening history exceeds its storage limit",
                    ));
                };
                self.remove_day(oldest)?;
            }
            files::replace_file(&self.path(day), &raw)?;
            self.sizes.insert(day, size);
            self.dirty.remove(&day);
        }
        Ok(())
    }

    pub(super) fn retention_days(&self) -> u16 {
        self.retention_days
    }

    pub(super) fn clear(&mut self) -> io::Result<()> {
        self.load(false)?;
        if !self.loaded {
            return Ok(());
        }
        // Retire the entire versioned shard set before deleting anything. If the process exits
        // halfway through unlinking, startup resumes deletion without loading retired records.
        self.clean_retired()?;
        if self.dir().exists() {
            Self::shards(&self.dir())?;
            fs::rename(self.dir(), self.retired())?;
        }
        self.days = Arc::default();
        self.sizes.clear();
        self.dirty.clear();
        self.clean_retired()
    }

    pub(super) fn days(&self) -> Arc<Days> {
        self.days.clone()
    }

    pub(super) fn usage(&self) -> Usage {
        Usage {
            bytes: self.sizes.values().sum(),
            first_day: self.sizes.keys().next().and_then(|&day| label(day)),
            last_day: self.sizes.keys().next_back().and_then(|&day| label(day)),
        }
    }
}
