# Files and command line

Where QSO Studio keeps its data, how to recover it, and how to run without a window.

[Back to the README](../README.md)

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

## Running without a window

- `qso-studio --headless` runs only the web page, for a radio computer with no screen.
- `--browser` opens the page in the default browser instead of a window.
- `--port N` or `--port=N` sets the port (default 8075). Use `--port 0` to let the system pick a free port.
- `--help` shows the command-line options and `--version` prints the version. Invalid options or port values exit with status 2.

A second launch can open an existing QSO Studio session on the same port and in the same mode
(live or simulated). If another service owns the port, choose another port or close that service.
