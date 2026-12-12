//! Station sounds. Always check the actual playback endpoint against the radio, including
//! after a hotplug or a change in the system default. Never substitute a different chime output.

use cpal::traits::{DeviceTrait, StreamTrait};
use qso_audio::{AudioDevices, DeviceInfo};
use std::time::Duration;

#[cfg(target_os = "macos")]
const MAC_NAMES: &[&str] = &[
    "Basso", "Blow", "Bottle", "Frog", "Funk", "Glass", "Hero", "Morse", "Ping", "Pop", "Purr", "Sosumi", "Submarine", "Tink",
];
const CHIMES: &[&str] = &["Chime", "Ding", "Bell", "Blip", "Fanfare", "Pop"];

// afplay only supports the system output. A pinned device uses the cross-platform synthesizer.
pub fn names(_output: &str) -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    if _output.is_empty() {
        return MAC_NAMES;
    }
    CHIMES
}

pub fn default_name(output: &str) -> &'static str {
    if cfg!(target_os = "macos") && output.is_empty() { "Hero" } else { "Chime" }
}

pub fn country_alert(output: &str) -> &'static str {
    if cfg!(target_os = "macos") && output.is_empty() { "Glass" } else { "Bell" }
}

/// Empty means follow the system default. Never use fuzzy matching to *select* an endpoint.
pub fn resolve(outputs: &[DeviceInfo], wanted: &str, radio: &str) -> Result<usize, &'static str> {
    let mut matches = outputs.iter().enumerate().filter(|(_, d)| {
        if wanted.is_empty() { d.is_default } else { d.name == wanted }
    });
    let Some((index, dev)) = matches.next() else {
        return Err("Sound output unavailable. Choose another device.");
    };
    if matches.next().is_some() {
        return Err("Several outputs share this name. Rename one or choose another device.");
    }
    // An empty radio selection also follows the default (or the first output if none is marked).
    let implicit_radio = radio.is_empty() && AudioDevices::best_match(radio, outputs) == Some(index);
    if implicit_radio || AudioDevices::could_be_radio(dev, radio) {
        return Err("Sounds muted because this output is the radio. Choose speakers or headphones.");
    }
    Ok(index)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn run(mut command: std::process::Command, timeout: Duration) -> Option<Vec<u8>> {
    let mut child = command.stdout(std::process::Stdio::piped()).spawn().ok()?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Some(child.wait_with_output().ok()?.stdout),
            Ok(Some(_)) => return None,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_default_sink_is(radio_out: &str) -> bool {
    let mut command = std::process::Command::new("pactl");
    command.arg("get-default-sink");
    let Some(sink) = run(command, Duration::from_millis(500)) else { return true };
    let sink = String::from_utf8_lossy(&sink).trim().to_lowercase();
    if sink.is_empty() || radio_out.is_empty() {
        return true;
    }
    let squash = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
    let sink_sq = squash(&sink);
    // The card id from a PCM name ("plughw:CARD=CODEC,DEV=0" -> "codec"), and the device's name.
    let card = radio_out.split("CARD=").nth(1).map(|r| r.split([',', ':']).next().unwrap_or("")).unwrap_or("");
    let card = squash(card);
    let whole = squash(radio_out);
    (card.len() >= 3 && sink_sq.contains(&card)) || (whole.len() >= 6 && sink_sq.contains(&whole))
}

/// Ordinary notifications stay silent on failure. The alarm can retry on the system
/// default and then on the computer's own speakers, subject to the same radio checks.
fn route_sound(
    alarm: bool, output: &str, try_output: impl Fn(&str) -> Result<String, String>,
    speakers: impl FnOnce() -> Option<Result<String, String>>,
) -> Result<String, String> {
    let result = try_output(output);
    if !alarm || result.is_ok() {
        return result;
    }
    if !output.is_empty() {
        if let Ok(target) = try_output("") {
            return Ok(target);
        }
    }
    speakers().unwrap_or(result)
}

/// Run off the station lock.
pub fn play(name: &str, output: &str, radio: &str) -> Result<String, String> {
    let (devices, infos): (Vec<_>, Vec<_>) = AudioDevices::output_endpoints().into_iter().unzip();
    let try_output = |wanted: &str| -> Result<String, String> {
        let i = resolve(&infos, wanted, radio)?;
        let target = &infos[i].name;
        #[cfg(target_os = "linux")]
        if matches!(target.as_str(), "default" | "pulse" | "pipewire" | "sysdefault") && linux_default_sink_is(radio) {
            return Err("Can't verify that the system output is separate from the radio.".into());
        }
        #[cfg(target_os = "macos")]
        if wanted.is_empty() && MAC_NAMES.contains(&name) {
            if AudioDevices::default_output_name().as_ref() != Some(target) {
                return Err("The default audio device changed.".into());
            }
            let mut command = std::process::Command::new("/usr/bin/afplay");
            command.arg(format!("/System/Library/Sounds/{name}.aiff"));
            run(command, Duration::from_secs(5)).ok_or("Couldn't play the system sound")?;
            return Ok(target.clone());
        }
        play_on(&devices[i], name).map_err(|err| format!("Couldn't play sound on {target} ({err})"))?;
        Ok(target.clone())
    };
    route_sound(name == "Alarm", output, try_output, || {
        if radio.is_empty() && !infos.iter().any(|d| d.is_default) {
            return None;
        }
        let (dev, target) = AudioDevices::own_speakers(radio)?;
        Some(play_on(&dev, name).map(|()| target))
    })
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

fn play_on(dev: &cpal::Device, name: &str) -> Result<(), String> {
    let cfg = dev.default_output_config().map_err(|e| e.to_string())?;
    let sr = cfg.sample_rate() as f32;
    let ch = cfg.channels() as usize;
    if sr == 0.0 || ch == 0 {
        return Err("invalid device format".into());
    }
    let samples = synth(name, sr);
    let seconds = samples.len() as f32 / sr;
    let mut i = 0usize;
    let (errors, error) = std::sync::mpsc::sync_channel(1);
    macro_rules! stream {
        ($t:ty) => {
            dev.build_output_stream(
                cfg.config(),
                move |out: &mut [$t], _| {
                    for frame in out.chunks_mut(ch) {
                        let v = samples.get(i).copied().unwrap_or(0.0);
                        i += 1;
                        frame.fill(<$t as cpal::FromSample<f32>>::from_sample_(v));
                    }
                },
                move |e| { let _ = errors.try_send(e); },
                None,
            )
        };
    }
    let stream = match cfg.sample_format() {
        cpal::SampleFormat::F32 => stream!(f32),
        cpal::SampleFormat::F64 => stream!(f64),
        cpal::SampleFormat::I16 => stream!(i16),
        cpal::SampleFormat::I24 => stream!(cpal::I24),
        cpal::SampleFormat::I32 => stream!(i32),
        cpal::SampleFormat::U16 => stream!(u16),
        _ => return Err("unsupported device format".into()),
    }.map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    if let Ok(e) = error.recv_timeout(Duration::from_secs_f32(seconds + 0.2)) {
        return Err(e.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_alarm_retries_on_other_safe_outputs() {
        let play = |target: &str| match target {
            "Headset" => Ok("Headset".to_string()),
            "" => Ok("System".to_string()),
            _ => Err("Disconnected".to_string()),
        };
        let speakers = || Some(Ok("Built-in".to_string()));
        assert_eq!(route_sound(false, "Headset", play, speakers).unwrap(), "Headset");
        assert_eq!(route_sound(false, "Gone", play, speakers).unwrap_err(), "Disconnected");
        assert_eq!(route_sound(true, "Headset", play, speakers).unwrap(), "Headset");
        assert_eq!(route_sound(true, "Gone", play, speakers).unwrap(), "System");
        assert_eq!(route_sound(true, "", |_| Err("Radio".into()), speakers).unwrap(), "Built-in");
        assert!(route_sound(true, "Gone", |_| Err("Radio".into()), || None).is_err());
    }

    #[test]
    fn radio_as_default_blocks_chimes_but_allows_a_pinned_headset() {
        let radio = "Speakers (FX-4CR)";
        let mut outputs = [DeviceInfo::new(radio), DeviceInfo::new("Headset")];
        outputs[0].is_default = true;
        assert!(resolve(&outputs, "", radio).is_err());
        assert!(resolve(&outputs, radio, radio).is_err());
        assert!(resolve(&outputs, "", "").is_err());
        assert_eq!(resolve(&outputs, "Headset", radio), Ok(1));
        assert!(resolve(&outputs, "Headset", "Headset").is_err());
        outputs[0].is_default = false;
        outputs[1].is_default = true;
        assert_eq!(resolve(&outputs, "", radio), Ok(1));
        assert!(resolve(&outputs, radio, radio).is_err());
    }

    #[test]
    fn never_guess_a_disconnected_or_ambiguous_device() {
        let mut speaker = DeviceInfo::new("Speakers (PC)");
        speaker.is_default = true;
        let outputs = [speaker.clone(), speaker];
        assert!(resolve(&outputs, "Speakers (PC)", "Radio").is_err());
        assert!(resolve(&outputs, "PC", "Radio").is_err());
        assert!(resolve(&outputs, "Headset", "Radio").is_err());
        assert!(resolve(&[], "", "Radio").is_err());
    }

    #[test]
    fn block_other_names_for_the_radio() {
        for (name, radio) in [
            ("Speakers (2- USB Audio CODEC )", "USB Audio CODEC"),
            ("Speakers (FX-4CR)", "fx-4cr"),
            ("hw:CARD=CODEC,DEV=0", "plughw:CARD=CODEC,DEV=0"),
        ] {
            assert!(resolve(&[DeviceInfo::new(name)], name, radio).is_err());
        }
    }

    #[test]
    fn synth_lengths() {
        for n in ["Chime", "Ding", "Bell", "Blip", "Fanfare", "Pop", "Alarm"] {
            let s = super::synth(n, 48_000.0);
            assert!(s.len() > 1000 && s.iter().all(|x| x.abs() <= 0.9), "{n}");
        }
    }
}
