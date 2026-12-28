# Radios, PTT and safety

Which radios work and how, and what QSO Studio does to protect them.

[Back to the README](../README.md)

## Radios

**Settings › Radio › Radio type** says which commands the radio speaks:

| Radio type | Radios |
|---|---|
| **Find out** (the default) | checks the radio ID, distinguishes F5BUD from Kenwood by firmware reply, then tries Icom |
| **Yaesu** | FT-991/991A, FT-891, FT-710, FTdx10, FTdx101, FT-450, FT-950, FTdx1200/3000/5000 |
| **Kenwood, Elecraft, FlexRadio** | TS-480, TS-590S/SG, TS-890, TS-990, TS-2000; K3, K4, KX2, KX3; Flex (SmartSDR CAT); SDRs posing as a TS-2000 |
| **FX-4CR (F5BUD)** | [BG2FX FX-4CR with F5BUD V2 firmware](#fx-4cr-with-f5bud-firmware), tested with 2.19 over USB |
| **Icom (CI-V)** | IC-7300, IC-705, IC-7610, IC-9700, IC-905, IC-7100, IC-7851, IC-7600, IC-7410, IC-9100, IC-7200, IC-7000, IC-718, IC-746/756…, and the Xiegu G7250 (tested). The CI-V address is found by asking, or set it (the G7250's is in its system menu). |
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
  connections can prevent release. See the [Windows shutdown audit](windows-shutdown-audit.md)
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
  you on (300 Hz off it if that brings no RR73), and its RR73 logs the QSO with no 73. [SuperFox reception](modes.md#ft2-and-superfox-reception)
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
