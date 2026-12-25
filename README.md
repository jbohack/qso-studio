# QSO Studio

**FT8 and FT4 operating, mapping and logging for Windows, macOS and Linux.**

Pick a station from the Call Roster or let QSO Studio rank CQs by the countries, bands and grids
you still need. Follow the exchange on your desktop, phone or tablet. QSO Studio logs completed
contacts in ADIF and can upload them to Logbook of the World (LoTW).

[**Download the latest release**](https://github.com/jbohack/qso-studio/releases/latest) ·
[Getting started](#getting-started) · [Radios](#radios) · [Operating](#operating) ·
[Phone and tablet](#phone-and-tablet) · [FAQ](#faq) · [Support](#support)

[![CI](https://github.com/jbohack/qso-studio/actions/workflows/ci.yml/badge.svg)](https://github.com/jbohack/qso-studio/actions/workflows/ci.yml)
[![License GPL v3 or later](https://img.shields.io/badge/license-GPLv3%2B-blue)](LICENSE)

![QSO Studio Dashboard showing a simulated FT4 contact, live map, waterfall and ranked CQs](docs/dashboard.png)

## Getting started

### Download and install

Open the [latest release](https://github.com/jbohack/qso-studio/releases/latest) and choose the
package for your computer under **Assets**. To compile the app yourself, see [Building from source](#building-from-source).

| Platform | Package and installation |
|---|---|
| **Windows 10 or 11** (x86-64) | Run the `-setup.exe` installer for your account, or extract the portable ZIP and open `QSO Studio.exe`. Requires WebView2, included in Windows 11. [Windows setup notes](packaging/windows/README.txt) |
| **macOS 11 or later** | Extract the macOS ZIP matching your Mac and move `QSO Studio.app` to Applications. Use `arm64` for Apple silicon or `x86_64` for Intel. If your architecture is missing, [build locally](#building-from-source). The first time you open a downloaded copy, macOS may block it: choose **Open Anyway** under System Settings › Privacy & Security. |
| **Linux** (x86-64 or ARM64) | Extract the matching `.tar.gz` and run `./qso-studio` from that folder. Run `./install.sh` to add a menu entry and icon, or `./install.sh --remove` to remove them. [Linux setup notes](packaging/linux/INSTALL.txt) |

### Requirements

- **For on-air operation**, use a [CAT-compatible radio](#radios) and a working audio connection.
  On Linux, install `libwebkit2gtk-4.1`, `libgtk-3` and `libasound2`. The program needs them to
  start, even with `--headless`.
  Your account may need membership in `dialout` for serial port access.
- **Optional software** includes WSJT-X for its [`jt9` decoder](#decoding). [LoTW uploads](#lotw)
  need your LoTW callsign certificate. QSO Studio signs with it itself, or through ARRL's TQSL
  if you prefer. Some radios also need Hamlib.

### First launch

1. Open **Settings** and confirm your call sign and grid. QSO Studio imports available WSJT-X
   settings on first launch, including radio, audio and transmit settings.
2. Check **Radio** for the model, serial port, speed and PTT method. On a dual-port Yaesu
   under Windows, CAT uses the CP210x **Enhanced** COM port.
3. Check the input and output in **Audio**. If devices have identical names, rename them
   in Windows so you can tell them apart.
4. Select the band and FT8 or FT4. Look for signals on the waterfall and decoded messages
   in **Band Activity**. Check **Activity** for connection or audio errors.
5. Review **Settings › LoTW** and the [radio safeguards](#radio-and-safety). When you're
   ready, choose [Manual](#manual) to pick a station or [Automatic](#automatic) to run a strategy.

> [!IMPORTANT]
> Connecting does not start operating. **Stop** cancels upcoming transmissions and lets the
> current one finish. **Halt Tx** stops transmit audio immediately, cancels pending transmissions
> and requests PTT release. Use **Ctrl+.** on Windows or Linux, or **⌘.** on macOS.

Want to explore without a radio? [Try a dry run](#dry-run) with simulated hardware and silent audio.

### Application sounds

In **Settings › Audio › Application sounds** on the station computer, choose speakers or
headphones and press **Test** to hear the log sound. This also sets the output for new
country alerts and the high-SWR alarm. **Output (to radio)** stays dedicated to transmit
audio. The system-wide playback device stays unchanged.

**System default** follows the computer's current output. If that output is the radio,
QSO Studio mutes chimes and shows a warning. A selected device that is unplugged or
ambiguous also stays silent until it is available again. The high-SWR alarm can still
use another safe output. On macOS, System default uses macOS sounds and a specific
device uses QSO Studio's synthesized chimes.

## Features

| Feature | What you can do |
|---|---|
| **Dashboard** | Follow the current contact, map, waterfall, spectrum and ranked CQs in one window. |
| **Live map** | See who's calling you, today's contacts and lines between stations working each other. Toggle the lines with **QSOs**. Choose **Clean**, **Detailed** or **Political** (coloured countries with their names, and US, Canadian and Australian state and province lines) in the map legend. |
| **Station selection** | Prioritize new countries, bands and grids. Automatic selection skips stations already worked on the same band that UTC day. |
| **Decoding** | Select Native, WSJT-X, JTDX CE or Hybrid for FT8 and FT4. FT2 uses Native. |
| **Experimental modes** | [FT2](#ft2-operating), [Super Hound](#super-hound) and [WSPR monitoring and beacon](#wspr) use native codecs. |
| **SSTV** | [Receive and send slow-scan TV pictures](#sstv) on the SSTV calling frequencies, with a gallery of both. |
| **JS8** | [Typed messages](#js8) with stations using JS8Call, at every speed at once, with its own decoder. |
| **Radio control** | Use native CAT drivers or Hamlib, with transmit watchdogs and high-SWR protection on radios that report SWR. |
| **Logging** | Save contacts in ADIF, play an optional sound when logged and queue LoTW uploads while offline. |
| **PSK Reporter** | See where you're heard and compare signal reports in both directions. |
| **Phone and tablet** | Operate through a browser on a trusted local network. |

## Operating

### Manual

Choose how to start a contact.

- **Call** next to a CQ, **Answer** next to a station calling you, or double-click any decode.
  QSO Studio works one contact, then stops. If you select a station late, what's left
  of the message still goes out in the current period, up to about 8 s into it for FT8 or 2.5 s
  for FT4. Later calls wait for the next period of the same parity. FT2 always needs a full
  waveform. An opening call cut by more than 4 s of FT8 or 1 s of FT4 doesn't count toward
  the retry limit. Reports and sign-offs still count.
- **Call CQ** calls until someone answers, works them, then stops.

Switching to Manual while the automation is running lets the current contact finish first.

### Automatic

Pick a strategy and press **Start**. Stay with the station while it operates.

| Strategy | What it does |
|---|---|
| **CQ** | Calls CQ and works whoever answers |
| **Answer** | Answers other stations' CQs, best first |
| **Adaptive** | Answers CQs first. When the band is quiet, calls CQ for a few cycles and then goes back to answering. |

CQ and Answer were called Run and Hunt, and Adaptive was called Auto, in earlier versions. Your
saved strategy still works.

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
- **DX only** (the button on the Dashboard, Band Activity and Call Roster): Answer and Adaptive answer
  only CQs from other countries than yours, CQs go out as `CQ DX` (unless Settings › Directed CQ
  has a word of its own), and the lists and maps show only DX. A station calling you is still
  shown and answered, whatever its country.

<details>
<summary>Retries, late answers and logging rules</summary>

- **Gives up** after 2 unanswered calls (configurable), or 4 repeats once a contact is under way,
  then leaves that station alone for 10 minutes.
  - If they keep repeating their report after a give-up, the same contact resumes (grid, start
    time and report kept) for one more round of 4; after that they're left alone for 5 minutes.
- **Moves on** as soon as the station it's calling is heard working someone else. The exceptions:
  - new countries are kept through their pileup (up to 8 periods);
  - so are stations you picked yourself;
  - once such a station is free again (calling CQ), it gets at least one more call; and periods
    spent waiting through its pileup don't count against the contact once it answers.
- **Late answers are still taken.** Giving up only stops the calling: if the station answers a
  period or two later, the contact goes ahead.
- **Logged** when RR73 is sent (CQ), or when RR73, RRR or 73 is received (Answer). A station that
  repeats its R-report within 3 minutes (it missed your RR73) gets RR73 again, never a second log
  entry. A log entry without a grid takes the one the station sent earlier, if heard.
- **False decodes ignored.** A decode that needed the decoder's guess at your call ("a2" and up),
  from a station not heard on its own in the last 30 minutes, isn't treated as a call to you: those
  are usually noise (impossible calls and grids).

</details>

### Goals

Open **Goals** from the sidebar or **More** on a phone. An active goal also appears
on the Dashboard unless privacy mode is on. On the station
computer, choose **New goal** or open a station's details to watch its call or received grid.
Choose the bands and modes, then **Preview matches** to count recent CQs. **Save & watch**
highlights matches and explains them on the Dashboard and in the Call Roster. Only one goal
can be active. **Matches goal** filters the roster on this screen only.

- Watch exact calls (including portable suffixes), countries or four-character grid squares.
  Keep watching, set an expiry, or finish when all targets are worked or confirmed.
  Optional in-app notices repeat at most once per target and band in ten minutes.
- For **New grid squares** and **New entity**, the starting point is what you've already
  worked in those bands and modes. Only later contacts count. **Pause** keeps that starting
  point. **Start over** replaces it with the current log.
- Progress uses the station and WSJT-X logs. A contact needs the same station call and
  station grid, including grid precision. Changing either suspends the goal. Confirmation
  uses `LOTW_QSL_RCVD=Y` or [matched LoTW receipts](#confirmations-and-awards).
  The LoTW user badge and an upload alone don't count.
- To highlight several groups alongside the active goal, paste up to 64 exact calls per
  group, choose **Keep watching**, then **Save as watchlist**. Pinned lists add badges and a
  **Watchlists** filter to the roster. They follow their own bands, modes and expiry. Only
  the active goal can notify or affect Answer. **Watch** promotes a list to the active goal.
- Watch leaves normal selection in place. To **Answer first**, select Automatic and Answer
  on the station computer while connected and idle on a matching band and mode. Press
  **Start** separately. Callers still come first. Among eligible CQs, Answer considers new
  countries first, then goal matches, then its usual priorities. A match never bypasses
  exclusions or interrupts a contact. Manual, Adaptive and CQ keep their usual behavior.
- Completion or pausing returns Answer to normal priority. Use **Stop** or **Halt Tx** to stop
  operating. Preference clears on stop, disconnect, sleep, restart, a band or mode change,
  a change of station or goal, or enabling privacy mode. A saved Watch survives restart.
  A phone on the trusted network can view, pause and activate saved goals in Watch.
  Privacy mode hides goal details on all screens.

### Confirmations and awards

In **Settings › LoTW** on the station computer, enter your LoTW website username
and password. **Confirmed since (UTC)** filters when LoTW matched or updated a
confirmation. A contact from last year can appear in today's report. The first
request starts on January 1, 2000 by default. Choose an earlier date if needed.

- **Sync now** downloads and applies the [LoTW confirmation report](https://lotw.arrl.org/lotw-help/developer-query-qsos-qsls/)
  immediately. It updates Goals, Statistics › Awards and the Log without changing
  your ADIF files, uploading contacts or submitting award applications.
- **Remember in system credential manager** is optional and takes effect with
  **Sync now**. The login and password go to Windows Credential Manager, macOS
  Keychain or a Linux Secret Service provider such as GNOME Keyring. Unlock the
  store if prompted. Without a working store you can still enter a login for one
  request or use a file. Each callsign and exact station grid has its own setup.
- With a saved login you can sync in one click or turn on **Automatically sync
  every 6 hours**. The app checks while open and idle, and defers during a
  pending preview, Privacy mode, field battery saver or radio operation. Live
  downloads and credential access are disabled in simulation. Replacing a saved
  login turns automatic sync off. **Forget saved login** also clears this site's
  sync schedule and checkpoint, keeping previously applied confirmations.
- Subsequent syncs include the last reported confirmation day again to catch
  later updates on that day. A successful empty report advances to the request
  date. Failed downloads leave the checkpoint alone. Allow a minute between
  requests. If the report exceeds 32 MiB, choose a later date or import smaller
  files. For a different account, review the date before starting.
- For a manual review choose **Download preview**, or use **Open imports folder**
  and place the report there as `lotw.adi`, then choose **Preview import**.
  Review the counts and choose **Apply confirmations** or **Discard preview**.
  Previewing alone never saves a login or changes the automatic schedule. If
  the log, station or file changes, preview again. Previews expire after five minutes.

The panel shows worked and confirmed contacts for this callsign and grid. A local
notification reports new confirmations, entities, US states and grid squares.
**Review exclusions** shows up to 250 excluded local records with their log source
and reason. Check the station callsign, grid precision, band, mode and UTC start.
The count covers your logs, independently of the latest download. Applying a report
stores evidence separately in `confirmations-v1.json`. Repeating an import doesn't
duplicate contacts. A partial report doesn't revoke previous receipts.

Open **Statistics › Awards** to explore entity, US state and grid progress by band and mode,
inspect the contacts behind a cell or create a goal for a country or grid. Estimates cover
FT8, FT4 and experimental FT2 from this station call and grid. Matching uses call, band, mode and UTC start,
allowing a minute-only timestamp when unambiguous. Review conflicting evidence and unmatched
receipts in the scope panel. Explicit [ADIF DXCC codes](https://www.adif.org/316/ADIF_316_annotated.htm#DXCC_Entity_Code_Enumeration)
take precedence over current prefix estimates. Deleted or conflicting codes stay unresolved.
Historical eligibility, applications and official credit remain with the award issuer.

### Personal propagation and Band Scout

Under **Propagation › My station**, compare recent reception by destination, band and mode.
Choose **View path** on an entity in Awards to check the same destination here. For an
all-band or all-mode cell, the station's current band or mode fills in the missing choice.
Worked and confirmed totals use the same scoped log as Awards. A contact alone never
counts as listening coverage. **Create goal** carries the destination, band and mode into
an editable draft. **Active now** lists other openings on this band and mode. Inspect
a sample to see calls and matching watchlists, or open **Live roster** to filter the
current roster by destination. Clear the filter or leave the roster to reset it.

**Active** requires at least one minute monitored, three distinct calls and two periods in
the current five-minute window. **Uncommon** also requires ten or more monitored days for
this UTC hour with that path heard on at most two. Time spent transmitting, retuning, missing
audio and interrupted periods don't qualify as quiet listening. PSK Reporter provides separate,
delayed evidence of who heard you. An opening is an observation, never a command to call.

Turn on **Record listening history** in **Settings › Operating** to retain local aggregates
in `history-v1/` for 1–90 days. Recording defaults off. History is scoped by station call
and grid and stores no archive of decoded calls. The hourly comparison uses up to 30 days,
requiring five monitored minutes per qualifying hour. Clear history separately from your log.

On the station computer, open **Plan an activation** on the portable operating page and
enter the planned Maidenhead grid. The planner compares saved reception by band, mode
and UTC hour over the last 30 completed days within your retention setting. A band and
hour needs at least five minutes of valid listening on each of three days. Results rank
by the share of those days with an identified station heard. A four-character grid
includes its subsquares. A six-character grid requires a matching saved subsquare.
Home-grid history, when shown, is a separate reference. The planner uses local history
with Privacy mode off and makes no radio or logging changes.

In **Propagation › Band Scout**, select up to six bands in the current mode, review the order
and choose 30 or 60 seconds per band. Start locally while idle. On a supported direct serial
connection, Scout sets the dial over CAT, as band changes do. If the radio doesn't take the
command or doesn't report the new dial within 10 seconds, it asks you to move the dial by hand.
Either way it checks idle receive readback and the exact requested frequency, waits for complete
periods and ranks samples using goal matches, new entities and eligible CQs. A phone can follow
and stop a survey. Scout samples never queue a call or start operation.
With the FX-4CR profile, Scout offers the same 80 m through 6 m presets as the Dashboard.

At the end Scout returns to the original dial the same way and verifies it before you resume. If disrupted, reconnect the same
receiver, restore the original frequency and use **Verify return dial**. A pending check in
`scout-recovery-v1.json` blocks operating across restarts. Frequency readback cannot establish
VFO, split, mode or antenna configuration. Check those yourself. Select **Start** separately.

### POTA and SOTA

Open **POTA / SOTA** on the station computer with Privacy mode off. You can prepare
a trip, log contacts and export files offline. No separate logger, mapping service
or format converter is required for these steps.

1. **Prepare the site.** In **Offline reference atlas**, enter references manually
   or import a regional CSV. Save sites for later. Enter a Maidenhead grid or
   coordinates, or request device location once if the browser supports it.
   The plot shows distance and direction to reference points without map tiles.
   Verify park boundaries and the summit activation zone yourself. Copy your
   position and references into the form and check them before starting.
2. **Confirm the activation while idle.** Enter one or more parks with optional
   location codes, a summit, or both. A field grid applies to on-air messages,
   reception history, distance calculations, reporting and the local log. The
   saved home grid remains in Settings. With a different field grid, automatic LoTW
   uploads use a [station location](#lotw) for that grid when you have one. Otherwise
   they are suspended for those contacts. Use the correct station location when signing.
3. **Operate from the Dashboard.** Use Call, Answer or Manual Call CQ for each
   contact. Automatic contacts stay in the ordinary log without portable tags.
   Confirm the other station's exact call, parks, summit and any separate station
   identity for the next matching QSO on this band and mode within 15 minutes.
   Confirming a site or partner never starts transmission.
4. **Check progress.** Expand the Dashboard strip for separate park and summit
   counts, the last saved contact and review notes. The local estimates track
   10 qualifying QSOs per park and UTC day and 4 distinct summit stations.
   A repeat on another band can advance a park while the summit count stays put.
   The programs determine official credit. With web access enabled, **Share
   counts on LAN** lets a phone follow progress for this activation. References,
   partner details, draft, history, exports and activation controls stay local.
5. **Finish or resume.** Stop operating and end logging before moving. Restart,
   Privacy mode or a new UTC day requires a fresh confirmation. An interrupted
   trip reopens as a draft. If a different field grid expires at UTC midnight,
   the app stops operating and restores the home grid. Confirm the location
   again before operating from the field.
6. **Review the files.** Check the preview and warnings, then download one
   [POTA ADIF](https://docs.pota.app/docs/activator_reference/ADIF_for_POTA_reference.html)
   per park, location and UTC date or SOTA V2 CSV for a summit activation or
   chaser day. Park-to-park and summit-to-summit records retain both ends.
   POTA hunt ADIF is for your records. Upload activator logs and SOTA files
   yourself. Check the UTC date, call, reports and references before submitting.

**Reference lists.** Put a park list in `catalog-imports/pota.csv` or a
[summit list](https://www.sotadata.org.uk/summitslist.csv) in
`catalog-imports/sota.csv` in the [data folder](#files). The atlas accepts
regional subsets with `reference,name,latitude,longitude` or
`SummitCode,SummitName,Latitude,Longitude` headers. Importing replaces the list
for that program. Manual sites and pinned sites missing from the replacement
remain available. The file date indicates cache age. Check any validity dates
against the current program list.

**Hunting and chasing.** Refresh the POTA and SOTA feeds separately. Summit
reports come through [Spothole](https://spothole.app/help/usage/clients).
Reports become cached after five minutes or a refresh failure and expire within
30 minutes. **Heard here** requires a recent local decode of that call on the
same band, with a matching mode when reported. **New references** uses this
callsign's local log. The roster marks possible cross-activation contacts.
Review and confirm references yourself. Spots cannot tune, call or tag a QSO
on their own. **Prepare a self-spot** copies details for you to check and post
on the program website. Privacy mode clears the active labels and spot cache.

### FT2 operating

Select **FT2 (experimental)** on the Dashboard or in Band Activity. Leave operation
stopped to listen. FT2 decodes appear in Band Activity every 3.75 seconds. Selecting
the mode alone does not start a contact. The usual Call, Answer, Start and Tune
controls remain available.

1. Synchronize the computer clock. Check your callsign, grid, audio devices and PTT.
   Start with a simulated contact or a supervised test into a dummy load.
2. Select a testing preset (7.052, 14.084 or 21.144 MHz) or use **Band Activity › Set FT2 dial**
   on the station computer. Check local allocations and coordinate a clear frequency with your
   test partner. The single saved override applies to its band. The app excludes 60 m and
   WSPR presets. Verify the radio's readback and set Tx delay to 0.4 s or less.
3. Choose Manual or Automatic as for FT8. Use **Start** only when ready. The 2.52-second
   waveform needs a fast turnaround. The scheduler drops a late start and stops if it cannot
   verify the dial. Check Activity for timing or audio failures. Use **Halt Tx** to cancel.
4. Confirm the exchange with the other station. Completed contacts use ADIF `MODE=MFSK`
   and `SUBMODE=FT2`. Check support in your logging and award services before uploading.

### FT2 and SuperFox reception

The native FT2 decoder uses the first 3.2 seconds of complete 12 kHz audio in each
period. It searches the captured samples directly and can recover a late signal
when its data arrived before the cutoff but its last sync block did not.
Signal strength is approximate. Optional external FT2 messages appear separately
in **Band Activity › SuperFox and external decodes**.

Native SuperFox reception runs during idle, connected FT8 listening on even periods
(00 and 30 seconds UTC). Look in **Band Activity › SuperFox and external decodes** for **Local audio**.
Enable **Super Hound** for priority decoding and contact controls. No external decoder
is required for FT2, SuperFox or WSPR.

#### Super Hound

Tune to the DXpedition's announced FT8 dial, pick a clear Tx audio offset and check the
radio's readback. Use CAT, RTS or DTR and a Tx delay of at most 0.5 s. On the station
computer, choose **Enable Super Hound** and wait for a fresh local decode. Enabling
listening alone does not start a call.

- A decoded callsign starts unverified. **Verify** optionally sends the Fox callsign,
  frame time and verification code to DXVerify (9dx.cc) for that frame only. Wait for
  a result before calling. A pending or invalid check blocks that candidate. A failed
  network request does not authenticate the Fox.
- **Call** starts one contact. The app uses odd FT8 periods on the selected offset,
  waits for another transmission from the same Fox if necessary, and sends its R+report
  after an addressed report. A matching RR73 after the acknowledgment logs one FT8 QSO.
  The watchdog caps the attempt at five minutes. **Halt Tx** cancels the session.
- This implementation requires unambiguous addresses. Unresolved callsign hashes,
  free text, external decoder rows and stale results cannot authorize a call. Check
  the [SuperFox operating guide](https://wsjt.sourceforge.io/SuperFox_User_Guide.pdf)
  and the expedition's own instructions. SuperFox transmission is outside this feature.

#### Optional receiver feeds

You can also set these optional environment variables before launch.

- `QSOSTUDIO_WSJTX_UDP_PORT` selects an unused local UDP port for FT2. In WS or WSJT-X
  Improved, configure the [UDP server](https://wsjt-x-improved.sourceforge.io/ws-main_en.html#_udp_server)
  for that port on `127.0.0.1`. New [FT2 Decode messages](https://sourceforge.net/p/wsjt-x-improved/mailman/message/59300908/)
  appear with their sender and playback flag.
- `QSOSTUDIO_SFRX` selects an absolute path to a trusted, separately built WSJT-X
  [sfrx executable](https://github.com/WSJTX/wsjtx/blob/master/lib/superfox/sfrx.f90).
  While connected and idle in FT8, QSO Studio submits complete local audio from even
  periods with a 750 Hz sync frequency and 50 Hz tolerance. The helper runs off the
  operating thread with a four-second timeout. A temporary WAV in the station data
  directory is removed after each attempt. This option is off in simulation.
- `QSOSTUDIO_SUPERFOX_ALL` selects the absolute path of a WSJT-X `ALL.TXT`. Enable logging
  and [Super Hound reception](https://wsjt.sourceforge.io/SuperFox_User_Guide.pdf) there.
  QSO Studio follows newly appended `Rx FT8_SH` lines from 00 and 30 seconds UTC. Change
  the path if the log filename changes. A recent playback can look live. These rows do
  not establish Fox identity or authentication.

The app labels each source. The external feeds have no control over the radio or sequencer.
Privacy mode clears the received rows. FT2 in an imported ADIF submode appears in Log.

### WSPR

Open **WSPR** from the sidebar or **More** on a phone. The native codec supports standard
Type 1 messages with a callsign, four-character grid and power. Compound calls and hashed
messages are unsupported. Spots are separate from contacts, awards and LoTW.

1. Stop other operating sessions. Set the radio to USB or data USB, select a receive
   preset and choose **Set dial** if needed. Confirm the readback. After stopping WSPR,
   select a QSO band and verify the ordinary dial before resuming FT operation.
2. Choose **Start listening** for the next full two-minute UTC period. **Schedule and upload**
   also accepts local start and stop times. One session holds one dial. Keep the app open
   and the computer awake. The session locks transmit controls even while waiting.
   Changing the dial, losing the receiver or sleeping cancels monitoring. A recording
   with a gap is skipped. Restarting the app leaves operation stopped.
3. The map and hourly history show recent reception over 24 hours. Grid positions are
   approximate. Signal strength and drift are estimates. The station keeps up to seven
   days of local history and displays up to 200 recent spots. Privacy mode hides history
   and cancels operating and reporting work. Existing history remains on disk.
4. **Upload spots to WSPRnet** opts in for this monitoring session only. It sends the
   station call, grid and received spots to WSPRnet. Looking up reception reports sends
   your callsign to WSPR.live and shows other receivers' reports separately. Network
   reporting is disabled in simulation and Privacy mode. Public reports can be delayed.

#### WSPR beacon

Stop monitoring first. On the station computer review the beacon callsign, grid, dial,
audio tone, power, interval and duration. **The dBm value is the power encoded in the
message. Set and verify the radio's actual output separately.** Confirm that the station
can handle a continuous 110.6-second transmission. Check cooling, SWR, time sync and
frequency accuracy. Use CAT, RTS or DTR with VOX, split, RIT and XIT off.

The explicit confirmation arms a finite session of 1–30 two-minute periods. The first
eligible period transmits. The 10%, 20% and 25% settings repeat every tenth, fifth or
fourth period respectively. A short session can therefore spend much more than the
selected percentage transmitting. The app listens between transmissions and stores
those spots locally. **Stop beacon** or **Halt Tx** cancels pending and active frames.
Supervise the whole session. It will not resume after a restart.

### SSTV

Open **SSTV** from the sidebar or **More** on a phone. Choose a frequency and **Start
listening** on the station computer to receive pictures, or send one from **Send a picture**.

| Band | Frequency | Sideband |
|---|---|---|
| 80m | 3.845 MHz (Americas), 3.735 MHz (Europe) | LSB |
| 40m | 7.171 MHz (Americas), 7.165 MHz (Europe) | LSB |
| 20m | 14.230 MHz (calling), 14.233 MHz | USB |
| 15m | 21.340 MHz | USB |
| 10m | 28.680 MHz | USB |

- **Modes:** the VIS code at the start of each picture selects the mode. Supported modes are
  Martin M1 and M2, Scottie S1, S2 and DX, Robot 36 and 72, PD50, PD90, PD120, PD160, PD180,
  PD240 and PD290, and Wraase SC2-180.
- **Colour:** Robot and PD pictures are sent and read with the studio-range colour of the
  Robot specification, as MMSSTV and the Robot36 app use. Pictures from QSSTV or slowrx in
  those modes come out with slightly stronger contrast.
- **Drawn as it arrives:** **Receiving** shows the picture line by line, with its mode, as soon
  as it starts. If the VIS code was missed (noise, a fade, or tuning in partway), the picture is
  still recognised by its sync pulses: once a few have come at one mode's line rate, it's drawn
  from the earliest line still in memory, marked *joined partway*. Signals within 100 Hz of the
  frequency are recognised this way.
- **Tuning:** the radio stays in its data USB mode. For the LSB frequencies the dial is set
  3.5 kHz lower, and the decoder reads the mirrored audio. Signals up to 250 Hz off
  frequency are corrected.
- **Slant and fading:** the timing of each picture is fitted to its sync pulses, so a
  sender's clock error doesn't slant the picture. A picture that fades out partway keeps
  the lines that arrived, if there are enough of them.
- **While listening:** transmitting and QSO controls are locked, and FT decoding pauses.
  Changing the frequency keeps the session running.
- **Stopping:** **Stop SSTV** (in the page or the toolbar) and **Halt Tx** return the radio
  to its previous dial. Privacy mode, a disconnect, the computer sleeping, or a dial changed
  by hand also stop the monitor.
- **If the radio can't be tuned over CAT:** set the dial shown on the page by hand.

Pictures are saved as PNG files in the `sstv` folder. The newest 500 are kept. Select a
picture to see it full size, show it in its folder, reply with it, or delete it.

#### Sending a picture

1. Choose the frequency at the top of the page, a mode, and a picture: **Choose picture…**
   (any picture file), **Call sign card** (your call and grid), or **Reply with this picture**
   on one you received. The picture is cropped to fill the mode's frame.
2. **Show my call sign on the picture** and **Message** put a caption along the bottom. What
   the preview shows is exactly what's sent.
3. **Send picture** asks you to confirm first. The radio is set to the frequency's dial in
   data USB; for 80m and 40m the audio is mirrored so the signal goes out as LSB.

SSTV keeps the transmitter on for the whole picture: from 37 s (Robot 36) to 4 min 50 s
(PD290). **Turn the power down if the radio or amplifier isn't rated for that duty cycle.**
Listen first, use only frequencies your licence allows, and identify as your licence
requires; the caption is a convenient way to do it.

Sending is supervised like a WSPR beacon frame. Before keying, the radio's dial is read
back. While the picture is sent, the dial must keep reading back the same, and the station
must keep confirming the transmission every 2 s, or the radio unkeys itself. The radio
never stays keyed longer than 300 s. It needs CAT, RTS or DTR PTT (not VOX), and a radio
QSO Studio can read the transmit state of. **Stop sending**, **Stop SSTV** and **Halt Tx**
unkey at once, and so do high SWR, Privacy mode, a disconnect, a dial change or the
computer sleeping. If the monitor was listening, it pauses for the transmission and then
resumes. Sent pictures are kept in the gallery, marked **sent**. Sending is only possible
from the station computer. SSTV's audio runs from 1100 to 2300 Hz (to 2400 Hz on 80m and
40m, mirrored). **Highest Tx audio** doesn't limit it, but if the radio loses power on high
audio, the picture's bright parts go out weaker.

### JS8

JS8 is for typed messages under weak-signal conditions, compatible with
[JS8Call](https://github.com/js8call/js8call). Open **JS8** from the sidebar or **More** on a phone, choose a
band and **Start listening** on the station computer. The radio is set to the band's JS8 dial in
data USB: 1.842, 3.578, 7.078, 10.130, 14.078, 18.104, 21.078, 24.922, 28.078, 50.318 or
144.178 MHz.

| Speed | Period | Width |
|---|---|---|
| Slow | 30 s | 25 Hz |
| Normal | 15 s | 50 Hz |
| Fast | 10 s | 80 Hz |
| Turbo | 6 s | 160 Hz |

- **Messages:** all four speeds are decoded together, from 200 to 4000 Hz. A long message shows
  as it arrives. Messages to you are highlighted. *Incomplete* means a part wasn't copied, and
  *may be wrong* that a checksum failed or a decode is doubtful.
- **Stations heard:** everyone heard in the last hour, how strong they are, and how well they
  said they hear you.
- **While JS8 is on:** FT8 and FT4 are paused and their controls locked. **Stop JS8** returns the
  radio to its previous dial. Privacy mode and the computer sleeping do the same. A dial changed by
  hand stops JS8 too, and stays where you put it.
- Messages are kept in `js8/messages.txt` in the data folder. JS8 isn't reported to PSK Reporter.

#### Sending a message

1. Select a station or a message to fill in **To**, or type a call sign or a group such as
   `@ALLCALL`. Leave it empty to write to everyone listening.
2. Choose the speed and an offset nobody is using, and type the message. The common ones (**CQ**,
   **SNR?**, **73** and so on) have buttons. The page shows exactly what will be sent and for how
   long. JS8 has no lower case, and characters it can't send are left out.
3. **Send**, or Enter. It goes out at the start of the next period.

A message of several frames is one transmission of up to 285 s, with the radio keyed throughout
(JS8Call's *Hold PTT between frames*). It's supervised as an [SSTV picture](#sending-a-picture)
is, with the same requirements. **Stop sending** and **Halt Tx** unkey at once, switch off
everything automatic and leave JS8 listening. The offset is limited by **Highest Tx audio** in
Settings › Operating.

**Log contact…** logs a contact as MFSK with submode JS8, the way ADIF and LoTW
expect it.

#### Automatic answers

All of these are off each time JS8 starts. They go off again with **Stop sending**, **Halt Tx**,
a change of frequency, any fault, and after an hour without anyone at the page. **The radio
transmits by itself while they're on, so stay with it.**

- **Answer questions sent to me:** `SNR?`, `GRID?`, `HEARING?` and `AGN?`, and `INFO?` and
  `STATUS?` if you've filled in an answer. `MSG` is acknowledged. Only whole messages to your own
  call sign are answered, never those to a group.
- **Answer heartbeats with a report:** at most once every 4 minutes to each station.
- **Send a heartbeat** every 10, 15, 30 or 60 minutes. Heartbeats and their answers go to a clear
  place between 500 and 1000 Hz.

Relaying (`>`), messages stored for other stations (`MSG TO:`, `QUERY`), the 4-second Ultra speed
and JS8Call's API aren't supported.

### Keyboard shortcuts

| Action | Windows and Linux | macOS |
|---|---|---|
| **Halt Tx immediately** | Ctrl+. | ⌘. |
| Start or stop automation, or call CQ in Manual | Ctrl+Enter | ⌘↩ |
| Switch between Automatic and Manual | Ctrl+Shift+M | ⇧⌘M |
| Skip the current contact | Ctrl+Shift+K | ⇧⌘K |
| Move Tx to a clear frequency | Ctrl+Shift+F | ⇧⌘F |
| Toggle privacy mode to hide your call and grid | Ctrl+Shift+P | ⇧⌘P |

### Pages

| Page | What it shows |
|---|---|
| **Dashboard** | Map, current contact, waterfall, CQs from the latest period and clock check |
| **Band Activity** | Full decode lists (as in WSJT-X), Rx frequency, Tune |
| **Call Roster** | Everyone heard recently, with new country, band and grid flags, distance and LoTW status |
| **[Goals](#goals)** | Watch a call, country or grid, follow progress and optionally answer matching CQs first |
| **Map** | Stations on the air and the grids you've worked |
| **Propagation** | Space weather, personal paths, UTC listening history and receive-only Band Scout |
| **[WSPR](#wspr)** | Monitor WSPR signals, review spots and manage beacon sessions |
| **[SSTV](#sstv)** | Receive and send slow-scan TV pictures, and browse both |
| **[JS8](#js8)** | Read and send JS8Call messages |
| **PSK Reporter** | Reception map, signal reports, distances and receivers by band and continent |
| **Log** | Your log |
| **Statistics** | Contact counts and other figures |
| **Activity** | What the app did, and why |
| **Settings** | Station, radio, audio, operating, LoTW, QRZ Logbook, web page |

In **Settings**, use **Jump to section** to reach any section available on your
device. **Back to top** returns to Station. Support is below LoTW confirmations.

**Dashboard** can zoom to the station you're working. The waterfall highlights your Tx
while sending and the other station while listening. The clock check shows the latest
period's median time offset (DT), orange beyond ±0.5 s and red beyond ±1 s.

**PSK Reporter** shows who heard you in the past 15 minutes, the farthest receiver,
median SNR and a map coloured by SNR. **Both ways** compares reports with your own decodes.
QSO Studio queries [PSK Reporter](https://pskreporter.info) every five minutes while the page
is open or you've transmitted in the past hour. It sends your call sign. Reports lag 5–10 minutes.
After a busy or rate-limit response, QSO Studio waits 15 minutes before trying again.

**Space Weather** updates NOAA feeds every 15 minutes and requests HamQSL data at most once
per hour. Manual refresh follows the same HamQSL limit.

**Hide worked today** (on CQs Now and the Call Roster) drops stations you already worked on this
band today. The station you're working and stations calling you always stay. The choice is saved
on each device.

CQs Now, Band Activity and the Call Roster share a call sign filter. Type part of a call
(`K1ABC`, `VK` or `/P`) to see matches, including stations being called. The filter resets
on restart. Each phone has its own filter.

### Field battery saver

Turn on **Settings › Power › Field battery saver** on the station computer. The setting
is saved across restarts and applies to the app window and connected web pages. It is off
by default.

The waterfall updates about every three seconds while in view and stops requesting data
when hidden. The period bar updates four times per second and the Dashboard map redraws
less often. Use **Refresh** on PSK Reporter and Space Weather to request fresh online data
when you need it. The profile keeps state and controls responsive and uses the same audio,
decoder and PTT timing.

### Phone and tablet

| Call Roster | Band Activity |
|:---:|:---:|
| <img src="docs/phone-roster.png" width="290" alt="Phone roster showing new country, band and grid flags"> | <img src="docs/phone-band.png" width="290" alt="Phone band controls and decoded FT8 messages"> |

*Phone views with simulated station data.*

> [!WARNING]
> **Share only on a trusted network.** Anyone who can reach the page can read the log and
> operate the station, including starting transmissions, without a password.

New installations listen only on this computer. Existing installations keep their saved sharing
preference. To share, open **Settings › Web page** on the station computer, enable local network
access and confirm. Open the displayed address on the phone or tablet, then use Share › Add to
Home Screen. On a headless computer you can reach the local page through an SSH tunnel such as
`ssh -L 8075:127.0.0.1:8075 user@station`, then open `http://127.0.0.1:8075/`.

Disable sharing to restore local-only access. The desktop window keeps working.

- **Phone and tablet** controls include Start, Stop, Halt Tx, Tune, mode, band, frequency, calling
  stations and operating settings. The phone stacks pages with tabs along the bottom. Tablets
  use a sidebar.
- **On the station computer**, use the local page for station identity, connection, radio and
  audio devices, SWR limit, LoTW, file access, privacy, support reports and network sharing.
- The maps load tiles from Esri. Everything else comes from the computer running QSO Studio
  (the Political map is bundled and needs no internet).

## Radios

**Settings › Radio › Radio type** says which commands the radio speaks:

| Radio type | Radios |
|---|---|
| **Find out** (the default) | checks the radio ID, distinguishes F5BUD from Kenwood by firmware reply, then tries Icom |
| **Yaesu** | FT-991/991A, FT-891, FT-710, FTdx10, FTdx101, FT-450, FT-950, FTdx1200/3000/5000 |
| **Kenwood, Elecraft, FlexRadio** | TS-480, TS-590S/SG, TS-890, TS-990, TS-2000; K3, K4, KX2, KX3; Flex (SmartSDR CAT); SDRs posing as a TS-2000 |
| **FX-4CR (F5BUD)** | [BG2FX FX-4CR with F5BUD V2 firmware](#fx-4cr-with-f5bud-firmware), tested with 2.19 over USB |
| **Icom (CI-V)** | IC-7300, IC-705, IC-7610, IC-9700, IC-905, IC-7100, IC-7851, IC-7600, IC-7410, IC-9100, IC-7200, IC-7000, IC-718, IC-746/756…, and the Xiegu G7250. The CI-V address is found by asking, or set it (the G7250's is in its system menu). |
| **Yaesu FT-817, FT-818, FT-857, FT-897** | set the radio's DIG MODE to USER-U |
| **Another radio (Hamlib)** | every radio in WSJT-X's list, more than 300: Xiegu, Ten-Tec, Alinco, AOR, older Yaesu, Kenwood and Icom models, FLRig, SDR consoles… Needs Hamlib: WSJT-X includes it (`rigctld-wsjtx`), or install Hamlib. |
| **Hamlib rigctld already running** | a radio behind a rigctld you run yourself, here or on another computer |

The first six are spoken directly. **Another radio** runs Hamlib's `rigctld`, the radio library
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
| FX-4CR (F5BUD) | — | — | — | yes |
| Icom | yes | yes | yes | yes |
| FT-817 family | — | Po | — | yes |
| Hamlib | where Hamlib has it | where Hamlib has it | start only | where Hamlib has it |

> **FT-991/991A:** set menu **062 DATA MODE** to **OTHERS**. With PSK, the radio reads 1 kHz
> high in DATA-USB: transmissions land 1 kHz below where you think, and the top of the band isn't
> received.

### FX-4CR with F5BUD firmware

1. With the radio disconnected in QSO Studio, choose **Settings › Radio › FX-4CR (F5BUD)**.
   This selects **115200 baud** (8N1) and **CAT** PTT. Use the CH340 serial port on
   the USB-C model. A second COM port on the USB audio device may not answer CAT.
   Choose the FX-4CR microphone and speakers under **Audio**. Existing device choices stay
   in place when you change profiles.
2. Use **VFO A**, turn off the radio's split and RIT/XIT, and select **DATA-U**.
   For CAT PTT, turn off **RTS as PTT** in the radio's DATA menu. RTS can key this
   radio, including outside DATA mode. Some operating systems briefly raise RTS when
   opening a serial port. Check the radio stays in receive when connecting.
3. Press **Connect** and check that the firmware version and dial match the radio.
   Select your band (80 through 6 metres) and FT8 or FT4. Band changes request DATA-U.
   Before keying, QSO Studio checks the active dial, VFOs, receive state and data mode.
   **Fake It** works on VFO A and verifies the shifted dial before PTT. A failed check
   skips the transmission and stops automation. Recheck the radio settings and Activity before retrying.

**Find out** and imported Kenwood TS-590S settings can recognize the radio at the right
baud rate. The dedicated profile requires the F5BUD version reply. Use it to prevent
a missing firmware reply from selecting the generic Kenwood driver. The original
BG2FX firmware and Bluetooth were not tested.

**Monitor SWR and power on the radio.** This profile has no automatic high-SWR stop or
CAT antenna tuner. The [F5BUD release notes](https://github.com/f5bud/FX-4CR-V2/releases)
describe meter limitations. On 2.19 the CAT power reply at 2.5 W was 2 W. QSO Studio
leaves the power setting alone and omits this imprecise value from the display and ADIF.

## Radio and safety

- **Connecting never starts operating.** Start, Call, Answer and Call CQ can initiate
  transmissions. **Tune** sends a steady tone for up to two minutes. **Antenna tuner**
  can also cause the radio to transmit. Supervise automatic operation and use **Halt Tx**
  to interrupt a transmission.
- **High SWR** stops transmission and operation after two consecutive readings above the
  limit (default 3.0 in **Settings › Radio**). The app shows an alert on open pages and
  sounds an alarm. This protection requires a radio that reports SWR.
- QSO Studio attempts to release PTT on Halt Tx, quit, log off, shutdown, sleep (on Linux,
  on wake), a handled crash or a watchdog timeout. Forced termination, power loss and failed
  connections can prevent release. See the [Windows shutdown audit](docs/windows-shutdown-audit.md)
  for the tested paths and remaining hardware checks. With direct Icom CI-V CAT PTT,
  QSO Studio checks that its own transmission ended, retries release up to twice if
  needed, and reports when it cannot confirm release. After a split transmission,
  it waits for that confirmation before restoring the receive dial.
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
- **Tx level** (Settings > Audio) adjusts transmit audio. Move left for more attenuation, up to
  30 dB, or right toward **Full** (0 dB attenuation).
- **Audio watchdog:** if receive audio stops, QSO Studio tries to reopen it every 10 s and
  reports recovery in Activity. If the transmit output disappears while a transmission is
  queued or active, QSO Studio cancels playback and attempts to release PTT. Check the selected
  output before pressing Start again. A reopened stream discards the old audio.
- **Radio reconnect:** if the radio stops answering on CAT (turned off, USB reset), operating stops
  and QSO Studio connects again every 10 s until it's back. Press Start to carry on. Moving the
  radio to another band by hand while operating also stops, so a QSO isn't logged on the wrong band.
  A scheduled PTT request belongs to its original radio connection.
- **Tx watchdog:** stops after 20 minutes of transmitting with no answers. Time spent only
  listening doesn't count.

### Transmit and receive frequencies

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
  you on (300 Hz off it if that brings no RR73), and its RR73 logs the QSO with no 73. [SuperFox reception](#ft2-and-superfox-reception)
  has its own opt-in Super Hound session.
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
- **PTT is timed as in WSJT-X.** The radio is keyed 0.4 s (or the Tx delay, if longer) before the
  signal. The signal reaches the radio with its first sync symbol 0.5 s into the period, which
  WSJT-X shows as DT 0.0; FT4's ramp-up symbol starts 48 ms before that. A strict timer thread
  keeps PTT within about 1 ms, and the display can't delay it (on macOS, App Nap is turned off
  for QSO Studio; on Windows, the timer resolution is 1 ms). When the Tx delay exceeds FT4's
  waveform offset, ordinary FT4 transmissions key at the boundary and skip the start of the ramp.
- **Late starts are cut short, not sent whole.** A transmission that starts late skips the part
  of the message already due, so it still ends on time. The automation cuts at most 4 s of
  FT8 or 1 s of FT4. A station you pick yourself is answered in the current period with up to 8 s
  of FT8 or 2.5 s of FT4 cut; any later, it waits for the next period of the same parity, and
  says so. Cutting 4 s of FT8 costs about 1 dB at the station you answer, which has just called
  CQ: WSJT-X decodes replies to its own call with a-priori help. In simulations it decoded all
  replies at -16 dB and up with 6 s cut, about half at -14 dB and up with 8 s cut, and none with
  9 s cut. Other decoders may need more of the message. WSJT-X itself starts until three quarters
  of the period have passed, when too little is left to decode.

## Decoding

QSO Studio starts decoding 13.9 s into an FT8 period or 6.6 s into an FT4 period.
FT8 also gets a read-only early decode at 11.8 s (see **Early FT8 decodes** below).
Stop operation and choose **Settings › Operating › FT8 / FT4 decoder** on the
station computer. Changing decoders discards work still pending for the previous
selection. **Decoder in use** shows the last source or a fallback.

| Selection | Behavior |
|---|---|
| **Native** | The default when no decoder is saved. Uses the built-in decoder alone. No extra software is required. |
| **WSJT-X** | Runs the selected depth of WSJT-X's `jt9` with contact context. |
| **JTDX CE** | Runs JTDX Contest Edition's `jtdxjt9` at the selected depth with eight workers and no contact hints. Set `QSO_STUDIO_JTDX` to the absolute path of the executable before launch. |
| **Hybrid** | Combines Native with WSJT-X when available. Otherwise uses Native. Version 0.2.0 and earlier always decoded this way, so choose Hybrid after upgrading to keep it. A saved Auto selection appears as Hybrid. |

With either explicit external choice, a timely result is used alone, even
when it contains no messages. Missing software falls back to Native. If a
process fails or is still running after 800 ms on FT8 or 550 ms on FT4,
QSO Studio starts a built-in fallback at up to Normal depth. The external
result can still win until 1.1 s on FT8 or 750 ms on FT4. Deep results after
that cutoff are read-only. JTDX CE must report one complete period in the
expected mode. Flagged JTDX messages are excluded from live operation.

FT2 always uses the [native FT2 decoder](#ft2-and-superfox-reception) for
contacts. Deep is available while listening. During operation FT2 caps the
search at Normal to leave time for a reply.

- **WSJT-X's `jt9`** runs with the same a-priori context WSJT-X gives it:
  - your call and grid;
  - the station you're working;
  - your Rx frequency;
  - how far the contact has progressed.

  Decode time varies with band activity, hardware and depth. QSO Studio waits up to 1.1 s
  for `jt9` on FT8 and 0.75 s on FT4 before using the native results for replies.
  With Deep selected, the same process can finish in the background for display.
  Its total process limit is 14 s on FT8 and 6.5 s on FT4. If it is still busy after
  a mode change, the next period uses the native decoder without waiting. While operating, the deepest setting backs off to depth 2
  when the previous decode took more than 600 ms. On Windows, live decoding uses fast
  FFT planning to reduce the time needed to start with an empty cache.
- **QSO Studio's own decoder** (`Sources/FTX`, C) is [ft8_lib](https://github.com/kgoba/ft8_lib)
  extended to work the way WSJT-X does:
  - coherent demodulation over 1, 2 and 3 symbols (1, 2 and 4 for FT4);
  - a-priori decoding. Once PTT and audio have started for your R-report or RR73, FT8 and FT4
    also try RR73, RRR and 73 from the station you're working in its reply periods, within
    20 Hz of its frequency. These hints are checked against the entire received codeword;
  - multi-pass signal subtraction;
  - SNR referenced to 2500 Hz of noise.

  Native FT8 and FT4 estimate the noise floor across 100–3100 Hz and exclude
  sharply attenuated filter edges from the fit. This can produce different
  reports from WSJT-X near the edges of a receiver's passband. The calibrated
  SNR is used for signal reports and minimum SNR settings. FT8 Deep uses a
  separate measure of signal strength for subtraction and overlap recovery.

  At depth 2 or 3, both modes retry promising signals with a different weighting
  of the received bits. FT8 can subtract several copies of one strong transmission
  to uncover a neighbor while displaying that transmission once. Ordered-statistics
  decoding checks only the closest candidate against the CRC and requires a plausible
  standard message. Both modes at Normal or Deep use early parity-check
  estimates to rank unreliable bits, then check the result against the received signal.

  FT4 refines time and frequency together across the four synchronization
  blocks to recover weak signals whose timing shifts with frequency error.
  Normal and Deep also retry up to 30 promising misses per pass with the
  original timing held fixed during the frequency search. They use the
  synchronization frequency when a strong neighbor pulls the estimate away
  from the signal. Both depths also try coherent windows of seven and nine
  symbols. If the four FT4 sync blocks agree on a stable carrier phase, they
  use that phase for one more attempt at reading the data tones. A final
  retry aligns the four sync blocks while allowing a different phase on
  each block. Normal retries up to 16 remaining FT4 candidates this way
  and Deep up to 60. Deep also refines the frequency against the decoded waveform.

  Normal and Deep FT8 combine neighboring symbols over a range of carrier phases
  and check timing and frequency across the sync blocks. If the recording
  cuts off the start of a signal, the seven-symbol phase window requires
  support from at least two sync blocks. Additional phase windows
  require corroboration in two sync blocks and both halves of the data. Both
  depths can estimate the carrier phase between consecutive sync blocks.
  For signals that still haven't decoded, Normal tries correcting linear
  frequency drift among the top 32 candidates per pass and Deep the top 128.
  When subtraction still reveals signals in a period with at least ten decodes,
  Normal can rescan the remaining audio once and Deep up to twice, with at most
  120 candidates per scan.

  Deep keeps the full first FT8 search. On later FT8 passes and all FT4
  passes, it skips poorly synchronized candidates beyond the top 300 to
  limit CPU use. Deep FT8 checks marginal CRC-valid ordered-statistics
  results against two sync blocks and the data tones in both halves of
  the transmission. Before subtracting a strong, unassisted signal, it
  aligns the decoded waveform and tracks amplitude over three quarters of
  a symbol. It also retries overlapping candidates with a shorter subtraction
  window and a second fit to the original audio. Recent transmitter calls, frequencies
  and timings guide up to 32 unaided searches over the next four periods.

  Deep FT8 and FT4 also look for weak stations after subtracting stronger
  signals. They check up to 48 recently heard transmitters from the same
  even or odd period sequence, going back at most 16 periods. Callsigns help
  locate the signal. FT8 can also try a return to CQ or the common format
  of reports and acknowledgements. The decoder reads the current report or
  grid from the audio and checks the CRC and the strength of the remaining
  data tones. It never copies a previous report or grid.
  These history-assisted results are **read-only**, even when ready before
  the reply deadline. They never seed another search. Gaps, retuning and
  contact changes clear the live track history. The separate callsign cache
  still resolves hashes that `jt9` shows as `<...>`. It keeps calls heard in the last
  10 minutes of decoding, and drops the oldest above 3,072.

**Preview and Deep results.** With Hybrid and `jt9` available, or in Native Deep, Band Activity
can show the initial built-in results as a read-only **Preview**. Deep starts a
second native search after the Normal pass. Results ready when `jt9` returns
or times out join the final batch. In native-only Deep, the foreground waits
up to 1,000 ms on FT8 or 650 ms on FT4 from the start of decoding, including the
Normal pass. Most computers finish well before that. If the full search is still running at that deadline, unaided
messages from completed Deep passes can join the final batch. The remaining
results are display-only. While operating, native Deep drops to Normal without waiting
if the previous decode took more than 50 ms beyond that budget. A busy Deep worker
skips a new request instead of building a queue.

Only the final batch can be selected to call, advance a contact, trigger alerts
or enter the log. If `jt9` fails, the built-in results become final. Late results
from either decoder can add read-only **Deep** rows until the next decode.
These include unaided messages, native history-assisted messages and WSJT-X
`a1` CQ messages, for which only the CQ prefix was assumed. Hints from the
operator's current contact are excluded. Privacy mode hides both previews
and read-only Deep messages. Selecting Normal skips the background search.

**Early FT8 decodes.** As WSJT-X does, QSO Studio also decodes FT8 11.8 s
into the period, from the audio received so far. Stations calling show up
about two seconds sooner, so you have longer to choose. The early pass mostly
finds strong signals: the last symbols haven't arrived yet. It uses the built-in decoder at Fast
depth with no a-priori hints, whatever the decoder selection, and takes a few
milliseconds.

Early rows appear in Band Activity under **Early · receiving**. CQs Now
waits for the final decode, so its list doesn't change twice in two seconds.
Early rows are read-only, like a Preview. They can't be called, advance a contact, trigger
alerts or enter the log, PSK Reporter, `ALL.TXT` or the history that guides
Deep. The final decode at 13.9 s replaces them; call the station from there.
Privacy mode hides them.

The early pass runs on its own thread, and a busy pass skips a period rather
than queueing, so it can't delay the final decode or a reply. It is skipped
while transmitting or tuning, at Fast depth (WSJT-X skips it too), after a
decode that used the whole reply wait or made operation reduce the depth,
and for eight periods after an early pass that took more than 400 ms. FT4
and FT2 have no early pass: WSJT-X has none for FT4, and both modes decode
about a second or less after a transmission ends.

Set `QSOSTUDIO_OWN_DECODER=1` before launch to use just the built-in decoder
at the selected depth. Unset it to restore the saved selection.

Every final decode and transmission is also written to `ALL.TXT` in WSJT-X's format, for comparison.

`jt9` is found next to QSO Studio (including local Mac builds that bundle it), in WSJT-X's install, or where
`QSO_STUDIO_JT9` points.

After a band or mode change or a reconnect, old decode results are discarded. If you stop
or switch contacts while decoding, messages decoded without a-priori assistance can still
appear in Band Activity, but the old batch cannot advance the new contact.

**Experimental FT8 option.** With a compatible `jt9` (tested with WSJT-X 3.0.2 on Windows),
set `QSO_STUDIO_JT9_MT=1` before launch to try one multithreaded cycle with four workers
at Normal or Deep depth. QSO Studio checks the executable's help at startup and
keeps the usual arguments if the options are missing. This setting can recover
different signals and use more CPU. Fast, FT4,
the reply deadlines and the built-in fallback are unchanged. Compare the timed replay
below on your machine before using it. Unset the variable and restart to restore the default.

## LoTW

With uploads enabled, QSO Studio signs each logged contact with your LoTW callsign
certificate and uploads it. If the internet or LoTW is unavailable, uploads are queued,
survive restarts and are retried every 5 minutes. Contacts waiting for a certificate's
password go as soon as you enter it. When LoTW rejects a built-in upload, automatic
retries pause for the current session. To try again, update the certificate or station
location in Settings, or select **Retry now**. The activity log shows LoTW's reason.

**Settings › LoTW** has the certificates, station locations and the choice of signer:

- **Certificates.** **Import from TQSL** copies your callsign certificates, their keys
  and your station locations from TQSL. You can also import a `.p12` backup (**Save the
  callsign certificate** in TQSL) or load ARRL's `.tq6` for a request made in TQSL.
  QSO Studio keeps its own copies, readable only by your user account. A key
  protected by a password asks for it once each time QSO Studio starts. The password
  is never saved. **Back up** saves a `.p12` file TQSL can import. Settings warns
  60 days before a certificate expires. Renew it in TQSL, then import again.
- **Station locations** are the call sign, DXCC entity, grid, zones and, for some
  entities, state, county or province. They are checked the way TQSL checks them.
  Contacts are signed with the chosen location. If QSO Studio doesn't have that location,
  contacts wait until you import it or choose another. They are never signed with a
  different one. A contact logged at a [field grid](#pota-and-sota) is queued only when
  exactly one of your locations for the call has exactly that grid, and is signed with it.
  A queued contact whose grid, state or zone differs from the selected location
  waits for a matching location. The activity log identifies the mismatch. A contact
  outside the date range of your certificates waits for one that covers its QSO date.
- **Signer.** **Automatic** signs in QSO Studio when it has the station location and a
  certificate for its call sign. Otherwise it uses TQSL, if TQSL has that location.
  **Built in** and **TQSL** use only that one. TQSL signs with the TQSL station location
  of the same name. It can't sign field-grid contacts.

**Upload whole log** signs everything in the log and skips contacts already uploaded
from QSO Studio. Each signer keeps its own record of what it has uploaded. LoTW
ignores contacts it already has.

If the upload queue cannot be read, QSO Studio leaves the file intact. If a queue update
cannot be saved, new uploads may be only in memory. Keep the app open, back up and repair
`lotw_queue.json` or restore write access, then select **Settings › LoTW › Retry now**.
With automatic uploads enabled, storage is also retried every five minutes. After an
interrupted queue update, a contact may be signed again. LoTW keeps only one copy.

QSO Studio is not made, endorsed or supported by the ARRL.

## QRZ Logbook

QRZ can import QSOs and confirmations from LoTW for free. Other programs can only add
QSOs to a QRZ logbook through QRZ's Logbook API, and that needs a QRZ subscription. So
**Settings › QRZ Logbook** tells you when there's something to import, using the LoTW login
saved under [LoTW confirmations](#confirmations-and-awards).

- **Check LoTW** counts the QSOs LoTW received and the confirmations it made for your
  call sign, in any mode, since your last QRZ import. A new QSO that LoTW has already
  confirmed counts once, as a confirmation. With **Check LoTW every hour** on,
  this repeats hourly while QSO Studio is open, except in privacy mode or with field
  battery saver on. When the count goes from zero to something, the event log says so.
  If LoTW refuses the login, automatic checks wait six hours before trying again.
- **Import on QRZ** opens your QRZ logbook in the browser. There, choose
  Settings › LoTW Settings › Import. The count starts again from that moment.
- **Last QRZ import** sets the starting day yourself if you imported somewhere else. Until
  you do, the count starts from the first time this version of QSO Studio ran.

## State and region names

The map uses grids heard in `ALL.TXT` and can fall back to country locations for small
countries. Grids spanning a border can show both regions, such as Maryland / Pennsylvania.
Names come from [OpenStreetMap](https://www.openstreetmap.org)'s Nominatim, looked up once per
grid square and kept in `regions.json`. Only the grid square's coordinates are sent.

## FAQ

**Do I need WSJT-X?** No. QSO Studio has a [built-in decoder](#decoding). If WSJT-X is
running and controls the radio, QSO Studio leaves CAT alone, listens on the shared audio
input and follows WSJT-X's band and mode.

**What happens to my existing log?** QSO Studio seeds its own [ADIF log](#files) once from
the WSJT-X log. Writing new contacts back to `wsjtx_log.adi` is optional.

**Can I operate offline?** Local decoding and logging work offline. Map tiles, new region
lookups, PSK Reporter and LoTW need internet access. Pending uploads survive restarts.

**Does it support DXpeditions?** QSO Studio recognizes standard Fox/Hound exchanges.
See [SuperFox reception](#ft2-and-superfox-reception). See [frequency handling](#transmit-and-receive-frequencies).

**Can I try it without a radio?** Yes. Use a [dry run](#dry-run). The `--headless` option
alone only hides the window and can still operate real hardware.

## Troubleshooting

| Symptom | What to check |
|---|---|
| No decodes | Check **Settings › Audio**, the waterfall, band and mode. Look in **Activity** for audio or radio errors. |
| Radio won't connect | Check the [radio type](#radios), port and speed, and whether WSJT-X owns the radio. On Linux, check serial port permissions. |
| Phone can't connect | Check [network sharing](#phone-and-tablet) on the station computer and use the address shown there. |
| Uploads are waiting | Check the certificate (and its password), the station location in **Settings › LoTW** and internet access. The activity log says what's missing. [Queued uploads](#lotw) retry every five minutes. |
| Log or settings warning | Follow the [file recovery instructions](#files) before restarting. |

## Running without a window

- `qso-studio --headless` runs only the web page, for a radio computer with no screen.
- `--browser` opens the page in the default browser instead of a window.
- `--port N` or `--port=N` sets the port (default 8075). Use `--port 0` to let the system pick a free port.
- `--help` shows the command-line options and `--version` prints the version. Invalid options or port values exit with status 2.

A second launch can open an existing QSO Studio session on the same port and in the same mode
(live or simulated). If another service owns the port, choose another port or close that service.

## Files

QSO Studio keeps everything in one folder (`QSO_STUDIO_DATA` sets another):

- **Windows:** `%APPDATA%\QSO Studio`
- **macOS:** `~/Library/Application Support/QSO Studio`
- **Linux:** `~/.local/share/qso-studio`

| File | Contents |
|---|---|
| `settings.json` | Settings |
| `goals-v1.json` | Saved goals, station call and grid, starting points and active selection. If unreadable, back it up and repair it or move it aside before restarting. |
| `goals-v1.lock` | Coordinates goal updates across instances |
| `imports/lotw.adi` | Optional LoTW report for local preview and import |
| `lotw-sync-v1.json` | Per-station sync dates, automatic sync preference and OS credential references. Credentials stay in the system store. |
| `confirmations-v1.json` | Applied LoTW receipts and per-station update information. Back up before restoring older data. |
| `qrz-import-v1.json` | Last QRZ import date, hourly check preference and the latest counts |
| `wspr-history-v1/` | Local WSPR spots by UTC hour, retained up to seven days. Close the app before removing these files. |
| `sstv/` | SSTV pictures received and sent, named by UTC time, frequency and mode. The newest 500 are kept. |
| `js8/` | `messages.txt`, the JS8 messages received and sent. At 4 MB it becomes `messages-old.txt` and a new one begins. |
| `history-v1/` | Optional daily listening aggregates. Manage retention and clearing in Settings. |
| `scout-recovery-v1.json` | Original receiver settings for an interrupted survey. Resolve the recovery prompt before removing this file. |
| `qsostudio_log.adi` | Your log. Seeded once from WSJT-X's log; optionally also written to `wsjtx_log.adi` |
| `ALL.TXT` | Every decode and transmission |
| `portable-draft.json` | Last confirmed portable site for manual recovery |
| `portable-catalog.json` | Local park and summit lists, saved references and source dates |
| `catalog-imports/` | Optional operator-supplied POTA and SOTA CSV files |
| `lotw_queue.json` | Contacts waiting to upload |
| `lotw-certificates.json` | Your LoTW callsign certificates and keys, readable only by you. Keys keep the password they were imported with. |
| `lotw-locations.json` | LoTW station locations |
| `lotw-signed.jsonl` | Contacts uploaded by QSO Studio's signer, so the whole log can be sent again |
| `LoTW/` | Upload files: the last few LoTW rejected, and TQSL's failed ones for a week |
| `LoTW/Backups/` | Certificate backups (`.p12`) saved from Settings › LoTW |
| `regions.json` | States and regions already looked up, by grid |
| `qsostudio_log.pending.json` | Pending local ADIF writes. Keep this file during recovery. |
| `qsostudio_log.lock` | Coordinates log updates across instances |
| `diagnostics-v1.json` | Up to 128 recent diagnostic events |

Before reverting to a build without watchlists, back up the station folder. Older Goals
builds can reject `goals-v1.json` with pinned lists. Restore a compatible copy when
downgrading, and keep the newer file for use when upgrading again.

If a log write fails, QSO Studio retries after 15 seconds and checks pending writes on startup.
If the warning says contacts are only in memory, keep the app open and restore write access.
If settings are unreadable, QSO Studio leaves the original file intact and starts with temporary
settings. Back up and repair the file or move it aside before restarting.

## Support

[Report a bug or request a feature](https://github.com/jbohack/qso-studio/issues). For bugs,
include your operating system, QSO Studio version, radio model and steps to reproduce.

For troubleshooting, open **Activity › Copy support report** on the station computer. Review
the JSON before sharing it. The report includes diagnostic event categories and session
counts for FT8 and FT4, including decoder fallbacks, skipped periods and last and maximum
decode times in milliseconds. It excludes contact details, device names and file paths.

QSO Studio is free. If it's useful to you, you can support its development on
[Ko-fi](https://ko-fi.com/jbohack). The same link is at the end of Settings.

## Development

### Building from source

Install stable Rust with [rustup](https://rustup.rs) and a C compiler. Use MSVC Build Tools
on Windows, Xcode Command Line Tools on macOS or `build-essential` on Linux.
On Ubuntu, install the desktop build dependencies used by the [release workflow](.github/workflows/build.yml).

```sh
sudo apt-get install build-essential pkg-config libasound2-dev libudev-dev libwebkit2gtk-4.1-dev libgtk-3-dev
```

From the repository root, build the executable in `target/release/`.

```sh
cargo build --release -p qso-studio
```

To create a distribution archive, run `packaging/package.sh` in Bash. It rebuilds the app
and **replaces `dist/`**. On Windows, use Git Bash with 7-Zip on PATH. Set `QSO_STUDIO_ISCC`
to Inno Setup 6's `ISCC.exe` to build the installer alongside the ZIP.

On macOS, `./build.sh` builds and signs `~/Applications/QSO Studio.app` and bundles `jt9`
when WSJT-X and its required libraries are available. If QSO Studio is operating, the script
waits for **Stop** before replacing the app (`FORCE_INSTALL=1` skips the wait). It reopens
the app if it was running.

### Testing

[GitHub Actions](.github/workflows/ci.yml) runs workspace tests and a headless build on
Linux, macOS and Windows for pull requests and pushes to `main`. Linux also runs Clippy
and Windows checks the C decoder against a WAV recording. Changes limited to `README.md`
and `docs/` skip CI. New updates cancel older runs for the same PR or branch.

Use stable Rust with Clippy and a C compiler. The `ci` profile keeps release optimizations
for DSP, disables LTO and uses parallel code generation. To reproduce release checks,
replace `--profile ci` with `--release` in the first three commands.

```sh
cargo test --locked --workspace --profile ci
cargo clippy --locked --workspace --profile ci --all-targets -- -D warnings
cargo build --locked --profile ci -p qso-studio --no-default-features

# Compare verified log updates to complete rebuilds on disposable logs
cargo test --locked --release -p qso-station --lib log_view_latency -- --ignored --nocapture

# Optional synthetic loopback and timed FT8 replay (use jt9 by default)
cargo test --locked --release -p qso-ftx --test ota_loopback -- --ignored --nocapture
cargo test --locked --release -p qso-ftx --test ft8_replay -- --ignored --nocapture

# Seeded FT8 and FT4 signals, including fading, drift, overlap and noise
cargo test --locked --release -p qso-ftx --test decoder_stress -- --ignored --nocapture

# Repeatable FT2 and WSPR receive benchmarks with synthetic signals
cargo test --locked --release -p qso-ftx --test ft2_bench -- --ignored --nocapture
cargo test --locked --release -p qso-ftx --test wspr_tests benchmark_native_receive -- --ignored --nocapture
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
- **Timed FT8 replay** (`crates/ftx/tests/ft8_replay.rs`) runs nine recordings three times
  and reports when local rows were ready, final decode times, fallbacks and matches
  against WSJT-X. The nine recordings contain 90 reference rows and 87 distinct
  messages. For repeated messages in a slot, the distinct count uses the strongest copy.
  Set `QSO_STUDIO_REPLAY_PASSES` to change the run length or `QSO_STUDIO_REPLAY_DEPTH`
  to request depth 1, 2 or 3. Set `QSO_STUDIO_REPLAY_LOCAL=1` to time just the built-in
  decoder at that fixed depth, even without WSJT-X. For replay only,
  `QSO_STUDIO_REPLAY_LOCAL_DEPTH` overrides the built-in depth independently.
  The first pass lists missed and additional messages.
- **Directory replay** uses the same `ft8_replay` command. Set `QSO_STUDIO_REPLAY_DIR`
  to a folder of single-period WAVs (12 kHz mono, 16-bit PCM), and
  `QSO_STUDIO_REPLAY_MODE` to `FT8` or `FT4`. For example, unpack one of the
  on-air suites
  and point it at the folder containing the 240 recordings. It reads each file once
  at the live cutoff, padding shorter files with silence. By default it compares
  the built-in decoder with offline `jt9` at the same depth, without station context.
  Messages must agree within 5 Hz for FT8 or 8 Hz for FT4. A result unique to one
  decoder needs independent verification. Use `QSO_STUDIO_REPLAY_LOCAL=1` to skip
  the external comparison. Unset `QSO_STUDIO_REPLAY_DIR` to return to the nine fixtures.
- **Generic CQ a-priori decoding** uses the native station's generic CQ template
  in directory replay, fresh native runs of the three-way comparison, and
  miss attribution, with no local or DX callsign context. Set
  `QSOSTUDIO_NATIVE_CQ_AP=0` to reproduce the previous replay configuration.
  Use the same setting for comparison and attribution.
- **Three-way comparison** runs QSO Studio, WSJT-X and JTDX Contest Edition
  against the same recordings at the live audio cutoff. With Python 3.11 or
  newer, unpack the on-air suites under one directory (`ft8_onair_1h`,
  `ft4_onair_1h`, optional `crowded_band`). Run from the repository root with
  the two decoder executables on your path or supply their full paths.

  ```sh
  python scripts/decoder_compare.py --mode FT8 --suite /path/to/suites --wsjtx jt9 --jtdx jtdxjt9 --output target/compare-ft8
  ```

  Use `--mode FT4` with a new output directory for FT4. Add `--limit 5` for a
  smoke test. For a depth comparison, use `--jtdx-preset default --depth 2`
  for Normal and `--jtdx-preset default --depth 3` for Deep in separate
  output directories. Depth applies to all three fresh runs. The original
  `suite` preset adds MaxDec options for JTDX FT8. Archived TSVs retain
  their original settings. The directory contains per-decoder TSVs and `summary.json`.
  Reuse matching prior runs with `--wsjtx-tsv`, `--jtdx-tsv` or `--qso-tsv`.
  Use the same recordings and cutoff. `missing_wsjtx.tsv` lists every in-band
  WSJT-X message the native decoder missed, weakest first. Add
  `--require-wsjtx-coverage` to return a failing status for any miss across the
  selected recordings, or when WSJT-X returned no in-band messages. Extra
  messages cannot offset a miss. Counts show agreement by message and
  frequency, with SNR bins from the reference decoder. Native Deep totals
  include display-only history matches. The native replay clears signal tracks
  at gaps in the WAV timestamps, between dates and before undated fixtures.
  Counts measure recovery after the full
  search finishes, regardless of the reply deadline. Only the crowded files
  have reference lists. JTDX reports internal receive time. The WSJT-X time
  includes starting its process for each slot.
- **Miss attribution** explains each reference message the native decoder
  missed. It replays the recordings with a trace of every search candidate,
  then checks each reference message against the audio and tries the native
  demodulator from the best match. Each miss is labeled with the first stage
  that lost it: no nearby candidate, failed sync, failed decode, or a correct
  message rejected by the message checks. The label also says whether the
  message decodes when started from the best match. For misses that
  synchronize but don't decode, it compares the soft bits with the message's
  true codeword. It reports wrong-sign bits and the information each bit
  carries, both at the decoder's scale and at the best scale. It also reports
  whether LDPC then decodes, side by side with decoded messages. Pass the
  archived reference TSVs and, for JTDX, its raw output to count its
  annotations.

  ```sh
  python scripts/decoder_attribution.py --mode FT8 --wavs /path/to/suites/ft8_onair_1h --wsjtx-tsv wsjtx.tsv --jtdx-tsv jtdx.tsv --jtdx-log jtdx.log --raw target/attrib/ft8-raw.tsv --summary target/attrib/ft8.json
  ```

  Use `--depth 2` for Normal and `--reuse` to analyze an existing `--raw` file
  again. Include all reference files in the original run so the replay has
  a probe for each message you want to analyze.
  The raw replay and the optional `--details` file name stations, so
  keep them private. The printed summary contains only counts.
- **Synthetic stress** runs 24 seeded periods per mode at depth 2 by default.
  Set `QSO_STUDIO_REPLAY_DEPTH` to select depth, `QSO_STUDIO_STRESS_PASSES` to
  increase the number of seeds and `QSO_STUDIO_STRESS_JT9=1` to compare offline
  WSJT-X. The test reports recovery by signal level and scenario, latency and
  unexpected messages. No radio is used.
- **FT2 reference replay** uses the JTDX CE synthetic FT2 suite.
  Set `QSO_STUDIO_FT2_REFERENCE` to the directory containing the WAVs and
  `ft2_periods_truth.tsv`. Set `QSO_STUDIO_FT2_CAPTURE_SAMPLES=38400` for the
  live cutoff or leave it unset for all 45,000 samples. Run
  `cargo test --locked --release -p qso-ftx --test ft2_tests decodes_jtdx_reference -- --ignored --nocapture`.
  The test reports a correction for one manifest entry in `260829_235100.wav`.
  WSJT-X confirmed the free-text correction on the time-doubled audio.
- **WSPR cross-checks** use `QSO_STUDIO_WSPR_SAMPLE` pointing to the
  [WSJT-X sample 150426_0918.wav](https://sourceforge.net/projects/wsjt/files/samples/WSPR/150426_0918.wav/download)
  and `QSO_STUDIO_WSPRD` pointing to the standalone WSJT-X `wsprd` executable.
  Run `cargo test --locked --release -p qso-ftx --test wspr_tests -- --include-ignored --nocapture --test-threads=1`
  to check both directions and time the receiver.

On Windows, use the [station soak test](Tests/Windows-StationSoak.ps1) after building
the release executable. It uses temporary settings, a simulated station and a free loopback
port. It checks the idle station APIs and reports timing, memory, threads and handles.
It stops its own test process when finished. It does not exercise physical audio or RF.

```powershell
.\Tests\Windows-StationSoak.ps1 -DurationSeconds 600 -IntervalSeconds 2
```

### Dry run

A dry run uses a simulated radio and silent audio. It skips physical devices, WSJT-X imports
and LoTW uploads. By default it keeps its data under `simulation/` in the data folder.
Explicit `QSO_STUDIO_DATA`, `QSOSTUDIO_SIM_LOG` and `QSOSTUDIO_SIM_ALL` paths are honored,
so use separate test paths. `QSOSTUDIO_SIM_OUT` no longer opens a physical output.

After a desktop build, run one of these examples from the repository root in a fresh shell
with port 8076 free. Confirm **DRY RUN: simulated radio, silent audio** in **Activity**.

**Windows PowerShell** (close this shell afterward to clear the simulation settings)

```powershell
$data = New-Item -ItemType Directory -Path (Join-Path $env:TEMP ([guid]::NewGuid().ToString()))
$env:QSOSTUDIO_SIMULATE = '1'
$env:QSO_STUDIO_DATA = $data.FullName
$env:QSOSTUDIO_SIM_LOG = Join-Path $data.FullName 'dry.adi'
.\target\release\qso-studio.exe --port 8076
```

**macOS and Linux**

```sh
data=$(mktemp -d) &&
  QSOSTUDIO_SIMULATE=1 QSO_STUDIO_DATA="$data" QSOSTUDIO_SIM_LOG="$data/dry.adi" \
  target/release/qso-studio --port 8076
```

### Web interface and releases

- **Web page:** `Resources/web` (plain HTML, CSS and JavaScript; no build step; built into the
  app). With `QSOSTUDIO_WEB_DIR=$PWD/Resources/web`, the app serves the files from there, so a
  page reload picks up edits. The data comes from `/api/<name>` (`crates/station/src/api.rs`).
  See the [interface guide](docs/ui-design.md) for shared controls, labels and layout checks.
- **Releases** run through `.github/workflows/build.yml` on version tags. The workflow tests
  and packages Windows (ZIP and installer), macOS and Linux (x86-64 and ARM64), then publishes
  a GitHub Release. To release, set `version` in Cargo.toml, commit, then
  `git tag v<version> && git push origin v<version>` (a tag that doesn't match the version stops
  before anything builds).

### Layout

```
crates/
  common/    shared types: modes, bands, calls, grids, paths
  ftx/       FT8/FT4, FT2, WSPR, SuperFox reception, optional jt9 and QSO sequencing
  radio/     CAT (Yaesu, Kenwood, FX-4CR, Icom, FT-817, Hamlib's rigctld), PTT, serial ports, unkey-on-crash
  js8/       JS8 modem, message coding and assembly
  sstv/      SSTV decoder and encoder
  audio/     radio audio in and out, resampling, the waterfall
  data/      the log and statistics, LoTW queue, PSK Reporter, propagation, regions
  lotw/      LoTW signing: certificates, station locations, TQSL's upload format
  station/   the station: decoding, Tx timing, logging; the web page's server and API
  app/       the program: window, menus, command line
Sources/FTX/ FT8/FT4 encoder and decoder (C, from ft8_lib)
Resources/   icons, country file (cty.dat), jt9 notice, TQSL's config.xml
  web/         the page (Leaflet in web/vendor)
packaging/   Info.plist, Linux desktop entry and installer, package.sh
Tests/       sample recordings, C decoder tests
```

## License

QSO Studio is free software: you can redistribute it and/or modify it under the terms of the
[GNU General Public License](LICENSE), version 3 or (at your option) any later version. It comes
with no warranty. Copyright © 2026 jbohack.

## Credits and licenses

The parts below keep their own licenses.

- [ft8_lib](https://github.com/kgoba/ft8_lib) by Kārlis Goba: MIT (`Sources/FTX/LICENSE-ft8_lib.txt`)
- [JS8Call](https://github.com/js8call/js8call) © 2018 Jordan Sherer (KN4CRD) and contributors:
  GPL version 3. The JS8 modem and message coding (`crates/js8`) are written from its source, and
  use its word list and tables.
- `jt9` from [WSJT-X](https://wsjt.sourceforge.io) by Joe Taylor K1JT and the WSJT Development
  Group, and FFTW: GPLv3, optionally bundled by `build.sh` on macOS and run as a separate program
  (`Resources/JT9-NOTICE.txt`)
- Country file `cty.dat` by AD1C ([country-files.com](https://www.country-files.com))
- `config.xml` from [TrustedQSL](https://www.arrl.org/tqsl-download) (TQSL), version 11.35,
  compressed in `Resources/tqsl/`: Copyright © 2001-2015 American Radio Relay League, Inc.;
  portions © 2003-2026 The TrustedQSL Developers. BSD-style licence (`Resources/tqsl/LICENSE.txt`).
  The licence does not allow "Logbook of the World", "LoTW" or ARRL's marks in a product name
  without permission, or the use of the ARRL's or contributors' names to endorse or promote
  products. QSO Studio is not made, endorsed or supported by the ARRL. QSO Studio's signer
  follows TQSL's file formats. A newer `config.xml` from an installed TQSL is used when present.
- [Leaflet](https://leafletjs.com) 1.9.4 for the web page's maps: BSD-2-Clause
  (`Resources/web/vendor/LICENSE-leaflet.txt`). Map tiles and imagery © Esri and its partners.
- [Natural Earth](https://www.naturalearthdata.com) 1:50m countries and US, Canadian and Australian state and province lines
  for the Political map style: public domain, simplified (`Resources/web/vendor/LICENSE-naturalearth.txt`).
  Made with Natural Earth.
