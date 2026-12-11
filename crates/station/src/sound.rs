//! The logged-QSO sound and the new-country alert. macOS plays its own alert sounds
//! (/System/Library/Sounds); Windows and Linux play short synthesized chimes. Always on the
//! computer's default output, and never when that output is the radio (the sound would go out on
//! the air).

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

#[cfg(target_os = "macos")]
pub const NAMES: &[&str] = &[
    "Basso", "Blow", "Bottle", "Frog", "Funk", "Glass", "Hero", "Morse", "Ping", "Pop", "Purr", "Sosumi", "Submarine", "Tink",
];
#[cfg(target_os = "macos")]
pub const DEFAULT: &str = "Hero";
#[cfg(target_os = "macos")]
pub const ALERT: &str = "Glass";

#[cfg(not(target_os = "macos"))]
pub const NAMES: &[&str] = &["Chime", "Ding", "Bell", "Blip", "Fanfare", "Pop"];
#[cfg(not(target_os = "macos"))]
pub const DEFAULT: &str = "Chime";
#[cfg(not(target_os = "macos"))]
pub const ALERT: &str = "Bell";

/// The computer's default sound output, by name.
pub fn default_output_name() -> Option<String> {
    qso_audio::AudioDevices::default_output_name()
}

/// Is `name` (the radio's output, as saved in Settings) where system sounds would play? When
/// that can't be told, yes: a chime on the air is worse than a missing one.
pub fn is_default_output(name: &str) -> bool {
    let Some(def) = default_output_name() else { return true };
    if name.trim().is_empty() {
        return false;
    }
    if qso_audio::AudioDevices::same_device(&def, name) {
        return true;
    }
    // Compared loosely too: a saved "USB Audio CODEC" matches Windows' "Speakers (USB Audio CODEC)".
    let (a, b) = (def.trim().to_lowercase(), name.trim().to_lowercase());
    if a == b || a.contains(&b) || b.contains(&a) {
        return true;
    }
    #[cfg(target_os = "linux")]
    if matches!(a.as_str(), "default" | "pulse" | "pipewire" | "sysdefault") {
        // ALSA's "default" goes through PulseAudio / PipeWire to a sink this name doesn't reveal.
        return linux_default_sink_is(name);
    }
    false
}

/// Linux: whether the sound server's default sink is the radio's card. Unknown (no pactl): yes.
#[cfg(target_os = "linux")]
fn linux_default_sink_is(radio_out: &str) -> bool {
    let Some(sink) = std::process::Command::new("pactl")
        .arg("get-default-sink")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_lowercase())
        .filter(|s| !s.is_empty())
    else {
        return true;
    };
    let squash = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
    let sink_sq = squash(&sink);
    // The card id from a PCM name ("plughw:CARD=CODEC,DEV=0" -> "codec"), and the device's name.
    let card = radio_out.split("CARD=").nth(1).map(|r| r.split([',', ':']).next().unwrap_or("")).unwrap_or("");
    let card = squash(card);
    let whole = squash(radio_out);
    (card.len() >= 3 && sink_sq.contains(&card)) || (whole.len() >= 6 && sink_sq.contains(&whole))
}

/// Plays `name` on the default output, unless that's `radio_out`. Returns false if not played
/// because the default output is the radio.
pub fn play(name: &str, radio_out: &str) -> bool {
    if is_default_output(radio_out) {
        return false;
    }
    let name = if NAMES.contains(&name) { name.to_string() } else { DEFAULT.to_string() };
    std::thread::spawn(move || play_now(&name));
    true
}

#[cfg(target_os = "macos")]
fn play_now(name: &str) {
    let path = format!("/System/Library/Sounds/{name}.aiff");
    let _ = std::process::Command::new("/usr/bin/afplay").arg(path).status();
}

#[cfg(not(target_os = "macos"))]
fn play_now(name: &str) {
    let _ = synth_play(name);
}

/// A short chime: a few decaying partials (sample rate `sr`).
pub fn synth(name: &str, sr: f32) -> Vec<f32> {
    // (start s, frequency Hz, length s, level)
    let notes: &[(f32, f32, f32, f32)] = match name {
        "Ding" => &[(0.0, 1318.5, 0.6, 0.5)],
        "Bell" => &[(0.0, 880.0, 0.9, 0.45), (0.0, 1760.0, 0.6, 0.2), (0.0, 2637.0, 0.4, 0.1)],
        "Blip" => &[(0.0, 1046.5, 0.12, 0.5), (0.13, 1568.0, 0.15, 0.5)],
        "Fanfare" => &[(0.0, 523.3, 0.18, 0.4), (0.15, 659.3, 0.18, 0.4), (0.3, 784.0, 0.18, 0.4), (0.45, 1046.5, 0.5, 0.45)],
        "Pop" => &[(0.0, 600.0, 0.08, 0.6)],
        // The high-SWR alarm: three falling two-tone beeps.
        "Alarm" => &[
            (0.0, 1318.5, 0.16, 0.5), (0.18, 988.0, 0.16, 0.5),
            (0.5, 1318.5, 0.16, 0.5), (0.68, 988.0, 0.16, 0.5),
            (1.0, 1318.5, 0.16, 0.5), (1.18, 988.0, 0.3, 0.5),
        ],
        _ => &[(0.0, 784.0, 0.5, 0.4), (0.12, 1175.0, 0.7, 0.35)], // Chime
    };
    let total = notes.iter().map(|n| n.0 + n.2).fold(0.0, f32::max) + 0.05;
    let mut out = vec![0f32; (total * sr) as usize];
    for &(start, f, len, level) in notes {
        let s0 = (start * sr) as usize;
        let n = (len * sr) as usize;
        for i in 0..n {
            let t = i as f32 / sr;
            let attack = (t / 0.005).min(1.0);
            let decay = (-t * 6.0 / len).exp();
            if let Some(o) = out.get_mut(s0 + i) {
                *o += level * attack * decay * (2.0 * std::f32::consts::PI * f * t).sin();
            }
        }
    }
    for o in out.iter_mut() {
        *o = o.clamp(-0.9, 0.9);
    }
    out
}

/// Sounds the high-SWR alarm where it can't go on the air: the system's default output, or the
/// computer's own speakers when that's the radio. Returns where, or None if nowhere was safe.
pub fn alarm(radio_out: &str) -> Option<String> {
    let (dev, name) = alarm_output(radio_out)?;
    std::thread::spawn(move || play_on(dev, "Alarm"));
    Some(name)
}

/// Where `alarm` would sound.
pub fn alarm_output(radio_out: &str) -> Option<(cpal::Device, String)> {
    if is_default_output(radio_out) {
        qso_audio::AudioDevices::own_speakers(radio_out)
    } else {
        let dev = cpal::default_host().default_output_device()?;
        Some((dev, default_output_name().unwrap_or_else(|| "the computer's sound output".into())))
    }
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn synth_play(name: &str) -> Option<()> {
    play_on(cpal::default_host().default_output_device()?, name)
}

fn play_on(dev: cpal::Device, name: &str) -> Option<()> {
    let cfg = dev.default_output_config().ok()?;
    let sr = cfg.sample_rate() as f32;
    let ch = cfg.channels() as usize;
    let samples = synth(name, sr);
    let seconds = samples.len() as f32 / sr;
    let mut i = 0usize;
    let stream = dev
        .build_output_stream(
            cfg.config(),
            move |out: &mut [f32], _| {
                for frame in out.chunks_mut(ch) {
                    let v = samples.get(i).copied().unwrap_or(0.0);
                    i += 1;
                    frame.iter_mut().for_each(|s| *s = v);
                }
            },
            |_| {},
            None,
        )
        .ok()?;
    stream.play().ok()?;
    std::thread::sleep(std::time::Duration::from_secs_f32(seconds + 0.2));
    Some(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn synth_lengths() {
        for n in ["Chime", "Ding", "Bell", "Blip", "Fanfare", "Pop", "Alarm"] {
            let s = super::synth(n, 48_000.0);
            assert!(s.len() > 1000 && s.iter().all(|x| x.abs() <= 0.9), "{n}");
        }
    }
}
