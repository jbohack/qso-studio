//! Parser for the official extended park list and summit list, plus regional CSV subsets.

use super::{Program, Site};
use chrono::NaiveDate;
use std::collections::BTreeMap;
use std::sync::Arc;

const MAX_ROWS: usize = 300_000;
const MAX_ROW_BYTES: usize = 16 * 1024;
const MAX_COLUMNS: usize = 128;

pub(super) fn parse(bytes: &[u8], program: Program) -> Result<(Vec<Arc<Site>>, usize), String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "Catalogue CSV must use UTF-8.")?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Rows {
        input: text.as_bytes(),
        position: 0,
    };
    let mut headings = rows.next()?.ok_or("The catalogue CSV is empty.")?;
    // Older SOTA lists include a single title line before the column names.
    if program == Program::Sota && headings.len() == 1 {
        headings = rows
            .next()?
            .ok_or("The summit list is missing its column names.")?;
    }
    let columns = Columns::new(&headings, program)?;
    let mut sites = BTreeMap::<String, Site>::new();
    let mut rejected = 0;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        if row.iter().all(|field| field.trim().is_empty()) {
            continue;
        }
        count += 1;
        if count > MAX_ROWS {
            return Err(format!("Catalogue CSV exceeds {MAX_ROWS} rows."));
        }
        match columns.site(&row, program) {
            Ok(site) => {
                let existing = sites.entry(site.reference.clone());
                match existing {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(site);
                    }
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        // Prefer the latest listed validity period if a reference is repeated.
                        if site.valid_from > entry.get().valid_from {
                            entry.insert(site);
                        }
                    }
                }
            }
            Err(_) => rejected += 1,
        }
    }
    if sites.is_empty() {
        return Err("The CSV contains no valid catalogue references.".into());
    }
    Ok((sites.into_values().map(Arc::new).collect(), rejected))
}

struct Columns {
    reference: usize,
    name: usize,
    region: Option<usize>,
    association: Option<usize>,
    latitude: Option<usize>,
    longitude: Option<usize>,
    from: Option<usize>,
    to: Option<usize>,
    active: Option<usize>,
}

fn normalized(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

impl Columns {
    fn new(heading: &[String], program: Program) -> Result<Self, String> {
        let fields: Vec<_> = heading.iter().map(|s| normalized(s)).collect();
        let column = |aliases: &[&str]| {
            aliases
                .iter()
                .find_map(|alias| fields.iter().position(|name| name == alias))
        };
        let (reference, name, region) = match program {
            Program::Pota => (
                column(&["reference", "parkreference", "parkcode"]),
                column(&["name", "parkname"]),
                column(&["locationdesc", "region", "location", "locations"]),
            ),
            Program::Sota => (
                column(&["summitcode", "reference"]),
                column(&["summitname", "name"]),
                column(&["regionname", "region", "regioncode"]),
            ),
        };
        let latitude = column(&["latitude", "lat"]);
        let longitude = column(&["longitude", "lon", "long", "lng"]);
        if latitude.is_some() != longitude.is_some() {
            return Err(
                "CSV must include both latitude and longitude columns when supplying coordinates."
                    .into(),
            );
        }
        Ok(Self {
            reference: reference
                .ok_or("CSV has no reference column for the selected programme.")?,
            name: name.ok_or("CSV has no name column for the selected programme.")?,
            region,
            association: column(&["associationname", "association"]),
            latitude,
            longitude,
            from: column(&["validfrom", "startdate"]),
            to: column(&["validto", "enddate"]),
            active: column(&["active", "status"]),
        })
    }

    fn site(&self, row: &[String], program: Program) -> Result<Site, String> {
        let value = |col: Option<usize>| {
            col.and_then(|col| row.get(col))
                .map(|s| s.trim())
                .unwrap_or("")
        };
        let coord = |col| match value(col) {
            "" => Ok(None),
            raw => raw
                .parse()
                .map(Some)
                .map_err(|_| "Invalid coordinate".to_string()),
        };
        let status = value(self.active).to_ascii_lowercase();
        let active = match status.as_str() {
            "" | "1" | "true" | "y" | "yes" | "active" => true,
            "0" | "false" | "n" | "no" | "inactive" | "retired" => false,
            _ => return Err("Invalid reference status".into()),
        };
        let date = |col| match value(col) {
            "" => Ok(None),
            raw => ["%Y-%m-%d", "%d/%m/%Y", "%Y/%m/%d", "%d-%b-%Y"]
                .iter()
                .find_map(|fmt| NaiveDate::parse_from_str(raw, fmt).ok())
                .map(Some)
                .ok_or_else(|| "Invalid validity date".to_string()),
        };
        let tidy = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let (region, association) = (tidy(value(self.region)), tidy(value(self.association)));
        let region = match (association.is_empty(), region.is_empty()) {
            (false, false) if association != region => format!("{association} / {region}"),
            (_, false) => region,
            (_, true) => association,
        };
        let reference = value(Some(self.reference)).to_owned();
        let name = tidy(
            row.get(self.name)
                .ok_or("CSV row is missing its name field")?,
        );
        Site {
            program,
            reference,
            name,
            region,
            active,
            latitude: coord(self.latitude)?,
            longitude: coord(self.longitude)?,
            valid_from: date(self.from)?,
            valid_to: date(self.to)?,
        }
        .validated()
    }
}

struct Rows<'a> {
    input: &'a [u8],
    position: usize,
}

#[derive(Clone, Copy)]
enum Field {
    Start,
    Plain,
    Quoted,
    Closed,
}

impl Rows<'_> {
    fn next(&mut self) -> Result<Option<Vec<String>>, String> {
        if self.position == self.input.len() {
            return Ok(None);
        }
        let start = self.position;
        let mut row = Vec::new();
        let mut bytes = Vec::new();
        let mut field = Field::Start;
        loop {
            if self.position - start > MAX_ROW_BYTES || row.len() == MAX_COLUMNS {
                return Err("Catalogue CSV row exceeds the size or column limit.".into());
            }
            let b = self.input.get(self.position).copied();
            if b.is_some() {
                self.position += 1;
            }
            match (field, b) {
                (Field::Quoted, Some(b'"')) => field = Field::Closed,
                (Field::Quoted, Some(b)) => bytes.push(b),
                (Field::Quoted, None) => {
                    return Err("Catalogue CSV has an unclosed quoted field.".into())
                }
                (Field::Closed, Some(b'"')) => {
                    bytes.push(b'"');
                    field = Field::Quoted;
                }
                (_, Some(b',' | b'\n' | b'\r') | None) => {
                    let value = String::from_utf8(std::mem::take(&mut bytes))
                        .map_err(|_| "Catalogue CSV must use UTF-8.")?;
                    row.push(value);
                    if b == Some(b',') {
                        field = Field::Start;
                        continue;
                    }
                    if b == Some(b'\r') && self.input.get(self.position) == Some(&b'\n') {
                        self.position += 1;
                    }
                    return Ok(Some(row));
                }
                (Field::Start, Some(b'"')) => field = Field::Quoted,
                (Field::Closed, Some(b' ' | b'\t')) => (),
                (Field::Closed, _) => {
                    return Err("Catalogue CSV has text after a closing quote.".into())
                }
                (_, Some(b)) => {
                    bytes.push(b);
                    field = Field::Plain;
                }
            }
        }
    }
}
