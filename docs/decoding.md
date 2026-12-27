# Decoding

The decoders, what each one does and when its results can be used.

[Back to the README](../README.md)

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

FT2 always uses the [native FT2 decoder](modes.md#ft2-and-superfox-reception) for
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
the reply deadlines and the built-in fallback are unchanged. Compare the [timed
replay](development.md#testing) on your machine before using it. Unset the variable and restart to restore the default.
