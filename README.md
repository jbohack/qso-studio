# QSO Studio

An FT8 and FT4 app for Windows, macOS and Linux. It decodes, works stations automatically or by
hand, keys the radio over CAT, logs, and uploads to LoTW. It does the work of WSJT-X, an
auto-sequencer and GridTracker in one window, and the same pages work on a phone or tablet.

![Dashboard](docs/dashboard.png)

## Features

- **One-screen Dashboard**: the map, the contact in progress, the waterfall and spectrum, and
  every CQ heard, ranked and ready to call.
- **Live map**:
  - who's on the air, who's calling you, and today's contacts;
  - lines between other stations working each other (the QSOs checkbox turns them off);
  - stations placed by grid, remembered from everything in your ALL.TXT history, or by country
    for small countries when the grid has never been heard.
- **Automatic or Manual**: let it run (Auto, Hunt or Run), or pick each station yourself.
- **WSJT-X's own decoder**: `jt9` (bundled on macOS, or WSJT-X's), plus a second decoder of its
  own that fills in hashed calls and catches the odd weak signal `jt9` misses.
- **State and region** next to each station's country (Maryland, Ontario, Bavaria…), from its
  grid. Grids that cross a border show both ("Maryland / Pennsylvania").
- **Smart sequencing**:
  - new countries first;
  - no duplicate contacts on the same day;
  - moves on from stations that are busy or not answering;
  - answers stations calling you first.
- **CAT control** for the radios WSJT-X supports, with PTT that is timed precisely and several
  layers of protection against getting stuck transmitting. See [Radios](#radios).
- **High-SWR stop**: if the radio reads an SWR over the limit (3.0 by default, in Settings › Radio)
  twice in a row while transmitting, QSO Studio stops transmitting and operating, shows an alert on
  every open page and sounds an alarm: on the computer's own speakers when its sound output is the
  radio, and on a phone showing the page.
- **Logging and LoTW**: ADIF log, an optional sound for each logged contact, and each contact
  is uploaded through TQSL as soon as it's logged.
- **Phone and tablet** access is optional. Enable it on a trusted network to operate the station
  from a small screen or add it to the Home Screen.
- **Standalone**: WSJT-X doesn't need to be running. If it is, QSO Studio listens alongside it.

## Requirements

- **Windows** 10 or 11 (x86-64), with the WebView2 runtime (already part of Windows 11)
- **macOS** 11 or later (Apple silicon or Intel)
- **Linux** x86-64 or ARM64, with `libwebkit2gtk-4.1`, `libgtk-3` and `libasound2`
- A radio with CAT (see [Radios](#radios))
- WSJT-X installed, for its `jt9` decoder (optional: without it, QSO Studio uses its own decoder)
- ARRL TQSL, for LoTW uploads (optional)

To build: Rust ([rustup.rs](https://rustup.rs)) and a C compiler (Xcode Command Line Tools on
macOS, `build-essential` on Linux, MSVC Build Tools on Windows).

## Install

**macOS:**

```sh
./build.sh
```

This builds and signs `~/Applications/QSO Studio.app` (bundling WSJT-X's `jt9` if it's
installed), then opens it if it was running. If QSO Studio is operating, the build waits until you
press Stop before replacing it (`FORCE_INSTALL=1` skips the wait).

**Windows and Linux:**

```sh
cargo build --release -p qso-studio
packaging/package.sh                    # a .zip (Windows) or .tar.gz (Linux) in dist/
```

- **Windows** users can run the per-user setup EXE or extract the portable ZIP and launch
  `QSO Studio.exe`. For packaging, use Git Bash with 7-Zip on PATH. To build both the ZIP and
  installer, set `QSO_STUDIO_ISCC` to the path of Inno Setup 6's `ISCC.exe` before running
  `packaging/package.sh`. Packaging replaces `dist/`.
  On a Yaesu with two ports, CAT is the CP210x **Enhanced** COM port. If multiple audio devices
  match, give the intended endpoints distinct names in Windows and select them in Settings › Audio.
  See [Windows setup notes](packaging/windows/README.txt).
- **Linux:** run `./install.sh` from the unpacked folder for a menu entry and icon (`--remove`
  takes it out). Add yourself to the `dialout` group for the serial port. See
  `packaging/linux/INSTALL.txt`.

On first launch it imports your call, grid, radio (model, port, speed, PTT), audio devices and Tx
settings from WSJT-X. Check them in **Settings**.

## Radios

**Settings › Radio › Radio type** says which commands the radio speaks:

| Radio type | Radios |
|---|---|
| **Find out** (the default) | asks the radio: Yaesu and Kenwood by their ID, then Icom |
| **Yaesu** | FT-991/991A, FT-891, FT-710, FTdx10, FTdx101, FT-450, FT-950, FTdx1200/3000/5000 |
| **Kenwood, Elecraft, FlexRadio** | TS-480, TS-590S/SG, TS-890, TS-990, TS-2000; K3, K4, KX2, KX3; Flex (SmartSDR CAT); SDRs posing as a TS-2000 |
| **Icom (CI-V)** | IC-7300, IC-705, IC-7610, IC-9700, IC-905, IC-7100, IC-7851, IC-7600, IC-7410, IC-9100, IC-7200, IC-7000, IC-718, IC-746/756…, and the Xiegu G7250. The CI-V address is found by asking, or set it (the G7250's is in its system menu). |
| **Yaesu FT-817, FT-818, FT-857, FT-897** | set the radio's DIG MODE to USER-U |
| **Another radio (Hamlib)** | every radio in WSJT-X's list, more than 300: Xiegu, Ten-Tec, Alinco, AOR, older Yaesu, Kenwood and Icom models, FLRig, SDR consoles… Needs Hamlib: WSJT-X includes it (`rigctld-wsjtx`), or install Hamlib. |
| **Hamlib rigctld already running** | a radio behind a rigctld you run yourself, here or on another computer |

The first five are spoken directly. **Another radio** runs Hamlib's `rigctld`, the radio library
WSJT-X itself uses, for the chosen model; QSO Studio starts and stops it, and stops it if QSO Studio
is killed.

**PTT** is by CAT (the default), RTS or DTR (on the CAT port or a port of its own, as an interface
cable needs), or VOX (the radio keys itself on the audio). The radio is put in its data mode
(DATA-USB, USB-D, DATA A, DIGU, PKTUSB…) on every band change.

What each type reads besides the dial:

| | power setting | Po / ALC / SWR while transmitting | antenna tuner | transmitting by itself |
|---|---|---|---|---|
| Yaesu | yes | yes | yes | yes |
| Kenwood | yes | — | TS models | yes |
| Icom | yes | yes | yes | yes |
| FT-817 family | — | Po | — | yes |
| Hamlib | where Hamlib has it | where Hamlib has it | start only | where Hamlib has it |

> **FT-991/991A:** set menu **062 DATA MODE** to **OTHERS**. With PSK, the radio reads 1 kHz
> high in DATA-USB: transmissions land 1 kHz below where you think, and the top of the band isn't
> received.

## Operating

### Automatic

Pick a strategy and press **Start** (⌘↩):

| Strategy | What it does |
|---|---|
| **Hunt** | Answers CQs, best first |
| **Run** | Calls CQ and works whoever answers |
| **Auto** | Hunts when there's something worth answering; calls CQ when the band is quiet |

### Manual

Nothing is transmitted until you choose to:

- **Call** next to a CQ, **Answer** next to a station calling you, or double-click any decode.
  That works one contact, then stops. Too late in a period for the next one, the first message goes
  out in the one after (same parity), and nothing is given up until it has.
- **Call CQ** calls until someone answers, works them, then stops.

Switching to Manual while the automation is running lets the current contact finish first.

### How stations are chosen

- **Priority**:
  1. stations calling you;
  2. new countries;
  3. countries new on this band;
  4. new grids;
  5. then the strongest signal.
- **Skipped**: stations already worked on this band today (UTC), contest CQs, and CQs directed
  somewhere you're not (`CQ DX` from your own country, `CQ JA` and so on). DX means another
  country, here and for DX only.
- **DX only** (the button on the Dashboard, Band Activity and Call Roster): Hunt and Auto answer
  only CQs from other countries than yours, CQs go out as `CQ DX` (unless Settings › Directed CQ
  has a word of its own), and the lists and maps show only DX. A station calling you is still
  shown and answered, whatever its country.
- **Gives up** after 2 unanswered calls (configurable), or 4 repeats once a contact is under way,
  then leaves that station alone for 10 minutes.
  - Based on WSJT-X history: a third call was answered 4–7% of the time, a fourth almost never.
  - If they keep repeating their report after a give-up, the same contact resumes (grid, start
    time and report kept) for one more round of 4; after that they're left alone for 5 minutes.
- **Moves on** as soon as the station it's calling is heard working someone else. The exceptions:
  - new countries are kept through their pileup (up to 8 periods);
  - so are stations you picked yourself;
  - once such a station is free again (calling CQ), it gets at least one more call; and periods
    spent waiting through its pileup don't count against the contact once it answers.
- **Late answers are still taken.** Giving up only stops the calling: if the station answers a
  period or two later, the contact goes ahead.
- **Logged** when RR73 is sent (Run), or when RR73, RRR or 73 is received (Hunt). A station that
  repeats its R-report within 3 minutes (it missed your RR73) gets RR73 again, never a second log
  entry. A log entry without a grid takes the one the station sent earlier, if heard.
- **False decodes ignored.** A decode that needed the decoder's guess at your call ("a2" and up),
  from a station not heard on its own in the last 30 minutes, isn't treated as a call to you: those
  are usually noise (impossible calls and grids).

### Keyboard shortcuts

⌘ on macOS, Ctrl on Windows and Linux:

| Keys | Action |
|---|---|
| ⌘↩ | Start / Stop (Manual: Call CQ) |
| ⇧⌘M | Switch Automatic / Manual |
| ⌘. | Halt Tx, immediately |
| ⇧⌘K | Skip the current contact |
| ⇧⌘F | Move Tx to a clear frequency |
| ⇧⌘P | Privacy mode (hides your call and grid) |

### Pages

| Page | |
|---|---|
| **Dashboard** | Controls, map (Auto Zoom follows the station you're working), current contact and activity, waterfall (highlights where to look: your Tx while sending, the station you're working while listening for their reply), CQs Now (the latest period only, each with the time heard and its DT), and the clock check: the median DT of the latest period, orange past ±0.5 s and red past ±1 s |
| **Band Activity** | Full decode lists (as in WSJT-X), Rx frequency, Tune |
| **Call Roster** | Everyone heard recently, with new country, band and grid flags, distance and LoTW status |
| **Map** | Stations on the air and the grids you've worked |
| **Propagation** | Band conditions |
| **PSK Reporter** | Who hears you, from [PSK Reporter](https://pskreporter.info): stations heard by in the last 15 minutes (the headline), receivers, countries, farthest, median SNR, a map coloured by SNR, receivers by band and continent, and "both ways": for stations that report you and that you decode, how well they hear you against how well you hear them. Asked every 5 minutes (PSK Reporter's limit) while you've transmitted in the last hour or the page is open; only your call sign is sent. Reports lag 5–10 minutes |
| **Log** | Your log |
| **Statistics** | Contact counts and other figures |
| **Activity** | What the app did, and why |
| **Settings** | Station, radio, audio, operating, LoTW, web page |

CQs Now, Band Activity and the Call Roster share a call sign filter: type any part of a call (K1ABC, VK, /P) to show only matching stations, including ones being called. It isn't saved, so it can't hide stations after a restart. On the phone page the filter is per device.

### Phone and tablet

New installations listen only on this computer. Existing installations keep their saved sharing
preference. To share, open **Settings › Web page** on the station computer, enable local network
access and confirm. Open the displayed address on the phone or tablet, then use Share › Add to
Home Screen. On a headless computer you can reach the local page through an SSH tunnel such as
`ssh -L 8075:127.0.0.1:8075 user@station`, then open `http://127.0.0.1:8075/`.

- **Only share on a trusted network.** Anyone who can reach the service can view the log and
  operate the station, including starting transmissions, without a password. Disable sharing to
  return to local access. The desktop window keeps working.
- **Phone and tablet** controls include Start, Stop, Halt Tx, Tune, mode, band, frequency, calling
  stations and operating settings. The phone stacks pages with tabs along the bottom. Tablets
  use a sidebar.
- **On the station computer**, use the local page for station identity, connection, radio and
  audio devices, SWR limit, LoTW, file access, privacy, support reports and network sharing.
- The maps load tiles from Esri. Everything else comes from the computer running QSO Studio.

## Radio and safety

- **Connecting only reads the radio.** Nothing is transmitted until you press Start or Call.
  Operating never starts by itself.
- QSO Studio attempts to release PTT on Halt Tx, quit, log off, shutdown, sleep (on Linux,
  on wake), a handled crash or a watchdog timeout. Forced termination, power loss and failed
  connections can prevent release. See the [Windows shutdown audit](docs/windows-shutdown-audit.md)
  for the tested paths and remaining hardware checks.
- **Antenna tuner:** when the radio's tuner tunes (started from QSO Studio, from the radio's
  TUNE button, or on its own), the Dashboard and the web page show it, with the SWR as it tunes
  and the result after. The web page also shows live SWR during Tune, for tuning by hand away
  from the radio. Nothing is keyed over it: a transmission due meanwhile is skipped.
  Starting the tuner from the phone shows "Tuner starting" at once. The radio is checked every
  0.25 s while it tunes, so even a quick retune from the tuner's memory is caught. If the radio
  hasn't started tuning after 5 s, the page says so. The result (SWR green to 1.5, orange to 2,
  red above) stays up for 2 minutes.
- **The computer stays awake** while QSO Studio is open (the display can still turn off), and on
  macOS starting QSO Studio wakes it fully. Sleep suspends USB, which stops the radio's audio.
  Closing a laptop's lid still sleeps it (on a Mac, unless it's on power with an external display).
- **Audio watchdog:** if the radio's audio stops (the radio power-cycled, USB reset, the computer
  woke from sleep), QSO Studio reopens it every 10 s until it's back, and says so in Activity.
- **Radio reconnect:** if the radio stops answering on CAT (turned off, USB reset), operating stops
  and QSO Studio connects again every 10 s until it's back. Press Start to carry on. Moving the
  radio to another band by hand while operating also stops, so a QSO isn't logged on the wrong band.
- **Tx watchdog:** stops after 20 minutes of transmitting with no answers. Time spent only
  listening doesn't count.
- **Tx and Rx frequencies, as in WSJT-X:**
  - **Split operation (Fake It)**, on by default (Settings › Operating). While transmitting, the
    dial moves in 500 Hz steps so the Tx audio is always 1500–2000 Hz, and moves back for
    receiving. This uses the same formula as WSJT-X. The audio stays where the radio's passband is
    flat, its harmonics fall outside it, and power doesn't depend on where Tx sits on the waterfall.
  - **Rx follows the station you're working**, including when it moves. Your Tx stays on your own
    spot, as with WSJT-X's Hold Tx Freq.
  - **Waterfall:** click sets Rx, Shift-click sets Tx, and Command- (or Control-) click sets both.
    On the phone page, Tap: Rx / Tx chooses.
  - **Fox/Hound DXpeditions:** a station sending several answers in one message
    ("A RR73; B <FOX> -05") is treated as WSJT-X's Hound mode treats a Fox. It's called above
    1000 Hz, even with the automatic move off. Calling continues while the Fox works others, for up
    to 5 minutes (WSJT-X's Hound watchdog). The R+report goes out on the frequency the Fox called
    you on (300 Hz off it if that brings no RR73), and its RR73 logs the QSO with no 73. SuperFox
    signals can't be decoded; use WSJT-X for those.
  - **Split safety:** every dial move is read back. The dial goes back 0.1 s after unkeying, since
    the FT-991 can miss a change sent right after TX0. If the radio doesn't follow a move, that
    transmission is stopped rather than sent off frequency, and split stays off until the radio
    reconnects. QSO Studio attempts to restore the receive dial on exit and can retry
    on reconnect if it saved the recovery information before an interruption.
- **Moving off busy Tx frequencies (QSO Studio's own; WSJT-X has no automatic move):** before a CQ or
  a call to a station, in Manual and Automatic, a busy Tx frequency moves to the nearest clear gap.
  Busy means a signal in the same half of the cycle you're about to transmit in (signals in the
  other half can't collide with yours, such as stations answering your CQ on your own frequency),
  or the frequency of the station you're calling, where its other callers pile up.
  It never moves once a contact is under way, and Activity says why it moved and for which call.
  - With split, the move stays within 500–2900 Hz.
  - Without split, it stays within 1000 Hz to Settings › Highest Tx audio, since lower audio puts
    harmonics in the passband.
  - Either way, it stays below the top of the radio's receive passband, measured from the
    waterfall's noise floor. A spot can't be checked for signals the radio filters out.
- **Power by audio frequency:** some radios cut high audio in DATA mode (an FT-991A with DATA MODE
  set to OTHERS loses most of its power above about 2 kHz). QSO Studio compares each
  transmission's power meter with the best this session and says in Activity when higher Tx audio
  comes out much weaker. The fix is the radio's DATA filter: WIDTH 3000 Hz, DATA HCUT FREQ OFF.
- **PTT is timed as in WSJT-X.** The radio is keyed before the signal, which starts 0.5 s into the
  period. A strict timer thread keeps PTT within about 1 ms, and the display can't delay it (on
  macOS, App Nap is turned off for QSO Studio; on Windows, the timer resolution is 1 ms).
- **Sharing with WSJT-X:** while WSJT-X has the radio, QSO Studio leaves CAT alone, listens on the
  shared audio input, and follows WSJT-X's band and mode.

## Decoding

At the end of each period (13.9 s into FT8, 6.6 s into FT4), the audio is decoded two ways at once.

- **WSJT-X's `jt9`** runs with the same a-priori context WSJT-X gives it:
  - your call and grid;
  - the station you're working;
  - your Rx frequency;
  - how far the contact has progressed.

  Decode time varies with band activity, hardware and depth. QSO Studio waits up to 1.1 s
  for the `jt9` process on FT8 and 0.75 s on FT4. If it fails or runs late, QSO Studio uses
  its own decoder for that period. While operating, the deepest setting backs off to depth 2
  when the previous decode took more than 600 ms. On Windows, live decoding uses fast
  FFT planning to reduce the time needed to start with an empty cache.
- **QSO Studio's own decoder** (`Sources/FTX`, C) is [ft8_lib](https://github.com/kgoba/ft8_lib)
  extended to work the way WSJT-X does:
  - coherent demodulation over 1, 2 and 3 symbols (1, 2 and 4 for FT4);
  - a-priori decoding;
  - multi-pass signal subtraction;
  - WSJT-X-style SNR.

  It finds about 85% of what WSJT-X does on live band recordings, with no false decodes. It also
  remembers calls between periods, which fills in the hashed calls `jt9` shows as `<...>`.

Every decode and transmission is also written to `ALL.TXT` in WSJT-X's format, for comparison.

`jt9` is found next to QSO Studio (macOS bundles it), in WSJT-X's install, or where
`QSO_STUDIO_JT9` points.

## LoTW

Each contact is signed and uploaded with TQSL as soon as it's logged. If TQSL or the internet is
unavailable, uploads are queued, survive restarts, and are retried every 5 minutes. Pick the TQSL
station location in **Settings › LoTW**, where Upload Whole Log sends everything (TQSL skips what's
already there).

## State and region names

Names come from [OpenStreetMap](https://www.openstreetmap.org)'s Nominatim, looked up once per
grid square and kept in `regions.json`. Only the grid square's coordinates are sent.

## Running without a window

- `qso-studio --headless` runs only the web page, for a radio computer with no screen.
- `--browser` opens the page in the default browser instead of a window.
- `--port N` sets the port (default 8075). Use `--port 0` to let the system pick a free port.

A second launch can open an existing QSO Studio session on the same port and in the same mode
(live or simulated). If another service owns the port, choose another port or close that service.

## Files

QSO Studio keeps everything in one folder (`QSO_STUDIO_DATA` sets another):

- **Windows:** `%APPDATA%\QSO Studio`
- **macOS:** `~/Library/Application Support/QSO Studio`
- **Linux:** `~/.local/share/qso-studio`


| File | |
|---|---|
| `settings.json` | Settings |
| `qsostudio_log.adi` | Your log. Seeded once from WSJT-X's log; optionally also written to `wsjtx_log.adi` |
| `ALL.TXT` | Every decode and transmission |
| `lotw_queue.json` | Contacts waiting to upload |
| `regions.json` | States and regions already looked up, by grid |
| `qsostudio_log.pending.json` | Pending local ADIF writes. Keep this file during recovery. |
| `qsostudio_log.lock` | Coordinates log updates across instances |
| `diagnostics-v1.json` | Up to 128 recent diagnostic events |

If a log write fails, QSO Studio retries after 15 seconds and checks pending writes on startup.
If the warning says contacts are only in memory, keep the app open and restore write access.
If settings are unreadable, QSO Studio leaves the original file intact and starts with temporary
settings. Back up and repair the file or move it aside before restarting.

For troubleshooting, open **Activity › Copy support report** on the station computer. Review
the JSON before sharing it. The report uses diagnostic event categories and excludes contact
details, device names and file paths.

## Development

```sh
cargo test --workspace --release           # all tests (under a minute)
cargo clippy --workspace --release -- -D warnings
cargo test --release -p qso-ftx --test ota_loopback -- --ignored --nocapture
                                           # over-the-air loopback (needs jt9)
```

- **Engine and sequencing tests** (`crates/ftx/tests`) run the sequencer through each scenario:
  - full contacts in each mode;
  - give-ups and busy stations;
  - new-country priority;
  - Manual and one-shot behaviour.
- **Over-the-air loopback** (`crates/ftx/tests/ota_loopback.rs`) tests calling and decoding end
  to end with no radio:
  1. it synthesizes a busy band, with noise and a DX station at a set SNR and clock offset;
  2. the app's two decoders run in parallel with the same depth adjustment used on the air.
     The summary reports elapsed time and how often the built-in decoder took over.
  3. At the DX end, `jt9` decodes each transmission. For compound calls, it first hears the
     earlier CQ recording so it can resolve a hashed callsign. Only the current reply counts.
- **Dry run** uses a simulated radio and silent audio. It skips physical devices, WSJT-X
  imports and LoTW uploads. By default it keeps its data under `simulation/` in the data folder.
  Explicit `QSO_STUDIO_DATA`, `QSOSTUDIO_SIM_LOG` and `QSOSTUDIO_SIM_ALL` paths are honored,
  so choose separate test paths. `QSOSTUDIO_SIM_OUT` no longer opens a physical output.

  ```sh
  QSOSTUDIO_SIMULATE=1 QSO_STUDIO_DATA=/tmp/qso-dry QSOSTUDIO_SIM_LOG=/tmp/qso-dry/dry.adi \
    target/release/qso-studio --port 8076
  ```

  With its own `QSO_STUDIO_DATA` and port it runs alongside the installed app.
- **Web page:** `Resources/web` (plain HTML, CSS and JavaScript; no build step; built into the
  app). With `QSOSTUDIO_WEB_DIR=$PWD/Resources/web`, the app serves the files from there, so a
  page reload picks up edits. The data comes from `/api/<name>` (`crates/station/src/api.rs`).
- **Windows CI** runs the release tests, Clippy, a headless build and a C decoder recording
  check on branch pushes and pull requests.
- **Releases** run through `.github/workflows/build.yml` on version tags. The workflow tests
  and packages Windows (ZIP and installer), macOS and Linux (x86-64 and ARM64), then publishes
  a GitHub Release. To release, set `version` in Cargo.toml, commit, then
  `git tag v<version> && git push origin v<version>` (a tag that doesn't match the version stops
  before anything builds).

### Layout

```
crates/
  common/    shared types: modes, bands, calls, grids, paths
  ftx/       FT8/FT4 decoding and encoding (wraps Sources/FTX), jt9, the QSO sequencer
  radio/     CAT (Yaesu, Kenwood, Icom, FT-817, Hamlib's rigctld), PTT, serial ports, unkey-on-crash
  audio/     radio audio in and out, resampling, the waterfall
  data/      the log and statistics, LoTW, PSK Reporter, propagation, regions
  station/   the station: decoding, Tx timing, logging; the web page's server and API
  app/       the program: window, menus, command line
Sources/FTX/ FT8/FT4 encoder and decoder (C, from ft8_lib)
Resources/   icons, country file (cty.dat), jt9 notice
  web/         the page (Leaflet in web/vendor)
packaging/   Info.plist, Linux desktop entry and installer, package.sh
Tests/       sample recordings, C decoder tests
```

## Support

QSO Studio is free. If it's useful to you, you can support its development on
[Ko-fi](https://ko-fi.com/jbohack). The same link is at the end of Settings.

## License

QSO Studio is free software: you can redistribute it and/or modify it under the terms of the
[GNU General Public License](LICENSE), version 3 or (at your option) any later version. It comes
with no warranty. Copyright © 2026 jbohack.

## Credits and licenses

The parts below keep their own licenses.

- [ft8_lib](https://github.com/kgoba/ft8_lib) by Kārlis Goba: MIT (`Sources/FTX/LICENSE-ft8_lib.txt`)
- `jt9` from [WSJT-X](https://wsjt.sourceforge.io) by Joe Taylor K1JT and the WSJT Development
  Group, and FFTW: GPLv3, bundled on macOS at build time and run as a separate program
  (`Resources/JT9-NOTICE.txt`)
- Country file `cty.dat` by AD1C ([country-files.com](https://www.country-files.com))
- [Leaflet](https://leafletjs.com) 1.9.4 for the web page's maps: BSD-2-Clause
  (`Resources/web/vendor/LICENSE-leaflet.txt`). Map tiles and imagery © Esri and its partners.
