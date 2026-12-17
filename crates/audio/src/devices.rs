//! Audio devices: listing inputs and outputs, and finding the one a saved setting names.
//!
//! Device names are the system's own (Core Audio's on macOS, which WSJT-X also stores, e.g. the
//! TI PCM2903's "USB Audio CODEC " with its trailing space). Settings travel between systems and
//! come from WSJT-X on each, so an unambiguous portable name can resolve to a local device.
//! A saved Windows endpoint label retains its full name, including any instance number:
//! - macOS: "USB Audio CODEC " (trailing space and all).
//! - Windows (WASAPI): "Microphone (USB Audio CODEC )", "Speakers (2- USB Audio CODEC )".
//! - Linux (ALSA): device names are PCM ids ("plughw:CARD=CODEC,DEV=0", "hw:CARD=CODEC,DEV=0",
//!   "sysdefault:CARD=CODEC", "default", "pulse", "pipewire"), each with ALSA's description
//!   ("USB Audio CODEC, USB Audio" / "Hardware device with all software conversions"), which is
//!   what a friendly name like "USB Audio CODEC" or a PulseAudio/PipeWire source name
//!   ("alsa_input.usb-Burr-Brown_from_TI_USB_Audio_CODEC-00.analog-stereo") is matched against.
//!
//! - Linux (sound server): PulseAudio's, or PipeWire's through pipewire-pulse, sinks and sources
//!   by their own names ("alsa_input.usb-C-Media_Electronics_Inc._USB_Audio_Device-00.mono-fallback"),
//!   listed after ALSA's. WSJT-X saves these names on most Linux desktops; opened through the server,
//!   they work while the server holds the card, which its ALSA PCMs then don't ("device busy").
//!
//! Listing devices never opens a stream.

use cpal::traits::{DeviceTrait, HostTrait};

/// One input or output, as listed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DeviceInfo {
    /// The name settings store and `start`/`open` take: on Linux the ALSA PCM id,
    /// elsewhere the system's device name.
    pub name: String,
    /// A human-readable label for pickers (the same as `name` on macOS and Windows).
    pub label: String,
    /// Other names the device answers to when matching (descriptions, the card's name).
    #[serde(skip)]
    pub aliases: Vec<String>,
    /// The system's default device in this direction.
    pub is_default: bool,
}

impl DeviceInfo {
    pub fn new(name: &str) -> DeviceInfo {
        DeviceInfo { name: name.to_string(), label: name.to_string(), aliases: vec![], is_default: false }
    }
}

pub enum AudioDevices {}

#[derive(Debug)]
pub(crate) struct AmbiguousDevice;

/// Lower case, `_` as a space, runs of white space as one, trimmed: "USB Audio CODEC " and
/// "usb_audio_codec" both become "usb audio codec".
pub fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split(|c: char| c.is_whitespace() || c == '_').filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.extend(word.chars().flat_map(|c| c.to_lowercase()));
    }
    out
}

/// Windows' "Microphone (2- USB Audio CODEC )": the part in brackets without the "2- " that
/// Windows adds to a second device of the same name.
pub fn windows_inner_name(s: &str) -> Option<String> {
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    if close <= open + 1 {
        return None;
    }
    let inner = s[open + 1..close].trim();
    let digits = inner.chars().take_while(|c| c.is_ascii_digit()).count();
    let inner = if digits > 0 && inner[digits..].starts_with("- ") { &inner[digits + 2..] } else { inner };
    let inner = inner.trim();
    (!inner.is_empty()).then(|| inner.to_string())
}

/// "plughw:CARD=CODEC,DEV=0" -> ("plughw", Some("CODEC")).
pub fn alsa_pcm_parts(name: &str) -> (Option<&str>, Option<&str>) {
    let Some(colon) = name.find(':') else { return (None, None) };
    let prefix = &name[..colon];
    if prefix.is_empty() || !prefix.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return (None, None);
    }
    let card = name[colon + 1..].split(',').find_map(|kv| kv.strip_prefix("CARD="));
    (Some(prefix), card)
}

/// Names too general to identify a device by an alias or a partial match.
fn generic(n: &str) -> bool {
    n.len() < 4
        || matches!(
            n,
            "default" | "sysdefault" | "pulse" | "pipewire" | "jack" | "null" | "usb audio" | "speakers"
                | "microphone" | "line in" | "line out" | "headphones" | "headset" | "headset earphone"
                | "headset microphone" | "digital" | "digital audio" | "stereo mix" | "audio"
        )
}

/// `hay` contains `needle` starting and ending at word boundaries.
fn contains_word(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(i) = hay[from..].find(needle) {
        let s = from + i;
        let e = s + needle.len();
        let before = !matches!(hay[..s].chars().next_back(), Some(c) if c.is_alphanumeric());
        let after = !matches!(hay[e..].chars().next(), Some(c) if c.is_alphanumeric());
        if before && after {
            return true;
        }
        from = s + needle.chars().next().map_or(1, |c| c.len_utf8());
    }
    false
}

/// How well `dev` matches the saved name `wanted` (0: not at all). Tiers of 100: exact name,
/// the same name give or take case and spaces, a description that is the name, the name inside
/// the device's name or a description, the device's name inside the saved one.
pub fn match_score(wanted: &str, dev: &DeviceInfo) -> u32 {
    if wanted.is_empty() {
        return 0;
    }
    if dev.name == wanted {
        return 1000;
    }
    let w = normalize(wanted);
    if w.is_empty() {
        return 0;
    }
    let n = normalize(&dev.name);
    if n == w {
        return 900;
    }
    let mut names: Vec<String> = vec![];
    if let Some(inner) = windows_inner_name(&dev.name) {
        names.push(normalize(&inner));
    }
    for a in &dev.aliases {
        names.push(normalize(a));
        // ALSA's "USB Audio CODEC, USB Audio": the card's own name is the first part.
        if let Some((card, _)) = a.split_once(", ") {
            names.push(normalize(card));
        }
    }
    names.retain(|a| !a.is_empty());
    if names.contains(&w) {
        return 800;
    }
    // The saved name is a Windows-style one ("Microphone (USB Audio CODEC )"): its inner name.
    if let Some(inner) = windows_inner_name(wanted).map(|s| normalize(&s)) {
        if inner == n || names.contains(&inner) {
            return 700;
        }
    }
    if !generic(&w) && (contains_word(&n, &w) || names.iter().any(|a| contains_word(a, &w))) {
        return 600;
    }
    if (!generic(&n) && contains_word(&w, &n)) || names.iter().any(|a| !generic(a) && contains_word(&w, a)) {
        return 400;
    }
    0
}

/// Among equally good matches on Linux, which ALSA PCM to prefer: plughw converts any rate and
/// format, sysdefault is the card's own default, hw is the bare device, dsnoop/dmix share it.
fn alsa_preference(name: &str) -> i32 {
    match alsa_pcm_parts(name).0 {
        Some("plughw") => 5,
        Some("sysdefault") => 4,
        Some("hw") => 3,
        Some("dsnoop") | Some("dmix") => 2,
        Some("front") => 1,
        _ => 0,
    }
}

/// Is `b` the same physical device as `a` (another ALSA PCM on the same card)?
fn same_alsa_card(a: &str, b: &str) -> bool {
    match (alsa_pcm_parts(a).1, alsa_pcm_parts(b).1) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Preserve the endpoint portion of a Windows label, including any instance number.
fn windows_endpoint(name: &str) -> Option<&str> {
    let (label, endpoint) = name.trim().split_once('(')?;
    let endpoint = endpoint.strip_suffix(')')?.trim();
    (!label.trim().is_empty() && !endpoint.is_empty()).then_some(endpoint)
}

fn endpoint_is_numbered(endpoint: &str) -> bool {
    let suffix = endpoint.trim_start_matches(|c: char| c.is_ascii_digit());
    suffix.len() < endpoint.len() && suffix.starts_with("- ")
}

impl AudioDevices {
    /// Indexes of `devices` that match `wanted`, best first. An empty `wanted` means the default
    /// device (or the first, if none is marked default). Reject a tie between different devices.
    /// Multiple best matches are allowed for ALSA PCMs on the same card.
    pub fn rank(wanted: &str, devices: &[DeviceInfo]) -> Vec<usize> {
        Self::rank_for_host(wanted, devices, false).unwrap_or_default()
    }

    fn rank_for_host(
        wanted: &str, devices: &[DeviceInfo], wasapi: bool,
    ) -> Result<Vec<usize>, AmbiguousDevice> {
        if wanted.is_empty() {
            let d = devices.iter().position(|d| d.is_default).or(if devices.is_empty() { None } else { Some(0) });
            return Ok(d.into_iter().collect());
        }
        let endpoint = windows_endpoint(wanted);
        let portable_name = endpoint.unwrap_or(wanted);
        let require_full_name = generic(&normalize(portable_name))
            || endpoint.is_some_and(|e| wasapi || endpoint_is_numbered(e));
        let mut scored: Vec<(u32, i32, usize, usize)> = devices
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                let score = match_score(wanted, d);
                // A saved endpoint label identifies an instance. Never fall back to a
                // different endpoint on Windows or discard its instance number on another host.
                let full_name_only = require_full_name
                    || (endpoint.is_some() && windows_endpoint(&d.name).is_some());
                let acceptable = if full_name_only {
                    score >= 900
                        && wanted.split_whitespace().map(str::to_lowercase)
                            .eq(d.name.split_whitespace().map(str::to_lowercase))
                } else {
                    score > 0
                };
                acceptable.then(|| (score, alsa_preference(&d.name), d.name.len(), i))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)).then(a.3.cmp(&b.3)));
        let Some(&(top, _, _, first)) = scored.first() else { return Ok(vec![]) };
        let first_name = &devices[first].name;
        let mut matches = vec![first];
        for &(_, _, _, candidate) in scored.iter().skip(1).take_while(|entry| entry.0 == top) {
            if !same_alsa_card(first_name, &devices[candidate].name) {
                return Err(AmbiguousDevice);
            }
            matches.push(candidate);
        }
        Ok(matches)
    }

    /// The best match for `wanted`, if any.
    pub fn best_match(wanted: &str, devices: &[DeviceInfo]) -> Option<usize> {
        Self::rank(wanted, devices).first().copied()
    }

    /// Whether two saved names likely mean the same device (for "is the system's sound output
    /// the radio?" checks), allowing for the naming differences between systems.
    pub fn same_device(a: &str, b: &str) -> bool {
        if a.is_empty() || b.is_empty() {
            return false;
        }
        let da = DeviceInfo::new(a);
        let db = DeviceInfo::new(b);
        match_score(a, &db) >= 700 || match_score(b, &da) >= 700
    }

    /// Input device names.
    pub fn inputs() -> Vec<String> {
        Self::input_devices().into_iter().map(|d| d.name).collect()
    }

    /// Output device names.
    pub fn outputs() -> Vec<String> {
        Self::output_devices().into_iter().map(|d| d.name).collect()
    }

    pub fn input_devices() -> Vec<DeviceInfo> {
        enumerate(true).into_iter().map(|(_, i)| i).collect()
    }

    pub fn output_devices() -> Vec<DeviceInfo> {
        enumerate(false).into_iter().map(|(_, i)| i).collect()
    }

    /// Keep each handle paired with the identity we checked, even if the default changes.
    pub fn output_endpoints() -> Vec<(cpal::Device, DeviceInfo)> {
        enumerate(false)
    }

    /// Conservative check for notification audio. Include portable radio settings, Windows
    /// endpoint aliases and different ALSA PCMs referring to the same physical card.
    pub fn could_be_radio(output: &DeviceInfo, radio: &str) -> bool {
        if radio.trim().is_empty() {
            return output.is_default;
        }
        let radio_name = normalize(radio);
        let overlaps = |name: &str| {
            let n = normalize(name);
            !n.is_empty() && (n.contains(&radio_name) || radio_name.contains(&n))
        };
        same_alsa_card(&output.name, radio)
            || match_score(radio, output) > 0
            || overlaps(&output.name)
            || output.aliases.iter().any(|a| overlaps(a))
    }

    /// The name of the system's default output (where system sounds play).
    pub fn default_output_name() -> Option<String> {
        let host = system_host();
        let d = host.default_output_device()?;
        Some(info_for(&host, &d, true).name)
    }

    /// The name of the system's default input.
    pub fn default_input_name() -> Option<String> {
        let host = system_host();
        let d = host.default_input_device()?;
        Some(info_for(&host, &d, true).name)
    }

    /// The computer's own speakers or headphones, when its default output is the radio
    /// (`radio_out`, as saved): somewhere an alarm can sound without going on the air. Never a
    /// virtual device (a recorder, a meeting app) or anything that might be the radio.
    pub fn own_speakers(radio_out: &str) -> Option<(cpal::Device, String)> {
        // Speakers first (heard across the shack), then headphones (the AirPods may be off).
        let own = ["macbook", "imac", "built-in", "speaker", "realtek", "analog", "hda intel", "display audio", "headphone"];
        let rank = |i: &DeviceInfo| {
            let n = format!("{} {}", i.label, i.aliases.join(" ")).to_lowercase();
            if n.contains("codec") || n.contains("usb") {
                return None; // may be a radio
            }
            if n.contains("airpods") {
                return Some(own.len()); // only if there's nothing else
            }
            own.iter().position(|w| n.contains(w))
        };
        let mut found: Vec<(usize, cpal::Device, DeviceInfo)> = enumerate(false)
            .into_iter()
            .filter(|(_, i)| !i.is_default && !Self::could_be_radio(i, radio_out))
            .filter_map(|(d, i)| rank(&i).map(|r| (r, d, i)))
            .collect();
        found.sort_by_key(|f| f.0);
        found.into_iter().next().map(|(_, d, i)| (d, i.name))
    }

    /// The cpal device for `wanted`, with its listing, best first (see `rank`).
    pub(crate) fn find(wanted: &str, input: bool) -> Result<Vec<(cpal::Device, DeviceInfo)>, AmbiguousDevice> {
        let mut all = enumerate(input);
        let infos: Vec<DeviceInfo> = all.iter().map(|(_, i)| i.clone()).collect();
        let wasapi = system_host().id().name().eq_ignore_ascii_case("wasapi");
        let order = Self::rank_for_host(wanted, &infos, wasapi)?;
        let mut slots: Vec<Option<(cpal::Device, DeviceInfo)>> = all.drain(..).map(Some).collect();
        Ok(order.into_iter().filter_map(|i| slots[i].take()).collect())
    }
}

/// What to say when `name` can't be opened because something else has it. On Linux that's
/// usually the sound server (PipeWire or PulseAudio), which keeps a card's ALSA PCMs busy:
/// the same card's sound-server entry ("alsa_input.usb-…", "alsa_output.usb-…") works.
pub fn busy_message(name: &str, input: bool) -> String {
    let (dir, entry) = if input { ("input", "alsa_input") } else { ("output", "alsa_output") };
    if alsa_pcm_parts(name).1.is_some() {
        format!(
            "Audio {dir} {name} is in use, usually by the sound system (PipeWire or PulseAudio): \
             choose the same card's {entry}.… entry in Settings › Audio"
        )
    } else {
        format!("Audio {dir} {name} is in use by another program")
    }
}

/// The system's own audio API: Core Audio, WASAPI, or on Linux ALSA. Not `cpal::default_host`,
/// which on Linux picks the sound server when one runs (so ALSA's devices, which settings may
/// name, would no longer be listed); the sound server is listed after it instead.
pub(crate) fn system_host() -> cpal::Host {
    #[cfg(target_os = "linux")]
    if let Ok(alsa) = cpal::host_from_id(cpal::HostId::Alsa) {
        return alsa;
    }
    cpal::default_host()
}

fn is_alsa(host: &cpal::Host) -> bool {
    host.id().name().eq_ignore_ascii_case("alsa")
}

/// The Linux sound server's host (PulseAudio, or PipeWire's pipewire-pulse), when one is running.
#[cfg(target_os = "linux")]
fn sound_server() -> Option<cpal::Host> {
    // Checked first: only looks for the server's socket, where connecting can take up to 2 s.
    if !cpal::available_hosts().contains(&cpal::HostId::PulseAudio) {
        return None;
    }
    cpal::host_from_id(cpal::HostId::PulseAudio).ok()
}

#[cfg(target_os = "linux")]
fn is_sound_server(host: &cpal::Host) -> bool {
    host.id() == cpal::HostId::PulseAudio
}

#[cfg(not(target_os = "linux"))]
fn is_sound_server(_host: &cpal::Host) -> bool {
    false
}

/// ALSA PCMs that are never a radio's audio (or need settings of their own).
fn alsa_listed(pcm: &str, input: bool) -> bool {
    let prefix = alsa_pcm_parts(pcm).0.unwrap_or(pcm);
    let never = ["null", "surround21", "surround40", "surround41", "surround50", "surround51", "surround71",
        "iec958", "hdmi", "usbstream", "upmix", "vdownmix", "samplerate", "speexrate", "lavrate", "speex", "lavcrate"];
    if never.contains(&prefix) {
        return false;
    }
    if input && prefix == "dmix" {
        return false;
    }
    if !input && prefix == "dsnoop" {
        return false;
    }
    true
}

fn info_for(host: &cpal::Host, dev: &cpal::Device, is_default: bool) -> DeviceInfo {
    let Ok(desc) = dev.description() else {
        return DeviceInfo { is_default, ..DeviceInfo::new("") };
    };
    let shown = desc.name().to_string();
    if is_sound_server(host) {
        // Named as the server names it (and WSJT-X saves it); its description is the label.
        let Ok(id) = dev.id() else {
            return DeviceInfo { is_default, ..DeviceInfo::new("") };
        };
        let name = id.id().to_string();
        let label = if shown.is_empty() || shown == name { name.clone() } else { format!("{shown}: {name}") };
        let aliases = if shown.is_empty() || shown == name { vec![] } else { vec![shown] };
        return DeviceInfo { name, label, aliases, is_default };
    }
    let extended: Vec<String> = desc.extended().map(|s| s.to_string()).collect();
    if is_alsa(host) {
        let pcm = desc.driver().map(|s| s.to_string()).unwrap_or_else(|| shown.clone());
        let mut label = shown.clone();
        if let Some(purpose) = extended.get(1) {
            label = format!("{label} ({purpose})");
        }
        if pcm != shown {
            label = format!("{label}: {pcm}");
        }
        let mut aliases = vec![shown];
        aliases.extend(extended);
        aliases.dedup();
        DeviceInfo { name: pcm, label, aliases, is_default }
    } else {
        let mut aliases = extended;
        aliases.retain(|a| *a != shown);
        DeviceInfo { label: shown.clone(), name: shown, aliases, is_default }
    }
}

/// Lists the default host's inputs or outputs, with their cpal devices, then on Linux the sound
/// server's. Never opens a stream. The default host comes first, so with nothing saved its
/// default device is the one chosen, as before.
fn enumerate(input: bool) -> Vec<(cpal::Device, DeviceInfo)> {
    #[allow(unused_mut)]
    let mut all = enumerate_on_host(&system_host(), input);
    #[cfg(target_os = "linux")]
    if let Some(server) = sound_server() {
        all.extend(enumerate_on_host(&server, input));
    }
    all
}

fn enumerate_on_host(host: &cpal::Host, input: bool) -> Vec<(cpal::Device, DeviceInfo)> {
    let default_id = if input { host.default_input_device() } else { host.default_output_device() }
        .and_then(|d| d.id().ok());
    let devices: Vec<cpal::Device> = if input {
        host.input_devices().map(|d| d.collect()).unwrap_or_default()
    } else {
        host.output_devices().map(|d| d.collect()).unwrap_or_default()
    };
    let alsa = is_alsa(host);
    let mut out: Vec<(cpal::Device, DeviceInfo)> = vec![];
    for d in devices {
        let is_default = default_id.is_some() && d.id().ok() == default_id;
        let info = info_for(host, &d, is_default);
        if info.name.is_empty() || (alsa && !alsa_listed(&info.name, input)) {
            continue;
        }
        out.push((d, info));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, aliases: &[&str]) -> DeviceInfo {
        DeviceInfo { aliases: aliases.iter().map(|s| s.to_string()).collect(), ..DeviceInfo::new(name) }
    }

    fn mac() -> Vec<DeviceInfo> {
        vec![dev("MacBook Pro Microphone", &[]), dev("USB Audio CODEC ", &[]), dev("BlackHole 2ch", &[])]
    }

    fn windows() -> Vec<DeviceInfo> {
        vec![
            dev("Microphone (Realtek(R) Audio)", &[]),
            dev("Microphone (2- USB Audio CODEC )", &[]),
            dev("Microphone (USB Audio CODEC )", &[]),
            dev("Line In (Realtek(R) Audio)", &[]),
        ]
    }

    fn linux() -> Vec<DeviceInfo> {
        vec![
            dev("default", &["Default ALSA Output (currently PulseAudio Sound Server)"]),
            dev("pipewire", &["PipeWire Sound Server"]),
            dev("sysdefault:CARD=PCH", &["HDA Intel PCH, ALC293 Analog", "Default Audio Device"]),
            dev("hw:CARD=CODEC,DEV=0", &["USB Audio CODEC, USB Audio", "Direct hardware device without any conversions"]),
            dev("plughw:CARD=CODEC,DEV=0", &["USB Audio CODEC, USB Audio", "Hardware device with all software conversions"]),
            dev("sysdefault:CARD=CODEC", &["USB Audio CODEC, USB Audio", "Default Audio Device"]),
            dev("dsnoop:CARD=CODEC,DEV=0", &["USB Audio CODEC, USB Audio", "Direct sample snooping device"]),
        ]
    }

    fn best<'a>(wanted: &str, d: &'a [DeviceInfo]) -> Option<&'a str> {
        AudioDevices::best_match(wanted, d).map(|i| d[i].name.as_str())
    }

    #[test]
    fn mac_names() {
        let d = mac();
        assert_eq!(best("USB Audio CODEC ", &d), Some("USB Audio CODEC "));
        // WSJT-X's trailing space missing (the app's own default), or different case.
        assert_eq!(best("USB Audio CODEC", &d), Some("USB Audio CODEC "));
        assert_eq!(best("usb audio codec", &d), Some("USB Audio CODEC "));
        // A Windows setting on the Mac.
        assert_eq!(best("Microphone (USB Audio CODEC )", &d), Some("USB Audio CODEC "));
        assert_eq!(best("IC-7300", &d), None);
        assert_eq!(best("", &d), Some("MacBook Pro Microphone"));
    }

    #[test]
    fn windows_names() {
        let d = windows();
        assert_eq!(best("Microphone (2- USB Audio CODEC )", &d), Some("Microphone (2- USB Audio CODEC )"));
        assert_eq!(best("Microphone (USB Audio CODEC )", &d), Some("Microphone (USB Audio CODEC )"));
        // A portable name can resolve a single codec, but cannot choose between two.
        assert_eq!(best("USB Audio CODEC ", &d), None);
        assert_eq!(best("USB Audio CODEC", &d[..2]), Some("Microphone (2- USB Audio CODEC )"));
        assert_eq!(best("Realtek", &d), None);
        let outs = vec![dev("Speakers (Realtek(R) Audio)", &[]), dev("Speakers (USB Audio CODEC )", &[])];
        assert_eq!(best("USB Audio CODEC ", &outs), Some("Speakers (USB Audio CODEC )"));
        assert_eq!(windows_inner_name("Speakers (2- USB Audio CODEC )").as_deref(), Some("USB Audio CODEC"));
        assert_eq!(windows_inner_name("Microphone (Realtek(R) Audio)").as_deref(), Some("Realtek(R) Audio"));
    }

    #[test]
    fn missing_windows_endpoint_does_not_open_another_device() {
        for label in ["Microphone", "Speakers"] {
            let unnumbered = format!("{label} (USB Audio CODEC )");
            let numbered = format!("{label} (2- USB Audio CODEC )");
            let other = format!("{label} (3- USB Audio CODEC )");
            let d = [
                dev(&unnumbered, &["USB Audio CODEC"]),
                dev(&numbered, &["USB Audio CODEC"]),
                dev(&other, &["USB Audio CODEC"]),
            ];
            assert_eq!(best(&numbered, &d), Some(numbered.as_str()));
            assert_eq!(best(&numbered.to_lowercase(), &d), Some(numbered.as_str()));
            for (wanted, available) in [
                (&numbered, &d[..1]), (&numbered, &d[2..]), (&unnumbered, &d[1..]),
            ] {
                assert!(AudioDevices::rank_for_host(wanted, available, true).unwrap().is_empty());
                assert_eq!(best(wanted, available), None);
            }

            let different = [dev(&numbered.replace("USB Audio", "USB_Audio"), &[])];
            assert_eq!(best(&numbered, &different), None);
            let bare = [dev("USB Audio CODEC", &[])];
            assert_eq!(best(&numbered, &bare), None);
            assert!(AudioDevices::rank_for_host(&unnumbered, &bare, true).unwrap().is_empty());
            assert_eq!(best(&unnumbered, &bare), Some("USB Audio CODEC"));
        }
    }

    #[test]
    fn duplicate_device_names_are_ambiguous() {
        for name in ["Microphone (USB Audio CODEC )", "Speakers (USB Audio CODEC )"] {
            let d = [dev(name, &[]), DeviceInfo { is_default: true, ..dev(name, &[]) }];
            assert!(AudioDevices::rank_for_host(name, &d, true).is_err());
            assert_eq!(best(name, &d), None);
            assert_eq!(AudioDevices::best_match("", &d), Some(1));
        }
        let d = [dev("USB Audio CODEC", &[]), dev("Usb Audio Codec", &[])];
        assert_eq!(best("usb audio codec", &d), None);
        assert_eq!(best("USB Audio CODEC", &d), Some("USB Audio CODEC"));
    }

    #[test]
    fn a_busy_card_points_to_its_sound_server_entry() {
        let m = busy_message("plughw:CARD=Device,DEV=0", true);
        assert!(m.contains("plughw:CARD=Device,DEV=0") && m.contains("alsa_input"), "{m}");
        assert!(busy_message("hw:CARD=Device,DEV=0", false).contains("alsa_output"));
        // Not an ALSA card (another system, or the sound server's own entry): no such advice.
        assert_eq!(busy_message("USB Audio CODEC ", true), "Audio input USB Audio CODEC  is in use by another program");
    }

    #[test]
    fn a_sound_server_name_beats_the_alsa_pcm_it_resembles() {
        // WSJT-X on a PipeWire or PulseAudio desktop saves the server's name for the card: with
        // the server's entries listed after ALSA's, that exact entry is chosen over the card's
        // plughw (which the server may be holding).
        let mut d = linux();
        let server = "alsa_input.usb-Burr-Brown_from_TI_USB_Audio_CODEC-00.analog-stereo";
        d.push(dev(server, &["USB Audio CODEC Analog Stereo"]));
        assert_eq!(best(server, &d), Some(server));
        // Anything else still finds what it did: ALSA's names, a friendly name, the default.
        assert_eq!(best("plughw:CARD=CODEC,DEV=0", &d), Some("plughw:CARD=CODEC,DEV=0"));
        assert_eq!(best("USB Audio CODEC", &d), Some("plughw:CARD=CODEC,DEV=0"));
        assert_eq!(best("USB Audio CODEC ", &d), Some("plughw:CARD=CODEC,DEV=0"));
    }

    #[test]
    fn linux_names() {
        let d = linux();
        // A friendly name: plughw first, then the card's other PCMs, never another card.
        let r = AudioDevices::rank("USB Audio CODEC", &d);
        let names: Vec<&str> = r.iter().map(|&i| d[i].name.as_str()).collect();
        assert_eq!(names[0], "plughw:CARD=CODEC,DEV=0");
        assert!(names.iter().all(|n| n.contains("CARD=CODEC")), "{names:?}");
        assert_eq!(names.len(), 4);
        let mut two_cards = d.clone();
        two_cards.push(dev("hw:CARD=CODEC2,DEV=0", &["USB Audio CODEC, USB Audio"]));
        assert_eq!(best("USB Audio CODEC", &two_cards), None);
        // WSJT-X (Qt, ALSA) stores the PCM id: exact.
        assert_eq!(best("hw:CARD=CODEC,DEV=0", &d), Some("hw:CARD=CODEC,DEV=0"));
        // A PulseAudio/PipeWire source name.
        assert_eq!(
            best("alsa_input.usb-Burr-Brown_from_TI_USB_Audio_CODEC-00.analog-stereo", &d),
            Some("plughw:CARD=CODEC,DEV=0")
        );
        // The Mac's name with its trailing space.
        assert_eq!(best("USB Audio CODEC ", &d), Some("plughw:CARD=CODEC,DEV=0"));
        assert_eq!(best("pipewire", &d), Some("pipewire"));
        assert_eq!(best("Default", &d), Some("default"));
        assert_eq!(best("IC-705", &d), None);
        assert_eq!(alsa_pcm_parts("plughw:CARD=CODEC,DEV=0"), (Some("plughw"), Some("CODEC")));
        assert_eq!(alsa_pcm_parts("USB Audio CODEC"), (None, None));
        assert!(alsa_listed("dsnoop:CARD=CODEC,DEV=0", true));
        assert!(!alsa_listed("dsnoop:CARD=CODEC,DEV=0", false));
        assert!(!alsa_listed("surround51:CARD=PCH,DEV=0", false));
    }

    #[test]
    fn generic_names_require_the_full_device_name() {
        let d = [
            dev("Microphone (USB Audio CODEC )", &["Microphone"]),
            dev("Speakers (USB Audio)", &["Speakers"]),
            dev("USB Audio", &[]),
        ];
        assert_eq!(best("Microphone", &d), None);
        assert_eq!(best("USB", &d), None);
        assert_eq!(best("Speakers", &d), None);
        assert_eq!(best("USB Audio", &d[..2]), None);
        assert_eq!(best("USB Audio", &d), Some("USB Audio"));
    }

    #[test]
    fn same_device() {
        assert!(AudioDevices::same_device("USB Audio CODEC ", "USB Audio CODEC"));
        assert!(AudioDevices::same_device("Speakers (USB Audio CODEC )", "USB Audio CODEC "));
        assert!(!AudioDevices::same_device("MacBook Pro Speakers", "USB Audio CODEC "));
        assert!(!AudioDevices::same_device("", "USB Audio CODEC"));
    }

    #[test]
    fn normalizing() {
        assert_eq!(normalize("  USB_Audio   CODEC "), "usb audio codec");
        assert!(contains_word("microphone (usb audio codec )", "usb audio codec"));
        assert!(!contains_word("usb audio codecx", "usb audio codec"));
    }
}
