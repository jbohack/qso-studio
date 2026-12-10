# QSO Studio

A native macOS app for FT8 and FT4. It decodes, works stations automatically or by hand, keys the
radio over CAT, logs, and uploads to LoTW. It does the work of WSJT-X, an auto-sequencer and
GridTracker in one window.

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
- **WSJT-X's own decoder**: `jt9` is bundled, plus a second decoder of its own that fills in
  hashed calls and catches the odd weak signal `jt9` misses.
- **State and region** next to each station's country (Maryland, Ontario, Bavaria…), from its
  grid. Grids that cross a border show both ("Maryland / Pennsylvania").
- **Smart sequencing**:
  - new countries first;
  - no duplicate contacts on the same day;
  - moves on from stations that are busy or not answering;
  - answers stations calling you first.
- **CAT control** for Yaesu radios, with PTT that is timed precisely and several layers of
  protection against getting stuck transmitting.
- **Logging and LoTW**: ADIF log, an optional sound for each logged contact, and each contact
  is uploaded through TQSL as soon as it's logged.
- **Phone and tablet**: the same pages and controls in a web page on your network, laid out for a
  small screen. It can be added to the Home Screen.
- **Standalone**: WSJT-X doesn't need to be running. If it is, QSO Studio listens alongside it.

## Requirements

- macOS 14 or later (Apple silicon or Intel)
- Xcode Command Line Tools (`xcode-select --install`); Xcode isn't needed
- WSJT-X installed once at build time, to bundle its `jt9` decoder. Without it, QSO Studio uses
  its own decoder.
- A Yaesu radio with CAT over USB: FT-991/991A, FT-891, FT-710, FTdx10 or FTdx101
- ARRL TQSL, for LoTW uploads (optional)

## Install

```sh
./build.sh
```

This builds and signs `~/Applications/QSO Studio.app`, then opens it. If QSO Studio is operating,
the build waits until you press Stop before replacing it (`FORCE_INSTALL=1` skips the wait).

On first launch it imports your call, grid, serial port, audio devices and Tx settings from WSJT-X.
Check them in **Settings**.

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
  somewhere you're not (`CQ DX`, `CQ JA` and so on).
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

QSO Studio serves the same pages on your network, at port 8075 (Settings › Web page shows the
address). Open it on the phone, then use Share › Add to Home Screen to run it as an app.

- **Phone:** the pages stack, with tabs along the bottom (Dashboard, Band, Roster, Log, More).
- **Tablet:** a sidebar. From about 1000 px wide, the Dashboard is laid out as on the Mac.
- **Same controls:**
  - Start, Stop and Halt Tx;
  - Automatic or Manual, and the Run, Hunt or Auto strategy;
  - mode, band, and Tx and Rx frequencies (tap or drag on the waterfall: Tap: Rx / Tx chooses which; with a mouse, Shift sets Tx and Ctrl/Cmd sets both);
  - Answer and Call (tap any station on a list or the map);
  - Tune and the antenna tuner;
  - most settings.
  Your call, grid, serial port and audio devices are set on the Mac.
- **No password:** anyone on your network can use it, controls included. Turn it off in
  Settings › Web page on a network you don't trust. Other web sites open in a browser can't use
  it: it answers only to this Mac's own addresses, and takes controls only from its own page.
- The maps load tiles from Esri. Everything else comes from the Mac.

## Radio and safety

- **Connecting only reads the radio.** Nothing is transmitted until you press Start or Call.
  Operating never starts by itself.
- **The radio is unkeyed** on:
  - Halt Tx;
  - quit;
  - a crash or kill (signal handlers send `TX0;`);
  - a transmission that runs past its time (a watchdog in the CAT poll).
- **Antenna tuner:** when the radio's tuner tunes (started from QSO Studio, from the radio's
  TUNE button, or on its own), the Dashboard and the web page show it, with the SWR as it tunes
  and the result after. The web page also shows live SWR during Tune, for tuning by hand away
  from the Mac. Nothing is keyed over it: a transmission due meanwhile is skipped.
  Starting the tuner from the phone shows "Tuner starting" at once. The radio is checked every
  0.25 s while it tunes, so even a quick retune from the tuner's memory is caught. If the radio
  hasn't started tuning after 5 s, the page says so. The result (SWR green to 1.5, orange to 2,
  red above) stays up for 2 minutes.
- **The Mac stays awake** while QSO Studio is open (the display can still turn off), and starting
  QSO Studio wakes it fully. Sleep suspends USB, which stops the radio's audio. Closing a laptop's
  lid still sleeps it, unless it's on power with an external display.
- **Audio watchdog:** if the radio's audio stops (the radio power-cycled, USB reset, the Mac woke
  from sleep), QSO Studio reopens it every 10 s until it's back, and says so in Activity.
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
    reconnects. The receive dial is also restored if QSO Studio quits or crashes mid-transmission,
    and on the next connect if it was killed.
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
  period. A strict timer off the main thread keeps PTT within about 1 ms, and the display can't
  delay it.
- **Sharing with WSJT-X:** while WSJT-X has the radio, QSO Studio leaves CAT alone, listens on the
  shared audio input, and follows WSJT-X's band and mode.

## Decoding

At the end of each period (13.9 s into FT8, 6.6 s into FT4), the audio is decoded two ways at once.

- **WSJT-X's `jt9`** runs with the same a-priori context WSJT-X gives it:
  - your call and grid;
  - the station you're working;
  - your Rx frequency;
  - how far the contact has progressed.

  A busy FT8 period takes 0.3–0.6 s. If `jt9` fails or runs late, that period's decodes come from
  QSO Studio's own decoder.
- **QSO Studio's own decoder** (`Sources/FTX`) is [ft8_lib](https://github.com/kgoba/ft8_lib)
  extended to work the way WSJT-X does:
  - coherent demodulation over 1, 2 and 3 symbols (1, 2 and 4 for FT4);
  - a-priori decoding;
  - multi-pass signal subtraction;
  - WSJT-X-style SNR.

  It finds about 85% of what WSJT-X does on live band recordings, with no false decodes. It also
  remembers calls between periods, which fills in the hashed calls `jt9` shows as `<...>`.

Every decode and transmission is also written to `ALL.TXT` in WSJT-X's format, for comparison.

## LoTW

Each contact is signed and uploaded with TQSL as soon as it's logged. If TQSL or the internet is
unavailable, uploads are queued, survive restarts, and are retried every 5 minutes. Pick the TQSL
station location in **Settings › LoTW**.

## Windows, Linux and macOS (cross-platform version)

A second version of QSO Studio, written in Rust, runs on Windows 10/11, Linux (x86-64 and ARM64)
and macOS. It shares the decoder (`Sources/FTX`), the sequencer's rules and the web page with the
Mac app. The window shows the same pages as the phone page.

```sh
cargo build --release -p qso-studio     # needs Rust (rustup.rs) and a C compiler
packaging/package.sh                    # a .zip (Windows), .tar.gz (Linux) or .app (macOS) in dist/
```

- **Windows** needs the WebView2 runtime (already part of Windows 11). The radio's CAT port is the
  CP210x **Enhanced** COM port. Keep the clock synced (`w32tm /resync`). See
  `packaging/windows/README.txt`.
- **Linux** needs `libwebkit2gtk-4.1`, `libgtk-3` and `libasound2`, plus membership of the
  `dialout` group for the serial port. See `packaging/linux/INSTALL.txt`.
- **`jt9`** is used when WSJT-X is installed (or `jt9` is next to the app, or `QSO_STUDIO_JT9`
  points to it). Without it, the built-in decoder does the work.
- **Without a window:** `qso-studio --headless` runs only the web page, for a radio computer with
  no screen. `--browser` opens it in the default browser instead of a window, and `--port` sets
  the port (default 8075).
- **Files** live in `%APPDATA%\QSO Studio` (Windows), `~/.local/share/qso-studio` (Linux), or the
  same folder as the Mac app on macOS, so both versions share one log. On first launch it takes
  its settings from the Mac app or from WSJT-X.
- **Differences from the Mac app:** state and region names come from OpenStreetMap (only grid
  coordinates are sent), the contact sounds on Windows and Linux are built in, and the radio is
  unkeyed even if the app crashes or is killed.

`.github/workflows/build.yml` builds and tests all four platforms and uploads the packages.

## Files

The Mac app keeps everything in `~/Library/Application Support/QSO Studio/`:

| File | |
|---|---|
| `qsostudio_log.adi` | Your log. Seeded once from WSJT-X's log; optionally also written to `wsjtx_log.adi` |
| `ALL.TXT` | Every decode and transmission |
| `lotw_queue.json` | Contacts waiting to upload |
| `regions.json` | States and regions already looked up, by grid |

## Development

```sh
Tests/run.sh        # QSO engine tests (seconds)
Tests/run.sh all    # plus the over-the-air loopback (a few minutes; needs jt9)
```

- **Engine tests** (`Tests/sim/EngineTests.swift`) run the sequencer through each scenario:
  - full contacts in each mode;
  - give-ups and busy stations;
  - new-country priority;
  - Manual and one-shot behaviour.
- **Over-the-air loopback** (`Tests/sim/OTALoopback.swift`) tests calling and decoding end to end
  with no radio:
  1. it synthesizes a busy band, with noise and a DX station at a set SNR and clock offset;
  2. that audio goes through the app's decode path into the engine;
  3. each transmission is decoded by `jt9` at the DX end, and the DX answers as a WSJT-X
     operator would.
- **Dry run:** a simulated radio and silent audio, with a separate log. It never touches the
  serial port:

  ```sh
  QSOSTUDIO_SIMULATE=1 QSOSTUDIO_SIM_LOG=/tmp/dry.adi \
    ~/Applications/QSO\ Studio.app/Contents/MacOS/QSOStudio
  ```

  It shares settings with the installed app. Run it only while the installed app is closed, or
  set `QSOSTUDIO_WEB_PORT` (for example 8076) so the two web servers don't clash.
- **Web page:** `Resources/web` (plain HTML, CSS and JavaScript; no build step). With
  `QSOSTUDIO_WEB_DIR=$PWD/Resources/web`, the app serves the files from there, so a page reload
  picks up edits. The data comes from `/api/<name>` (`WebAPI.swift`).

### Layout

```
Sources/App/       SwiftUI app
  QSOEngine.swift    the sequencer (pure logic, tested)
  Station.swift      app state: audio, decoding, Tx scheduling, logging
  Radio.swift        Yaesu CAT
  Dashboard.swift    the main screen
  WebServer.swift    the web page's server
  WebAPI.swift       what the web page reads, and its controls
Sources/FTX/       FT8/FT4 encoder and decoder (C)
Resources/         icon, country file (cty.dat), jt9 notice
  web/               the phone and tablet page (Leaflet in web/vendor)
Tests/             engine tests, loopback, sample recordings
```

## Support

QSO Studio is free. If it's useful to you, you can support its development on
[Ko-fi](https://ko-fi.com/jbohack). The same link is in Help and at the end of Settings, on the
Mac and the phone page.

## Credits and licenses

- [ft8_lib](https://github.com/kgoba/ft8_lib) by Kārlis Goba: MIT (`Sources/FTX/LICENSE-ft8_lib.txt`)
- `jt9` from [WSJT-X](https://wsjt.sourceforge.io) by Joe Taylor K1JT and the WSJT Development
  Group, and FFTW: GPLv3, bundled at build time and run as a separate program
  (`Resources/JT9-NOTICE.txt`)
- Country file `cty.dat` by AD1C ([country-files.com](https://www.country-files.com))
- [Leaflet](https://leafletjs.com) 1.9.4 for the web page's maps: BSD-2-Clause
  (`Resources/web/vendor/LICENSE-leaflet.txt`). Map tiles and imagery © Esri and its partners.
