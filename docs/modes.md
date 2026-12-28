# FT2, SuperFox, WSPR, SSTV and JS8

How to use the modes beyond FT8 and FT4.

[Back to the README](../README.md)

## FT2 operating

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

## FT2 and SuperFox reception

The native FT2 decoder uses the first 3.2 seconds of complete 12 kHz audio in each
period. It searches the captured samples directly and can recover a late signal
when its data arrived before the cutoff but its last sync block did not.
Signal strength is approximate. Optional external FT2 messages appear separately
in **Band Activity › SuperFox and external decodes**.

Native SuperFox reception runs during idle, connected FT8 listening on even periods
(00 and 30 seconds UTC). Look in **Band Activity › SuperFox and external decodes** for **Local audio**.
Enable **Super Hound** for priority decoding and contact controls. No external decoder
is required for FT2, SuperFox or WSPR.

### Super Hound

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

### Optional receiver feeds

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

## WSPR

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

### WSPR beacon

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

## SSTV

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

### Sending a picture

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

## JS8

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

### Sending a message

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

### Automatic answers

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
