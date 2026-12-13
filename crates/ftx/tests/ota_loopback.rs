//! Over-the-air loopback of calling and decoding (dry: nothing reaches a radio). Synthesized band
//! audio (other stations, the DX, noise, at WSJT-X SNRs) goes through the app's decode path (jt9
//! plus the own decoder, `JT9Decoder::merge`) into the QSO engine. Each transmission the engine
//! plans is encoded as the app encodes it, mixed into the DX's noisy audio and decoded there by
//! jt9, as the DX's WSJT-X would; the DX answers what it decoded.
//!
//! Takes a few minutes and needs WSJT-X's jt9, so it's ignored by default:
//!   cargo test --release -p qso-ftx --test ota_loopback -- --ignored --nocapture

use std::cell::Cell;
use std::collections::HashMap;
use std::time::Instant;

use qso_common::{Calls, Locator};
use qso_ftx::{
    Decode, EngineContext, Event, FtxDecoder, FtxEncoder, FtxMode, JT9Context, JT9Decoder, OpMode,
    QSOEngine, QSORecord, Step,
};

const ME: &str = "KD0TST";
const MYGRID: &str = "DM79lv";
const SR: f64 = 12_000.0;
const SIGMA: f32 = 0.03;

thread_local! {
    static RNG: Cell<u64> = const { Cell::new(0x9E37_79B9_7F4A_7C15) };
}

/// Uniform in [0, 1) (xorshift64*: seeded, so a failure repeats).
fn urand() -> f64 {
    RNG.with(|r| {
        let mut x = r.get();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        r.set(x);
        (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    })
}
fn uniform(lo: f64, hi: f64) -> f64 {
    lo + (hi - lo) * urand()
}
fn gauss() -> f32 {
    let u = urand().max(1e-12);
    let v = urand();
    ((-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()) as f32
}

struct Sig {
    msg: String,
    freq: i32,
    dt: f64,
    snr: f64,
}

fn synth(sigs: &[Sig], mode: FtxMode) -> Vec<f32> {
    let mut x: Vec<f32> = (0..(mode.decode_at() * SR) as usize).map(|_| SIGMA * gauss()).collect();
    for s in sigs {
        let Some((tones, _)) = FtxEncoder::tones(&s.msg, mode) else {
            println!("   !! can't encode {}", s.msg);
            continue;
        };
        let a = FtxEncoder::audio(&tones, mode, s.freq as f64, SR);
        // SNR in 2500 Hz: (A^2/2) / (sigma^2 * 2500/6000); the synthesized amplitude is 1.
        let amp = (2.0 * (SIGMA * SIGMA) as f64 * (2500.0 / 6000.0) * 10f64.powf(s.snr / 10.0)).sqrt() as f32;
        let off = ((FtxMode::TX_START + s.dt) * SR) as i64;
        for (i, v) in a.iter().enumerate() {
            let j = off + i as i64;
            if j >= 0 && (j as usize) < x.len() {
                x[j as usize] += amp * v;
            }
        }
    }
    x
}

fn bare(m: &str) -> String {
    m.replace(['<', '>'], "")
}

struct Rig {
    jt9: JT9Decoder,
    own: HashMap<FtxMode, FtxDecoder>,
    times: HashMap<FtxMode, Vec<i64>>,
    fallbacks: HashMap<FtxMode, usize>,
    last_ms: i64,
}

impl Rig {
    /// The app's period decode (Station's finish of a slot), for QSO Studio's side.
    fn app_decode(&mut self, x: &[f32], mode: FtxMode, slot: i64, e: &QSOEngine, tx_freq: i32) -> Vec<Decode> {
        let t = e.target();
        let c = JT9Context {
            my_call: ME.into(),
            my_grid: MYGRID.into(),
            dx_call: t.map(|t| t.call.clone()).unwrap_or_default(),
            dx_grid: t.map(|t| t.grid.clone()).unwrap_or_default(),
            rx_freq: t.map(|t| t.freq).unwrap_or(tx_freq),
            progress: match t.map(|t| t.step) {
                None => 0,
                Some(Step::Calling) => 1,
                Some(Step::Report) => 2,
                Some(Step::RogerReport) => 3,
                Some(Step::Rr73) => 4,
                Some(Step::SeventyThree) => 5,
            },
        };
        let depth = JT9Decoder::period_depth(3, e.running(), self.last_ms);
        let t0 = Instant::now();
        let dec = self.own.get_mut(&mode).unwrap();
        dec.set_ap(ME, &c.dx_call, t.map(|t| t.freq));
        let (raw, completed) = self.jt9.decode_period(dec, x, depth, &c);
        self.last_ms = t0.elapsed().as_millis() as i64;
        self.times.entry(mode).or_default().push(self.last_ms);
        if !completed {
            *self.fallbacks.entry(mode).or_default() += 1;
            println!("   !! jt9 failed or ran late at depth {depth}: own decoder used");
        }
        raw.iter()
            .map(|r| {
                let mut d = Decode::new(slot, mode, r.snr, r.dt, r.freq, r.text.clone(), 14_074_000);
                d.ap = r.ap;
                d
            })
            .collect()
    }
}

/// The DX: a WSJT-X operator. Decodes what it hears with jt9 (its own call and ours as context).
struct Dx {
    call: &'static str,
    grid: &'static str,
    freq: i32,
    dt: f64,
    snr: f64,
    parity: i64,
    caller: bool,
    /// What it sends in its next period.
    next: Option<String>,
    logged: bool,
    done: bool,
    heard_from_me: Vec<String>,
    cq_audio: Option<Vec<f32>>,
    /// Our last transmission with our call in full: a fresh jt9 resolves our hashed call (in a
    /// type 4 sign-off to a nonstandard call) only from a recording that carried it.
    my_call_audio: Option<Vec<f32>>,
}

impl Dx {
    fn new(call: &'static str, grid: &'static str, freq: i32, dt: f64, snr: f64, parity: i64, caller: bool) -> Dx {
        let mut d = Dx { call, grid, freq, dt, snr, parity, caller, next: None, logged: false, done: false, heard_from_me: vec![], cq_audio: None, my_call_audio: None };
        if !caller {
            d.next = Some(d.cq());
        }
        d
    }
    fn cq(&self) -> String {
        if self.grid.is_empty() { format!("CQ {}", self.call) } else { format!("CQ {} {}", self.call, self.grid) }
    }
    fn rpt(v: i32) -> String {
        format!("{:+03}", v.clamp(-30, 20))
    }
    /// Its message to us, as WSJT-X's genStdMsgs makes it. A nonstandard call of its own goes in
    /// full where there's no grid or report (type 4, our call hashed), hashed where there is.
    fn to_me(&self, payload: &str) -> String {
        let standard = FtxEncoder::is_standard_call(self.call);
        let m = if standard {
            format!("{ME} {} {payload}", self.call)
        } else if payload.is_empty() || ["RRR", "RR73", "73"].contains(&payload) {
            format!("<{ME}> {} {payload}", self.call)
        } else {
            format!("{ME} <{}> {payload}", self.call)
        };
        m.trim_end().to_string()
    }
    fn hear(&mut self, jt9: &JT9Decoder, x: &[f32], mode: FtxMode, earlier: Option<&[f32]>) {
        let c = JT9Context {
            my_call: self.call.into(),
            my_grid: self.grid.into(),
            dx_call: ME.into(),
            dx_grid: "DM79".into(),
            ..Default::default()
        };
        // The simulated peer runs offline. Allow time for cold FFT planning
        // and distinguish a process failure from a genuine missed signal.
        let start = Instant::now();
        let d = jt9
            .decode_with_history(x, mode, 3, &c, 20.0, earlier.or(self.cq_audio.as_deref()))
            .expect("simulated peer's jt9 failed or timed out");
        if start.elapsed().as_secs() >= 5 {
            println!("   {mode} offline peer took {:.1} s", start.elapsed().as_secs_f64());
        }
        for r in d {
            let t: Vec<String> = r.text.split(' ').filter(|s| !s.is_empty()).map(bare).collect();
            self.heard_from_me.push(r.text.clone());
            if t.first().map(String::as_str) == Some("CQ") && t.len() >= 2 && t[1] == ME && self.caller && self.next.is_none() && !self.done {
                // WSJT-X's Tx1: a nonstandard call goes without the grid.
                let grid = if FtxEncoder::is_standard_call(self.call) { self.grid } else { "" };
                self.next = Some(self.to_me(grid));
            }
            if !(t.len() >= 2 && t[0] == self.call && t[1] == ME) {
                continue;
            }
            let p = t.get(2).cloned().unwrap_or_default();
            if self.caller {
                if p.starts_with('-') || p.starts_with('+') {
                    self.next = Some(self.to_me(&format!("R{}", Self::rpt(r.snr))));
                } else if p == "RR73" || p == "RRR" {
                    self.next = Some(self.to_me("73"));
                    self.logged = true;
                    self.done = true;
                }
            } else if Locator::is_grid(&p) || t.len() == 2 {
                self.next = Some(self.to_me(&Self::rpt(r.snr))); // a call: report
            } else if p.starts_with("R-") || p.starts_with("R+") {
                self.next = Some(self.to_me("RR73"));
                self.logged = true;
            } else if p == "73" {
                self.done = true;
                self.next = Some(self.cq());
            }
        }
    }
    /// What it sends in slot `s` (None: nothing).
    fn send(&mut self, s: i64) -> Option<String> {
        if s & 1 != self.parity {
            return None;
        }
        let m = self.next.clone()?;
        if self.caller && self.done {
            self.next = None; // its 73 goes once
        }
        Some(m)
    }
}

/// Other stations on the band: QSOs at -20..+8 dB, away from the DX and our Tx. (Busy with each
/// other: no CQs, so the DX is the only station QSO Studio may answer.)
const OTHERS: [&str; 14] = [
    "K1BCD FN42", "W8XYZ EN52", "N0AB EM48", "VE3ABC FN03", "EA7TL IM87", "JA2XX PM84", "G3ABC IO91",
    "K5TR EM10", "W6OP CM87", "DL2BBB JO62", "KH6LC BL01", "PY2XX GG66", "ZL1AB RF72", "VK2DX QF56",
];

fn background(s: i64, avoid: &[i32]) -> Vec<Sig> {
    let mut out = vec![];
    let mut f = 300;
    for (i, o) in OTHERS.iter().enumerate() {
        f += uniform(120.0, 191.0) as i32;
        if avoid.iter().any(|a| (a - f).abs() < 120) {
            f += 150;
        }
        if f >= 2900 {
            break;
        }
        let p: Vec<&str> = o.split(' ').collect();
        let peer = OTHERS[(i + 3) % OTHERS.len()].split(' ').next().unwrap();
        let msgs = [
            format!("{peer} {} RR73", p[0]),
            format!("{peer} {} {}", p[0], p[1]),
            format!("{peer} {} -{:02}", p[0], i + 3),
            format!("{peer} {} R-{:02}", p[0], i + 5),
            format!("{peer} {} RR73", p[0]),
        ];
        let msg = msgs[((s as usize) + i) % 5].clone();
        out.push(Sig { msg, freq: f, dt: uniform(-0.3, 0.6), snr: uniform(-20.0, 8.0) });
    }
    out
}

struct Outcome {
    name: String,
    ok: bool,
    periods: usize,
    notes: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn scenario(rig: &mut Rig, name: &str, mode: FtxMode, op: OpMode, mut dx: Dx, snr_at_dx: f64, manual: bool, max_periods: i64) -> Outcome {
    println!("\n=== {name}");
    // Slot parity and the background messages depend on the starting time.
    let now0 = 1_700_000_000.0;
    rig.last_ms = 0;
    let mut e = QSOEngine::new(now0);
    e.settings.my_call = ME.into();
    e.settings.my_grid = MYGRID.into();
    e.settings.mode = op;
    e.settings.watchdog_minutes = 0;
    let tx_freq = 1500;
    let ctx = EngineContext::new("20m", 14_074_000, mode, tx_freq);
    if !manual {
        e.start(now0, false);
    }
    let slot0 = mode.slot(now0) + 2;
    let (mut logged, mut wrong_on_air, mut bg_sent, mut bg_decoded): (Option<QSORecord>, usize, usize, usize) = (None, 0, 0, 0);
    let mut periods = 0;
    for s in slot0..slot0 + max_periods {
        periods += 1;
        let now = mode.start_of_slot(s) + mode.decode_at();
        if let Some(p) = e.plan().filter(|p| p.slot == s).cloned() {
            let Some((_, normalized)) = FtxEncoder::tones(&p.message, mode) else {
                println!("   !! can't encode our {}", p.message);
                wrong_on_air += 1;
                break;
            };
            let x = synth(&[Sig { msg: p.message.clone(), freq: tx_freq, dt: 0.0, snr: snr_at_dx }], mode);
            let before = dx.heard_from_me.len();
            // Our call hashed (a type 4 sign-off to a nonstandard call): the DX's WSJT-X has
            // heard it in full before; a fresh jt9 hears that again first.
            let words = Calls::tokens(&normalized);
            let hashed_me = words.iter().any(|w| *w == format!("<{ME}>"));
            let earlier = if hashed_me { dx.my_call_audio.clone() } else { None };
            dx.hear(&rig.jt9, &x, mode, earlier.as_deref());
            if words.iter().any(|w| w == ME) {
                dx.my_call_audio = Some(x.clone());
            }
            let heard = &dx.heard_from_me[before..];
            let ok_air = heard.iter().any(|h| bare(h) == bare(&normalized));
            if !ok_air {
                wrong_on_air += 1;
            }
            println!(
                "   {:2} TX  {normalized:<24} DX decoded: {}{}",
                s % 100,
                if heard.is_empty() { "nothing".into() } else { heard.join(" | ") },
                if ok_air { "" } else { "  <-- MISMATCH" }
            );
            e.process(s, &[], false, &ctx, now);
            continue;
        }
        let dx_msg = dx.send(s);
        let bg = background(s, &[dx.freq, tx_freq]);
        let mut sigs: Vec<Sig> = bg.iter().map(|b| Sig { msg: b.msg.clone(), ..*b }).collect();
        if let Some(m) = &dx_msg {
            sigs.push(Sig { msg: m.clone(), freq: dx.freq, dt: dx.dt, snr: dx.snr });
        }
        let x = synth(&sigs, mode);
        // A fresh command-line jt9 has no callsign history. Replay the actual
        // compound station's CQ before its replies, so jt9 can look up the hash.
        if dx.call.contains('/') && dx_msg.as_deref().is_some_and(|msg| msg.starts_with("CQ ")) {
            dx.cq_audio = Some(x.clone());
        }
        let decodes = rig.app_decode(&x, mode, s, &e, tx_freq);
        let strong: Vec<&Sig> = bg.iter().filter(|b| b.snr >= -15.0).collect();
        bg_sent += strong.len();
        bg_decoded += strong.iter().filter(|b| decodes.iter().any(|d| (d.freq - b.freq).abs() <= 4)).count();
        let dx_dec = decodes.iter().find(|d| (d.freq - dx.freq).abs() <= 6);
        println!(
            "   {:2} RX  DX sent: {:<24} we decoded: {}   [{} decodes]",
            s % 100,
            dx_msg.as_deref().unwrap_or("-"),
            dx_dec.map_or("nothing".into(), |d| format!(
                "{} ({} dB, DT {:.1}{})",
                d.message,
                d.snr,
                d.dt,
                if d.ap > 0 { format!(", a{}", d.ap) } else { String::new() }
            )),
            decodes.len()
        );
        if manual && !e.running() {
            if let Some(d) = dx_dec.filter(|d| d.message.starts_with("CQ")) {
                let ev = e.call_manually(d, &ctx, now, None);
                println!("   double-click \"{}\" -> {ev:?}", d.message);
            }
            continue;
        }
        for v in e.process(s, &decodes, true, &ctx, now) {
            if let Event::Logged(r) = v {
                println!("   LOGGED {} sent {} rcvd {} grid {}", r.call, r.sent, r.rcvd, r.grid);
                logged = Some(r);
            }
        }
        if logged.is_some() && dx.logged && (dx.done || !e.running() || e.target().map(|t| t.call.as_str()) != Some(dx.call)) {
            break;
        }
    }
    let mut notes = vec![];
    notes.push(match &logged {
        Some(r) => format!("we logged {} {}/{}", r.call, r.sent, r.rcvd),
        None => "we did NOT log".into(),
    });
    notes.push(if dx.logged { "DX logged us" } else { "DX did NOT log us" }.into());
    if wrong_on_air > 0 {
        notes.push(format!("{wrong_on_air} Tx not decoded as sent"));
    }
    if manual {
        notes.push(if e.running() { "still running after QSO" } else { "stopped after QSO (one-shot)" }.into());
    }
    notes.push(format!("other stations ≥ -15 dB decoded {bg_decoded}/{bg_sent}"));
    let ok = logged.as_ref().map(|r| r.call.as_str()) == Some(dx.call)
        && dx.logged
        && wrong_on_air == 0
        && (!manual || !e.running() || e.target().is_none());
    Outcome { name: name.into(), ok, periods, notes }
}

#[test]
#[ignore = "minutes long; needs WSJT-X's jt9"]
fn over_the_air_loopback() {
    let Some(jt9) = JT9Decoder::new() else {
        println!("jt9 isn't installed: skipped");
        return;
    };
    let mut rig = Rig {
        jt9,
        own: HashMap::from([(FtxMode::Ft8, FtxDecoder::new(FtxMode::Ft8)), (FtxMode::Ft4, FtxDecoder::new(FtxMode::Ft4))]),
        times: HashMap::new(),
        fallbacks: HashMap::new(),
        last_ms: 0,
    };
    use FtxMode::{Ft4, Ft8};
    use OpMode::{Hunt, Run};
    let results = vec![
        scenario(&mut rig, "FT8 Hunt: answer a CQ (-12 dB, busy band)", Ft8, Hunt, Dx::new("W9XYZ", "EN52", 1840, 0.3, -12.0, 0, false), -10.0, false, 14),
        scenario(&mut rig, "FT8 Hunt: weak DX (-20 dB, needs AP)", Ft8, Hunt, Dx::new("JA1XX", "PM95", 900, -0.2, -20.0, 0, false), -16.0, false, 14),
        scenario(&mut rig, "FT8 Run: CQ, a station answers (-15 dB)", Ft8, Run, Dx::new("EA8TL", "IL18", 1320, 0.1, -15.0, 1, true), -12.0, false, 14),
        scenario(&mut rig, "FT8 manual: double-click a CQ while stopped", Ft8, Hunt, Dx::new("VE3QRP", "FN03", 2210, 0.0, -8.0, 0, false), -8.0, true, 14),
        scenario(&mut rig, "FT4 Hunt: W1AW/4 (compound call, slow clock DT +0.8)", Ft4, Hunt, Dx::new("W1AW/4", "", 1726, 0.8, 5.0, 0, false), -5.0, false, 18),
        scenario(&mut rig, "FT4 Hunt: weak DX (-14 dB)", Ft4, Hunt, Dx::new("G4ABC", "IO91", 1100, 0.1, -14.0, 1, false), -12.0, false, 18),
        scenario(&mut rig, "FT4 Run: CQ, a station answers (-10 dB)", Ft4, Run, Dx::new("DL1AAA", "JO62", 2050, 0.2, -10.0, 1, true), -10.0, false, 18),
    ];

    println!("\n================ SUMMARY");
    for r in &results {
        println!("{}  {}: {} periods; {}", if r.ok { "PASS" } else { "FAIL" }, r.name, r.periods, r.notes.join("; "));
    }
    for (m, t) in &rig.times {
        let mut v = t.clone();
        v.sort();
        let limit = (JT9Decoder::period_timeout(*m) * 1000.0) as i64;
        println!(
            "{} decode ms: median {}, worst {}, over limit {}/{}, jt9 fallbacks {}",
            m.name(),
            v[v.len() / 2],
            v.last().unwrap(),
            v.iter().filter(|&&x| x > limit).count(),
            v.len(),
            rig.fallbacks.get(m).copied().unwrap_or(0),
        );
    }
    let failed: Vec<&str> = results.iter().filter(|r| !r.ok).map(|r| r.name.as_str()).collect();
    assert!(failed.is_empty(), "failed: {failed:?}");
}
