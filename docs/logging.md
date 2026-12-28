# LoTW, confirmations and QRZ

Signing and uploading contacts, and tracking confirmations and awards.

[Back to the README](../README.md)

## LoTW

**Automatic uploads are on by default.** To disable them, turn off **Upload each QSO to
LoTW as it's logged** in **Settings › LoTW** before logging a contact.
QSO Studio can use an existing TQSL station location and certificate on first launch.

With uploads enabled, QSO Studio signs each logged contact with your LoTW callsign
certificate and uploads it. If the internet or LoTW is unavailable, uploads are queued,
survive restarts and are retried every 5 minutes. Contacts waiting for a certificate's
password go as soon as you enter it. When LoTW rejects a built-in upload, automatic
retries pause for the current session. To try again, update the certificate or station
location in Settings, or select **Retry now**. The activity log shows LoTW's reason.

**Settings › LoTW** has the certificates, station locations and the choice of signer:

- **Certificates.** **Import from TQSL** copies your callsign certificates, their keys
  and your station locations from TQSL. You can also import a `.p12` backup (**Save the
  callsign certificate** in TQSL) or load ARRL's `.tq6` (up to 1 MB) for a request made in TQSL.
  QSO Studio keeps its own copies, readable only by your user account. A key
  protected by a password asks for it once each time QSO Studio starts. The password
  is never saved. **Back up** saves a `.p12` file TQSL can import. Settings warns
  60 days before a certificate expires. Renew it in TQSL, then import again.
- **Station locations** are the call sign, DXCC entity, grid, zones and, for some
  entities, state, county or province. They are checked the way TQSL checks them.
  Contacts are signed with the chosen location. If QSO Studio doesn't have that location,
  contacts wait until you import it or choose another. They are never signed with a
  different one. A contact logged at a [field grid](operating.md#pota-and-sota) is queued only when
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

## Confirmations and awards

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
