//! TQSL's configuration data (config.xml): DXCC entities, bands, modes, ADIF mode mapping,
//! station location fields and the LoTW signature specification. QSO Studio ships ARRL's
//! file (Resources/tqsl/config.xml.gz) and prefers a newer one from an installed TQSL.

use crate::xml::{self, Element};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

/// ARRL's config.xml as shipped with TQSL, gzip-compressed.
const BUNDLED: &[u8] = include_bytes!("../../../Resources/tqsl/config.xml.gz");

/// The notice ARRL's licence asks redistributors of this data to reproduce.
pub const LICENSE: &str = include_str!("../../../Resources/tqsl/LICENSE.txt");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Band {
    pub name: String,
    pub spectrum: String,
    /// kHz for HF, MHz otherwise (as TQSL stores them).
    pub low: i64,
    pub high: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    pub number: i32,
    pub name: String,
    pub deleted: bool,
    /// "ITU:CQ" pairs, comma-separated. Empty means any zone.
    pub zonemap: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputType {
    Text,
    List,
    /// TQSL's zone error placeholder. Never written to a station record.
    BadZone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumItem {
    pub value: String,
    pub label: String,
    pub zonemap: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumList {
    /// The value of the field this list depends on, if it depends on one.
    pub dependency: Option<String>,
    pub items: Vec<EnumItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDef {
    pub id: String,
    pub label: String,
    pub integer: bool,
    pub input: InputType,
    /// TQSL_LOCATION_FIELD_UPPER (1), MUSTSEL (2), SELNXT (4).
    pub flags: u32,
    pub len: usize,
    pub lower: i64,
    pub upper: i64,
    pub depends_on: Option<String>,
    pub enums: Vec<EnumList>,
}

impl FieldDef {
    pub fn must_select(&self) -> bool {
        self.flags & 2 != 0
    }
    pub fn upper_case(&self) -> bool {
        self.flags & 1 != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub id: i32,
    pub follows: i32,
    pub depends_on: Option<String>,
    pub dependency: Option<String>,
    pub fields: Vec<String>,
}

/// One field of a signature specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecField {
    pub name: String,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigSpec {
    pub name: String,
    pub version: String,
    pub contact: Vec<SpecField>,
    pub station: Vec<SpecField>,
}

impl SigSpec {
    /// The signature field's name in a tCONTACT record: "SIGN_LOTW_V2.0".
    pub fn field_name(&self) -> String {
        format!("SIGN_{}_V{}", self.name, self.version)
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub major: i32,
    pub minor: i32,
    /// Where this copy came from ("built in" or a path), for support.
    pub source: String,
    adif: HashMap<String, String>,
    modes: HashSet<String>,
    bands: Vec<Band>,
    propmodes: HashSet<String>,
    satellites: HashSet<String>,
    entities: BTreeMap<i32, Entity>,
    fields: HashMap<String, FieldDef>,
    pages: BTreeMap<i32, Page>,
    pub sigspec: SigSpec,
}

/// TQSL compares element names with a multimap, so children come back sorted by name and,
/// within a name, in document order. Signature fields rely on that order.
fn sorted_children(e: &Element) -> Vec<&Element> {
    let mut v: Vec<&Element> = e.children.iter().collect();
    v.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    v
}

fn num(s: Option<&str>) -> i64 {
    // strtol: leading digits, anything else ignored.
    let s = s.unwrap_or("").trim();
    let (neg, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    let v = digits[..end].parse::<i64>().unwrap_or(0);
    if neg { -v } else { v }
}

impl Config {
    pub fn parse(bytes: &[u8], source: &str) -> Result<Config, String> {
        let doc = xml::parse(bytes)?;
        let top = doc.child("tqslconfig").ok_or("not a TQSL configuration file")?;
        let section = |name: &str| top.child(name).ok_or_else(|| format!("the configuration file has no {name} section"));

        let mut adif = HashMap::new();
        for item in section("adifmap")?.all("adifmode") {
            let mut adif_mode = item.attr("adif-mode").unwrap_or("").to_string();
            let submode = item.attr("adif-submode").unwrap_or("");
            let gabbi = item.attr("mode").unwrap_or("");
            let element = item.text.trim();
            if adif_mode.is_empty() {
                adif_mode = element.to_string();
            }
            if gabbi.is_empty() {
                continue;
            }
            if !adif_mode.is_empty() {
                adif.insert(adif_mode.to_uppercase(), gabbi.to_string());
            }
            if !submode.is_empty() && submode != adif_mode {
                adif.insert(submode.to_uppercase(), gabbi.to_string());
            }
            if !element.is_empty() && element != adif_mode {
                adif.insert(element.to_uppercase(), gabbi.to_string());
            }
            if !adif_mode.is_empty() && !submode.is_empty() {
                adif.insert(format!("{adif_mode}%{submode}").to_uppercase(), gabbi.to_string());
            }
        }

        let modes = section("modes")?.all("mode").map(|m| m.text.trim().to_string()).collect();
        let bands = section("bands")?
            .all("band")
            .map(|b| Band {
                name: b.text.trim().to_string(),
                spectrum: b.attr("spectrum").unwrap_or("").to_string(),
                low: num(b.attr("low")),
                high: num(b.attr("high")),
            })
            .collect();
        let propmodes = section("propmodes")?.all("propmode").map(|p| p.attr("name").unwrap_or("").to_string()).collect();
        let satellites = section("satellites")?.all("satellite").map(|s| s.attr("name").unwrap_or("").to_string()).collect();

        let mut entities = BTreeMap::new();
        for e in section("dxcc")?.all("entity") {
            let Some(id) = e.attr("arrlId") else { continue };
            let number = num(Some(id)) as i32;
            entities.insert(
                number,
                Entity {
                    number,
                    name: e.text.trim().to_string(),
                    deleted: e.attr("deleted") == Some("1"),
                    zonemap: e.attr("zonemap").unwrap_or("").to_string(),
                },
            );
        }

        let mut fields = HashMap::new();
        for f in section("locfields")?.all("field") {
            let Some(id) = f.attr("Id") else { return Err("a location field has no Id".into()) };
            let input = match num(f.attr("intype")) {
                2 | 3 => InputType::List,
                4 => InputType::BadZone,
                _ => InputType::Text,
            };
            let enums = f
                .all("enums")
                .map(|list| EnumList {
                    dependency: list.attr("dependency").map(str::to_string),
                    items: list
                        .all("enum")
                        .map(|i| EnumItem {
                            value: i.attr("value").unwrap_or("").to_string(),
                            label: i.text.trim().to_string(),
                            zonemap: i.attr("zonemap").unwrap_or("").to_string(),
                        })
                        .collect(),
                })
                .collect();
            fields.insert(
                id.to_string(),
                FieldDef {
                    id: id.to_string(),
                    label: f.attr("label").unwrap_or("").to_string(),
                    integer: f.attr("type") != Some("C"),
                    input,
                    flags: num(f.attr("flags")) as u32,
                    len: num(f.attr("len")).max(0) as usize,
                    lower: num(f.attr("lower")),
                    upper: num(f.attr("upper")),
                    depends_on: f.attr("dependsOn").filter(|s| !s.is_empty()).map(str::to_string),
                    enums,
                },
            );
        }

        let mut pages = BTreeMap::new();
        for p in section("locpages")?.all("page") {
            let id = num(p.attr("Id")) as i32;
            if id < 1 {
                return Err("a location page has no Id".into());
            }
            let page_fields: Vec<String> = p.all("pageField").map(|f| f.text.trim().to_string()).collect();
            if let Some(missing) = page_fields.iter().find(|f| !fields.contains_key(f.as_str())) {
                return Err(format!("location page {id} names an undefined field {missing}"));
            }
            pages.insert(
                id,
                Page {
                    id,
                    follows: num(p.attr("follows")) as i32,
                    depends_on: p.attr("dependsOn").filter(|s| !s.is_empty()).map(str::to_string),
                    dependency: p.attr("dependency").map(str::to_string),
                    fields: page_fields,
                },
            );
        }

        // The newest specification that isn't deprecated, as TQSL picks it.
        let specs = section("sigspecs")?;
        let mut best: Option<&Element> = None;
        for s in specs.all("sigspec") {
            if s.attr("status") == Some("deprecated") {
                continue;
            }
            let version = |e: &Element| e.attr("version").and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
            if best.is_none_or(|b| version(s) > version(b)) {
                best = Some(s);
            }
        }
        let spec = best.ok_or("the configuration file has no signature specification")?;
        let list = |name: &str| -> Result<Vec<SpecField>, String> {
            let e = spec.child(name).ok_or_else(|| format!("the signature specification has no {name}"))?;
            let v: Vec<SpecField> = sorted_children(e)
                .into_iter()
                .map(|f| SpecField { name: f.name.clone(), required: num(f.attr("required")) != 0 })
                .collect();
            if v.is_empty() {
                return Err(format!("the signature specification's {name} is empty"));
            }
            Ok(v)
        };
        let sigspec = SigSpec {
            name: spec.attr("name").unwrap_or("").to_string(),
            version: spec.attr("version").unwrap_or("").to_string(),
            contact: list("tCONTACT")?,
            station: list("tSTATION")?,
        };

        Ok(Config {
            major: num(top.attr("majorversion")) as i32,
            minor: num(top.attr("minorversion")) as i32,
            source: source.to_string(),
            adif,
            modes,
            bands,
            propmodes,
            satellites,
            entities,
            fields,
            pages,
            sigspec,
        })
    }

    pub fn bundled() -> Config {
        Config::parse(BUNDLED, "built in").expect("the bundled TQSL configuration parses")
    }

    /// "11.35"
    pub fn version(&self) -> String {
        format!("{}.{}", self.major, self.minor)
    }

    fn newer_than(&self, other: &Config) -> bool {
        (self.major, self.minor) > (other.major, other.minor)
    }

    /// The TQSL mode for an ADIF MODE and SUBMODE (both upper-cased), as TQSL looks it up:
    /// MODE%SUBMODE, then SUBMODE, then MODE; with no submode, MODE. Unmapped modes stay as
    /// they are (and then must be TQSL modes themselves).
    pub fn tqsl_mode(&self, mode: &str, submode: &str) -> String {
        let found = if !submode.is_empty() {
            self.adif
                .get(&format!("{mode}%{submode}"))
                .or_else(|| self.adif.get(submode))
                .or_else(|| self.adif.get(mode))
        } else {
            self.adif.get(mode)
        };
        found.cloned().unwrap_or_else(|| mode.to_string())
    }

    pub fn is_mode(&self, mode: &str) -> bool {
        self.modes.contains(mode)
    }

    pub fn is_band(&self, band: &str) -> bool {
        self.bands.iter().any(|b| b.name == band)
    }

    pub fn is_propmode(&self, p: &str) -> bool {
        self.propmodes.contains(p)
    }

    pub fn is_satellite(&self, s: &str) -> bool {
        self.satellites.contains(s)
    }

    /// The band holding a frequency in MHz (TQSL's tqsl_infer_band), or "" if none does. HF edges
    /// are in kHz and some are widened for loggers that record only the dial frequency.
    pub fn band_for(&self, freq: &str) -> String {
        let mhz = atof(freq);
        let khz = mhz * 1000.0;
        for b in &self.bands {
            let hit = if b.spectrum == "HF" {
                let low = match b.low {
                    10100 => 10000,
                    18068 => 18000,
                    24890 => 24000,
                    l => l,
                };
                khz >= low as f64 && khz <= b.high as f64
            } else {
                (mhz >= b.low as f64 && mhz <= b.high as f64) || (mhz >= b.low as f64 && b.high == 0)
            };
            if hit {
                return b.name.clone();
            }
        }
        String::new()
    }

    pub fn entity(&self, number: i32) -> Option<&Entity> {
        self.entities.get(&number)
    }

    pub fn entities(&self) -> impl Iterator<Item = &Entity> {
        self.entities.values()
    }

    pub fn field(&self, id: &str) -> Option<&FieldDef> {
        self.fields.get(id)
    }

    pub fn page(&self, id: i32) -> Option<&Page> {
        self.pages.get(&id)
    }

    pub fn pages(&self) -> impl Iterator<Item = &Page> {
        self.pages.values()
    }
}

/// C's atof: the longest leading decimal number, 0 if there's none.
pub(crate) fn atof(s: &str) -> f64 {
    let s = s.trim_start();
    let mut end = 0;
    let mut seen_dot = false;
    let mut seen_digit = false;
    for (i, c) in s.char_indices() {
        match c {
            '+' | '-' if i == 0 => {}
            '0'..='9' => seen_digit = true,
            '.' if !seen_dot => seen_dot = true,
            _ => break,
        }
        end = i + c.len_utf8();
    }
    if !seen_digit {
        return 0.0;
    }
    s[..end].parse().unwrap_or(0.0)
}

static CURRENT: OnceLock<RwLock<Arc<Config>>> = OnceLock::new();

/// Where an installed TQSL keeps a configuration file, newest-downloaded first.
pub fn installed_candidates(tqsl_dir: &Path) -> Vec<PathBuf> {
    let mut v = vec![tqsl_dir.join("config.xml")];
    if cfg!(target_os = "macos") {
        v.push("/Applications/TrustedQSL/tqsl.app/Contents/Resources/config.xml".into());
        v.push(crate::home_dir().join("Applications/TrustedQSL/tqsl.app/Contents/Resources/config.xml"));
    } else if cfg!(windows) {
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(pf) = std::env::var_os(var) {
                v.push(PathBuf::from(pf).join("TrustedQSL").join("config.xml"));
            }
        }
    } else {
        v.push("/usr/share/trustedqsl/config.xml".into());
        v.push("/usr/local/share/trustedqsl/config.xml".into());
        v.push("/usr/share/tqsl/config.xml".into());
    }
    v
}

/// The bundled configuration, parsed once.
pub fn bundled_shared() -> Arc<Config> {
    static BUNDLED_CONFIG: OnceLock<Arc<Config>> = OnceLock::new();
    Arc::clone(BUNDLED_CONFIG.get_or_init(|| Arc::new(Config::bundled())))
}

/// The configuration in use: the newest of the bundled copy and any installed TQSL's.
pub fn current() -> Arc<Config> {
    let lock = CURRENT.get_or_init(|| {
        let mut best = (*bundled_shared()).clone();
        if !qso_common::paths::simulate() {
            for path in installed_candidates(&crate::tqsl_store::default_dir()) {
                if let Ok(bytes) = std::fs::read(&path) {
                    if let Ok(c) = Config::parse(&bytes, &path.display().to_string()) {
                        if c.newer_than(&best) {
                            best = c;
                        }
                    }
                }
            }
        }
        RwLock::new(Arc::new(best))
    });
    lock.read().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_configuration_matches_tqsl() {
        let c = Config::bundled();
        assert_eq!(c.version(), "11.35");
        assert_eq!(c.sigspec.field_name(), "SIGN_LOTW_V2.0");
        let names = |v: &[SpecField]| v.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(&c.sigspec.contact),
            ["BAND", "BAND_RX", "CALL", "FREQ", "FREQ_RX", "MODE", "PROP_MODE", "QSO_DATE", "QSO_TIME", "SAT_NAME"]
        );
        assert_eq!(
            names(&c.sigspec.station),
            ["AU_STATE", "CA_PROVINCE", "CA_US_PARK", "CN_PROVINCE", "CQZ", "DX_US_PARK", "FI_KUNTA", "GRIDSQUARE", "IOTA",
                "ITUZ", "JA_CITY_GUN_KU", "JA_PREFECTURE", "RU_OBLAST", "US_COUNTY", "US_PARK", "US_STATE"]
        );
        assert!(c.sigspec.contact.iter().find(|f| f.name == "CALL").unwrap().required);
        assert_eq!(c.entity(291).unwrap().name, "UNITED STATES OF AMERICA");
        assert_eq!(c.page(1).unwrap().fields, ["CALL", "DXCC", "GRIDSQUARE", "ITUZ", "CQZ", "IOTA", "ZERR"]);
    }

    #[test]
    fn modes_map_like_tqsl() {
        let c = Config::bundled();
        assert_eq!(c.tqsl_mode("FT8", ""), "FT8");
        assert_eq!(c.tqsl_mode("MFSK", "FT4"), "FT4");
        // FT2 isn't a LoTW mode: MFSK%FT2 and FT2 aren't mapped, so MFSK's DATA applies.
        assert_eq!(c.tqsl_mode("MFSK", "FT2"), "DATA");
        assert_eq!(c.tqsl_mode("USB", ""), "SSB");
        assert!(c.is_mode("FT4") && c.is_mode("DATA") && !c.is_mode("MFSK"));
    }

    #[test]
    fn bands_from_frequency() {
        let c = Config::bundled();
        assert_eq!(c.band_for("14.076740"), "20M");
        assert_eq!(c.band_for("7.074"), "40M");
        assert_eq!(c.band_for("10.136"), "30M");
        // TQSL widens some HF edges for dial-only loggers.
        assert_eq!(c.band_for("10.05"), "30M");
        assert_eq!(c.band_for("50.313"), "6M");
        assert_eq!(c.band_for("144.174"), "2M");
        assert_eq!(c.band_for("0.475"), "630M");
        assert_eq!(c.band_for("12.0"), "");
        assert_eq!(c.band_for(""), "");
        assert_eq!(atof(" 14.07.4x"), 14.07);
    }
}
