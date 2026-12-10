//! The waterfall and spectrum (`RxAudio.makeRow`, `passbandTopHz` and `webWaterfall` in
//! Sources/App/Audio.swift), without the Mac UI's CGImage: rows as palette indexes, as the web
//! page draws them (Resources/web/app.js `loadWaterfall` base64-decodes `px` and `spectrum`).

use std::sync::Arc;

use base64::Engine as _;
use realfft::{RealFftPlanner, RealToComplex};

// Waterfall: 5 Hz columns to 3 kHz, 2 rows a second, 2 minutes.
pub const MAX_HZ: f64 = 3000.0;
pub const COL_HZ: f64 = 5.0;
pub const COLUMNS: usize = (MAX_HZ / COL_HZ) as usize;
pub const ROWS: usize = 240;
pub(crate) const ROW_SAMPLES: usize = 6_000;
pub const FFT_LEN: usize = 1 << 12; // 4096 samples, 0.34 s
const RATE: f64 = 12_000.0;

/// One waterfall line for the web page: palette indexes (0-255, one byte a column), numbered so a
/// page can ask for only what it hasn't got.
#[derive(Debug, Clone)]
pub struct WebRow {
    pub seq: i64,
    pub time: f64,
    pub band: String,
    pub px: Vec<u8>,
}

/// The FFT side of the waterfall: a Hann-windowed 4096-point FFT of the newest audio, as 5 Hz
/// columns relative to the noise floor.
pub struct WaterfallDsp {
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    scratch_in: Vec<f32>,
    scratch_out: Vec<realfft::num_complex::Complex<f32>>,
    recent: Vec<Vec<f32>>,
}

/// A computed line: palette indexes for the waterfall, the dB-over-floor columns, and the
/// spectrum (average of the last 4 lines, dB over the floor).
pub struct Row {
    pub px: Vec<u8>,
    pub rel: Vec<f32>,
    pub spectrum: Vec<f32>,
}

impl Default for WaterfallDsp {
    fn default() -> Self {
        Self::new()
    }
}

impl WaterfallDsp {
    pub fn new() -> WaterfallDsp {
        let n = FFT_LEN;
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(n);
        // Hann (vDSP_hann_window's form; the scale cancels: everything is relative to the floor).
        let window = (0..n)
            .map(|i| (0.5 * (1.0 - (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos())) as f32)
            .collect();
        let scratch_in = fft.make_input_vec();
        let scratch_out = fft.make_output_vec();
        WaterfallDsp { fft, window, scratch_in, scratch_out, recent: vec![] }
    }

    /// Per-column power, dB (arbitrary reference), of the last `FFT_LEN` samples `x`.
    pub fn columns_db(&mut self, x: &[f32]) -> Vec<f32> {
        let n = FFT_LEN;
        let half = n / 2;
        assert_eq!(x.len(), n);
        for ((d, s), w) in self.scratch_in.iter_mut().zip(x).zip(&self.window) {
            *d = s * w;
        }
        let _ = self.fft.process(&mut self.scratch_in, &mut self.scratch_out);
        let mut power: Vec<f32> = self.scratch_out[..half].iter().map(|c| c.norm_sqr()).collect();
        // vDSP's packed real FFT keeps Nyquist with DC in bin 0.
        power[0] += self.scratch_out[half].norm_sqr();
        let bin_hz = RATE / n as f64;
        let mut cols = vec![0f32; COLUMNS];
        for (c, col) in cols.iter_mut().enumerate() {
            let lo = (c as f64 * COL_HZ / bin_hz) as usize;
            let hi = lo.max(((c + 1) as f64 * COL_HZ / bin_hz) as usize - 1);
            let mut m = 0f32;
            for p in &power[lo..=hi.min(half - 1)] {
                m = m.max(*p);
            }
            *col = 10.0 * (m + 1e-20).log10();
        }
        cols
    }

    /// The next line from the last `FFT_LEN` samples.
    pub fn row(&mut self, x: &[f32]) -> Row {
        let cols = self.columns_db(x);
        let mut mid = cols[40..560].to_vec(); // median over 200-2800 Hz
        mid.sort_by(|a, b| a.total_cmp(b));
        let floor = mid[260];
        let rel: Vec<f32> = cols.iter().map(|c| c - floor).collect();
        let px: Vec<u8> = rel.iter().map(|r| pixel(*r)).collect();
        self.recent.push(rel.clone());
        if self.recent.len() > 4 {
            self.recent.remove(0);
        }
        let k = 1.0 / self.recent.len() as f32;
        let mut avg = vec![0f32; COLUMNS];
        for r in &self.recent {
            for (a, v) in avg.iter_mut().zip(r) {
                *a += v;
            }
        }
        for a in &mut avg {
            *a *= k;
        }
        Row { px, rel, spectrum: avg }
    }
}

/// Waterfall level: (dB over the floor + 8) / 36 of the palette.
pub fn pixel(rel_db: f32) -> u8 {
    let t = (rel_db + 8.0) / 36.0;
    (t.clamp(0.0, 1.0) * 255.0) as u8
}

/// Spectrum for the web page: dB above the floor, -6...+34 as 0...200.
pub fn spectrum_bytes(avg: &[f32]) -> Vec<u8> {
    avg.iter().map(|v| ((v + 6.0) * 5.0).round().clamp(0.0, 200.0) as u8).collect()
}

/// The web page's rows and spectrum (guarded by the receiver's lock).
#[derive(Default)]
pub struct WebWaterfall {
    pub seq: i64,
    pub rows: std::collections::VecDeque<WebRow>,
    pub spectrum: Vec<u8>,
}

impl WebWaterfall {
    pub fn push(&mut self, time: f64, band: &str, px: Vec<u8>, spectrum: Vec<u8>) {
        self.seq += 1;
        self.rows.push_back(WebRow { seq: self.seq, time, band: band.to_string(), px });
        while self.rows.len() > ROWS {
            self.rows.pop_front();
        }
        self.spectrum = spectrum;
    }

    /// Copies what `web_json` needs (rows newer than `since`), for encoding outside the lock.
    pub fn snapshot(&self, since: i64) -> (i64, Vec<WebRow>, Vec<u8>) {
        (self.seq, self.rows.iter().filter(|r| r.seq > since).cloned().collect(), self.spectrum.clone())
    }

    /// The top of the radio's receive passband on `band`: the highest frequency where the noise
    /// floor (median over the last minute or so of waterfall lines) is within 6 dB of the
    /// band's middle. Signals are rare enough not to move a median. None until there are enough lines.
    pub fn passband_top_hz(&self, band: &str) -> Option<i32> {
        let skip = self.rows.len().saturating_sub(120);
        let rows: Vec<&[u8]> = self.rows.iter().skip(skip).filter(|r| r.band == band).map(|r| r.px.as_slice()).collect();
        if rows.len() < 40 {
            return None;
        }
        // Waterfall levels are (dB over the floor + 8) / 36 * 255: -6 dB is about 14.
        let group = 4; // 20 Hz
        let mut c = COLUMNS as i64 - group as i64;
        while c >= 0 {
            let cu = c as usize;
            let mut v: Vec<u8> = Vec::with_capacity(rows.len() * group);
            for r in &rows {
                if r.len() >= cu + group {
                    v.extend_from_slice(&r[cu..cu + group]);
                }
            }
            v.sort_unstable();
            if !v.is_empty() && v[v.len() / 2] >= 14 {
                return Some(((cu + group / 2) as f64 * COL_HZ) as i32);
            }
            c -= group as i64;
        }
        None
    }
}

/// Waterfall rows newer than `since` (all of them, up to 2 minutes, for a new page), oldest
/// first, and the current spectrum; for the web page:
/// `{"seq", "columns", "maxHz", "rowsMax", "rows": [{"seq", "t", "band", "px"}], "spectrum"}`,
/// `px` and `spectrum` base64.
pub fn web_json(seq: i64, rows: &[WebRow], spectrum: &[u8]) -> serde_json::Value {
    let b64 = base64::engine::general_purpose::STANDARD;
    let rows: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| serde_json::json!({"seq": r.seq, "t": r.time, "band": r.band, "px": b64.encode(&r.px)}))
        .collect();
    serde_json::json!({
        "seq": seq, "columns": COLUMNS, "maxHz": MAX_HZ, "rowsMax": ROWS,
        "rows": rows, "spectrum": b64.encode(spectrum),
    })
}

/// WSJT-X-like palette: dark navy noise, blue, then yellow and red for strong signals.
/// RGBA bytes packed little-endian (R in the low byte), as the Swift's image and app.js use.
pub fn palette() -> [u32; 256] {
    let stops: [(f64, [f64; 3]); 6] = [
        (0.00, [0.00, 0.00, 0.10]),
        (0.22, [0.02, 0.10, 0.62]),
        (0.42, [0.10, 0.30, 1.00]),
        (0.58, [0.85, 0.88, 0.20]),
        (0.78, [1.00, 0.70, 0.00]),
        (1.00, [1.00, 0.15, 0.00]),
    ];
    let mut out = [0u32; 256];
    for (i, o) in out.iter_mut().enumerate() {
        let t = i as f64 / 255.0;
        let j = stops.iter().rposition(|s| s.0 <= t).unwrap_or(0);
        let (a, b) = (stops[j], stops[(j + 1).min(stops.len() - 1)]);
        let f = if b.0 > a.0 { (t - a.0) / (b.0 - a.0) } else { 0.0 };
        let ch = |x: f64, y: f64| ((x + (y - x) * f) * 255.0).clamp(0.0, 255.0) as u32;
        *o = ch(a.1[0], b.1[0]) | (ch(a.1[1], b.1[1]) << 8) | (ch(a.1[2], b.1[2]) << 16) | (255 << 24);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tone in deterministic pseudo-noise.
    fn signal(hz: f64, amp: f32, noise: f32) -> Vec<f32> {
        let mut s = 0x1234_5678u32;
        (0..FFT_LEN)
            .map(|i| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                let r = (s as f32 / u32::MAX as f32) - 0.5;
                amp * (2.0 * std::f64::consts::PI * hz * i as f64 / RATE).sin() as f32 + noise * r
            })
            .collect()
    }

    #[test]
    fn tone_lands_in_its_column() {
        let mut w = WaterfallDsp::new();
        for hz in [1000.0, 1507.0, 2207.0, 600.0] {
            let row = w.row(&signal(hz, 0.1, 0.01));
            let (peak, _) = row.rel.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
            assert_eq!(peak, (hz / COL_HZ) as usize, "{hz} Hz");
            assert_eq!(row.px[peak], 255, "a strong tone is full scale");
            // Noise columns sit near the floor: palette index around 8/36 * 255.
            let mut quiet: Vec<u8> = row.px.clone();
            quiet.sort_unstable();
            let med = quiet[quiet.len() / 2];
            assert!((45..=70).contains(&med), "noise index {med}");
        }
    }

    #[test]
    fn spectrum_is_average_of_four() {
        let mut w = WaterfallDsp::new();
        let x = signal(1000.0, 0.1, 0.01);
        let mut last = None;
        for _ in 0..6 {
            last = Some(w.row(&x));
        }
        let r = last.unwrap();
        for (s, v) in r.spectrum.iter().zip(&r.rel) {
            assert!((s - v).abs() < 1e-3);
        }
        let b = spectrum_bytes(&r.spectrum);
        assert_eq!(b.len(), COLUMNS);
        assert_eq!(b[200], 200); // the tone, clipped at +34 dB
        assert_eq!(spectrum_bytes(&[-6.0, 0.0, 34.0, -20.0, 50.0]), vec![0, 30, 200, 0, 200]);
        assert_eq!(pixel(-8.0), 0);
        assert_eq!(pixel(28.0), 255);
        assert_eq!(pixel(10.0), 127);
    }

    #[test]
    fn web_rows_and_json() {
        let mut ww = WebWaterfall::default();
        for i in 0..250 {
            ww.push(1000.0 + i as f64 * 0.5, "20m", vec![i as u8; COLUMNS], vec![7; COLUMNS]);
        }
        assert_eq!(ww.rows.len(), ROWS);
        assert_eq!(ww.seq, 250);
        let (seq, rows, spec) = ww.snapshot(245);
        assert_eq!(rows.len(), 5);
        let j = web_json(seq, &rows, &spec);
        assert_eq!(j["seq"], 250);
        assert_eq!(j["columns"], 600);
        assert_eq!(j["maxHz"].as_f64(), Some(3000.0));
        assert_eq!(j["rowsMax"], 240);
        let r0 = &j["rows"][0];
        assert_eq!(r0["seq"], 246);
        assert_eq!(r0["band"], "20m");
        assert_eq!(r0["t"].as_f64(), Some(1000.0 + 245.0 * 0.5));
        let px = base64::engine::general_purpose::STANDARD.decode(r0["px"].as_str().unwrap()).unwrap();
        assert_eq!(px, vec![245u8; COLUMNS]);
        let sp = base64::engine::general_purpose::STANDARD.decode(j["spectrum"].as_str().unwrap()).unwrap();
        assert_eq!(sp, vec![7u8; COLUMNS]);
        assert_eq!(web_json(seq, &ww.snapshot(250).1, &spec)["rows"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn passband_top() {
        let mut ww = WebWaterfall::default();
        // Noise floor (index 57, 0 dB) to 2700 Hz, then a filter's roll-off (index 0).
        let mut px = vec![57u8; COLUMNS];
        for p in px.iter_mut().skip(540) {
            *p = 0;
        }
        for _ in 0..39 {
            ww.push(0.0, "40m", px.clone(), vec![]);
        }
        assert_eq!(ww.passband_top_hz("40m"), None, "too few lines");
        ww.push(0.0, "40m", px.clone(), vec![]);
        assert_eq!(ww.passband_top_hz("40m"), Some(2690));
        assert_eq!(ww.passband_top_hz("20m"), None);
    }

    #[test]
    fn palette_matches_web() {
        let p = palette();
        assert_eq!(p[0] & 0xff_ffff, 25 << 16); // (0, 0, 0.1) -> b = 25
        assert_eq!(p[255] & 0xff, 255);
    }
}
